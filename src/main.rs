//! Entry point and the two pipelines.
//! Host: capture (main thread) -> encode H.264 + encrypted send (sender thread); a third thread sends the
//! cursor. Client: receive + decode (worker thread) -> window (main thread, see `view`).
//! `setup` is a standalone wizard and is not part of the streaming path.
mod capture;
mod net;
mod proto;
mod setup;
#[cfg(windows)]
mod vdisplay;
mod view;

use anyhow::Result;
use clap::{Parser, Subcommand};
use proto::Msg;
use std::{
    sync::{Arc, Mutex, mpsc::{self, RecvTimeoutError}},
    thread,
    time::{Duration, Instant},
};

/// Periodic IDR so a decoder that hit an error resyncs quickly.
const IDR_EVERY: Duration = Duration::from_secs(2);
/// Re-encode the last picture this many times once the screen goes static: H.264 P-frames
/// refine quality, otherwise text can stay blurry after a big change.
const REFINE: u8 = 3;

/// Command-line root: one subcommand per role.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

/// Subcommands: `host`, `client`, `setup`.
#[derive(Subcommand)]
enum Cmd {
    /// PC principale: cattura un monitor e lo trasmette
    Host {
        #[arg(long, default_value = "0.0.0.0:7878")]
        addr: String,
        /// PIN condiviso; se omesso ne genera uno a 6 cifre
        #[arg(long)]
        pin: Option<String>,
        /// id monitor da condividere (vedi --list)
        #[arg(long)]
        monitor: Option<u32>,
        #[arg(long)]
        list: bool,
        /// ogni secondo: fps inviati, ms medi di encode, kbit/s
        #[arg(long)]
        stats: bool,
    },
    /// Secondo schermo: mostra il video dell'host (solo display)
    Client {
        addr: String,
        #[arg(long)]
        pin: String,
    },
    /// Procedura guidata: installa le dipendenze esterne (con conferma)
    Setup {
        #[arg(long, value_enum)]
        role: Option<setup::Role>,
        /// salta le domande di conferma
        #[arg(long)]
        yes: bool,
        /// stampa il piano senza scaricare/eseguire nulla
        #[arg(long)]
        dry_run: bool,
        /// simula un altro OS (solo con --dry-run)
        #[arg(long, hide = true)]
        os: Option<String>,
    },
}

/// Dispatches the subcommand.
fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Host { addr, pin, monitor, list, stats } => host(addr, pin, monitor, list, stats),
        Cmd::Client { addr, pin } => client(addr, pin),
        Cmd::Setup { role, yes, dry_run, os } => setup::run(role, yes, dry_run, os),
    }
}

/// Windows: report physical pixels everywhere. A DPI-unaware host gets the cursor in coordinates scaled by
/// the monitor's DPI (the virtual monitor sits at 150%) while the monitor rect is physical, so the cursor
/// drawn on the client lands off target.
#[cfg(windows)]
fn dpi_aware() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(v: isize) -> i32;
    }
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
    unsafe { SetProcessDpiAwarenessContext(-4) };
}

/// A mirror nobody touches would let the display sleep. Windows: keep screen and system awake (the flag is
/// per thread, so call this from the thread that lives as long as the program). macOS: `caffeinate` tied to
/// our pid, it exits with us. Linux: not handled.
fn keep_awake() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        // ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        unsafe { SetThreadExecutionState(0x8000_0003) };
    }
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        if std::process::Command::new("caffeinate").args(["-d", "-i", "-w", &pid]).spawn().is_err() {
            eprintln!("caffeinate non disponibile: lo schermo potrebbe spegnersi");
        }
    }
}

/// Host: waits for ONE client (the listener is dropped after `accept`), then streams the chosen monitor
/// until the client disconnects or a thread fails.
fn host(addr: String, pin: Option<String>, monitor: Option<u32>, list: bool, stats: bool) -> Result<()> {
    #[cfg(windows)]
    dpi_aware();
    if list {
        for m in capture::list_monitors()? {
            println!("{} {} {}x{}+{}+{}{}", m.id, m.name, m.w, m.h, m.x, m.y, if m.primary { " (primary)" } else { "" });
        }
        return Ok(());
    }
    // main thread lives for the whole session, so the Windows per-thread flag sticks
    keep_awake();
    // The virtual monitor exists only while the host runs: switched on here (Windows asks permission),
    // switched off when `_vmon` is dropped. With --monitor the user shares an existing screen instead.
    #[cfg(windows)]
    let _vmon = if monitor.is_none() {
        match vdisplay::start() {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("{e:#}");
                None
            }
        }
    } else {
        None
    };
    let pin = pin.unwrap_or_else(|| {
        use std::hash::{BuildHasher, RandomState};
        // std-only randomness (RandomState is seeded by the OS); 6 digits, not a secret-grade generator
        format!("{:06}", RandomState::new().hash_one(0u8) % 1_000_000)
    });
    println!("PIN: {pin}  in ascolto su {addr}");
    let (tx, mut rx) = net::listen(&addr, &pin)?.split();
    println!("client connesso");

    // The client reports its screen size once (`Msg::Hello`). The reader thread then keeps draining the
    // stream: nothing else is expected, but an unread socket must not back up.
    let (hello_tx, hello_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut hello_tx = Some(hello_tx);
        while let Ok(m) = rx.recv() {
            if let Msg::Hello { w, h } = m {
                if let Some(t) = hello_tx.take() {
                    let _ = t.send((w, h));
                }
            }
        }
    });
    // Make the virtual monitor exactly the client's size, so the video is shown 1:1 on any screen. Only for
    // the monitor we pick ourselves (no --monitor): an explicit monitor is shared as it is. Windows only:
    // elsewhere there is no virtual display yet (mirror).
    #[cfg(windows)]
    if monitor.is_none() {
        match hello_rx.recv_timeout(Duration::from_secs(10)) {
            Ok((w, h)) => {
                // H.264 (YUV 4:2:0) needs even sizes; an odd window loses at most one pixel row/column
                if let Err(e) = vdisplay::fit(w & !1, h & !1) {
                    eprintln!("risoluzione del monitor virtuale non adattata: {e:#}");
                }
            }
            Err(_) => eprintln!("il client non ha inviato la sua risoluzione: monitor lasciato com'e"),
        }
    }
    #[cfg(not(windows))]
    drop(hello_rx);
    // created after the resize: the monitor id/rect can change when the driver reloads
    let mut cap = capture::Capturer::new(monitor)?;
    let rect = cap.rect();

    // Pipeline: capture (here) -> encode+send thread; cursor in its own thread at ~125 Hz.
    // The rendezvous channel (0) caps queueing: capture waits instead of building a stale backlog.
    // Frames and cursor updates both write to the same encrypted stream: the Mutex serializes whole
    // messages so records of different messages never interleave (and the nonce counter stays ordered).
    let tx = Arc::new(Mutex::new(tx));
    let tx_cur = tx.clone();
    thread::spawn(move || {
        let Ok(cur) = capture::CursorReader::new(rect) else { return };
        let mut last = None;
        loop {
            let c = cur.get();
            // send only on change: an idle cursor costs no bandwidth
            if c != last {
                if tx_cur.lock().unwrap().send(&Msg::Cursor(c)).is_err() {
                    return;
                }
                last = c;
            }
            // ~125 Hz
            thread::sleep(Duration::from_millis(8));
        }
    });
    let (ftx, frx) = mpsc::sync_channel::<(u32, u32, Vec<u8>)>(0);
    let sender = thread::spawn(move || -> Result<()> {
        let mut enc = capture::H264::new()?; // one encoder per connection: first frame is IDR
        let (mut w, mut h, mut refine) = (0, 0, 0);
        let mut last_idr: Option<Instant> = None;
        let (mut t0, mut n, mut enc_t, mut bytes) = (Instant::now(), 0u32, Duration::ZERO, 0usize);
        loop {
            match frx.recv_timeout(Duration::from_millis(50)) {
                // new picture: reload and arm REFINE re-encodes of the same picture
                Ok((fw, fh, rgba)) => {
                    enc.load(fw, fh, &rgba)?;
                    (w, h, refine) = (fw, fh, REFINE);
                }
                // static screen: re-encode the last picture to let P-frames sharpen it
                Err(RecvTimeoutError::Timeout) if refine > 0 => refine -= 1,
                // idle: send nothing
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            let t = Instant::now();
            // IDR on the first frame and then every IDR_EVERY; between them only P-frames
            let idr = last_idr.is_none_or(|i| i.elapsed() >= IDR_EVERY);
            // None = encoder emitted nothing
            let Some((keyframe, data)) = enc.encode(idr)? else { continue };
            enc_t += t.elapsed();
            if keyframe {
                last_idr = Some(Instant::now());
            }
            (n, bytes) = (n + 1, bytes + data.len());
            tx.lock().unwrap().send(&Msg::Frame { w, h, keyframe, data })?;
            // --stats: one line per second, counters reset after printing
            if stats && t0.elapsed() >= Duration::from_secs(1) {
                let s = t0.elapsed().as_secs_f64();
                println!(
                    "{:.1} fps  encode {:.1} ms  {:.0} kbit/s",
                    n as f64 / s,
                    enc_t.as_secs_f64() * 1000.0 / n as f64,
                    bytes as f64 * 8.0 / 1000.0 / s
                );
                (t0, n, enc_t, bytes) = (Instant::now(), 0, Duration::ZERO, 0);
            }
        }
    });
    let frame_dt = Duration::from_millis(16); // ponytail: 60fps cap; capture itself (~20ms) is the real limit
    loop {
        let t = Instant::now();
        if let Some(f) = cap.next_frame()? {
            if ftx.send(f).is_err() {
                return sender.join().expect("sender thread panicked"); // sender stopped: report why
            }
        }
        thread::sleep(frame_dt.saturating_sub(t.elapsed()));
    }
}

/// Client: connects, decodes on a worker thread and hands finished images to the window loop,
/// which owns the main thread (winit requires it on some platforms).
fn client(addr: String, pin: String) -> Result<()> {
    keep_awake();
    let (mut tx, mut rx) = net::connect(&addr, &pin)?.split();
    // the window reports its size here once; the only thing the client ever sends
    let (hello_tx, hello_rx) = mpsc::channel();
    thread::spawn(move || {
        if let Ok((w, h)) = hello_rx.recv() {
            let _ = tx.send(&Msg::Hello { w, h });
        }
    });
    let (msg_tx, msg_rx) = mpsc::channel();
    thread::spawn(move || {
        // H.264 decode here, off the UI thread, so a slow decode never freezes the window
        let mut dec = view::H264::new();
        while let Ok(m) = rx.recv() {
            let ev = match m {
                Msg::Frame { keyframe, data, .. } => match dec.decode(keyframe, &data) {
                    Some(i) => view::Ev::Frame(i),
                    // waiting for a keyframe or decoder error: show nothing new
                    None => continue,
                },
                Msg::Cursor(c) => view::Ev::Cursor(c),
                // client -> host only; a host never sends it
                Msg::Hello { .. } => continue,
            };
            if msg_tx.send(ev).is_err() {
                break;
            }
        }
        eprintln!("connessione chiusa");
    });
    view::run(msg_rx, hello_tx)
}

