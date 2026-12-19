//! Shared wire types. Owner: lead. Agents may APPEND variants, never rename/remove.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// host -> client. H.264 Annex B access unit of the shared monitor; keyframe = IDR (decoder resync point).
    Frame { w: u32, h: u32, keyframe: bool, data: Vec<u8> },
    /// host -> client. Cursor position normalized 0..1 inside the shared monitor; None = outside.
    Cursor(Option<(f32, f32)>),
}
