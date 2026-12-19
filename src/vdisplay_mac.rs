//! macOS host: a virtual display exactly as big as the client's screen, alive only during a session.
//! Uses CGVirtualDisplay, a private CoreGraphics API (the one behind Sidecar and apps like DeskPad), through
//! the Objective-C runtime. The display is extended (not mirrored), placed right of the main one, and goes
//! away when the guard is dropped (the last reference to the CGVirtualDisplay object is released).
use anyhow::{Context, Result, bail};
use objc2::{
    Encode, Encoding, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, Bool},
};
use std::{
    ffi::c_void,
    thread,
    time::{Duration, Instant},
};

/// Pixel density reported to macOS; only affects the physical size it shows, not the video.
const PPI: f64 = 110.0;
/// Fixed ids, so macOS recognizes the same display across sessions (and keeps its arrangement).
const VENDOR: u32 = 0x3456;
const PRODUCT: u32 = 0x1234;
const SERIAL: u32 = 0x0001;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    w: f64,
    h: f64,
}
// SAFETY: same layout and name as CoreGraphics' CGSize
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
struct CGRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(id: u32) -> CGRect;
    fn CGBeginDisplayConfiguration(cfg: *mut *mut c_void) -> i32;
    fn CGConfigureDisplayOrigin(cfg: *mut c_void, id: u32, x: i32, y: i32) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(cfg: *mut c_void, id: u32, master: u32) -> i32;
    fn CGCompleteDisplayConfiguration(cfg: *mut c_void, option: u32) -> i32;
}
// CGCompleteDisplayConfiguration option: until logout, not saved to the user's preferences
const CONFIGURE_FOR_SESSION: u32 = 1;

/// While alive the virtual display exists; `id` is its CGDirectDisplayID (= xcap's monitor id).
pub struct Display {
    pub id: u32,
    _obj: Retained<AnyObject>,
}

fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name).with_context(|| format!("{name:?} not available on this macOS"))
}

/// Uninitialized instance of a class looked up by name.
fn alloc(name: &std::ffi::CStr) -> Result<Allocated<AnyObject>> {
    // SAFETY: +alloc takes no arguments and returns an object to be initialized
    Ok(unsafe { msg_send![class(name)?, alloc] })
}

/// Creates a w x h (60 Hz, no HiDPI: one display pixel = one video pixel) display and waits until it is
/// listed. Recreated every session, so a client with another size simply gets another display.
pub fn start(w: u32, h: u32) -> Result<Display> {
    let mm = |px: u32| px as f64 / PPI * 25.4;
    // SAFETY: selectors and argument types match the CGVirtualDisplay headers (class-dump); every object
    // comes from alloc/init or a class constructor, so Retained owns its reference
    let (obj, id) = unsafe {
        let desc: Retained<AnyObject> = msg_send![alloc(c"CGVirtualDisplayDescriptor")?, init];
        let name: Retained<AnyObject> =
            msg_send![class(c"NSString")?, stringWithUTF8String: c"double-screen".as_ptr()];
        let _: () = msg_send![&desc, setName: &*name];
        let _: () = msg_send![&desc, setMaxPixelsWide: w];
        let _: () = msg_send![&desc, setMaxPixelsHigh: h];
        let _: () = msg_send![&desc, setSizeInMillimeters: CGSize { w: mm(w), h: mm(h) }];
        let _: () = msg_send![&desc, setVendorID: VENDOR];
        let _: () = msg_send![&desc, setProductID: PRODUCT];
        let _: () = msg_send![&desc, setSerialNum: SERIAL];
        let obj: Option<Retained<AnyObject>> =
            msg_send![alloc(c"CGVirtualDisplay")?, initWithDescriptor: &*desc];
        let obj = obj.context("CGVirtualDisplay initWithDescriptor returned nil")?;

        let mode: Retained<AnyObject> = msg_send![alloc(c"CGVirtualDisplayMode")?,
            initWithWidth: w, height: h, refreshRate: 60.0f64];
        let modes: Retained<AnyObject> = msg_send![class(c"NSArray")?, arrayWithObject: &*mode];
        let set: Retained<AnyObject> = msg_send![alloc(c"CGVirtualDisplaySettings")?, init];
        let _: () = msg_send![&set, setHiDPI: 0u32];
        let _: () = msg_send![&set, setModes: &*modes];
        let ok: Bool = msg_send![&obj, applySettings: &*set];
        if !ok.as_bool() {
            bail!("CGVirtualDisplay applySettings {w}x{h} failed");
        }
        let id: u32 = msg_send![&obj, displayID];
        (obj, id)
    };
    // guard first: if the display never shows up, dropping it removes it again
    let d = Display { id, _obj: obj };
    let t0 = Instant::now();
    while !xcap::Monitor::all()?.iter().any(|m| m.id().ok() == Some(id)) {
        if t0.elapsed() > Duration::from_secs(5) {
            bail!("virtual display {id} did not appear");
        }
        thread::sleep(Duration::from_millis(100));
    }
    place(id);
    Ok(d)
}

/// Extended (not a mirror) and right of the main display. Best effort: on failure macOS's placement stays.
fn place(id: u32) {
    // SAFETY: plain CoreGraphics calls; `cfg` is only used between Begin and Complete
    unsafe {
        let main = CGDisplayBounds(CGMainDisplayID());
        let mut cfg = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return;
        }
        CGConfigureDisplayMirrorOfDisplay(cfg, id, 0);
        CGConfigureDisplayOrigin(cfg, id, (main.x + main.w) as i32, main.y as i32);
        if CGCompleteDisplayConfiguration(cfg, CONFIGURE_FOR_SESSION) != 0 {
            eprintln!("display virtuale: posizione non impostata");
        }
    }
}
