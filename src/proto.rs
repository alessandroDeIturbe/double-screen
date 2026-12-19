//! Shared wire types. Owner: lead. Agents may APPEND variants, never rename/remove.
//! Serialized with postcard and framed/encrypted by `net`; the host sends, the client only receives.
use serde::{Deserialize, Serialize};

/// Messages exchanged on the wire (host -> client only).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// host -> client. H.264 Annex B access unit of the shared monitor; keyframe = IDR (decoder resync point).
    Frame { w: u32, h: u32, keyframe: bool, data: Vec<u8> },
    /// host -> client. Cursor position normalized 0..1 inside the shared monitor; None = outside.
    Cursor(Option<(f32, f32)>),
}
