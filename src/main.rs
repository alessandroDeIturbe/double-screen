mod capture;
mod inject;
mod net;
mod proto;
mod setup;
mod view;

use anyhow::Result;
use clap::{Parser, Subcommand};
use proto::{InputEvent, Msg};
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
    let (tx, mut rx) = net::listen(&addr, &pin)?.split();
    println!("client connesso");

    // input dal client -> host (Injector creato nel suo thread: puo non essere Send)
    let (itx, irx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(Msg::Input(ev)) = rx.recv() {
            if itx.send(ev).is_err() {
                break;
            }
        }
    });
    thread::spawn(move || {
        let Ok(mut inj) = inject::Injector::new(rect) else { return };
        while let Some(batch) = drain(&irx) {
            for ev in batch {
                if let Err(e) = inj.apply(&ev) {
                    eprintln!("input: {e}");
                }
            }
        }
    });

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
    let (mut tx, mut rx) = net::connect(&addr, &pin)?.split();
    let (msg_tx, msg_rx) = mpsc::channel();
    let (in_tx, in_rx) = mpsc::channel();
    thread::spawn(move || {
        // JPEG decode here, off the UI thread
        while let Ok(m) = rx.recv() {
            let ev = match m {
                Msg::Frame { jpeg, .. } => match view::decode(&jpeg) {
                    Some(i) => view::Ev::Frame(i),
                    None => continue,
                },
                Msg::Cursor(c) => view::Ev::Cursor(c),
                Msg::Input(_) => continue,
            };
            if msg_tx.send(ev).is_err() {
                break;
            }
        }
        eprintln!("connessione chiusa");
    });
    thread::spawn(move || {
        while let Some(batch) = drain(&in_rx) {
            for ev in batch {
                if tx.send(&Msg::Input(ev)).is_err() {
                    return;
                }
            }
        }
    });
    view::run(msg_rx, in_tx)
}

/// Blocks for one event, then takes all that is queued. Consecutive Moves collapse to the last
/// one: a backlog of stale moves would otherwise delay clicks and keys queued behind it.
fn drain(rx: &mpsc::Receiver<InputEvent>) -> Option<Vec<InputEvent>> {
    let mut out = vec![rx.recv().ok()?];
    while let Ok(e) = rx.try_recv() {
        match (out.last_mut(), &e) {
            (Some(l @ InputEvent::Move { .. }), InputEvent::Move { .. }) => *l = e,
            _ => out.push(e),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Button;

    #[test]
    fn drain_collapses_moves_keeps_order() {
        let (tx, rx) = mpsc::channel();
        let mv = |x| InputEvent::Move { x, y: 0.0 };
        let click = InputEvent::Button { button: Button::Left, down: true };
        for e in [mv(0.1), mv(0.2), mv(0.3), click.clone(), mv(0.4), mv(0.5)] {
            tx.send(e).unwrap();
        }
        assert_eq!(drain(&rx).unwrap(), vec![mv(0.3), click, mv(0.5)]);
    }
}
