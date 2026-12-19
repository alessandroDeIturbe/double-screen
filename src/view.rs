//! Client: shows decoded frames (display only, no input forwarded). Runs on main thread.
//! Last stage of the client pipeline: `Ev` events arrive from the decode thread (see main.rs) over a channel;
//! the host cursor is drawn here as a sprite, since the video does not contain it.
use softbuffer::{Context, Surface};
use std::{
    num::NonZeroU32,
    rc::Rc,
    sync::mpsc::{Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    window::{Fullscreen, Window, WindowId},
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

/// Window state: latest image and cursor, redrawn when events arrive.
struct App {
    rx: Receiver<Ev>,
    win: Option<Rc<Window>>,
    surf: Option<Surface<Rc<Window>, Rc<Window>>>,
    img: Option<Img>,
    // normalized 0..1 inside the video, None = host cursor outside the shared monitor
    cursor: Option<(f32, f32)>,
    /// Where to report the window size once (see `about_to_wait`); None after it was sent.
    hello: Option<Sender<(u32, u32)>>,
    /// Last resize and window creation times: the size is reported only after it stopped changing.
    size_since: Instant,
    born: Instant,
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

impl App {
    /// Video rect inside the current window, None until a frame and window exist.
    fn rect(&self) -> Option<(f64, f64, f64, f64)> {
        let (win, img) = (self.win.as_ref()?, self.img.as_ref()?);
        let s = win.inner_size();
        Some(video_rect(s.width as f64, s.height as f64, img.w as f64, img.h as f64))
    }

    /// Software render: clear, nearest-neighbor scale the video into the letterbox, then draw the cursor.
    fn draw(&mut self) {
        let Some(win) = self.win.clone() else { return };
        let PhysicalSize { width, height } = win.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(width), NonZeroU32::new(height)) else { return };
        let rect = self.rect();
        let Some(surf) = self.surf.as_mut() else { return };
        if surf.resize(nw, nh).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else { return };
        buf.fill(0);
        if let (Some(img), Some((rx, ry, rw, rh))) = (&self.img, rect) {
            let (x0, y0) = (rx as usize, ry as usize);
            let dw = (rw as usize).min(width as usize - x0);
            let dh = (rh as usize).min(height as usize - y0);
            // ponytail: nearest-neighbor scaling, add bilinear if quality matters.
            // Column map computed once per draw: no per-pixel division.
            let xs: Vec<usize> = (0..dw).map(|x| (x * img.w / dw).min(img.w - 1) * 3).collect();
            for y in 0..dh {
                let sy = (y * img.h / dh).min(img.h - 1);
                let src = &img.rgb[sy * img.w * 3..][..img.w * 3];
                let row = &mut buf[(y0 + y) * width as usize + x0..][..dw];
                for (p, &i) in row.iter_mut().zip(&xs) {
                    *p = (src[i] as u32) << 16 | (src[i + 1] as u32) << 8 | src[i + 2] as u32;
                }
            }
            if let Some((cx, cy)) = self.cursor {
                // sprite scaled by the window scale factor so it stays readable on HiDPI
                let k = win.scale_factor().round().max(1.0) as i64;
                // normalized cursor -> pixels inside the letterboxed video rect
                let (px, py) = ((rx + cx as f64 * rw) as i64, (ry + cy as f64 * rh) as i64);
                for (j, row) in ARROW.iter().enumerate() {
                    for (i, c) in row.bytes().enumerate() {
                        let col = match c {
                            b'#' => 0x00_00_00,
                            b'o' => 0xFF_FF_FF,
                            _ => continue,
                        };
                        for (dy, dx) in (0..k).flat_map(|y| (0..k).map(move |x| (y, x))) {
                            let (x, y) = (px + i as i64 * k + dx, py + j as i64 * k + dy);
                            if (0..width as i64).contains(&x) && (0..height as i64).contains(&y) {
                                buf[y as usize * width as usize + x as usize] = col;
                            }
                        }
                    }
                }
            }
        }
        let _ = buf.present();
    }
}

impl ApplicationHandler for App {
    /// Creates the window and softbuffer surface once; the host cursor is hidden because the video carries its own.
    /// Starts fullscreen: the host sizes the virtual monitor to the window, so fullscreen is the size to match.
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("double-screen").with_fullscreen(Some(Fullscreen::Borderless(None)));
        let win = Rc::new(el.create_window(attrs).unwrap());
        self.born = Instant::now();
        let ctx = Context::new(win.clone()).unwrap();
        self.surf = Some(Surface::new(&ctx, win.clone()).unwrap());
        win.set_cursor_visible(false); // the host cursor is drawn in the video
        self.win = Some(win);
    }

    /// Runs every loop turn: drains the channel (keeping only the newest frame), redraws if anything changed,
    /// and re-arms an 8 ms wake-up instead of using an event-loop proxy (simpler; costs a little idle CPU).
    /// A disconnected channel (decode thread ended) closes the window.
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // Drain without blocking; decode only the last frame.
        let mut dirty = false;
        loop {
            match self.rx.try_recv() {
                Ok(Ev::Frame(i)) => {
                    self.img = Some(i);
                    dirty = true;
                }
                Ok(Ev::Cursor(c)) => {
                    self.cursor = c;
                    dirty = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return el.exit(),
            }
        }
        if dirty {
            if let Some(w) = &self.win {
                w.request_redraw();
            }
        }
        // Tell the host our screen size, once. Fullscreen entry animates through several sizes, so wait
        // until it has been stable for 500 ms; if fullscreen never happens, report after 3 s anyway.
        if self.hello.is_some() {
            if let Some(w) = self.win.clone() {
                let s = w.inner_size();
                let settled = self.size_since.elapsed() >= Duration::from_millis(500);
                let ready = w.fullscreen().is_some() || self.born.elapsed() >= Duration::from_secs(3);
                if settled && ready && s.width > 0 && s.height > 0 {
                    if let Some(h) = self.hello.take() {
                        eprintln!("risoluzione inviata all'host: {}x{}", s.width, s.height);
                        let _ = h.send((s.width, s.height));
                    }
                }
            }
        }
        // ponytail: 8ms poll instead of an EventLoopProxy; switch if idle CPU matters.
        el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(8)));
    }

    /// Close, redraw, resize (log + redraw) and F11 fullscreen; all other input is ignored.
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(sz) => {
                eprintln!("finestra {}x{}", sz.width, sz.height);
                self.size_since = Instant::now();
                if let Some(w) = &self.win {
                    w.request_redraw();
                }
            }
            // F11 toggles borderless fullscreen; the only input handled, nothing goes to the host
            WindowEvent::KeyboardInput { event, .. } => {
                if event.logical_key == Key::Named(NamedKey::F11) {
                    if event.state == ElementState::Pressed && !event.repeat {
                        if let Some(w) = &self.win {
                            w.set_fullscreen(match w.fullscreen() {
                                Some(_) => None,
                                None => Some(Fullscreen::Borderless(None)),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Creates the window and blocks in the event loop until it closes or the decode thread ends.
/// `hello` receives the window size in pixels once, when it is stable (the caller forwards it to the host).
pub fn run(rx: Receiver<Ev>, hello: Sender<(u32, u32)>) -> anyhow::Result<()> {
    let el = EventLoop::new()?;
    let now = Instant::now();
    let mut app =
        App { rx, win: None, surf: None, img: None, cursor: None, hello: Some(hello), size_since: now, born: now };
    el.run_app(&mut app)?;
    Ok(())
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
