//! Shared wire types. Owner: lead. Agents may APPEND variants, never rename/remove.
//! Serialized with postcard and framed/encrypted by `net`; the host sends video and cursor, the client sends
//! one `Hello` with its screen size.
use serde::{Deserialize, Serialize};

/// Messages exchanged on the wire. Variants are only ever appended: postcard encodes the variant index.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// host -> client. H.264 Annex B access unit of the shared monitor; keyframe = IDR (decoder resync point).
    Frame { w: u32, h: u32, keyframe: bool, data: Vec<u8> },
    /// host -> client. Cursor position normalized 0..1 inside the shared monitor; None = outside.
    Cursor(Option<(f32, f32)>),
    /// client -> host, sent once after connecting. Pixel size of the area the client shows the video in
    /// (its fullscreen window). The host makes the virtual monitor exactly this size, so the stream is
    /// shown 1:1: no scaling and no bars, whatever the receiving screen is.
    Hello { w: u32, h: u32 },
}
