use anyhow::{Result, anyhow};
use enigo::{Enigo, Mouse, Settings};
use std::hash::{DefaultHasher, Hasher};
use xcap::Monitor;

pub struct MonitorInfo {
    pub id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    Monitor::all()?
        .iter()
        .map(|m| {
            Ok(MonitorInfo {
                id: m.id()?,
                name: m.name()?,
                x: m.x()?,
                y: m.y()?,
                w: m.width()?,
                h: m.height()?,
                primary: m.is_primary()?,
            })
        })
        .collect()
}

pub struct Capturer {
    mon: Monitor,
    rect: (i32, i32, u32, u32),
    last: u64,
}

/// Polls the host cursor; own struct so it can live in its own thread (Enigo may not be Send).
pub struct CursorReader {
    enigo: Enigo,
    rect: (i32, i32, u32, u32),
}

impl CursorReader {
    pub fn new(rect: (i32, i32, u32, u32)) -> Result<Self> {
        Ok(Self { enigo: Enigo::new(&Settings::default())?, rect })
    }

    /// Cursor normalized 0..1 inside monitor, None if outside.
    pub fn get(&self) -> Option<(f32, f32)> {
        let (px, py) = self.enigo.location().ok()?;
        let (x, y, w, h) = self.rect;
        let (nx, ny) = ((px - x) as f32 / w as f32, (py - y) as f32 / h as f32);
        ((0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny)).then_some((nx, ny))
    }
}

impl Capturer {
    pub fn new(monitor_id: Option<u32>) -> Result<Self> {
        let mons = Monitor::all()?;
        let mon = match monitor_id {
            Some(id) => mons.into_iter().find(|m| m.id().ok() == Some(id)),
            None => {
                let (prim, sec): (Vec<_>, Vec<_>) =
                    mons.into_iter().partition(|m| m.is_primary().unwrap_or(false));
                if sec.is_empty() {
                    eprintln!("warning: no secondary monitor, sharing primary (mirror)");
                }
                sec.into_iter().last().or(prim.into_iter().next())
            }
        }
        .ok_or_else(|| anyhow!("monitor not found"))?;
        let rect = (mon.x()?, mon.y()?, mon.width()?, mon.height()?);
        Ok(Self { mon, rect, last: 0 })
    }

    /// RGBA frame, None if identical to previous.
    pub fn next_frame(&mut self) -> Result<Option<(u32, u32, Vec<u8>)>> {
        let img = self.mon.capture_image()?;
        let (w, h) = (img.width(), img.height());
        let buf = img.into_raw();
        let mut hs = DefaultHasher::new();
        hs.write(&buf); // ponytail: SipHash ~1GB/s, swap for xxhash if frame hashing shows in profile
        let hash = hs.finish();
        if hash == self.last {
            return Ok(None);
        }
        self.last = hash;
        Ok(Some((w, h, buf)))
    }

    pub fn rect(&self) -> (i32, i32, u32, u32) {
        self.rect
    }
}

pub fn encode_jpeg(w: u32, h: u32, rgba: &[u8], quality: u8) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality).encode(
        rgba,
        u16::try_from(w)?,
        u16::try_from(h)?,
        jpeg_encoder::ColorType::Rgba,
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_roundtrip_and_monitors() {
        let (w, h) = (16u32, 8u32);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i * 2) as u8, 100, 200, 255]).collect();
        let jpg = encode_jpeg(w, h, &rgba, 80).unwrap();
        let mut dec = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(&jpg));
        let px = dec.decode().unwrap();
        let info = dec.info().unwrap();
        assert_eq!((info.width as u32, info.height as u32), (w, h));
        assert_eq!(px.len(), (w * h * 3) as usize);
        let _ = list_monitors(); // must not panic; Err/empty ok headless
    }
}
