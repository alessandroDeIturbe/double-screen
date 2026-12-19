//! Client: shows decoded frames, forwards input. Runs on main thread.
use crate::proto::{Button, InputEvent, KeyId};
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
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    window::{Fullscreen, Window, WindowId},
};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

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

struct App {
    rx: Receiver<Ev>,
    tx: Sender<InputEvent>,
    win: Option<Rc<Window>>,
    surf: Option<Surface<Rc<Window>, Rc<Window>>>,
    img: Option<Img>,
    cursor: Option<(f32, f32)>,
    /// local pointer is over the video: the OS cursor is already drawn with zero lag, skip the host one
    pointer_in: bool,
}

/// Largest aspect-preserving rect (x, y, w, h) centered in the window.
fn video_rect(ww: f64, wh: f64, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    let s = (ww / vw).min(wh / vh);
    let (w, h) = (vw * s, vh * s);
    ((ww - w) / 2.0, (wh - h) / 2.0, w, h)
}

/// Window pixel -> 0..1 inside the video rect; None if in the bars.
fn to_norm(px: f64, py: f64, r: (f64, f64, f64, f64)) -> Option<(f32, f32)> {
    let (x, y) = ((px - r.0) / r.2, (py - r.1) / r.3);
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x as f32, y as f32))
}

pub fn decode(jpeg: &[u8]) -> Option<Img> {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = JpegDecoder::new_with_options(ZCursor::new(jpeg), opts);
    let rgb = d.decode().ok()?;
    let i = d.info()?;
    Some(Img { w: i.width as usize, h: i.height as usize, rgb })
}

fn key_id(k: &Key) -> Option<KeyId> {
    Some(match k {
        Key::Named(n) => match n {
            NamedKey::Enter => KeyId::Enter,
            NamedKey::Backspace => KeyId::Backspace,
            NamedKey::Tab => KeyId::Tab,
            NamedKey::Escape => KeyId::Escape,
            NamedKey::Space => KeyId::Space,
            NamedKey::Delete => KeyId::Delete,
            NamedKey::ArrowLeft => KeyId::Left,
            NamedKey::ArrowRight => KeyId::Right,
            NamedKey::ArrowUp => KeyId::Up,
            NamedKey::ArrowDown => KeyId::Down,
            NamedKey::Home => KeyId::Home,
            NamedKey::End => KeyId::End,
            NamedKey::PageUp => KeyId::PageUp,
            NamedKey::PageDown => KeyId::PageDown,
            NamedKey::Shift => KeyId::Shift,
            NamedKey::Control => KeyId::Control,
            NamedKey::Alt => KeyId::Alt,
            NamedKey::Super | NamedKey::Meta => KeyId::Meta,
            _ => return None,
        },
        Key::Character(s) => KeyId::Char(s.chars().next()?),
        _ => return None,
    })
}

impl App {
    fn rect(&self) -> Option<(f64, f64, f64, f64)> {
        let (win, img) = (self.win.as_ref()?, self.img.as_ref()?);
        let s = win.inner_size();
        Some(video_rect(s.width as f64, s.height as f64, img.w as f64, img.h as f64))
    }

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
            if let (Some((cx, cy)), false) = (self.cursor, self.pointer_in) {
                let (px, py) = ((rx + cx as f64 * rw) as i64, (ry + cy as f64 * rh) as i64);
                for y in py.max(0)..(py + 6).min(height as i64) {
                    for x in px.max(0)..(px + 6).min(width as i64) {
                        buf[y as usize * width as usize + x as usize] = 0xFF_FF_FF;
                    }
                }
            }
        }
        let _ = buf.present();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        let win = Rc::new(el.create_window(Window::default_attributes().with_title("double-screen")).unwrap());
        let ctx = Context::new(win.clone()).unwrap();
        self.surf = Some(Surface::new(&ctx, win.clone()).unwrap());
        self.win = Some(win);
    }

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
        // ponytail: 8ms poll instead of an EventLoopProxy; switch if idle CPU matters.
        el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(8)));
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(_) => {
                if let Some(w) = &self.win {
                    w.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let n = self.rect().and_then(|r| to_norm(position.x, position.y, r));
                self.pointer_in = n.is_some();
                if let Some((x, y)) = n {
                    let _ = self.tx.send(InputEvent::Move { x, y });
                }
            }
            WindowEvent::CursorLeft { .. } => self.pointer_in = false,
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                let _ = self.tx.send(InputEvent::Button { button: b, down: state.is_pressed() });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x as i32, y as i32),
                    MouseScrollDelta::PixelDelta(p) => ((p.x / 20.0) as i32, (p.y / 20.0) as i32),
                };
                if dx != 0 || dy != 0 {
                    let _ = self.tx.send(InputEvent::Scroll { dx, dy });
                }
            }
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
                } else if let Some(key) = key_id(&event.logical_key) {
                    let _ = self.tx.send(InputEvent::Key { key, down: event.state.is_pressed() });
                }
            }
            _ => {}
        }
    }
}

pub fn run(rx: Receiver<Ev>, tx: Sender<InputEvent>) -> anyhow::Result<()> {
    let el = EventLoop::new()?;
    let mut app = App { rx, tx, win: None, surf: None, img: None, cursor: None, pointer_in: false };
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
        assert_eq!(to_norm(500.0, 500.0, r), Some((0.5, 0.5)));
        assert_eq!(to_norm(0.0, 218.75, r), Some((0.0, 0.0)));
        assert_eq!(to_norm(500.0, 100.0, r), None); // top bar
        assert_eq!(to_norm(500.0, 900.0, r), None); // bottom bar
    }
}
