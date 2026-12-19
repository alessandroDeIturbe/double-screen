mod capture;
mod inject;
mod net;
mod proto;
mod setup;
mod view;

use anyhow::Result;
use clap::{Parser, Subcommand};
use proto::Msg;
use std::{sync::mpsc, thread, time::{Duration, Instant}};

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
    let (mut tx, mut rx) = net::listen(&addr, &pin)?.split();
    println!("client connesso");

    // input dal client -> host (Injector creato nel suo thread: puo non essere Send)
    thread::spawn(move || {
        let Ok(mut inj) = inject::Injector::new(rect) else { return };
        while let Ok(Msg::Input(ev)) = rx.recv() {
            if let Err(e) = inj.apply(&ev) {
                eprintln!("input: {e}");
            }
        }
    });

    let frame_dt = Duration::from_millis(33); // ponytail: 30fps fissi, adattivo se serve
    let mut last_cursor = None;
    loop {
        let t = Instant::now();
        if let Some((w, h, rgba)) = cap.next_frame()? {
            let jpeg = capture::encode_jpeg(w, h, &rgba, quality)?;
            tx.send(&Msg::Frame { w, h, jpeg })?;
        }
        let c = cap.cursor();
        if c != last_cursor {
            tx.send(&Msg::Cursor(c))?;
            last_cursor = c;
        }
        thread::sleep(frame_dt.saturating_sub(t.elapsed()));
    }
}

fn client(addr: String, pin: String) -> Result<()> {
    let (mut tx, mut rx) = net::connect(&addr, &pin)?.split();
    let (msg_tx, msg_rx) = mpsc::channel();
    let (in_tx, in_rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(m) = rx.recv() {
            if msg_tx.send(m).is_err() {
                break;
            }
        }
        eprintln!("connessione chiusa");
    });
    thread::spawn(move || {
        while let Ok(ev) = in_rx.recv() {
            if tx.send(&Msg::Input(ev)).is_err() {
                break;
            }
        }
    });
    view::run(msg_rx, in_tx)
}
