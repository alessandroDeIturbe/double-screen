use crate::proto::{Button, InputEvent, KeyId};
use anyhow::Result;
use enigo::{Axis, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};

pub struct Injector {
    enigo: Enigo,
    rect: (i32, i32, u32, u32),
}

impl Injector {
    pub fn new(rect: (i32, i32, u32, u32)) -> Result<Self> {
        Ok(Self { enigo: Enigo::new(&Settings::default())?, rect })
    }

    pub fn apply(&mut self, ev: &InputEvent) -> Result<()> {
        let dir = |down| if down { Direction::Press } else { Direction::Release };
        match ev {
            InputEvent::Move { x, y } => {
                let (rx, ry, w, h) = self.rect;
                let ax = rx + (x.clamp(0.0, 1.0) * w as f32) as i32;
                let ay = ry + (y.clamp(0.0, 1.0) * h as f32) as i32;
                self.enigo.move_mouse(ax, ay, Coordinate::Abs)?;
            }
            InputEvent::Button { button, down } => {
                let b = match button {
                    Button::Left => enigo::Button::Left,
                    Button::Right => enigo::Button::Right,
                    Button::Middle => enigo::Button::Middle,
                };
                self.enigo.button(b, dir(*down))?;
            }
            InputEvent::Scroll { dx, dy } => {
                if *dy != 0 {
                    self.enigo.scroll(*dy, Axis::Vertical)?;
                }
                if *dx != 0 {
                    self.enigo.scroll(*dx, Axis::Horizontal)?;
                }
            }
            InputEvent::Key { key, down } => self.enigo.key(key_of(key), dir(*down))?,
        }
        Ok(())
    }
}

fn key_of(k: &KeyId) -> Key {
    match k {
        KeyId::Char(c) => Key::Unicode(*c),
        KeyId::Enter => Key::Return,
        KeyId::Backspace => Key::Backspace,
        KeyId::Tab => Key::Tab,
        KeyId::Escape => Key::Escape,
        KeyId::Space => Key::Space,
        KeyId::Delete => Key::Delete,
        KeyId::Left => Key::LeftArrow,
        KeyId::Right => Key::RightArrow,
        KeyId::Up => Key::UpArrow,
        KeyId::Down => Key::DownArrow,
        KeyId::Home => Key::Home,
        KeyId::End => Key::End,
        KeyId::PageUp => Key::PageUp,
        KeyId::PageDown => Key::PageDown,
        KeyId::Shift => Key::Shift,
        KeyId::Control => Key::Control,
        KeyId::Alt => Key::Alt,
        KeyId::Meta => Key::Meta,
    }
}
