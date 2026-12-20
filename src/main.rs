//! Entry point and the two pipelines.
//! Host: capture (main thread) -> encode H.264 + encrypted send (sender thread); a third thread sends the
//! cursor. Client: receive + decode (worker thread) -> window (main thread, see `view`).
//! `setup` is a standalone wizard and is not part of the streaming path.
//! No subcommand = the GUI (`gui`), which drives the same `host_session` / `client_stream` / `setup::plan`.
mod capture;
mod gui;
mod net;
mod proto;
mod setup;
#[cfg(windows)]
mod vdisplay;
#[cfg(target_os = "macos")]
mod vdisplay_mac;
mod view;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use proto::Msg;
use std::{
    net::{Shutdown, SocketAddr, TcpListener},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc::{self, RecvTimeoutError}},
    thread,
    time::{Duration, Instant},
};

/// Periodic IDR so a decoder that hit an error resyncs quickly.
const IDR_EVERY: Duration = Duration::from_secs(2);
/// Re-encode the last picture this many times once the screen goes static: H.264 P-frames
/// refine quality, otherwise text can stay blurry after a big change.
const REFINE: u8 = 3;

/// Command-line root: one subcommand per role; none = GUI.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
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

/// Dispatches the subcommand; without one, opens the GUI.
fn main() -> Result<()> {
    match Cli::parse().cmd {
        None => {
            #[cfg(windows)]
            {
                // opened by double click: drop the console window Windows gave this command-line binary
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn FreeConsole() -> i32;
                }
                unsafe { FreeConsole() };
                dpi_aware();
            }
            gui::run(None)
        }
        Some(Cmd::Host { addr, pin, monitor, list, stats }) => host(addr, pin, monitor, list, stats),
        Some(Cmd::Client { addr, pin }) => client(addr, pin),
        Some(Cmd::Setup { role, yes, dry_run, os }) => setup::run(role, yes, dry_run, os),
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

/// A mirror nobody touches would let the display sleep. `on` = keep awake, `!on` = back to normal.
/// Windows: the flag is per thread, so call it from the same thread both times (the UI/main thread).
/// macOS: a `caffeinate` child, killed on release (and tied to our pid, so it exits with us anyway).
/// Linux: not handled.
pub fn keep_awake(on: bool) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        // ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED, or ES_CONTINUOUS alone to clear them
        unsafe { SetThreadExecutionState(if on { 0x8000_0003 } else { 0x8000_0000 }) };
    }
    #[cfg(target_os = "macos")]
    {
        static CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
        let mut c = CHILD.lock().unwrap();
        if on && c.is_none() {
            let pid = std::process::id().to_string();
            match std::process::Command::new("caffeinate").args(["-d", "-i", "-w", &pid]).spawn() {
                Ok(ch) => *c = Some(ch),
                Err(_) => eprintln!("caffeinate non disponibile: lo schermo potrebbe spegnersi"),
            }
        } else if !on {
            if let Some(mut ch) = c.take() {
                let _ = ch.kill();
                let _ = ch.wait();
            }
        }
    }
    let _ = on;
}

/// What a running host session reports (the CLI prints it, the GUI shows it). Called from worker threads.
pub enum HostEv {
    /// A client completed the handshake.
    Connected(SocketAddr),
    /// Streaming started: size of the shared monitor.
    Streaming(u32, u32),
    /// About once per second: frames sent per second, mean encode ms, kbit/s.
    Stats { fps: f64, ms: f64, kbps: f64 },
    /// Something went wrong but the session goes on (e.g. no virtual monitor: the main screen is mirrored).
    Warn(String),
}

/// Sink for `HostEv`.
pub type Report = Arc<dyn Fn(HostEv) + Send + Sync>;

/// Appends a line to `double-screen.log` next to the config file. The GUI build has no console, so this is
/// where problems can be read afterwards. Best effort: a failure to log is ignored.
pub fn log(msg: &str) {
    use std::{io::Write, path::PathBuf};
    let Some(base) = (if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
    }) else {
        return;
    };
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(base.join("double-screen.log")) {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

/// A problem that does not stop the session: printed, logged and shown in the GUI.
fn warn(report: &Report, msg: String) {
    eprintln!("{msg}");
    log(&msg);
    report(HostEv::Warn(msg));
}

/// 6 random digits from std only (RandomState is seeded by the OS); not a secret-grade generator.
pub fn new_pin() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:06}", RandomState::new().hash_one(0u8) % 1_000_000)
}

/// Host CLI: waits for ONE client, then streams the chosen monitor until the client disconnects or a
/// thread fails.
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
    keep_awake(true);
    let pin = pin.unwrap_or_else(new_pin);
    if pin.len() != 6 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        bail!("il PIN deve essere di 6 cifre");
    }
    println!("PIN: {pin}  in ascolto su {addr}");
    let l = TcpListener::bind(&addr)?;
    let report: Report = Arc::new(move |e| match e {
        HostEv::Connected(_) => println!("client connesso"),
        // --stats: one line per second with frames in it
        HostEv::Stats { fps, ms, kbps } if stats && fps > 0.0 => println!("{fps:.1} fps  encode {ms:.1} ms  {kbps:.0} kbit/s"),
        _ => {}
    });
    // a failed handshake (wrong PIN, port scan) must not end the host: listen again
    loop {
        match host_session(&l, &pin, monitor, None, &AtomicBool::new(false), report.clone()) {
            Err(e) if handshake_failed(&e) => eprintln!("connessione rifiutata: {e:#}"),
            r => return r,
        }
    }
}

/// Marks an error from the accept + handshake phase of `host_session`.
#[derive(Debug)]
struct HandshakeFailed;

impl std::fmt::Display for HandshakeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("handshake fallito")
    }
}

/// True if `e` came from accept/handshake (nobody was streaming): the host can just listen again.
pub fn handshake_failed(e: &anyhow::Error) -> bool {
    e.is::<HandshakeFailed>()
}

/// One host session on an already bound listener: accept + handshake ONE client, then stream until the
/// client leaves, a thread fails, or `stop` is set (then returns Ok). The connection is closed on return.
/// `size`: fixed virtual monitor size; None = the client's screen size. Both only apply when `monitor` is None.
pub fn host_session(
    l: &TcpListener,
    pin: &str,
    monitor: Option<u32>,
    size: Option<(u32, u32)>,
    stop: &AtomicBool,
    report: Report,
) -> Result<()> {
    let (conn, peer) = match net::listen(l, pin) {
        Ok(x) => x,
        Err(e) => {
            // brute-force throttle: 1 s before the caller accepts again (cut short by `stop`)
            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            return Err(e.context(HandshakeFailed));
        }
    };
    let (tx, rx) = conn.split();
    let closer = tx.closer()?;
    report(HostEv::Connected(peer));
    let r = stream(tx, rx, monitor, size, stop, report);
    // ends every clone of the socket: the reader/cursor threads exit and the client sees the end
    let _ = closer.shutdown(Shutdown::Both);
    r
}

/// Body of `host_session` after the handshake.
fn stream(
    tx: net::Tx,
    mut rx: net::Rx,
    monitor: Option<u32>,
    size: Option<(u32, u32)>,
    stop: &AtomicBool,
    report: Report,
) -> Result<()> {
    // The client reports its screen size once (`Msg::Hello`). The reader thread then keeps draining the
    // stream: nothing else is expected, but an unread socket must not back up.
    // Its end means the client is gone: flagged, because a static screen sends nothing that could fail.
    let (hello_tx, hello_rx) = mpsc::channel();
    let gone = Arc::new(AtomicBool::new(false));
    let gone_r = gone.clone();
    thread::spawn(move || {
        let mut hello_tx = Some(hello_tx);
        while let Ok(m) = rx.recv() {
            if let Msg::Hello { w, h } = m {
                if let Some(t) = hello_tx.take() {
                    if (640..=7680).contains(&w) && (480..=4320).contains(&h) {
                        let _ = t.send((w, h));
                    } else {
                        // dropping `t` makes the waiting side give up at once: monitor left as it is
                        eprintln!("risoluzione del client ignorata: {w}x{h}");
                    }
                }
            }
        }
        gone_r.store(true, Ordering::Relaxed);
    });
    // Make the virtual monitor exactly the client's size (or the fixed `size`), so the video is shown 1:1 on
    // any screen. Only for the monitor we pick ourselves (no --monitor): an explicit monitor is shared as it
    // is. Windows here; macOS just below; elsewhere there is no virtual display (mirror).
    // The virtual monitor itself exists only while a client is connected: switched on here (Windows asks
    // permission), switched off when `_vmon` is dropped at the end of the session.
    #[cfg(windows)]
    let _vmon = if monitor.is_none() {
        vdisplay::start()
            .map_err(|e| warn(&report, format!("monitor virtuale non attivato, condivido lo schermo principale (mirror): {e:#}")))
            .ok()
    } else {
        None
    };
    #[cfg(windows)]
    if monitor.is_none() {
        match size.map_or_else(|| hello_rx.recv_timeout(Duration::from_secs(10)), Ok) {
            Ok((w, h)) => {
                // H.264 (YUV 4:2:0) needs even sizes; an odd window loses at most one pixel row/column
                if let Err(e) = vdisplay::fit(w & !1, h & !1) {
                    warn(&report, format!("risoluzione del monitor virtuale non adattata: {e:#}"));
                }
            }
            Err(_) => warn(&report, "il client non ha inviato la sua risoluzione: monitor lasciato com'e".into()),
        }
    }
    // macOS: a virtual display of the client's size is created for this session and shared by id;
    // `_vmon` removes it when dropped. If it cannot be created, the usual pick (mirror) is used.
    #[cfg(target_os = "macos")]
    let (_vmon, monitor) = match monitor {
        Some(m) => (None, Some(m)),
        None => match size.map_or_else(|| hello_rx.recv_timeout(Duration::from_secs(10)), Ok) {
            Ok((w, h)) => match vdisplay_mac::start(w & !1, h & !1) {
                Ok(d) => {
                    let id = d.id;
                    (Some(d), Some(id))
                }
                Err(e) => {
                    warn(&report, format!("display virtuale non creato, condivido lo schermo principale (mirror): {e:#}"));
                    (None, None)
                }
            },
            Err(_) => {
                warn(&report, "il client non ha inviato la sua risoluzione: condivido lo schermo principale (mirror)".into());
                (None, None)
            }
        },
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (hello_rx, size);
    // created after the resize: the monitor id/rect can change when the driver reloads
    let mut cap = capture::Capturer::new(monitor)?;
    let rect = cap.rect();
    report(HostEv::Streaming(rect.2, rect.3));
    // Pipeline: capture (here) -> encode+send thread; cursor in its own thread at ~125 Hz.
    // The rendezvous channel (0) caps queueing: capture waits instead of building a stale backlog.
    // Frames and cursor updates both write to the same encrypted stream: the Mutex serializes whole
    // messages so records of different messages never interleave (and the nonce counter stays ordered).
    let tx = Arc::new(Mutex::new(tx));
    let tx_cur = tx.clone();
    thread::spawn(move || {
        let cur = match capture::CursorReader::new(rect) {
            Ok(c) => c,
            Err(e) => {
                // without it the client never shows a cursor (macOS: Accessibility permission may be missing)
                eprintln!("cursore non leggibile, il client non lo vedra': {e:#}");
                return;
            }
        };
        let mut last = None;
        let mut sent = Instant::now();
        loop {
            let c = cur.get();
            // send on change, plus ~1 s keepalive: a vanished client makes the send fail even if the cursor is idle
            if c != last || sent.elapsed() >= Duration::from_secs(1) {
                sent = Instant::now();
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
            let encode = match frx.recv_timeout(Duration::from_millis(50)) {
                // new picture: reload and arm REFINE re-encodes of the same picture
                Ok((fw, fh, rgba)) => {
                    enc.load(fw, fh, &rgba)?;
                    (w, h, refine) = (fw, fh, REFINE);
                    true
                }
                // static screen: re-encode the last picture to let P-frames sharpen it
                Err(RecvTimeoutError::Timeout) if refine > 0 => {
                    refine -= 1;
                    true
                }
                // idle: send nothing
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            let t = Instant::now();
            // IDR on the first frame and then every IDR_EVERY; between them only P-frames
            let idr = last_idr.is_none_or(|i| i.elapsed() >= IDR_EVERY);
            // None = encoder emitted nothing
            if let Some((keyframe, data)) = if encode { enc.encode(idr)? } else { None } {
                enc_t += t.elapsed();
                if keyframe {
                    last_idr = Some(Instant::now());
                }
                (n, bytes) = (n + 1, bytes + data.len());
                tx.lock().unwrap().send(&Msg::Frame { w, h, keyframe, data })?;
            }
            // stats once per second (also while idle, so a GUI sees 0 fps), counters reset after reporting
            if t0.elapsed() >= Duration::from_secs(1) {
                let s = t0.elapsed().as_secs_f64();
                report(HostEv::Stats {
                    fps: n as f64 / s,
                    ms: if n > 0 { enc_t.as_secs_f64() * 1000.0 / n as f64 } else { 0.0 },
                    kbps: bytes as f64 * 8.0 / 1000.0 / s,
                });
                (t0, n, enc_t, bytes) = (Instant::now(), 0, Duration::ZERO, 0);
            }
        }
    });
    let frame_dt = Duration::from_millis(16); // ponytail: 60fps cap; capture itself (~20ms) is the real limit
    while !stop.load(Ordering::Relaxed) && !gone.load(Ordering::Relaxed) {
        let t = Instant::now();
        if let Some(f) = cap.next_frame()? {
            if ftx.send(f).is_err() {
                return sender.join().expect("sender thread panicked"); // sender stopped: report why
            }
        }
        thread::sleep(frame_dt.saturating_sub(t.elapsed()));
    }
    Ok(())
}

/// Client CLI: connects, then shows the video window (same window as the GUI's video screen).
fn client(addr: String, pin: String) -> Result<()> {
    keep_awake(true);
    let s = net::dial(&addr)?;
    // handshake = one round trip: shown in the HUD as the latency
    let t = Instant::now();
    let conn = net::handshake(s, &pin, true)?;
    gui::run(Some((conn, addr, t.elapsed())))
}

/// Decoded stream of a connected client: events for the window, and where the window reports its size once.
pub struct ClientStream {
    pub rx: mpsc::Receiver<view::Ev>,
    pub hello: mpsc::Sender<(u32, u32)>,
}

/// Starts the client threads on a handshaken connection: decode runs on a worker thread and hands
/// finished images to the window, which owns the main thread (winit requires it on some platforms).
/// `wake` is called after each event so the window redraws at once.
pub fn client_stream(conn: net::Conn, wake: impl Fn() + Send + 'static) -> ClientStream {
    let (mut tx, mut rx) = conn.split();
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
            wake();
        }
        eprintln!("connessione chiusa");
        // dropping msg_tx tells the window; wake it so it notices now
        drop(msg_tx);
        wake();
    });
    ClientStream { rx: msg_rx, hello: hello_tx }
}
