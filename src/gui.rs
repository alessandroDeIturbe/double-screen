//! GUI, opened when the program runs without arguments: role choice, host panel with live stats, client
//! connect form, fullscreen video, setup consent screen, error screens. It drives the same code as the CLI
//! (`host_session`, `client_stream`, `setup::plan`/`install`); `double-screen client` also uses this window,
//! showing only the video. Look: the approved mockup (double-screen-ui/mockup.html).
use crate::{
    HostEv, Report, capture, client_stream, host_session, keep_awake, net, new_pin,
    setup::{self, Dep, PORT, Plan, Role},
    view::Video,
};
use anyhow::anyhow;
use eframe::egui::{
    self, Align, Button, Color32, ComboBox, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Key, Layout, Rect, Response, RichText, Sense, Shadow, Stroke, StrokeKind, TextEdit, Theme, Ui, UiBuilder,
    ViewportCommand, pos2, vec2,
};
use std::{
    collections::VecDeque,
    env, fs,
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Content block width cap (the block is centered in the window).
const MAX_W: f32 = 760.0;
/// Fixed sizes offered for the virtual monitor (besides "Dal client").
const SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];
/// Sparkline length: one sample per second.
const HIST: usize = 20;

/// Opens the window and blocks until it closes. `cli` = an already connected `double-screen client`
/// (stream, host address, handshake time): video only, the window closes with the stream.
pub fn run(cli: Option<(net::Conn, String, Duration)>) -> anyhow::Result<()> {
    let vp = egui::ViewportBuilder::default()
        .with_title("double-screen")
        .with_inner_size([960.0, 680.0])
        .with_min_inner_size([420.0, 560.0]);
    let opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    eframe::run_native(
        "double-screen",
        opts,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(cc.egui_ctx.clone(), cli)))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// Mockup colors: red only for errors, missing dependencies and the connection dot.
struct Pal {
    bg: Color32,
    ink: Color32,
    muted: Color32,
    line: Color32,
    red: Color32,
}

fn pal(dark: bool) -> Pal {
    let c = |x: u32| Color32::from_rgb((x >> 16) as u8, (x >> 8) as u8, x as u8);
    if dark {
        Pal { bg: c(0x111111), ink: c(0xEDEDEA), muted: c(0x9A9A94), line: c(0x2A2A28), red: c(0xFF5A4E) }
    } else {
        Pal { bg: c(0xFFFFFF), ink: c(0x141414), muted: c(0x6B6B66), line: c(0xE4E4E0), red: c(0xD52B1E) }
    }
}

/// Family name of the bold weight (the regular weight is the default proportional family).
fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// One sans in two weights, taken from the system (no font bundled: keeps the binary small). Arial exists
/// on macOS and Windows; Linux gets Liberation Sans (Arial metrics) or DejaVu. None found = egui's default
/// font for both weights. Then flat styling for both themes: no rounding, no shadows, 1 px lines.
fn style(ctx: &egui::Context) {
    const FONTS: [(&str, &str); 4] = [
        ("/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf"),
        (r"C:\Windows\Fonts\arial.ttf", r"C:\Windows\Fonts\arialbd.ttf"),
        (
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        ),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
    ];
    let mut f = FontDefinitions::default();
    let mut prop = f.families[&FontFamily::Proportional].clone();
    let mut bold_list = prop.clone();
    if let Some((r, b)) = FONTS.iter().find_map(|(r, b)| Some((fs::read(r).ok()?, fs::read(b).ok()?))) {
        f.font_data.insert("sans".into(), Arc::new(FontData::from_owned(r)));
        f.font_data.insert("sans-bold".into(), Arc::new(FontData::from_owned(b)));
        prop.insert(0, "sans".into());
        bold_list.insert(0, "sans-bold".into());
    }
    f.families.insert(FontFamily::Proportional, prop);
    f.families.insert(bold(), bold_list);
    ctx.set_fonts(f);

    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |s| {
            let p = pal(theme == Theme::Dark);
            s.interaction.selectable_labels = false; // labels must not eat clicks meant for the role choices
            s.spacing.interact_size.y = 48.0; // targets >= 44 px
            s.spacing.button_padding = vec2(24.0, 0.0);
            s.spacing.item_spacing = vec2(16.0, 6.0);
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(18.0));
            s.text_styles.insert(egui::TextStyle::Button, FontId::new(18.0, bold()));
            let v = &mut s.visuals;
            v.panel_fill = p.bg;
            v.window_fill = p.bg;
            v.extreme_bg_color = p.bg;
            v.faint_bg_color = p.bg;
            v.window_stroke = Stroke::new(1.0, p.line);
            v.window_shadow = Shadow::NONE;
            v.popup_shadow = Shadow::NONE;
            v.window_corner_radius = CornerRadius::ZERO;
            v.menu_corner_radius = CornerRadius::ZERO;
            v.override_text_color = Some(p.ink);
            v.selection.bg_fill = p.line;
            v.selection.stroke = Stroke::new(1.0, p.ink);
            v.text_cursor.stroke = Stroke::new(2.0, p.ink);
            let ws = &mut v.widgets;
            for (w, edge) in [
                (&mut ws.noninteractive, p.line),
                (&mut ws.inactive, p.line),
                (&mut ws.hovered, p.ink),
                (&mut ws.active, p.ink),
                (&mut ws.open, p.ink),
            ] {
                w.bg_fill = p.bg;
                w.weak_bg_fill = p.bg;
                w.bg_stroke = Stroke::new(1.0, edge);
                w.fg_stroke = Stroke::new(1.0, p.ink);
                w.corner_radius = CornerRadius::ZERO;
                w.expansion = 0.0;
            }
        });
    }
}

/// Text in the app's font: `size` px, bold or regular.
fn txt(s: impl Into<String>, size: f32, bold_: bool, c: Color32) -> RichText {
    RichText::new(s).font(FontId::new(size, if bold_ { bold() } else { FontFamily::Proportional })).color(c)
}

/// Visible keyboard focus: 2 px ring 3 px outside the widget.
fn focus(ui: &Ui, r: &Response, p: &Pal) {
    if r.has_focus() {
        ui.painter().rect_stroke(r.rect.expand(3.0), 0.0, Stroke::new(2.0, p.ink), StrokeKind::Outside);
    }
    if r.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

/// 48 px button: primary = filled ink, otherwise outlined.
fn btn(ui: &mut Ui, label: &str, primary: bool, p: &Pal) -> Response {
    let (fill, fg) = if primary { (p.ink, p.bg) } else { (Color32::TRANSPARENT, p.ink) };
    let r = ui.add(
        Button::new(txt(label, 18.0, true, fg)).fill(fill).stroke(Stroke::new(1.0, p.ink)).min_size(vec2(0.0, 48.0)),
    );
    focus(ui, &r, p);
    r
}

/// Small underlined text button, 44 px tall target.
fn link(ui: &mut Ui, label: &str, c: Color32, p: &Pal) -> Response {
    let r = ui.add(Button::new(txt(label, 14.0, false, c).underline()).frame(false).min_size(vec2(0.0, 44.0)));
    focus(ui, &r, p);
    r
}

/// Row of buttons with the mockup's 48 px top gap.
fn actions(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(48.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(16.0, 12.0);
        add(ui)
    });
}

/// "1920 × 1080".
fn dims((w, h): (u32, u32)) -> String {
    format!("{w} × {h}")
}

/// Thousands separated by a space: 18400 -> "18 400".
fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Remembered between runs: the role (asked once) and the last addresses the client connected to.
#[derive(Default)]
struct Config {
    role: Option<Role>,
    recent: Vec<String>,
}

impl Config {
    /// `%APPDATA%\double-screen.conf` on Windows, `~/.config/double-screen.conf` elsewhere.
    fn path() -> Option<PathBuf> {
        let base = if cfg!(windows) {
            PathBuf::from(env::var_os("APPDATA")?)
        } else {
            PathBuf::from(env::var_os("HOME")?).join(".config")
        };
        Some(base.join("double-screen.conf"))
    }

    /// Lines `role=host|client` and `recent=<addr>`; unknown lines ignored, missing file = defaults.
    fn load() -> Self {
        let mut c = Self::default();
        let text = Self::path().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
        for l in text.lines() {
            match l.split_once('=') {
                Some(("role", "host")) => c.role = Some(Role::Host),
                Some(("role", "client")) => c.role = Some(Role::Client),
                Some(("recent", a)) => c.recent.push(a.into()),
                _ => {}
            }
        }
        c
    }

    /// Best effort: a config that cannot be written only means the role is asked again next time.
    fn save(&self) {
        let Some(p) = Self::path() else { return };
        let mut s = String::new();
        if let Some(r) = self.role {
            s += if r == Role::Host { "role=host\n" } else { "role=client\n" };
        }
        for a in &self.recent {
            s += &format!("recent={a}\n");
        }
        let _ = p.parent().map(fs::create_dir_all);
        let _ = fs::write(p, s);
    }
}

/// Error screens, one at a time.
enum Fail {
    Pin,
    Unreachable,
    /// Stream ended; automatic retry 3 s after this instant.
    Lost(Instant),
    Driver,
    Other(String, String),
}

enum Screen {
    Role,
    /// Host chosen: dependency check running (Windows: a PowerShell query, ~1 s).
    Checking,
    Host,
    Client,
    Video(Video),
    Setup,
    Error(Fail),
}

/// What the host worker thread tells the UI.
enum HostMsg {
    Ev(HostEv),
    /// Session over (client left or wrong PIN): listening again.
    End,
    /// Could not listen (port busy...).
    Fatal(String),
}

/// Running host: worker thread that listens and runs sessions back to back until `stop`.
struct HostRun {
    stop: Arc<AtomicBool>,
    rx: Receiver<HostMsg>,
    join: JoinHandle<()>,
}

/// Host panel state; the PIN stays the same while the window is open.
struct HostUi {
    pin: String,
    ip: String,
    mons: Vec<capture::MonitorInfo>,
    /// None = automatic (virtual monitor on Windows); otherwise a monitor id.
    monitor: Option<u32>,
    /// None = the client's screen size.
    size: Option<(u32, u32)>,
    run: Option<HostRun>,
    /// Worker told to stop, not finished yet (never joined on the UI thread).
    stopping: Option<HostRun>,
    /// Start again once `stopping` is done (settings changed while listening).
    restart: bool,
    peer: Option<SocketAddr>,
    res: Option<(u32, u32)>,
    /// Last problem the host reported without stopping (e.g. mirror instead of a virtual monitor).
    warn: Option<String>,
    /// Last HIST samples of fps, encode ms, kbit/s.
    hist: VecDeque<[f64; 3]>,
    copied: Option<Instant>,
}

/// Setup install in progress or finished.
struct Install {
    rx: Receiver<Result<(String, f32), String>>,
    step: (String, f32),
    /// Some once installed: message for the user.
    done: Option<String>,
}

struct App {
    ctx: egui::Context,
    cfg: Config,
    screen: Screen,
    /// `double-screen client`: video only, close the window when the stream ends.
    cli: bool,
    /// Height of the content block last frame, for vertical centering.
    content_h: f32,
    /// OS the setup plan is made for (`DS_OS` overrides it to preview another OS; then nothing installs).
    os: String,
    host: HostUi,
    addr: String,
    pin: String,
    focus_pin: bool,
    connecting: Option<Receiver<Result<(net::Conn, Duration), Fail>>>,
    plan: Option<Arc<Plan>>,
    plan_rx: Option<Receiver<Result<Plan, String>>>,
    install: Option<Install>,
}

impl App {
    fn new(ctx: egui::Context, cli: Option<(net::Conn, String, Duration)>) -> Self {
        let cfg = Config::load();
        let mut app = Self {
            screen: Screen::Role,
            cli: cli.is_some(),
            content_h: 0.0,
            os: env::var("DS_OS").unwrap_or_else(|_| env::consts::OS.into()),
            host: HostUi {
                pin: new_pin(),
                ip: setup::local_ip().unwrap_or_else(|| "?".into()),
                mons: vec![],
                monitor: None,
                size: None,
                run: None,
                stopping: None,
                warn: None,
                restart: false,
                peer: None,
                res: None,
                hist: VecDeque::new(),
                copied: None,
            },
            addr: cfg.recent.first().cloned().unwrap_or_default(),
            pin: String::new(),
            focus_pin: false,
            connecting: None,
            plan: None,
            plan_rx: None,
            install: None,
            ctx,
            cfg,
        };
        match (cli, app.cfg.role) {
            (Some((conn, addr, rtt)), _) => app.video(conn, addr, rtt),
            (None, Some(r)) => app.pick(r),
            (None, None) => {}
        }
        app
    }

    /// Role chosen (or remembered): host goes through the dependency check first.
    fn pick(&mut self, r: Role) {
        self.cfg.role = Some(r);
        self.cfg.save();
        if r == Role::Client {
            self.screen = Screen::Client;
            return;
        }
        self.screen = Screen::Checking;
        let (tx, rx) = channel();
        let (os, ctx) = (self.os.clone(), self.ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(setup::plan(&os, Role::Host).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        self.plan_rx = Some(rx);
    }

    /// Opens the host panel and starts listening.
    fn open_host(&mut self) {
        self.host.mons = capture::list_monitors().unwrap_or_default();
        self.screen = Screen::Host;
        self.start_host();
    }

    /// Worker: bind once, then run sessions back to back until stopped.
    fn start_host(&mut self) {
        // the old worker still owns the port: `poll` starts us when it is gone
        if self.host.stopping.is_some() {
            self.host.restart = true;
            return;
        }
        keep_awake(true);
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (pin, monitor, size) = (self.host.pin.clone(), self.host.monitor, self.host.size);
        let (stop2, ctx) = (stop.clone(), self.ctx.clone());
        let join = thread::spawn(move || {
            let l = match TcpListener::bind(("0.0.0.0", PORT)) {
                Ok(l) => l,
                Err(e) => {
                    let _ = tx.send(HostMsg::Fatal(format!("Porta {PORT}: {e}")));
                    return ctx.request_repaint();
                }
            };
            while !stop2.load(Ordering::Relaxed) {
                let (tx2, ctx2) = (tx.clone(), ctx.clone());
                let report: Report = Arc::new(move |e| {
                    let _ = tx2.send(HostMsg::Ev(e));
                    ctx2.request_repaint();
                });
                if let Err(e) = host_session(&l, &pin, monitor, size, &stop2, report) {
                    eprintln!("sessione host terminata: {e:#}");
                }
                let _ = tx.send(HostMsg::End);
                ctx.request_repaint();
            }
        });
        self.host.run = Some(HostRun { stop, rx, join });
    }

    /// Asks the worker to stop; `poll` notices when it has finished (no join on the UI thread). A worker
    /// blocked in `accept` is woken by a throwaway local connection (its handshake fails at once).
    fn stop_host(&mut self) {
        let Some(r) = self.host.run.take() else { return };
        r.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], PORT)), Duration::from_millis(500));
        keep_awake(false);
        self.host.stopping = Some(r);
        (self.host.peer, self.host.res, self.host.warn) = (None, None, None);
        self.host.hist.clear();
    }

    /// Starts connecting in the background: TCP first (fails = unreachable), then the handshake (fails = PIN).
    fn connect(&mut self) {
        if self.pin.len() != 6 {
            self.screen = Screen::Error(Fail::Pin);
            return;
        }
        let a = self.addr.trim().to_string();
        self.addr = if a.contains(':') { a } else { format!("{a}:{PORT}") };
        let (tx, rx) = channel();
        let (addr, pin, ctx) = (self.addr.clone(), self.pin.clone(), self.ctx.clone());
        thread::spawn(move || {
            let r = match net::dial(&addr) {
                Err(_) => Err(Fail::Unreachable),
                Ok(s) => {
                    let t = Instant::now();
                    net::handshake(s, &pin, true).map(|c| (c, t.elapsed())).map_err(|_| Fail::Pin)
                }
            };
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.connecting = Some(rx);
    }

    /// Connected: start decoding and show the video fullscreen.
    fn video(&mut self, conn: net::Conn, addr: String, rtt: Duration) {
        keep_awake(true);
        let ctx = self.ctx.clone();
        let s = client_stream(conn, move || ctx.request_repaint());
        self.screen = Screen::Video(Video::new(s, addr, rtt));
    }

    /// Background results: plan check, connect attempt, host worker, installer.
    fn poll(&mut self) {
        if let Some(r) = self.plan_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.plan_rx = None;
            match r {
                Ok(p) => {
                    let driver = p.win.contains(&Dep::VirtualDisplay);
                    let other = !p.win.is_empty();
                    self.plan = Some(Arc::new(p));
                    if driver {
                        self.screen = Screen::Error(Fail::Driver);
                    } else if other {
                        self.screen = Screen::Setup;
                    } else {
                        self.open_host();
                    }
                }
                Err(e) => self.screen = Screen::Error(Fail::Other("Controllo non riuscito".into(), e)),
            }
        }
        if let Some(r) = self.connecting.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.connecting = None;
            match r {
                Ok((conn, rtt)) => {
                    self.cfg.recent.retain(|a| *a != self.addr);
                    self.cfg.recent.insert(0, self.addr.clone());
                    self.cfg.recent.truncate(5);
                    self.cfg.save();
                    self.video(conn, self.addr.clone(), rtt);
                }
                Err(f) => self.screen = Screen::Error(f),
            }
        }
        let mut fatal = None;
        if let Some(run) = &self.host.run {
            for m in run.rx.try_iter() {
                match m {
                    HostMsg::Ev(HostEv::Connected(a)) => self.host.peer = Some(a),
                    HostMsg::Ev(HostEv::Streaming(w, h)) => self.host.res = Some((w, h)),
                    HostMsg::Ev(HostEv::Warn(w)) => self.host.warn = Some(w),
                    HostMsg::Ev(HostEv::Stats { fps, ms, kbps }) => {
                        if self.host.hist.len() == HIST {
                            self.host.hist.pop_front();
                        }
                        self.host.hist.push_back([fps, ms, kbps]);
                    }
                    HostMsg::End => {
                        (self.host.peer, self.host.res, self.host.warn) = (None, None, None);
                        self.host.hist.clear();
                    }
                    HostMsg::Fatal(e) => fatal = Some(e),
                }
            }
        }
        // the worker ended without saying so (panic): fatal
        if fatal.is_none() && self.host.run.as_ref().is_some_and(|r| r.join.is_finished()) {
            fatal = Some("il thread host si e' interrotto".into());
        }
        if let Some(e) = fatal {
            self.host.restart = false;
            self.stop_host();
            self.screen = Screen::Error(Fail::Other("Host non avviato".into(), e));
        }
        if self.host.stopping.as_ref().is_some_and(|r| r.join.is_finished()) {
            self.host.stopping = None;
            if std::mem::take(&mut self.host.restart) {
                self.start_host();
            }
        }
        let mut failed = None;
        if let Some(i) = &mut self.install {
            for m in i.rx.try_iter() {
                match m {
                    Ok((s, f)) if f >= 1.0 => i.done = Some(s),
                    Ok(step) => i.step = step,
                    Err(e) => failed = Some(e),
                }
            }
        }
        if let Some(e) = failed {
            self.install = None;
            self.screen = Screen::Error(Fail::Other("Installazione non riuscita".into(), e));
        }
    }

    /// Lays out `add` in a block at most MAX_W wide, centered horizontally and vertically (scrolls when taller
    /// than the window). Vertical centering uses last frame's height.
    fn centered(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Self, &mut Ui, bool)) {
        let full = ui.max_rect();
        let narrow = full.width() < 600.0;
        let pad = if narrow { 20.0 } else { 64.0 };
        let w = full.width().min(MAX_W) - 2.0 * pad;
        let mut h = 0.0;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            ui.add_space(((full.height() - self.content_h) / 2.0).max(pad));
            let x = ui.max_rect().left() + (ui.max_rect().width() - w) / 2.0;
            let rect = Rect::from_min_size(pos2(x, ui.cursor().top()), vec2(w, 1e6));
            let r = ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)), |ui| {
                ui.set_width(w);
                add(self, ui, narrow)
            });
            h = r.response.rect.height();
            ui.add_space(pad);
        });
        if (h - self.content_h).abs() > 0.5 {
            self.content_h = h;
            // redo this frame with the new height, so the block never shows off-center
            ui.ctx().request_discard("center content");
        }
    }

    fn role(&mut self, ui: &mut Ui, p: &Pal, narrow: bool) {
        ui.label(txt("Questo computer è", if narrow { 30.0 } else { 40.0 }, true, p.ink));
        ui.add_space(if narrow { 40.0 } else { 64.0 });
        let choice = |ui: &mut Ui, t: &str, d: &str| {
            // plain top-down layout: the justified columns layout would also justify the wrapped text
            let r = ui.scope_builder(UiBuilder::new().sense(Sense::click()).layout(Layout::top_down(Align::Min)), |ui| {
                let t = ui.label(txt(t, if narrow { 56.0 } else { 72.0 }, true, p.ink)).rect;
                ui.add_space(12.0);
                ui.add(egui::Label::new(txt(d, 18.0, false, p.muted)).wrap());
                t
            });
            let resp = r.response;
            if resp.hovered() || resp.has_focus() {
                let y = r.inner.bottom() + 4.0;
                ui.painter().line_segment([pos2(r.inner.left(), y), pos2(r.inner.right(), y)], Stroke::new(3.0, p.ink));
            }
            focus(ui, &resp, p);
            resp.clicked()
        };
        let mut picked = None;
        let host = "Lo schermo principale. Trasmette un monitor in più.";
        let client = "Il secondo schermo. Mostra quel monitor.";
        if narrow {
            if choice(ui, "Host", host) {
                picked = Some(Role::Host);
            }
            ui.add_space(40.0);
            if choice(ui, "Client", client) {
                picked = Some(Role::Client);
            }
        } else {
            ui.columns(2, |c| {
                c[0].set_max_width(260.0);
                if choice(&mut c[0], "Host", host) {
                    picked = Some(Role::Host);
                }
                c[1].set_max_width(260.0);
                if choice(&mut c[1], "Client", client) {
                    picked = Some(Role::Client);
                }
            });
        }
        if let Some(r) = picked {
            self.pick(r);
        }
    }

    fn host(&mut self, ui: &mut Ui, p: &Pal, narrow: bool) {
        if let (Some(peer), Some(_)) = (self.host.peer, &self.host.run) {
            return self.live(ui, p, narrow, peer);
        }
        let running = self.host.run.is_some();
        let stopping = self.host.stopping.is_some();
        let state = if running { "In attesa del client" } else if stopping { "Arresto..." } else { "Fermo" };
        ui.label(txt(state, 18.0, false, p.muted));
        let pin = format!("{} {}", &self.host.pin[..3], &self.host.pin[3..]);
        ui.label(txt(pin, if narrow { 72.0 } else { 128.0 }, true, p.ink));
        let addr = format!("{}:{PORT}", self.host.ip);
        ui.horizontal(|ui| {
            ui.label(txt(&addr, 18.0, false, p.ink));
            let copied = self.host.copied.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
            if link(ui, if copied { "Copiato" } else { "Copia" }, p.ink, p).clicked() {
                ui.ctx().copy_text(addr.clone());
                self.host.copied = Some(Instant::now());
                ui.ctx().request_repaint_after(Duration::from_millis(1600));
            }
        });
        ui.add_space(56.0);
        let (old_m, old_s) = (self.host.monitor, self.host.size);
        let col = if narrow { ui.available_width() } else { (ui.available_width().min(600.0) - 24.0) / 2.0 };
        let combos = |ui: &mut Ui, me: &mut HostUi| {
            ui.vertical(|ui| {
                ui.set_width(col);
                ui.label(txt("Monitor", 14.0, false, p.muted));
                let name = |m: &capture::MonitorInfo| format!("{} · {}", m.name, dims((m.w, m.h)));
                let sel = me.mons.iter().find(|m| Some(m.id) == me.monitor).map_or("Automatico".into(), name);
                let r = ComboBox::from_id_salt("mon").width(col).selected_text(sel).show_ui(ui, |ui| {
                    ui.selectable_value(&mut me.monitor, None, "Automatico");
                    for m in &me.mons {
                        ui.selectable_value(&mut me.monitor, Some(m.id), name(m));
                    }
                });
                focus(ui, &r.response, p);
            });
            if narrow {
                ui.add_space(18.0);
            }
            // the size only applies to the virtual monitor, which exists only on Windows
            let resizable = cfg!(windows) && me.monitor.is_none();
            ui.vertical(|ui| {
                ui.set_width(col);
                ui.label(txt("Risoluzione", 14.0, false, p.muted));
                ui.add_enabled_ui(resizable, |ui| {
                    let sel = me.size.map_or("Dal client".into(), dims);
                    let r = ComboBox::from_id_salt("res").width(col).selected_text(sel).show_ui(ui, |ui| {
                        ui.selectable_value(&mut me.size, None, "Dal client");
                        for s in SIZES {
                            ui.selectable_value(&mut me.size, Some(s), dims(s));
                        }
                    });
                    focus(ui, &r.response, p);
                });
            });
        };
        if narrow {
            combos(ui, &mut self.host);
        } else {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                combos(ui, &mut self.host)
            });
        }
        // new choice while listening: restart so the next client gets it
        if running && (old_m, old_s) != (self.host.monitor, self.host.size) {
            self.stop_host();
            self.host.restart = true;
        }
        let (mut toggle, mut leave) = (false, false);
        actions(ui, |ui| {
            ui.add_enabled_ui(!stopping, |ui| {
                toggle = btn(ui, if running { "Ferma" } else { "Avvia" }, true, p).clicked();
            });
            leave = link(ui, "Cambia ruolo", p.muted, p).clicked();
        });
        if toggle && running {
            self.stop_host();
        } else if toggle {
            self.start_host();
        }
        if leave {
            self.host.restart = false;
            self.stop_host();
            self.screen = Screen::Role;
        }
    }

    /// Host with a client: who, size, three live metrics with sparklines.
    fn live(&mut self, ui: &mut Ui, p: &Pal, narrow: bool, peer: SocketAddr) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
            ui.painter().rect_filled(r, 0.0, p.red);
            let res = self.host.res.map_or(String::new(), |s| format!(" · {}", dims(s)));
            ui.label(txt(format!("Connesso a {}{res}", peer.ip()), 18.0, false, p.ink));
        });
        if let Some(w) = &self.host.warn {
            ui.add_space(12.0);
            ui.label(txt(w.clone(), 14.0, false, p.red));
        }
        ui.add_space(if narrow { 40.0 } else { 64.0 });
        let last = self.host.hist.back().copied().unwrap_or_default();
        let hist = &self.host.hist;
        let metric = |ui: &mut Ui, i: usize, unit: &str| {
            let v = match i {
                0 => format!("{:.0}", last[0]),
                1 => format!("{:.1}", last[1]),
                _ => grouped(last[2].round() as u64),
            };
            // fixed height: Align::Max (baseline-ish) needs a bounded row
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 52.0), Layout::left_to_right(Align::Max), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(txt(v, 48.0, true, p.ink));
                ui.label(txt(unit, 16.0, false, p.muted));
            });
            ui.add_space(16.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
            let max = hist.iter().map(|h| h[i]).fold(f64::EPSILON, f64::max) * 1.1;
            let pts = hist
                .iter()
                .enumerate()
                .map(|(k, h)| {
                    pos2(r.left() + r.width() * k as f32 / (HIST - 1) as f32, r.bottom() - r.height() * (h[i] / max) as f32)
                })
                .collect();
            ui.painter().line(pts, Stroke::new(1.5, p.ink));
        };
        let units = ["fps", "ms", "kbit/s"];
        if narrow {
            for (i, u) in units.iter().enumerate() {
                metric(ui, i, u);
                ui.add_space(40.0);
            }
        } else {
            ui.columns(3, |c| {
                for (i, u) in units.iter().enumerate() {
                    metric(&mut c[i], i, u);
                }
            });
        }
        let mut stop = false;
        actions(ui, |ui| stop = btn(ui, "Disconnetti", false, p).clicked());
        if stop {
            self.stop_host();
        }
    }

    fn client(&mut self, ui: &mut Ui, p: &Pal, narrow: bool) {
        ui.label(txt("Connetti", if narrow { 30.0 } else { 40.0 }, true, p.ink));
        ui.add_space(48.0);
        let field_w = ui.available_width().min(360.0);
        ui.label(txt("Indirizzo", 14.0, false, p.muted));
        let a = ui.add(
            TextEdit::singleline(&mut self.addr)
                .hint_text(format!("192.168.1.24:{PORT}"))
                .desired_width(field_w)
                .margin(vec2(12.0, 13.0))
                .font(FontId::proportional(18.0)),
        );
        focus(ui, &a, p);
        ui.add_space(24.0);
        ui.label(txt("PIN", 14.0, false, p.muted));
        let pr = ui.add(
            TextEdit::singleline(&mut self.pin)
                .hint_text(txt("······", 28.0, true, p.muted))
                .char_limit(6)
                .desired_width(field_w)
                .margin(vec2(12.0, 6.0))
                .font(FontId::new(28.0, bold())),
        );
        self.pin.retain(|c| c.is_ascii_digit());
        if std::mem::take(&mut self.focus_pin) {
            pr.request_focus();
        }
        focus(ui, &pr, p);
        let enter = (a.lost_focus() || pr.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter));
        let busy = self.connecting.is_some();
        ui.add_space(32.0 - 48.0);
        let mut go = enter && !busy;
        actions(ui, |ui| {
            ui.add_enabled_ui(!busy, |ui| go |= btn(ui, if busy { "Connessione…" } else { "Connetti" }, true, p).clicked());
        });
        if go {
            self.connect();
        }
        if !self.cfg.recent.is_empty() {
            ui.add_space(56.0);
            ui.label(txt("Recenti", 14.0, false, p.muted));
            ui.add_space(6.0);
            for a in self.cfg.recent.clone() {
                let (r, resp) = ui.allocate_exact_size(vec2(field_w, 48.0), Sense::click());
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, p.line));
                ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, &a, FontId::proportional(18.0), p.ink);
                focus(ui, &resp, p);
                if resp.clicked() {
                    (self.addr, self.focus_pin) = (a, true);
                }
            }
        }
        ui.add_space(24.0);
        if link(ui, "Cambia ruolo", p.muted, p).clicked() {
            self.screen = Screen::Role;
        }
    }

    fn setup(&mut self, ui: &mut Ui, p: &Pal, narrow: bool) {
        let Some(plan) = self.plan.clone() else { return };
        let driver = plan.win.contains(&Dep::VirtualDisplay);
        let title = if driver { "Installare il driver\ndel monitor virtuale?" } else { "Aggiungere la regola firewall?" };
        ui.label(txt(title, if narrow { 30.0 } else { 40.0 }, true, p.ink));
        ui.add_space(40.0);
        let row = |ui: &mut Ui, k: &str, add: &mut dyn FnMut(&mut Ui)| {
            if narrow {
                ui.label(txt(k, 16.0, false, p.muted));
                add(ui);
                ui.add_space(12.0);
            } else {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 24.0;
                    let (r, _) = ui.allocate_exact_size(vec2(140.0, 0.0), Sense::hover());
                    ui.painter().text(r.left_top(), egui::Align2::LEFT_TOP, k, FontId::proportional(16.0), p.muted);
                    ui.vertical(|ui| add(ui));
                });
                ui.add_space(10.0);
            }
        };
        let val = |s: &str| egui::Label::new(txt(s, 16.0, false, p.ink)).wrap();
        let done = self.install.as_ref().is_some_and(|i| i.done.is_some());
        row(ui, "Stato", &mut |ui| {
            for (_, label, state) in &plan.deps {
                let (s, c) = match (done, state) {
                    (true, _) | (_, Some(true)) => ("presente", p.ink),
                    (_, Some(false)) => ("mancante", p.red),
                    (_, None) => ("non verificabile qui", p.red),
                };
                ui.add(egui::Label::new(txt(format!("{label}: {s}"), 16.0, false, c)).wrap());
            }
        });
        for a in &plan.dl {
            row(ui, "Scarica", &mut |ui| {
                ui.add(val(a.name));
                ui.add(val(a.url));
            });
            row(ui, "Versione", &mut |ui| {
                ui.add(val(a.version));
            });
            row(ui, "SHA-256", &mut |ui| {
                ui.add(val(a.sha256));
            });
        }
        row(ui, "Privilegi", &mut |ui| {
            ui.add(val("Amministratore, una volta (richiesta di Windows)"));
        });
        if plan.win.contains(&Dep::Firewall) {
            row(ui, "Firewall", &mut |ui| {
                ui.add(val(&format!("Regola \"double-screen\": TCP {PORT} in ingresso, solo reti private")));
            });
        }
        if driver {
            row(ui, "Editore", &mut |ui| {
                ui.add(val("SignPath Foundation: Windows può chiederti se fidarti, decidi tu"));
            });
        }
        egui::CollapsingHeader::new(txt("Comandi eseguiti", 16.0, false, p.ink)).show(ui, |ui| {
            ui.add(egui::Label::new(txt(plan.script.trim_end(), 13.0, false, p.muted)).wrap());
        });
        let simulated = self.os != env::consts::OS;
        match &self.install {
            None => {
                let (mut ok, mut no) = (false, false);
                actions(ui, |ui| {
                    ui.add_enabled_ui(!simulated, |ui| ok = btn(ui, "Accetto e installo", true, p).clicked());
                    no = btn(ui, "Annulla", false, p).clicked();
                });
                if simulated {
                    ui.label(txt(format!("Anteprima per {}: qui non si installa nulla.", self.os), 14.0, false, p.muted));
                }
                if ok {
                    self.start_install(plan);
                } else if no {
                    self.screen = Screen::Role;
                }
            }
            Some(Install { step, done: None, .. }) => {
                ui.add_space(40.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().min(480.0), 4.0), Sense::hover());
                ui.painter().rect_filled(r, 0.0, p.line);
                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * step.1, 4.0)), 0.0, p.ink);
                ui.add_space(12.0);
                ui.label(txt(format!("{}…", step.0), 14.0, false, p.muted));
            }
            Some(Install { done: Some(msg), .. }) => {
                ui.add_space(40.0);
                ui.label(txt(msg, 18.0, false, p.ink));
                let mut go = false;
                ui.add_space(-24.0);
                actions(ui, |ui| go = btn(ui, "Avvia host", true, p).clicked());
                if go {
                    self.install = None;
                    self.open_host();
                }
            }
        }
    }

    /// Runs `setup::install` on a worker; progress and outcome come back over a channel (fraction 1.0 = done).
    fn start_install(&mut self, plan: Arc<Plan>) {
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let step = |m: &str, f: f32| {
                let _ = tx.send(Ok((m.to_string(), f.min(0.99))));
                ctx.request_repaint();
            };
            let r = setup::install(&plan, &step);
            let _ = tx.send(match r {
                Ok(Some(id)) => Ok((format!("Installato. Hash verificato. Nuovo monitor virtuale: id {id}."), 1.0)),
                Ok(None) if plan.win.contains(&Dep::VirtualDisplay) => {
                    Ok(("Installato. Hash verificato. Se il monitor non compare, riavvia Windows.".into(), 1.0))
                }
                Ok(None) => Ok(("Regola firewall aggiunta.".into(), 1.0)),
                Err(e) => Err(format!("{e:#}")),
            });
            ctx.request_repaint();
        });
        self.install = Some(Install { rx, step: ("Avvio".into(), 0.0), done: None });
    }

    fn error(&mut self, ui: &mut Ui, p: &Pal, narrow: bool) {
        let Screen::Error(f) = &self.screen else { return };
        let lost_in = match f {
            Fail::Lost(t) => Some(3u64.saturating_sub(t.elapsed().as_secs())),
            _ => None,
        };
        let (title, msg) = match f {
            Fail::Pin => ("PIN errato".into(), "Controlla il PIN sullo schermo dell’host.".into()),
            Fail::Unreachable => (
                "Host non raggiungibile".into(),
                format!("{} non risponde. Verifica che l’host sia avviato e sulla stessa rete.", self.addr),
            ),
            Fail::Lost(_) if self.connecting.is_some() => ("Connessione persa".into(), "Nuovo tentativo…".into()),
            Fail::Lost(_) => ("Connessione persa".into(), format!("Nuovo tentativo tra {} s.", lost_in.unwrap_or(0))),
            Fail::Driver => ("Driver mancante".into(), "Senza driver puoi condividere solo un monitor esistente.".into()),
            Fail::Other(t, m) => (t.clone(), m.clone()),
        };
        let kind = match f {
            Fail::Pin => 0,
            Fail::Unreachable => 1,
            Fail::Lost(_) => 2,
            Fail::Driver => 3,
            Fail::Other(..) => 4,
        };
        ui.label(txt(title, if narrow { 30.0 } else { 40.0 }, true, p.red));
        ui.add_space(16.0);
        ui.scope(|ui| {
            ui.set_max_width(440.0);
            ui.add(egui::Label::new(txt(msg, 18.0, false, p.ink)).wrap());
        });
        let busy = self.connecting.is_some();
        let wait = if busy { "Connessione…" } else { "Riprova" };
        let (mut a, mut b) = (false, false);
        // primary + secondary button per screen
        let (first, second) = match kind {
            0 => ("Riprova", None),
            1 => (wait, Some("Modifica")),
            2 => (if busy { wait } else { "Riprova ora" }, Some("Annulla")),
            3 => ("Installa", Some("Usa monitor esistente")),
            _ => ("Indietro", None),
        };
        actions(ui, |ui| {
            ui.add_enabled_ui(!busy, |ui| a = btn(ui, first, true, p).clicked());
            if let Some(s) = second {
                b = btn(ui, s, false, p).clicked();
            }
        });
        if kind == 2 && !busy {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        match (kind, a, b) {
            (0, true, _) => self.screen = Screen::Client,
            (1 | 2, true, _) => self.connect(),
            (2, _, _) if lost_in == Some(0) && !busy => self.connect(),
            (1 | 2, _, true) => {
                self.connecting = None;
                self.screen = Screen::Client;
            }
            (3, true, _) => self.screen = Screen::Setup,
            (3, _, true) => self.open_host(),
            (4, true, _) => self.screen = Screen::Role,
            _ => {}
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.poll();
        let p = pal(ui.visuals().dark_mode);
        if let Screen::Video(v) = &mut self.screen {
            if !v.ui(ui) {
                if self.cli {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                } else {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Fullscreen(false));
                    keep_awake(false);
                    self.screen = Screen::Error(Fail::Lost(Instant::now()));
                }
            }
            return;
        }
        ui.painter().rect_filled(ui.max_rect(), 0.0, p.bg);
        self.centered(ui, |me, ui, narrow| match me.screen {
            Screen::Role => me.role(ui, &p, narrow),
            Screen::Checking => {
                ui.label(txt("Controllo il driver…", 18.0, false, p.muted));
            }
            Screen::Host => me.host(ui, &p, narrow),
            Screen::Client => me.client(ui, &p, narrow),
            Screen::Setup => me.setup(ui, &p, narrow),
            Screen::Error(_) => me.error(ui, &p, narrow),
            Screen::Video(_) => {}
        });
    }

    /// Closing the window stops a running host (the listener and the client's connection end with it).
    /// Waits at most 3 s for the worker (it drops the virtual monitor); never hangs the exit.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_host();
        keep_awake(false);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && self.host.stopping.as_ref().is_some_and(|r| !r.join.is_finished()) {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn grouped_thousands() {
        assert_eq!(super::grouped(18400), "18 400");
        assert_eq!(super::grouped(999), "999");
        assert_eq!(super::grouped(1234567), "1 234 567");
    }
}
