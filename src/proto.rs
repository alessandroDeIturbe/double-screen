//! Shared wire types. Owner: lead. Agents may APPEND variants, never rename/remove.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// host -> client. JPEG-encoded frame of the shared monitor.
    Frame { w: u32, h: u32, jpeg: Vec<u8> },
    /// host -> client. Cursor position normalized 0..1 inside the shared monitor; None = outside.
    Cursor(Option<(f32, f32)>),
}
