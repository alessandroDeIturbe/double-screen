use anyhow::{Result, anyhow, ensure};
use openh264::{
    encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, QpRange, RateControlMode, UsageType},
    formats::{RgbaSliceU8, YUVBuffer},
    OpenH264API,
};
use enigo::{Enigo, Mouse, Settings};
use std::hash::{DefaultHasher, Hasher};
use xcap::Monitor;

/// H.264 target bitrate. LAN has headroom: raise if text smears while scrolling.
pub const BITRATE_BPS: u32 = 30_000_000;
/// Max quantizer (lower = sharper). See the `.qp()` call in the encoder config.
pub const MAX_QP: u8 = 26;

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

/// Low-latency H.264 encoder: P-frames only (OpenH264 has no B-frames/lookahead), IDR on demand.
pub struct H264 {
    enc: Encoder,
    yuv: YUVBuffer,
}

impl H264 {
    pub fn new() -> Result<Self> {
        let cfg = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(BITRATE_BPS))
            .max_frame_rate(FrameRate::from_hz(60.0))
            .complexity(Complexity::Low)
            // rate control da solo sceglieva un QP alto (testo sfocato a ~1 Mbit/s su 12 di budget):
            // limito il quantizzatore, la LAN ha banda
            .qp(QpRange::new(10, MAX_QP))
            .scene_change_detect(false) // IDR only when we ask: no surprise bitrate spikes
            // Encoder-side skipping could drop the last frame before the screen goes static
            // (nothing would resend it); the capture pipeline already drops frames when we lag.
            .skip_frames(false);
        Ok(Self { enc: Encoder::with_api_config(OpenH264API::from_source(), cfg)?, yuv: YUVBuffer::new(2, 2) })
    }

    /// RGBA -> YUV420; becomes the picture for the next `encode`.
    pub fn load(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
        ensure!(w.is_multiple_of(2) && h.is_multiple_of(2), "odd frame size {w}x{h} unsupported by YUV420");
        self.yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(rgba, (w as usize, h as usize)));
        Ok(())
    }

    /// Encodes the loaded picture -> (is IDR, Annex B bytes). None if the encoder emitted nothing.
    pub fn encode(&mut self, idr: bool) -> Result<Option<(bool, Vec<u8>)>> {
        if idr {
            self.enc.force_intra_frame();
        }
        let bs = self.enc.encode(&self.yuv)?;
        Ok(match bs.frame_type() {
            FrameType::Skip | FrameType::Invalid => None,
            t => Some((t == FrameType::IDR, bs.to_vec())),
        })
    }
}
