//! Client: shows decoded frames (display only, no input forwarded). Drawn by egui as a texture on the main
//! thread, both for `double-screen client` and the GUI. Last stage of the client pipeline: `Ev` events arrive
//! from the decode thread (see main.rs) over a channel; the host cursor is drawn here as a sprite, since the
//! video does not contain it.
use crate::ClientStream;
use eframe::egui::{
    self, Align2, Color32, ColorImage, CursorIcon, FontId, Key, Rect, TextureHandle, TextureOptions, ViewportCommand,
    pos2, vec2,
};
use std::{
    sync::mpsc::{Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};
use openh264::{decoder::Decoder, formats::YUVSource};

/// Host cursor sprite: black outline, white fill. Scaled by the window scale factor.
const ARROW: [&str; 17] = [
    "#...........",
    "##..........",
    "#o#.........",
    "#oo#........",
    "#ooo#.......",
    "#oooo#......",
    "#ooooo#.....",
    "#oooooo#....",
    "#ooooooo#...",
    "#oooooooo#..",
    "#ooooo#####.",
    "#oo#oo#.....",
    "#o#.#oo#....",
    "##..#oo#....",
    "#....#oo#...",
    ".....#oo#...",
    "......##....",
];

/// Decoded RGB picture (3 bytes per pixel) at the host monitor's resolution.
pub struct Img {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

/// Already-decoded events for the UI thread.
pub enum Ev {
    Frame(Img),
    Cursor(Option<(f32, f32)>),
}

/// Video screen state: latest picture (as a texture) and cursor.
pub struct Video {
    rx: Receiver<Ev>,
    tex: Option<TextureHandle>,
    arrow: Option<TextureHandle>,
    /// Picture size in pixels (0 until the first frame).
    size: [usize; 2],
    // normalized 0..1 inside the video, None = host cursor outside the shared monitor
    cursor: Option<(f32, f32)>,
    /// Where to report the window size once; None after it was sent.
    hello: Option<Sender<(u32, u32)>>,
    /// Last seen window size and since when: the size is reported only after it stopped changing.
    px: (u32, u32),
    size_since: Instant,
    born: Instant,
    /// Fullscreen requested once the window is visible (macOS ignores it on the hidden window eframe creates).
    fs_asked: bool,
    /// HUD: host address and handshake round trip.
    host: String,
    rtt: Duration,
}

/// Largest aspect-preserving rect (x, y, w, h) centered in the window (letterbox).
/// Also the basis for placing the cursor, so video and cursor use the same mapping.
fn video_rect(ww: f64, wh: f64, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    let s = (ww / vw).min(wh / vh);
    let (w, h) = (vw * s, vh * s);
    ((ww - w) / 2.0, (wh - h) / 2.0, w, h)
}

/// H.264 decoder that never panics on bad input: after an error it drops its state
/// and ignores everything until the next keyframe (host sends one every ~2s).
pub struct H264 {
    dec: Option<Decoder>,
}

impl H264 {
    /// Starts without a decoder; it is created on the first keyframe.
    pub fn new() -> Self {
        Self { dec: None }
    }

    /// Decodes one access unit; None while waiting for a keyframe, when the decoder buffers, or on error.
    pub fn decode(&mut self, keyframe: bool, data: &[u8]) -> Option<Img> {
        if self.dec.is_none() {
            if !keyframe {
                return None;
            }
            self.dec = Some(Decoder::new().ok()?);
        }
        let dec = self.dec.as_mut()?;
        match dec.decode(data) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                let mut rgb = vec![0; w * h * 3];
                yuv.write_rgb8(&mut rgb);
                Some(Img { w, h, rgb })
            }
            Ok(None) => None,
            Err(e) => {
                eprintln!("h264 decode error ({e}), waiting for next keyframe");
                self.dec = None;
                None
            }
        }
    }
}

impl Video {
    pub fn new(s: ClientStream, host: String, rtt: Duration) -> Self {
        let now = Instant::now();
        Self {
            rx: s.rx,
            tex: None,
            arrow: None,
            size: [0, 0],
            cursor: None,
            hello: Some(s.hello),
            px: (0, 0),
            size_since: now,
            born: now,
            fs_asked: false,
            host,
            rtt,
        }
    }

    /// Draws the whole window: black, letterboxed video, cursor sprite, HUD while the mouse moves.
    /// Handles F11 (borderless fullscreen toggle) and reports the window size once. Returns false once the
    /// stream has ended.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> bool {
        let ctx = ui.ctx().clone();
        // Drain without blocking; upload only the newest frame.
        let mut alive = true;
        let mut img = None;
        loop {
            match self.rx.try_recv() {
                Ok(Ev::Frame(i)) => img = Some(i),
                Ok(Ev::Cursor(c)) => self.cursor = c,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    alive = false;
                    break;
                }
            }
        }
        if let Some(i) = img {
            self.size = [i.w, i.h];
            let ci = ColorImage::from_rgb(self.size, &i.rgb);
            match &mut self.tex {
                Some(t) => t.set(ci, TextureOptions::LINEAR),
                None => self.tex = Some(ctx.load_texture("video", ci, TextureOptions::LINEAR)),
            }
        }
        let arrow = self.arrow.get_or_insert_with(|| {
            let px: Vec<u8> = ARROW
                .iter()
                .flat_map(|r| r.bytes())
                .flat_map(|c| match c {
                    b'#' => [0, 0, 0, 255],
                    b'o' => [255, 255, 255, 255],
                    _ => [0, 0, 0, 0],
                })
                .collect();
            ctx.load_texture("arrow", ColorImage::from_rgba_unmultiplied([12, ARROW.len()], &px), TextureOptions::NEAREST)
        });

        let win = ui.max_rect();
        let p = ui.painter();
        p.rect_filled(win, 0.0, Color32::BLACK);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        if let Some(t) = &self.tex {
            let (x, y, w, h) =
                video_rect(win.width() as f64, win.height() as f64, self.size[0] as f64, self.size[1] as f64);
            let r = Rect::from_min_size(win.min + vec2(x as f32, y as f32), vec2(w as f32, h as f32));
            p.image(t.id(), r, uv, Color32::WHITE);
            if let Some((cx, cy)) = self.cursor {
                // sprite scaled by whole physical pixels so it stays crisp and readable on HiDPI
                let ppp = ctx.pixels_per_point();
                let k = ppp.round().max(1.0) / ppp;
                let at = r.min + vec2(cx * r.width(), cy * r.height());
                p.image(arrow.id(), Rect::from_min_size(at, vec2(12.0, ARROW.len() as f32) * k), uv, Color32::WHITE);
            }
        }

        // Starts fullscreen: the host sizes the virtual monitor to the window, so fullscreen is the size to match.
        // F11 toggles borderless fullscreen; the only input handled, nothing goes to the host
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if !self.fs_asked && self.born.elapsed() >= Duration::from_millis(200) {
            self.fs_asked = true;
            if !fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            }
        }
        if ctx.input(|i| i.key_pressed(Key::F11)) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
        }

        // Tell the host our screen size, once. Fullscreen entry animates through several sizes, so wait
        // until it has been stable for 500 ms; if fullscreen never happens, report after 3 s anyway.
        if self.hello.is_some() {
            let px = (win.size() * ctx.pixels_per_point()).round();
            let px = (px.x as u32, px.y as u32);
            if px != self.px {
                eprintln!("finestra {}x{}", px.0, px.1);
                (self.px, self.size_since) = (px, Instant::now());
            }
            let settled = self.size_since.elapsed() >= Duration::from_millis(500);
            let ready = fullscreen || self.born.elapsed() >= Duration::from_secs(3);
            if settled && ready && px.0 > 0 && px.1 > 0 {
                if let Some(h) = self.hello.take() {
                    eprintln!("risoluzione inviata all'host: {}x{}", px.0, px.1);
                    let _ = h.send(px);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        // HUD only while the mouse moves; otherwise the local cursor is hidden (the host's is in the video)
        let still = ctx.input(|i| i.pointer.time_since_last_movement());
        if still < 2.0 && ctx.input(|i| i.pointer.has_pointer()) {
            let bar = Rect::from_min_size(win.min, vec2(win.width(), 48.0));
            p.rect_filled(bar, 0.0, Color32::from_black_alpha(204));
            let font = FontId::proportional(14.0);
            let ink = Color32::from_rgb(0xED, 0xED, 0xEA);
            let mut x = bar.left() + 20.0;
            let items = [
                self.host.clone(),
                format!("{} ms", self.rtt.as_millis()),
                format!("{} × {}", self.size[0], self.size[1]),
            ];
            for t in items {
                x = p.text(pos2(x, bar.center().y), Align2::LEFT_CENTER, t, font.clone(), ink).right() + 24.0;
            }
            let exit = if fullscreen { "F11 esci" } else { "F11 schermo intero" };
            p.text(bar.right_center() - vec2(20.0, 0.0), Align2::RIGHT_CENTER, exit, font, Color32::from_rgb(0x9A, 0x9A, 0x94));
            ctx.request_repaint_after(Duration::from_secs_f32(2.0 - still));
        } else {
            ctx.set_cursor_icon(CursorIcon::None);
        }
        alive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_mapping() {
        // 16:9 video in 1000x1000 window -> 1000x562.5 centered, bars top/bottom.
        let r = video_rect(1000.0, 1000.0, 1600.0, 900.0);
        assert_eq!((r.0, r.2), (0.0, 1000.0));
        assert!((r.1 - 218.75).abs() < 1e-9 && (r.3 - 562.5).abs() < 1e-9);
    }

    #[test]
    // Real encoder -> decoder: IDR flags, color fidelity, P-frame decode, and resync after garbage / late join.
    fn h264_roundtrip() {
        let (w, h) = (64u32, 48u32);
        // Gradient background + 16x16 colored square in the center (the part we check).
        let frame = |c: [u8; 3]| -> Vec<u8> {
            (0..w * h)
                .flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    if x.abs_diff(w / 2) < 8 && y.abs_diff(h / 2) < 8 { [c[0], c[1], c[2], 255] } else { [x as u8 * 4, y as u8 * 5, 90, 255] }
                })
                .collect()
        };
        let colors = [[200, 40, 40], [40, 200, 40], [40, 40, 200], [220, 220, 30]];
        let mut enc = crate::capture::H264::new().unwrap();
        let mut stream = vec![];
        for (i, c) in colors.iter().enumerate() {
            enc.load(w, h, &frame(*c)).unwrap();
            stream.push((enc.encode(i == 0 || i == 2).unwrap().unwrap(), *c));
        }
        assert!(stream[0].0.0 && !stream[1].0.0 && stream[2].0.0 && !stream[3].0.0, "IDR flags wrong");

        let near = |img: &Img, c: [u8; 3]| {
            assert_eq!((img.w, img.h), (w as usize, h as usize));
            let p = &img.rgb[(img.h / 2 * img.w + img.w / 2) * 3..][..3];
            assert!(p.iter().zip(c).all(|(&a, b)| a.abs_diff(b) < 25), "got {p:?} want {c:?}");
        };
        let mut dec = H264::new();
        for ((key, data), c) in &stream {
            near(&dec.decode(*key, data).unwrap(), *c);
        }

        // Late joiner / after corruption: P-frames are ignored, resync on the next IDR.
        let mut dec = H264::new();
        assert!(dec.decode(false, &stream[1].0.1).is_none());
        assert!(dec.decode(true, &[0, 0, 0, 1, 0x65, 0xff, 0x00, 0x13]).is_none()); // garbage: no panic
        let ((_, idr), c) = &stream[2];
        near(&dec.decode(true, idr).unwrap(), *c);
        near(&dec.decode(false, &stream[3].0.1).unwrap(), stream[3].1);
    }
}
