//! Windows host: makes the virtual monitor exactly as big as the client's screen.
//! The Virtual Display Driver only offers the modes listed in its XML file, so a size it does not know is
//! added to that file and the driver is told to reload through its control pipe. No admin rights are needed:
//! the file and the pipe are both reachable by a normal user. The mode is then selected with the regular
//! display API and saved to the registry, so Windows keeps it across display reconfigurations (a mode set
//! without saving was silently reverted once).
use anyhow::{Context, Result, bail};
use std::{
    ffi::c_void,
    fs,
    io::Write,
    ptr,
    thread,
    time::{Duration, Instant},
};

/// Settings file of the driver (created by `setup`).
const VDD_XML: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";
/// Control pipe of the driver; the text "RELOAD_DRIVER" makes it re-read the XML and recreate the monitor.
const VDD_PIPE: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
/// The driver offers every resolution at several rates (60..240); 60 is plenty for a mirrored desktop.
const HZ: u32 = 60;
/// How long to wait for the recreated monitor to show up after a driver reload.
const RELOAD_WAIT: Duration = Duration::from_secs(15);
/// A mode this close to the requested size is used as it is, without reloading the driver (a reload
/// restarts its host process). The client's height moves by 32 px when the macOS menu bar slides in.
const TOL_W: u32 = 16;
const TOL_H: u32 = 64;

// EnumDisplaySettings index meaning "the mode in use now"
const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;
// DEVMODE.fields bits: which of width, height and frequency are being set
const DM_PELSWIDTH: u32 = 0x0008_0000;
const DM_PELSHEIGHT: u32 = 0x0010_0000;
const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;
// ChangeDisplaySettingsEx flag: store the mode in the registry
const CDS_UPDATEREGISTRY: u32 = 0x1;

/// DEVMODEW, the Win32 display-mode record (220 bytes). Only size, width, height, frequency and `fields`
/// matter here; the rest exists so the layout matches what Windows reads and writes.
#[repr(C)]
struct DevMode {
    name: [u16; 32],
    spec: u16,
    driver: u16,
    size: u16,
    extra: u16,
    fields: u32,
    pos_x: i32,
    pos_y: i32,
    orientation: u32,
    fixed_output: u32,
    color: i16,
    duplex: i16,
    y_res: i16,
    tt_option: i16,
    collate: i16,
    form: [u16; 32],
    log_pixels: u16,
    bits_per_pel: u32,
    w: u32,
    h: u32,
    flags: u32,
    hz: u32,
    icm_method: u32,
    icm_intent: u32,
    media: u32,
    dither: u32,
    reserved1: u32,
    reserved2: u32,
    pan_w: u32,
    pan_h: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumDisplaySettingsW(device: *const u16, mode: u32, dm: *mut DevMode) -> i32;
    fn ChangeDisplaySettingsExW(device: *const u16, dm: *mut DevMode, hwnd: *mut c_void, flags: u32, param: *mut c_void) -> i32;
    fn EnumDisplayDevicesW(device: *const u16, i: u32, dd: *mut DisplayDevice, flags: u32) -> i32;
}

/// DISPLAY_DEVICEW: one display source, with the hardware id of the adapter driving it.
#[repr(C)]
struct DisplayDevice {
    size: u32,
    name: [u16; 32],
    string: [u16; 128],
    flags: u32,
    id: [u16; 128],
    key: [u16; 128],
}
// DISPLAY_DEVICEW.flags bit: the source is part of the desktop
const ATTACHED_TO_DESKTOP: u32 = 0x1;
/// Hardware id of the Virtual Display Driver (same as `setup::HWID`).
const HWID: &str = r"Root\MttVDD";

/// NUL-terminated UTF-16 for the Win32 wide-string APIs.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Zeroed record with the size field Windows requires before it fills it in.
fn new_devmode() -> DevMode {
    // SAFETY: DevMode is plain integers and arrays; all-zero is a valid value
    let mut dm: DevMode = unsafe { std::mem::zeroed() };
    dm.size = size_of::<DevMode>() as u16;
    dm
}

/// Every (width, height, hertz) the device offers.
fn modes(dev: &str) -> Vec<(u32, u32, u32)> {
    let d = wide(dev);
    let mut out = Vec::new();
    let mut dm = new_devmode();
    // SAFETY: `d` is NUL-terminated and outlives the call; `dm` is a valid DEVMODEW
    while unsafe { EnumDisplaySettingsW(d.as_ptr(), out.len() as u32, &mut dm) } != 0 {
        out.push((dm.w, dm.h, dm.hz));
    }
    out
}

/// Size of the mode in use on the device.
fn current(dev: &str) -> Option<(u32, u32)> {
    let d = wide(dev);
    let mut dm = new_devmode();
    // SAFETY: as in `modes`
    (unsafe { EnumDisplaySettingsW(d.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0).then_some((dm.w, dm.h))
}

/// Device name (\\.\DISPLAYn) of the monitor driven by the Virtual Display Driver, picked by the adapter's
/// hardware id: never a physical monitor, and still found after a reload renames it. None when it is off.
pub fn virtual_device() -> Option<String> {
    let s = |w: &[u16]| String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())]);
    let mut found = None;
    for i in 0.. {
        // SAFETY: DisplayDevice is plain integers and arrays; all-zero is valid
        let mut dd: DisplayDevice = unsafe { std::mem::zeroed() };
        dd.size = size_of::<DisplayDevice>() as u32;
        // SAFETY: null device = enumerate the sources; `dd` is a valid DISPLAY_DEVICEW
        if unsafe { EnumDisplayDevicesW(ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        if dd.flags & ATTACHED_TO_DESKTOP != 0 && s(&dd.id).to_lowercase().starts_with(&HWID.to_lowercase()) {
            found = Some(s(&dd.name));
        }
    }
    found
}

/// Fallback PnP instance id of the Virtual Display Driver device, when pnputil cannot tell us.
/// While it is enabled Windows shows an extra monitor, so we enable it only while the host runs.
const VDD_DEVICE: &str = r"ROOT\DISPLAY\0000";

/// Instance id of the driver's device, looked up by hardware id. pnputil prints localized labels, so the
/// value is taken by shape: the first one with a backslash (the instance id comes first in each entry).
fn instance_id() -> String {
    std::process::Command::new("pnputil")
        .args(["/enum-devices", "/deviceid", HWID])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()))
                .find(|v| v.contains('\\'))
        })
        .unwrap_or_else(|| VDD_DEVICE.to_string())
}

#[repr(C)]
struct ShellExecuteInfo {
    size: u32,
    mask: u32,
    hwnd: isize,
    verb: *const u16,
    file: *const u16,
    params: *const u16,
    dir: *const u16,
    show: i32,
    inst: isize,
    id_list: *mut c_void,
    class: *const u16,
    hkey: isize,
    hotkey: u32,
    icon: isize,
    process: isize,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfo) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn GetExitCodeProcess(h: isize, code: *mut u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

/// Switches the driver's device on or off, elevated: Windows shows its usual permission prompt (UAC), which
/// is the only moment admin rights are needed. Waits for the result. Uses PowerShell's Enable/Disable-PnpDevice:
/// `pnputil /enable-device` was seen failing with "device not connected" (1167) on a device that the cmdlet
/// enables fine, and it reports 50 for an already enabled one. The cmdlet does nothing when already in state.
fn set_device(enable: bool) -> Result<()> {
    let verb = wide("runas");
    let file = wide("powershell.exe");
    let cmdlet = if enable { "Enable-PnpDevice" } else { "Disable-PnpDevice" };
    let params = wide(&format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -Command \"try {{ {cmdlet} -InstanceId '{}' -Confirm:$false -ErrorAction Stop }} catch {{ exit 3 }}\"",
        instance_id()
    ));
    let mut info = ShellExecuteInfo {
        size: std::mem::size_of::<ShellExecuteInfo>() as u32,
        mask: 0x40, // SEE_MASK_NOCLOSEPROCESS: we need the handle to wait for the exit code
        hwnd: 0,
        verb: verb.as_ptr(),
        file: file.as_ptr(),
        params: params.as_ptr(),
        dir: ptr::null(),
        show: 0, // SW_HIDE
        inst: 0,
        id_list: ptr::null_mut(),
        class: ptr::null(),
        hkey: 0,
        hotkey: 0,
        icon: 0,
        process: 0,
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.process == 0 {
        bail!("autorizzazione negata o PowerShell non avviabile");
    }
    let mut code = 1u32;
    unsafe {
        WaitForSingleObject(info.process, 60_000);
        GetExitCodeProcess(info.process, &mut code);
        CloseHandle(info.process);
    }
    if code != 0 {
        bail!("{cmdlet} ha restituito {code} (3 = il driver ha rifiutato il cambio di stato)");
    }
    Ok(())
}

/// Set once the monitor has been switched off again, so Drop and the Ctrl+C handler do not both ask.
static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn switch_off() {
    if !OFF.swap(true, std::sync::atomic::Ordering::SeqCst) {
        if let Err(e) = set_device(false) {
            eprintln!("monitor virtuale non disattivato: {e:#}");
        }
    }
}

/// Ctrl+C / Ctrl+Break: hide the virtual monitor before the process goes away. Close, logoff and shutdown
/// are left to Windows: the process is killed before the permission prompt could be answered.
unsafe extern "system" fn on_console_event(kind: u32) -> i32 {
    // 0 = CTRL_C_EVENT, 1 = CTRL_BREAK_EVENT; FALSE passes the rest to the next handler
    if kind > 1 {
        return 0;
    }
    switch_off();
    std::process::exit(0)
}

/// While alive the virtual monitor exists; dropping it (normal end, error, Ctrl+C) disables it again.
pub struct Monitor;

impl Drop for Monitor {
    fn drop(&mut self) {
        switch_off();
    }
}

/// Enables the virtual monitor (asks for permission) and waits until Windows lists it.
pub fn start() -> Result<Monitor> {
    set_device(true).context("attivazione del monitor virtuale")?;
    OFF.store(false, std::sync::atomic::Ordering::SeqCst);
    // guard first: if the monitor never shows up, dropping it switches the device off again
    let mon = Monitor;
    static HANDLER: std::sync::Once = std::sync::Once::new();
    // SAFETY: plain function pointer, valid for the whole process
    HANDLER.call_once(|| unsafe {
        SetConsoleCtrlHandler(Some(on_console_event), 1);
    });
    let t0 = Instant::now();
    while virtual_device().is_none() {
        if t0.elapsed() > RELOAD_WAIT {
            bail!("il monitor virtuale non e' comparso");
        }
        thread::sleep(Duration::from_millis(300));
    }
    Ok(mon)
}

/// The XML with a `<resolution>` for w x h at the top of the list, or None when it already has one
/// (whitespace-insensitive, so CRLF or different indentation still match) or has no list.
fn insert_resolution(xml: &str, w: u32, h: u32) -> Option<String> {
    let compact: String = xml.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains(&format!("<width>{w}</width><height>{h}</height>")) {
        return None;
    }
    let tag = "<resolutions>";
    let at = xml.find(tag)? + tag.len();
    let block = format!(
        "\n        <resolution>\n            <width>{w}</width>\n            <height>{h}</height>\n            <refresh_rate>{HZ}</refresh_rate>\n        </resolution>"
    );
    Some(format!("{}{}{}", &xml[..at], block, &xml[at..]))
}

/// Asks the driver to re-read its XML; it recreates the monitor, which comes back under a new device name.
fn reload() -> Result<()> {
    let mut pipe = fs::OpenOptions::new()
        .write(true)
        .open(VDD_PIPE)
        .context("driver control pipe not found: is the virtual display driver installed (double-screen setup)?")?;
    // the driver reads UTF-16
    let msg: Vec<u8> = "RELOAD_DRIVER".encode_utf16().flat_map(u16::to_le_bytes).collect();
    pipe.write_all(&msg)?;
    Ok(())
}

/// Selects w x h on the device and saves it to the registry.
fn set_mode(dev: &str, w: u32, h: u32) -> Result<()> {
    if current(dev) == Some((w, h)) {
        return Ok(());
    }
    let d = wide(dev);
    let mut dm = new_devmode();
    // start from the current mode so everything but the size (position, depth) stays as it is
    // SAFETY: as in `modes`
    if unsafe { EnumDisplaySettingsW(d.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } == 0 {
        bail!("cannot read the current mode of {dev}");
    }
    (dm.w, dm.h, dm.hz) = (w, h, HZ);
    dm.fields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    // SAFETY: valid NUL-terminated name and DEVMODEW; null window and parameter are allowed
    let r = unsafe { ChangeDisplaySettingsExW(d.as_ptr(), &mut dm, ptr::null_mut(), CDS_UPDATEREGISTRY, ptr::null_mut()) };
    if r != 0 {
        bail!("ChangeDisplaySettingsEx({dev}, {w}x{h}) returned {r}");
    }
    // give Windows a moment to apply the mode before capture starts
    thread::sleep(Duration::from_secs(1));
    Ok(())
}

/// The offered mode (at `HZ`) closest to w x h within `TOL_W` x `TOL_H`: smallest distance, and on a tie the
/// bigger one. None when nothing is close enough.
fn closest_mode(modes: &[(u32, u32, u32)], w: u32, h: u32) -> Option<(u32, u32)> {
    modes
        .iter()
        .filter(|&&(_, _, hz)| hz == HZ)
        .filter(|&&(mw, mh, _)| mw.abs_diff(w) <= TOL_W && mh.abs_diff(h) <= TOL_H)
        .min_by_key(|&&(mw, mh, _)| (mw.abs_diff(w) + mh.abs_diff(h), std::cmp::Reverse(mw * mh)))
        .map(|&(mw, mh, _)| (mw, mh))
}

/// Makes the virtual monitor w x h, or the closest mode the driver already offers (see `closest_mode`).
/// Does nothing when there is no virtual monitor (mirror mode). Only when no offered mode is close enough
/// is the size added to the driver's XML and the driver reloaded, which takes a few seconds.
pub fn fit(w: u32, h: u32) -> Result<()> {
    let Some(dev) = virtual_device() else { return Ok(()) };
    if let Some((mw, mh)) = closest_mode(&modes(&dev), w, h) {
        if (mw, mh) != (w, h) {
            println!("uso la modalita' {mw}x{mh} per {w}x{h}, senza ricaricare il driver");
        }
        return set_mode(&dev, mw, mh);
    }
    let dev = add_and_reload(w, h)?;
    set_mode(&dev, w, h)
}

/// Adds w x h to the driver's XML, reloads the driver and returns the (new) device name once it offers the mode.
fn add_and_reload(w: u32, h: u32) -> Result<String> {
    let xml = fs::read_to_string(VDD_XML).with_context(|| format!("cannot read {VDD_XML}"))?;
    if let Some(new) = insert_resolution(&xml, w, h) {
        // temp file + rename (replaces): the driver never reads a half-written file
        let tmp = format!("{VDD_XML}.tmp");
        fs::write(&tmp, new).and_then(|_| fs::rename(&tmp, VDD_XML)).with_context(|| format!("cannot write {VDD_XML}"))?;
    }
    println!("ricarico il driver display per {w}x{h}");
    reload()?;
    // the monitor is recreated under a new name: poll until the new one offers the mode
    let t = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(500));
        if let Some(d) = virtual_device() {
            if modes(&d).contains(&(w, h, HZ)) {
                return Ok(d);
            }
        }
        if t.elapsed() > RELOAD_WAIT {
            bail!("the driver did not offer {w}x{h} after reloading (size not supported?)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devmode_layout_and_xml_insert() {
        // the record must match the 220 bytes Windows reads and writes
        assert_eq!(size_of::<DevMode>(), 220);
        assert_eq!(size_of::<DisplayDevice>(), 840);
        let xml = "<resolutions>\r\n  <resolution>\r\n    <width>1920</width>\r\n    <height>1080</height>\r\n  </resolution>\r\n</resolutions>";
        // a size already listed (even with CRLF and other indentation) is left alone
        assert_eq!(insert_resolution(xml, 1920, 1080), None);
        // a new one goes first, the rest is untouched, and it is then recognised as present
        let new = insert_resolution(xml, 2048, 1286).unwrap();
        assert!(new.starts_with("<resolutions>\n        <resolution>\n            <width>2048</width>"));
        assert!(new.ends_with(&xml["<resolutions>".len()..]));
        assert_eq!(insert_resolution(&new, 2048, 1286), None);

        // near-size choice: the menu bar makes the client report 1254 instead of 1286 (32 px apart)
        let offered = [(2048, 1286, 60), (2048, 1286, 120), (1920, 1080, 60), (2048, 1254, 60), (3024, 1964, 60)];
        // exact match wins over a close one
        assert_eq!(closest_mode(&offered, 2048, 1254), Some((2048, 1254)));
        // without the exact one the 1286 mode is used, 32 px away; only the 60 Hz entries count
        assert_eq!(closest_mode(&offered[..2], 2048, 1254), Some((2048, 1286)));
        // 128 px off in height, or 40 px off in width: too far, a reload is needed
        assert_eq!(closest_mode(&offered[..1], 2048, 1158), None);
        assert_eq!(closest_mode(&offered[..1], 2008, 1286), None);
        // a tie between two modes goes to the bigger one
        assert_eq!(closest_mode(&[(2048, 1262, 60), (2048, 1294, 60)], 2048, 1278), Some((2048, 1294)));
    }

    /// Hardware test: `start()` from a worker thread, as the GUI host does (two permission prompts).
    #[test]
    #[ignore]
    fn start_from_worker_thread() {
        let r = std::thread::spawn(|| start().map(drop)).join().unwrap();
        r.expect("virtual monitor from a worker thread");
    }

    /// Hardware test, run on purpose (`cargo test --release -- --ignored fit_real_driver`): needs the driver
    /// installed. Takes a size the driver does not list yet, so it exercises XML edit + reload + mode change,
    /// then returns to the size that was in use.
    #[test]
    #[ignore]
    fn fit_real_driver() {
        // switches the device on (permission prompt) and off again when `_mon` drops
        let _mon = start().expect("virtual monitor: run `double-screen setup --role host`");
        let dev = virtual_device().unwrap();
        let (w0, h0) = current(&dev).expect("current mode");
        fit(1366, 768).unwrap();
        let dev = virtual_device().unwrap();
        assert_eq!(current(&dev), Some((1366, 768)));
        fit(w0, h0).unwrap();
        assert_eq!(current(&virtual_device().unwrap()), Some((w0, h0)));
    }
}
