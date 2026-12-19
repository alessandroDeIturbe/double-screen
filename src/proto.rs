//! Shared wire types. Owner: lead. Agents may APPEND variants, never rename/remove.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// host -> client. JPEG-encoded frame of the shared monitor.
    Frame { w: u32, h: u32, jpeg: Vec<u8> },
    /// host -> client. Cursor position normalized 0..1 inside the shared monitor; None = outside.
    Cursor(Option<(f32, f32)>),
    /// client -> host. Input on the client window, coords normalized 0..1.
    Input(InputEvent),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum InputEvent {
    Move { x: f32, y: f32 },
    Button { button: Button, down: bool },
    Scroll { dx: i32, dy: i32 },
    Key { key: KeyId, down: bool },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub enum Button { Left, Right, Middle }

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum KeyId {
    Char(char),
    Enter, Backspace, Tab, Escape, Space, Delete,
    Left, Right, Up, Down, Home, End, PageUp, PageDown,
    Shift, Control, Alt, Meta,
}
