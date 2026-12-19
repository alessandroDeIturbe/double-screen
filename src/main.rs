mod capture;
mod net;
mod proto;
mod setup;
mod view;

use anyhow::Result;
use clap::{Parser, Subcommand};
use proto::Msg;
use std::{sync::{Arc, Mutex, mpsc}, thread, time::{Duration, Instant}};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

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
        #[arg(long, default_value_t = 70)]
        quality: u8,
    },
    /// Secondo schermo: mostra il video dell'host e invia input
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

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Host { addr, pin, monitor, list, quality } => host(addr, pin, monitor, list, quality),
        Cmd::Client { addr, pin } => client(addr, pin),
        Cmd::Setup { role, yes, dry_run, os } => setup::run(role, yes, dry_run, os),
    }
}

fn host(addr: String, pin: Option<String>, monitor: Option<u32>, list: bool, quality: u8) -> Result<()> {
    if list {
        for m in capture::list_monitors()? {
            println!("{} {} {}x{}+{}+{}{}", m.id, m.name, m.w, m.h, m.x, m.y, if m.primary { " (primary)" } else { "" });
        }
        return Ok(());
    }
    let pin = pin.unwrap_or_else(|| {
        use std::hash::{BuildHasher, RandomState};
        format!("{:06}", RandomState::new().hash_one(0u8) % 1_000_000)
    });
    let mut cap = capture::Capturer::new(monitor)?;
    let rect = cap.rect();
    println!("PIN: {pin}  in ascolto su {addr}");
    let (tx, _rx) = net::listen(&addr, &pin)?.split(); // display only: nothing is read from the client
    println!("client connesso");

    // Pipeline: capture (here) -> encode+send thread; cursor in its own thread at ~125 Hz.
    // The rendezvous channel (0) caps queueing: capture waits instead of building a stale backlog.
    let tx = Arc::new(Mutex::new(tx));
    let tx_cur = tx.clone();
    thread::spawn(move || {
        let Ok(cur) = capture::CursorReader::new(rect) else { return };
        let mut last = None;
        loop {
            let c = cur.get();
            if c != last {
                if tx_cur.lock().unwrap().send(&Msg::Cursor(c)).is_err() {
                    return;
                }
                last = c;
            }
            thread::sleep(Duration::from_millis(8));
        }
    });
    let (ftx, frx) = mpsc::sync_channel::<(u32, u32, Vec<u8>)>(0);
    let sender = thread::spawn(move || -> Result<()> {
        while let Ok((w, h, rgba)) = frx.recv() {
            let jpeg = capture::encode_jpeg(w, h, &rgba, quality)?;
            tx.lock().unwrap().send(&Msg::Frame { w, h, jpeg })?;
        }
        Ok(())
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

fn client(addr: String, pin: String) -> Result<()> {
    let (_tx, mut rx) = net::connect(&addr, &pin)?.split();
    let (msg_tx, msg_rx) = mpsc::channel();
    thread::spawn(move || {
        // JPEG decode here, off the UI thread
        while let Ok(m) = rx.recv() {
            let ev = match m {
                Msg::Frame { jpeg, .. } => match view::decode(&jpeg) {
                    Some(i) => view::Ev::Frame(i),
                    None => continue,
                },
                Msg::Cursor(c) => view::Ev::Cursor(c),
            };
            if msg_tx.send(ev).is_err() {
                break;
            }
        }
        eprintln!("connessione chiusa");
    });
    view::run(msg_rx)
}

