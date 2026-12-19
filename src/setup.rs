//! `double-screen setup`: wizard that installs external dependencies with explicit consent.
//! Pinned versions + SHA256 only; nothing runs without [y/N] (or --yes).
//! Not part of the streaming path: run once per machine (`double-screen setup`) before host/client.
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Write},
    net::UdpSocket,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq, Debug, clap::ValueEnum)]
/// Which side of the link this machine is.
pub enum Role {
    Host,
    Client,
}

#[derive(Clone, Copy, PartialEq, Debug)]
/// External dependency the wizard can check or install.
pub enum Dep {
    VirtualDisplay,
    Firewall,
    LinuxLibs,
}

/// A pinned download: exact version and expected SHA256 (never "latest").
pub struct Asset {
    pub name: &'static str,
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub file: &'static str,
}

/// Must match the host's default listen port (main.rs).
const PORT: u16 = 7878;
/// Hardware id of the virtual display device node (IddCx driver).
const HWID: &str = r"Root\MttVDD";
/// Windows Display device class, used when creating the device node.
const DISPLAY_CLASS_GUID: &str = "4D36E968-E325-11CE-BFC1-08002BE10318";
/// Name of the inbound firewall rule.
const RULE: &str = "double-screen";
/// Where the driver reads its settings (resolutions, monitor count).
const VDD_SETTINGS_DIR: &str = r"C:\VirtualDisplayDriver";
/// Runtime libs winit/softbuffer dlopen on Linux (X11 or Wayland + xkbcommon).
const LINUX_LIBS: [(&str, &str); 7] = [
    ("libxkbcommon.so.0", "libxkbcommon0 / libxkbcommon"),
    ("libX11.so.6", "libx11-6 / libX11"),
    ("libXcursor.so.1", "libxcursor1 / libXcursor"),
    ("libXrandr.so.2", "libxrandr2 / libXrandr"),
    ("libXi.so.6", "libxi6 / libXi"),
    ("libxcb.so.1", "libxcb1 / libxcb"),
    ("libwayland-client.so.0", "libwayland-client0 / libwayland-client"),
];

/// Dependencies for os+role, plus what the user gets.
pub fn deps(os: &str, role: Role) -> Result<(Vec<Dep>, &'static str)> {
    Ok(match (os, role) {
        ("windows", Role::Host) => (
            vec![Dep::VirtualDisplay, Dep::Firewall],
            "Driver display virtuale IddCx: Windows vede un monitor in piu = schermo esteso vero.",
        ),
        ("windows" | "macos", Role::Client) => (vec![], "Nessuna dipendenza esterna per il client."),
        ("linux", Role::Client) => (
            vec![Dep::LinuxLibs],
            "Nessuna dipendenza da installare: controllo solo le librerie grafiche di sistema (non le installo).",
        ),
        ("macos", Role::Host) => (
            vec![],
            "Display virtuale macOS non ancora supportato (fase 5): ottieni solo MIRROR di un monitor reale. \
             Nessuna installazione; al primo avvio concedi Registrazione schermo + Accessibilita.",
        ),
        ("linux", Role::Host) => (
            vec![Dep::Firewall],
            "Display virtuale Linux non ancora supportato (fase 6): ottieni solo MIRROR di un monitor reale. Nessuna installazione.",
        ),
        (os, _) => bail!("sistema operativo non supportato: {os}"),
    })
}

/// Pinned downloads for the Windows virtual display. Source: GitHub releases
/// VirtualDrivers/Virtual-Display-Driver 26.12.3 and nefarius/nefcon v1.21.1 (hash checked by hand).
pub fn assets(arch: &str) -> Result<[Asset; 2]> {
    let (url, sha256) = match arch {
        "x86_64" => (
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip",
            "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066",
        ),
        "aarch64" => (
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-ARM64.Driver.Only.zip",
            "7cab01391c58219fd37d04d01114a1f9b55241c321b3b0b074ffbaa3868c2274",
        ),
        a => bail!("architettura Windows non supportata: {a}"),
    };
    Ok([
        Asset { name: "Virtual Display Driver (solo driver, firmato SignPath Foundation)", version: "26.12.3", url, sha256, file: "vdd.zip" },
        Asset {
            name: "nefcon (crea il device ROOT del driver)",
            version: "1.21.1",
            url: "https://github.com/nefarius/nefcon/releases/download/v1.21.1/nefcon_v1.21.1.zip",
            sha256: "28292f4b1417484db6ad23c47ffc18ea99d3de3bdb3bbbe60c8ed11703a3780a",
            file: "nefcon.zip",
        },
    ])
}

/// Downloads + the exact PowerShell script run elevated for the missing Windows deps.
pub fn windows_plan(missing: &[Dep], arch: &str, tmp: &str) -> Result<(Vec<Asset>, String)> {
    // the script itself is shown to the user verbatim before they consent
    let t = tmp.replace('\'', "''"); // PowerShell single-quote escape
    let mut s = String::from("$ErrorActionPreference = 'Stop'\n");
    let mut dl = vec![];
    if missing.contains(&Dep::VirtualDisplay) {
        let [vdd, nef] = assets(arch)?;
        let sub = if arch == "aarch64" { "ARM64" } else { "x64" };
        for a in [&vdd, &nef] {
            // re-check as admin: the temp dir is user-writable between download and UAC
            s += &format!(
                "if ((Get-FileHash -Algorithm SHA256 '{t}\\{f}').Hash -ne '{h}') {{ throw 'SHA256 errato: {f}' }}\n",
                f = a.file,
                h = a.sha256.to_uppercase()
            );
        }
        s += &format!(
            "Expand-Archive -Force '{t}\\vdd.zip' '{t}\\vdd'\n\
             Expand-Archive -Force '{t}\\nefcon.zip' '{t}\\nefcon'\n\
             New-Item -ItemType Directory -Force '{VDD_SETTINGS_DIR}' | Out-Null\n\
             if (-not (Test-Path '{VDD_SETTINGS_DIR}\\vdd_settings.xml')) {{ Copy-Item '{t}\\vdd\\vdd_settings.xml' '{VDD_SETTINGS_DIR}\\' }}\n\
             & '{t}\\nefcon\\{sub}\\nefconc.exe' --create-device-node --hardware-id '{HWID}' --class-name Display --class-guid {DISPLAY_CLASS_GUID} --no-duplicates\n\
             if ($LASTEXITCODE -ne 0) {{ throw \"nefconc exit $LASTEXITCODE\" }}\n\
             pnputil /add-driver '{t}\\vdd\\MttVDD.inf' /install\n\
             if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {{ throw \"pnputil exit $LASTEXITCODE\" }}\n"
        );
        dl = vec![vdd, nef];
    }
    if missing.contains(&Dep::Firewall) {
        s += &format!(
            "netsh advfirewall firewall add rule name={RULE} dir=in action=allow protocol=TCP localport={PORT} profile=private\n\
             if ($LASTEXITCODE -ne 0) {{ throw \"netsh exit $LASTEXITCODE\" }}\n"
        );
    }
    Ok((dl, s))
}

/// Lowercase hex SHA256, same format as the pinned hashes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Wizard entry: shows the plan, asks consent, downloads, verifies, installs elevated, then prints next steps.
/// `os_override` is only honored with dry_run, because it cannot install for another OS.
pub fn run(role: Option<Role>, yes: bool, dry_run: bool, os_override: Option<String>) -> Result<()> {
    let real_os = env::consts::OS;
    let os = os_override.as_deref().unwrap_or(real_os);
    if os != real_os && !dry_run {
        bail!("--os diverso dal sistema reale e' ammesso solo con --dry-run");
    }
    let arch = env::consts::ARCH;
    println!("Sistema: {os} ({arch})");
    let role = match role {
        Some(r) => r,
        None => loop {
            match ask("Ruolo di questa macchina? [host/client]: ")?.as_str() {
                "host" | "h" => break Role::Host,
                "client" | "c" => break Role::Client,
                _ => println!("scrivi host o client"),
            }
        },
    };
    let (deps, note) = deps(os, role)?;
    println!("\n{note}\n");

    let mut missing = vec![];
    for d in &deps {
        let state = if os != real_os { None } else { installed(*d) };
        let label = match d {
            Dep::VirtualDisplay => format!("driver display virtuale ({HWID})"),
            Dep::Firewall => format!("regola firewall TCP {PORT} in ingresso"),
            Dep::LinuxLibs => "librerie grafiche runtime".into(),
        };
        println!(
            "  - {label}: {}",
            match state {
                Some(true) => "gia presente",
                Some(false) => "MANCANTE",
                None => "non verificabile qui",
            }
        );
        if state != Some(true) {
            missing.push(*d);
        }
    }

    if missing.contains(&Dep::LinuxLibs) && os == real_os {
        println!("\nLibrerie mancanti (non le installo; Debian/Ubuntu / Fedora):");
        for (lib, pkg) in missing_linux_libs() {
            println!("  {lib}  ->  {pkg}");
        }
        println!("Serve X11 (libX*) oppure Wayland (libwayland-client) + libxkbcommon.");
    }
    if missing.contains(&Dep::Firewall) && os == "linux" {
        println!(
            "\nFirewall Linux (non modifico nulla). Se attivo, apri la porta sulla rete di casa:\n  \
             sudo ufw allow from 192.168.0.0/16 to any port {PORT} proto tcp\n  \
             sudo firewall-cmd --zone=home --add-port={PORT}/tcp --permanent && sudo firewall-cmd --reload"
        );
    }

    // ponytail: only Windows installs anything today, so no sudo path; add with fase 5/6 backends
    let win: Vec<Dep> = missing.iter().copied().filter(|d| os == "windows" && *d != Dep::LinuxLibs).collect();
    let mut new_monitor = None;
    if !win.is_empty() {
        let tmp = TempDir::new(!dry_run)?;
        let (dl, script) = windows_plan(&win, arch, &tmp.0.to_string_lossy())?;
        println!("\n=== Cosa succede ===");
        for a in &dl {
            println!("Scarico {} v{}\n  URL:    {}\n  SHA256: {}", a.name, a.version, a.url, a.sha256);
        }
        println!("Cartella temporanea nuova: {} (rimossa alla fine)", tmp.0.display());
        if win.contains(&Dep::Firewall) {
            println!("Regola firewall: '{RULE}', TCP {PORT} in ingresso, solo profilo Privato.");
        }
        println!(
            "Eseguito CON PRIVILEGI DI AMMINISTRATORE (prompt UAC, PowerShell Start-Process -Verb RunAs), script esatto:\n\
             ----\n{script}----"
        );
        if win.contains(&Dep::VirtualDisplay) {
            println!("Windows puo chiedere se fidarti dell'editore 'SignPath Foundation': decidi tu.");
        }
        if dry_run {
            println!("\n--dry-run: nessun download, nessuna esecuzione.");
        } else if !yes && !matches!(ask("\nProcedo? [y/N]: ")?.as_str(), "y" | "yes" | "s" | "si") {
            println!("Annullato, nulla modificato.");
        } else {
            let before = monitor_ids();
            for a in &dl {
                download_verified(a, &tmp.0)?;
            }
            let path = tmp.0.join("install.ps1");
            fs::write(&path, &script)?;
            run_elevated(&path)?;
            if win.contains(&Dep::VirtualDisplay) {
                new_monitor = wait_new_monitor(&before);
                match new_monitor {
                    Some(id) => println!("OK: nuovo monitor virtuale id {id}"),
                    None if installed(Dep::VirtualDisplay) == Some(true) => println!(
                        "Driver installato ma nessun monitor nuovo visto: riavvia Windows o controlla \
                         Gestione dispositivi -> Schede video, poi `double-screen host --list`."
                    ),
                    None => bail!("installazione driver non verificata: device {HWID} assente"),
                }
            }
            if win.contains(&Dep::Firewall) && installed(Dep::Firewall) != Some(true) {
                bail!("regola firewall non trovata dopo l'installazione");
            }
        }
    }

    let ip = local_ip().unwrap_or_else(|| "<ip-di-questa-macchina>".into());
    println!("\n=== Prossimi passi ===");
    match role {
        Role::Host => {
            let mon = new_monitor.map_or("<id da `double-screen host --list`>".into(), |id| id.to_string());
            println!(
                "Su questa macchina (host, IP {ip}):\n  double-screen host --monitor {mon}\n\
                 Il PIN lo stampa l'host all'avvio (oppure fissalo con --pin 123456).\n\
                 Sul secondo schermo:\n  double-screen client {ip}:{PORT} --pin <PIN>"
            );
        }
        Role::Client => println!(
            "Su questa macchina (client, IP {ip}):\n  double-screen client <ip-host>:{PORT} --pin <PIN>\n\
             IP e PIN li stampa l'host (`double-screen setup --role host`, poi `double-screen host`)."
        ),
    }
    println!("(da sorgente: sostituisci `double-screen` con `cargo run --release --`)");
    Ok(())
}

/// None = can't tell on this OS.
fn installed(d: Dep) -> Option<bool> {
    let ok = |c: &mut Command| c.output().map(|o| o.status.success()).ok();
    match d {
        Dep::VirtualDisplay if cfg!(windows) => ok(Command::new("powershell").args([
            "-NoProfile",
            "-Command",
            &format!("if (Get-CimInstance Win32_PnPEntity | Where-Object {{ $_.HardwareID -contains '{HWID}' }}) {{ exit 0 }} else {{ exit 1 }}"),
        ])),
        Dep::Firewall if cfg!(windows) => {
            ok(Command::new("netsh").args(["advfirewall", "firewall", "show", "rule", &format!("name={RULE}")]))
        }
        Dep::LinuxLibs if cfg!(target_os = "linux") => Some(missing_linux_libs().is_empty()),
        _ => None,
    }
}

/// Libraries from LINUX_LIBS absent from the `ldconfig -p` cache (all reported if ldconfig is missing).
fn missing_linux_libs() -> Vec<(&'static str, &'static str)> {
    let out = ["ldconfig", "/sbin/ldconfig"]
        .iter()
        .find_map(|c| Command::new(c).arg("-p").output().ok())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    LINUX_LIBS.into_iter().filter(|(lib, _)| !out.contains(lib)).collect()
}

/// Downloads with curl (https only, TLS 1.2+) and deletes the file if the SHA256 differs.
fn download_verified(a: &Asset, dir: &Path) -> Result<()> {
    let path = dir.join(a.file);
    println!("Scarico {} ...", a.url);
    let st = Command::new("curl")
        .args(["-fL", "--proto", "=https", "--proto-redir", "=https", "--tlsv1.2", "-o"])
        .arg(&path)
        .arg(a.url)
        .status()
        .context("curl non trovato")?;
    if !st.success() {
        bail!("download fallito: {}", a.url);
    }
    let got = sha256_hex(&fs::read(&path)?);
    if got != a.sha256 {
        let _ = fs::remove_file(&path);
        bail!("SHA256 NON combacia per {}: atteso {}, ottenuto {got}. File cancellato, interrotto.", a.file, a.sha256);
    }
    println!("  SHA256 verificato");
    Ok(())
}

/// Runs the install script in an elevated PowerShell (UAC prompt); fails if the user declines.
fn run_elevated(script: &Path) -> Result<()> {
    // script path via env var: no user data inside the -Command string, no quoting games
    let st = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "$a = '-NoProfile -ExecutionPolicy Bypass -File ' + [char]34 + $env:DS_SCRIPT + [char]34; \
             $p = Start-Process powershell -Verb RunAs -Wait -PassThru -ArgumentList $a; exit $p.ExitCode",
        ])
        .env("DS_SCRIPT", script)
        .status()?;
    if !st.success() {
        bail!("script amministratore fallito o UAC rifiutato ({st})");
    }
    Ok(())
}

/// Current monitor ids, used to spot the virtual monitor that appears after install.
fn monitor_ids() -> Vec<u32> {
    crate::capture::list_monitors().map(|v| v.iter().map(|m| m.id).collect()).unwrap_or_default()
}

/// Polls up to ~20 s for a monitor not in `before` (the driver needs a moment to register it).
fn wait_new_monitor(before: &[u32]) -> Option<u32> {
    for _ in 0..20 {
        if let Some(id) = monitor_ids().into_iter().find(|id| !before.contains(id)) {
            return Some(id);
        }
        thread::sleep(Duration::from_secs(1));
    }
    None
}

/// Local LAN IP via routing table (UDP connect sends no packets).
fn local_ip() -> Option<String> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // TEST-NET-1, never contacted
    Some(s.local_addr().ok()?.ip().to_string())
}

/// Prompts on stdout and returns the lowercase trimmed answer.
fn ask(q: &str) -> Result<String> {
    print!("{q}");
    io::stdout().flush()?;
    let mut l = String::new();
    io::stdin().read_line(&mut l)?;
    Ok(l.trim().to_lowercase())
}

/// Fresh temp dir, removed on drop (also on error paths).
struct TempDir(PathBuf);
impl TempDir {
    /// Unique path (pid + nanos). `create = false` only reserves the name, for --dry-run.
    fn new(create: bool) -> Result<Self> {
        let n = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let p = env::temp_dir().join(format!("double-screen-setup-{}-{n}", std::process::id()));
        if create {
            fs::create_dir(&p)?; // fails if it already exists: always a new dir
        }
        Ok(Self(p))
    }
}
impl Drop for TempDir {
    /// Best-effort cleanup: errors ignored, the dir may not exist.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // SHA256 helper, and the Windows plan: pinned https URLs/hashes, quote escaping, firewall rule.
    fn plan_and_hash() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let (d, _) = deps("windows", Role::Host).unwrap();
        let (dl, s) = windows_plan(&d, "x86_64", r"C:\Users\O'Neil\T").unwrap();
        assert_eq!(dl.len(), 2);
        assert!(dl.iter().all(|a| a.url.starts_with("https://") && !a.url.contains("latest") && a.sha256.len() == 64));
        assert!(s.contains("9238068C6288E05445381E7BFB111D71E1A554D44F5F9293D5156D181C83C066"));
        assert!(s.contains(r"'C:\Users\O''Neil\T\vdd.zip'"));
        assert!(s.contains("localport=7878 profile=private"));
        assert!(deps("macos", Role::Host).unwrap().0.is_empty());
        assert!(deps("macos", Role::Client).unwrap().0.is_empty());
        assert!(windows_plan(&[Dep::Firewall], "x86_64", "t").unwrap().0.is_empty());
    }
}
