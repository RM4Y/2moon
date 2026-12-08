//! Windows: a virtual display of the client's size when the Virtual Display Driver
//! (VDD, MIT, signed by SignPath Foundation) is installed; else
//! `ChangeDisplaySettingsExW` on the captured display, modes the driver lists.
//! `CDS_FULLSCREEN`: Windows restores the mode if the host dies.

use anyhow::{bail, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_FULLSCREEN, CDS_TYPE, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
};

use super::{closest, same, Changed, Mode};

/// GDI name (\\.\DISPLAYn) of the display the capture picks for `want`.
fn device(want: &str) -> Result<String> {
    let want = &capture_target(want);
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(out) = adapter.EnumOutputs(o) {
                o += 1;
                let desc = out.GetDesc()?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let name = String::from_utf16_lossy(&desc.DeviceName).trim_end_matches('\0').to_string();
                if want.is_empty() || name.to_lowercase().contains(&want.to_lowercase()) {
                    return Ok(name);
                }
            }
        }
    }
    bail!("no display matching '{want}'")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn mode_of(dm: &DEVMODEW) -> Mode {
    Mode { w: dm.dmPelsWidth, h: dm.dmPelsHeight, hz: dm.dmDisplayFrequency as f64 }
}

fn new_devmode() -> DEVMODEW {
    DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() }
}

fn set(name: &[u16], m: Mode) -> Result<()> {
    let mut dm = new_devmode();
    dm.dmPelsWidth = m.w;
    dm.dmPelsHeight = m.h;
    dm.dmDisplayFrequency = m.hz.round() as u32;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&dm), None, CDS_FULLSCREEN, None) };
    if r != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsEx({m}) failed ({})", r.0);
    }
    Ok(())
}

pub fn apply(want: &str, w: u32, h: u32, fps: u32, mode: moon_proto::screen::ScreenMode) -> Result<Option<Changed>> {
    let only = mode == moon_proto::screen::ScreenMode::Simple;
    let physical = super::physical::snapshot().map(|p| p.count).unwrap_or(1);
    // The client asks for the size of the screen itself: stream that screen as it is.
    if VDD_OUTPUT.lock().unwrap().is_none() && super::stream_real_screen_as_is(mode, physical) {
        if let Ok(output) = device(want) {
            let name = wide(&output);
            let mut dm = new_devmode();
            if unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() && dm.dmPelsWidth == w && dm.dmPelsHeight == h {
                tracing::info!("{output} is already {w}x{h}: streaming it as it is (no virtual display)");
                return Ok(None);
            }
        }
    }
    match vdd_apply(w, h, fps, only) {
        Ok(Some(c)) => return Ok(Some(c)),
        Ok(None) if VDD_OUTPUT.lock().unwrap().is_some() => return Ok(None),
        Ok(None) => {}
        Err(e) => tracing::warn!("virtual display (VDD) unavailable, changing the display's mode instead: {e:#}"),
    }
    let output = device(want)?;
    let name = wide(&output);
    let mut dm = new_devmode();
    if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        bail!("cannot read the mode of {output}");
    }
    let from = mode_of(&dm);
    let mut offered: Vec<(Mode, ())> = Vec::new();
    for i in 0.. {
        let mut dm = new_devmode();
        if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            break;
        }
        // Same colour depth as now (modes are listed once per depth).
        if dm.dmBitsPerPel == 32 {
            offered.push((mode_of(&dm), ()));
        }
    }
    let Some((to, _)) = closest(&offered, w, h, fps) else {
        bail!("{output} has no {w}x{h} mode (a virtual display driver can add it)");
    };
    if same(from, to) {
        return Ok(None);
    }
    set(&name, to)?;
    let restore: super::Restore = Box::new(move || {
        // No mode: back to the one saved in the registry.
        let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), None, None, CDS_TYPE(0), None) };
        if r != DISP_CHANGE_SUCCESSFUL {
            bail!("ChangeDisplaySettingsEx(restore) failed ({})", r.0);
        }
        Ok(())
    });
    Ok(Some(Changed { output, from, to, restore }))
}

// ---- Display menu: mirror (clone topology), main display, positions ----------

use std::sync::Mutex;

use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_CLONE, SDC_TOPOLOGY_EXTEND};
use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, CDS_NORESET, CDS_SET_PRIMARY, CDS_UPDATEREGISTRY, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DM_POSITION};

/// The displays were cloned by the menu (Windows shows a single source then).
static CLONED: Mutex<bool> = Mutex::new(false);

/// A display attached to the desktop: (index, GDI name, monitor name, primary, x, y, w, h).
type Attached = (u32, String, String, bool, i32, i32, i32, i32);

fn utf16(s: &[u16]) -> String {
    String::from_utf16_lossy(s).trim_end_matches('\0').to_string()
}

fn attached() -> Vec<Attached> {
    let mut out = Vec::new();
    for i in 0..32u32 {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        if dd.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 == 0 {
            continue;
        }
        let name = utf16(&dd.DeviceName);
        let wname = wide(&name);
        let mut dm = new_devmode();
        if !unsafe { EnumDisplaySettingsW(PCWSTR(wname.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
            continue;
        }
        let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        // The monitor on this output: its name (« DELL U2720Q », « Generic PnP Monitor »…).
        let mut mon = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let label = if unsafe { EnumDisplayDevicesW(PCWSTR(wname.as_ptr()), 0, &mut mon, 0) }.as_bool() { utf16(&mon.DeviceString) } else { String::new() };
        let primary = dd.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0;
        out.push((i, name, label, primary, pos.x, pos.y, dm.dmPelsWidth as i32, dm.dmPelsHeight as i32));
    }
    out
}

/// The real displays on the desktop (the 2moon VDD one left out) and the main
/// one's mode.
pub fn physical_screens() -> Result<super::PhysicalScreens> {
    let vdd = vdd_output();
    let real: Vec<Attached> = attached().into_iter().filter(|a| Some(&a.1) != vdd.as_ref()).collect();
    let main = real.iter().find(|a| a.3).or(real.first()).map(|a| {
        let name = wide(&a.1);
        let mut dm = new_devmode();
        let hz = if unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() { dm.dmDisplayFrequency as f64 } else { 60.0 };
        Mode { w: a.6 as u32, h: a.7 as u32, hz }
    });
    Ok(super::PhysicalScreens { count: real.len() as u32, main })
}

pub fn layout(want: &str) -> Result<super::Layout> {
    let captured = device(want)?;
    let list = attached();
    let mut n = 0;
    let screens = list
        .iter()
        .map(|(i, name, label, primary, x, y, w, h)| {
            n += 1;
            let shown = if label.is_empty() || label.starts_with("Generic") || label.starts_with("Moniteur") { format!("Écran {n}") } else { label.clone() };
            super::Screen { id: *i, name: shown, is_virtual: *name == captured, main: *primary, x: *x as f64, y: *y as f64, w: *w as f64, h: *h as f64 }
        })
        .collect::<Vec<_>>();
    let virtual_main = screens.iter().any(|s| s.is_virtual && s.main);
    // Scale: only on the 2moon display (VDD), which goes away with the session; the
    // real displays keep the user's own setting.
    let (scale, scales) = vdd_output().filter(|v| *v == captured).and_then(|v| dpi_scale(&v).ok()).unwrap_or((0, Vec::new()));
    let hdr = advanced_color(&captured).map(|(can, on)| super::hdr_word(can, on)).unwrap_or_default();
    Ok(super::Layout { supported: true, reason: String::new(), mirror: *CLONED.lock().unwrap(), virtual_main, screens, scale, scales, hdr, ..Default::default()  })
}

// ---- Scale of a display (Settings › System › Display › Scale) ----------------
//
// Not in the documented API: DisplayConfigGetDeviceInfo / SetDeviceInfo with the
// types -3 / -4 (source DPI scale), as Windows' own Settings app does. Values are
// steps from the display's recommended scale in `DPI_VALUES`.

use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::LUID;

const DPI_VALUES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];
const DPI_SCALE_GET: i32 = -3;
const DPI_SCALE_SET: i32 = -4;

#[repr(C)]
struct DpiScaleGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    cur: i32,
    max: i32,
}

#[repr(C)]
struct DpiScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale: i32,
}

/// The display configuration source behind a GDI name (`\\.\DISPLAY3`).
fn source_of(gdi: &str) -> Result<(LUID, u32)> {
    let (mut np, mut nm) = (0u32, 0u32);
    let r = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
    anyhow::ensure!(r.0 == 0, "GetDisplayConfigBufferSizes failed ({})", r.0);
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    let r = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
    anyhow::ensure!(r.0 == 0, "QueryDisplayConfig failed ({})", r.0);
    for p in paths.iter().take(np as usize) {
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        name.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: p.sourceInfo.adapterId,
            id: p.sourceInfo.id,
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0 && utf16(&name.viewGdiDeviceName).eq_ignore_ascii_case(gdi) {
            return Ok((p.sourceInfo.adapterId, p.sourceInfo.id));
        }
    }
    bail!("no display configuration source for {gdi}")
}

/// Make `gdi` the only display on the desktop, at the origin and (if Windows takes
/// it) of `mode`: the other screens go dark for the session. Not saved in Windows'
/// display database: `back_to_saved_layout` gives the usual layout back.
fn only_display(gdi: &str, mode: Mode) -> Result<()> {
    use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG};
    const INVALID: u32 = 0xffff_ffff;
    let (mut np, mut nm) = (0u32, 0u32);
    let r = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
    anyhow::ensure!(r.0 == 0, "GetDisplayConfigBufferSizes failed ({})", r.0);
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    let r = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
    anyhow::ensure!(r.0 == 0, "QueryDisplayConfig failed ({})", r.0);
    paths.truncate(np as usize);
    modes.truncate(nm as usize);
    let (adapter, id) = source_of(gdi)?;
    let mut path = *paths
        .iter()
        .find(|p| p.sourceInfo.id == id && p.sourceInfo.adapterId.LowPart == adapter.LowPart && p.sourceInfo.adapterId.HighPart == adapter.HighPart)
        .context("no display path for the virtual display")?;
    if paths.len() == 1 {
        return Ok(());
    }
    // Only the modes this path uses, renumbered.
    let mut kept = Vec::new();
    unsafe {
        let s = path.sourceInfo.Anonymous.modeInfoIdx;
        if s != INVALID && (s as usize) < modes.len() {
            let mut m = modes[s as usize];
            m.Anonymous.sourceMode.position.x = 0;
            m.Anonymous.sourceMode.position.y = 0;
            m.Anonymous.sourceMode.width = mode.w;
            m.Anonymous.sourceMode.height = mode.h;
            path.sourceInfo.Anonymous.modeInfoIdx = kept.len() as u32;
            kept.push(m);
        }
        let t = path.targetInfo.Anonymous.modeInfoIdx;
        if t != INVALID && (t as usize) < modes.len() {
            path.targetInfo.Anonymous.modeInfoIdx = kept.len() as u32;
            kept.push(modes[t as usize]);
        }
    }
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    let r = unsafe { SetDisplayConfig(Some(&[path]), Some(&kept), flags) };
    if r != 0 {
        // The size refused: keep the display's own and only switch the others off.
        unsafe {
            let s = path.sourceInfo.Anonymous.modeInfoIdx;
            if s != INVALID && (s as usize) < kept.len() {
                let orig = paths.iter().find(|p| p.sourceInfo.id == id).map(|p| p.sourceInfo.Anonymous.modeInfoIdx).unwrap_or(INVALID);
                if orig != INVALID && (orig as usize) < modes.len() {
                    kept[s as usize].Anonymous.sourceMode.width = modes[orig as usize].Anonymous.sourceMode.width;
                    kept[s as usize].Anonymous.sourceMode.height = modes[orig as usize].Anonymous.sourceMode.height;
                }
            }
        }
        let r2 = unsafe { SetDisplayConfig(Some(&[path]), Some(&kept), flags) };
        anyhow::ensure!(r2 == 0, "SetDisplayConfig(only the virtual display) failed ({r}, then {r2})");
        tracing::warn!("virtual display (VDD): Windows refused {mode} ({r}); kept its own size");
    }
    Ok(())
}

/// The layout Windows has saved for the screens connected now (the usual one).
fn back_to_saved_layout() {
    use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_EXTEND, SDC_USE_DATABASE_CURRENT};
    let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_USE_DATABASE_CURRENT) };
    if r != 0 || !wait_until(5, || !attached().is_empty()) {
        tracing::warn!("display layout: the saved layout did not come back ({r}): extending the desktop");
        let _ = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
        wait_until(5, || !attached().is_empty());
    }
}

/// (recommended index in `DPI_VALUES`, min step, current step, max step).
fn dpi_steps(adapter: LUID, id: u32) -> Result<(i32, i32, i32, i32)> {
    let mut g = DpiScaleGet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DPI_SCALE_GET), size: std::mem::size_of::<DpiScaleGet>() as u32, adapterId: adapter, id }, min: 0, cur: 0, max: 0 };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut g.header) };
    anyhow::ensure!(r == 0, "cannot read the display's scale ({r})");
    let rec = g.min.abs();
    Ok((rec, g.min, g.cur.clamp(g.min, g.max), g.max))
}

/// HDR (« advanced color ») of a display: (it can, it is on).
fn advanced_color(gdi: &str) -> Result<(bool, bool)> {
    #[repr(C)]
    struct Info {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        /// Bit 0: supported, bit 1: enabled.
        value: u32,
        color_encoding: i32,
        bits_per_channel: u32,
    }
    const GET_ADVANCED_COLOR_INFO: i32 = 9;
    let (adapter, id) = source_of(gdi)?;
    // The advanced colour state belongs to the path's target, not its source.
    let target = target_of(adapter, id)?;
    let mut i = Info { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(GET_ADVANCED_COLOR_INFO), size: std::mem::size_of::<Info>() as u32, adapterId: adapter, id: target }, value: 0, color_encoding: 0, bits_per_channel: 0 };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut i.header) };
    anyhow::ensure!(r == 0, "cannot read the display's HDR state ({r})");
    Ok((i.value & 1 != 0, i.value & 2 != 0))
}

/// The target (monitor) id of the active path whose source is (`adapter`, `source`).
fn target_of(adapter: LUID, source: u32) -> Result<u32> {
    let (mut np, mut nm) = (0u32, 0u32);
    let r = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
    anyhow::ensure!(r.0 == 0, "GetDisplayConfigBufferSizes failed ({})", r.0);
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    let r = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
    anyhow::ensure!(r.0 == 0, "QueryDisplayConfig failed ({})", r.0);
    paths
        .iter()
        .take(np as usize)
        .find(|p| p.sourceInfo.id == source && p.sourceInfo.adapterId.LowPart == adapter.LowPart && p.sourceInfo.adapterId.HighPart == adapter.HighPart)
        .map(|p| p.targetInfo.id)
        .context("no display path for this source")
}

/// Current scale (percent) of a display and those Windows offers for it.
fn dpi_scale(gdi: &str) -> Result<(u32, Vec<u32>)> {
    let (adapter, id) = source_of(gdi)?;
    let (rec, min, cur, max) = dpi_steps(adapter, id)?;
    let at = |step: i32| DPI_VALUES.get((rec + step).max(0) as usize).copied();
    let offered: Vec<u32> = (min..=max).filter_map(at).collect();
    Ok((at(cur).unwrap_or(100), offered))
}

/// Set a display's scale (percent; the nearest step Windows offers).
fn set_dpi_scale(gdi: &str, percent: u32) -> Result<()> {
    let (adapter, id) = source_of(gdi)?;
    let (rec, min, _, max) = dpi_steps(adapter, id)?;
    let index = DPI_VALUES.iter().enumerate().min_by_key(|(_, v)| (**v as i32 - percent as i32).abs()).map(|(i, _)| i as i32).unwrap_or(0);
    let step = (index - rec).clamp(min, max);
    let s = DpiScaleSet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DPI_SCALE_SET), size: std::mem::size_of::<DpiScaleSet>() as u32, adapterId: adapter, id }, scale: step };
    let r = unsafe { DisplayConfigSetDeviceInfo(&s.header) };
    anyhow::ensure!(r == 0, "Windows refused the scale {percent} % ({r})");
    Ok(())
}

/// Display menu: scale of the 2moon display (VDD only: the real displays keep theirs).
pub fn set_scale(want: &str, percent: u32) -> Result<()> {
    let captured = device(want)?;
    let vdd = vdd_output().filter(|v| *v == captured).context("la mise à l'échelle demande l'écran virtuel 2moon (Virtual Display Driver)")?;
    set_dpi_scale(&vdd, percent)?;
    tracing::info!("display menu: {vdd} at scale {percent} %");
    Ok(())
}

fn clone_topology(on: bool) -> Result<()> {
    let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | if on { SDC_TOPOLOGY_CLONE } else { SDC_TOPOLOGY_EXTEND }) };
    if r != 0 {
        bail!("SetDisplayConfig({}) failed ({r})", if on { "clone" } else { "extend" });
    }
    *CLONED.lock().unwrap() = on;
    // Windows switches the displays over a moment.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    Ok(())
}

/// Place every display (`(index, x, y)`; others keep theirs); `main` goes to the origin.
fn place(positions: &[(u32, f64, f64)], main: u32) -> Result<()> {
    let list = attached();
    let pos = |i: u32, x: i32, y: i32| positions.iter().find(|p| p.0 == i).map(|p| (p.1.round() as i32, p.2.round() as i32)).unwrap_or((x, y));
    let (mx, my) = list.iter().find(|d| d.0 == main).map(|d| pos(d.0, d.4, d.5)).context("main display not found")?;
    for (i, name, _, _, x, y, _, _) in &list {
        let (nx, ny) = pos(*i, *x, *y);
        let mut dm = new_devmode();
        dm.dmFields = DM_POSITION;
        #[allow(unused_unsafe)]
        unsafe {
            dm.Anonymous1.Anonymous2.dmPosition.x = nx - mx;
            dm.Anonymous1.Anonymous2.dmPosition.y = ny - my;
        }
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if *i == main {
            flags = flags | CDS_SET_PRIMARY;
        }
        let w = wide(name);
        let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), None, flags, None) };
        if r != DISP_CHANGE_SUCCESSFUL {
            bail!("ChangeDisplaySettingsEx({name}, position) failed ({})", r.0);
        }
    }
    // Apply everything at once.
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if r != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsEx(apply) failed ({})", r.0);
    }
    Ok(())
}

pub fn set_layout(want: &str, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<()> {
    // First change of the session: remember the layout to give it back at the end.
    let before = attached();
    let was_cloned = *CLONED.lock().unwrap();
    super::remember_layout(Box::new(move || {
        if *CLONED.lock().unwrap() {
            clone_topology(false)?;
        }
        let main = before.iter().find(|d| d.3).map(|d| d.0).unwrap_or(0);
        let pos: Vec<(u32, f64, f64)> = before.iter().map(|d| (d.0, d.4 as f64, d.5 as f64)).collect();
        place(&pos, main)
    }));
    if mirror {
        return if was_cloned { Ok(()) } else { clone_topology(true) };
    }
    if was_cloned {
        clone_topology(false)?;
    }
    let captured = device(want)?;
    let list = attached();
    let main = if virtual_main {
        list.iter().find(|d| d.1 == captured)
    } else {
        list.iter().find(|d| d.3 && d.1 != captured).or(list.iter().find(|d| d.1 != captured))
    }
    .or(list.first())
    .map(|d| d.0)
    .context("no display")?;
    place(positions, main)
}

// ---- Virtual display: Virtual Display Driver (VDD) ------------------------------
//
// VDD takes its modes from `vdd_settings.xml` when its device starts: for a session,
// 2moon writes the client's mode there (one monitor), (re)starts the device, makes
// the new display the main one and captures it. At the end the file goes back as it
// was and the device is switched off: the virtual display exists only during a
// session. A host that died meanwhile does it at its next start.

use std::path::PathBuf;

/// The session's VDD display (\\.\DISPLAYn) and its mode: capture and menu use it.
static VDD_OUTPUT: Mutex<Option<String>> = Mutex::new(None);
static VDD_MODE: Mutex<Option<Mode>> = Mutex::new(None);
/// The session's VDD display is the only one (Simple).
static VDD_ONLY: Mutex<bool> = Mutex::new(false);

/// Backup of the settings file (marker below if there was none). The `STATE_EXT`
/// file (the device's state before the session) was written by older versions.
const BACKUP_EXT: &str = "xml.2moon";
const STATE_EXT: &str = "xml.2moon-state";
const NO_FILE: &str = "<!-- 2moon: no settings file before -->";

/// The display to capture: the session's virtual one, else `want`.
pub fn capture_target(want: &str) -> String {
    VDD_OUTPUT.lock().unwrap().clone().unwrap_or_else(|| want.to_string())
}

fn powershell(script: &str) -> Result<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("cannot run PowerShell")?;
    if !out.status.success() {
        bail!("PowerShell: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

struct Vdd {
    instance: String,
    enabled: bool,
    settings: PathBuf,
}

/// The VDD device, if installed: its instance id, state and settings file.
fn find_vdd() -> Result<Option<Vdd>> {
    let out = powershell(
        r#"$d = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains 'Root\MttVDD' -or $_.FriendlyName -like '*Virtual Display Driver*' } | Select-Object -First 1
if ($d) { $p = (Get-ItemProperty -Path 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver' -Name VDDPATH -ErrorAction SilentlyContinue).VDDPATH; "$($d.InstanceId)|$($d.ConfigManagerErrorCode)|$p" }"#,
    )?;
    let mut f = out.lines().last().unwrap_or_default().split('|');
    let (Some(instance), Some(code)) = (f.next().filter(|s| !s.is_empty()), f.next()) else { return Ok(None) };
    let dir = f.next().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(r"C:\VirtualDisplayDriver");
    // Code 22: disabled (CM_PROB_DISABLED); "CM_PROB_DISABLED" when shown by name.
    let disabled = code.trim() == "22" || code.contains("DISABLED");
    Ok(Some(Vdd { instance: instance.trim().to_string(), enabled: !disabled, settings: PathBuf::from(dir).join("vdd_settings.xml") }))
}

fn set_enabled(instance: &str, on: bool) -> Result<()> {
    let id = instance.replace('\'', "''");
    powershell(&format!("{}-PnpDevice -InstanceId '{id}' -Confirm:$false", if on { "Enable" } else { "Disable" }))?;
    Ok(())
}

/// GDI name of the display VDD shows now, if any.
fn vdd_output() -> Option<String> {
    for i in 0..32u32 {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        let (desc, id) = (utf16(&dd.DeviceString), utf16(&dd.DeviceID).to_lowercase());
        if dd.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0 && (desc.contains("Virtual Display") || id.contains("mttvdd")) {
            return Some(utf16(&dd.DeviceName));
        }
    }
    None
}

/// A VDD display exists but is not part of the desktop.
fn vdd_detached() -> bool {
    (0..32u32).map_while(|i| {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool().then_some(dd)
    })
    .any(|dd| {
        let (desc, id) = (utf16(&dd.DeviceString), utf16(&dd.DeviceID).to_lowercase());
        dd.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 == 0 && (desc.contains("Virtual Display") || id.contains("mttvdd"))
    })
}

/// Replace `<tag>…</tag>` (first one) by `block`, or add it before the end.
fn put_block(xml: &str, tag: &str, block: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    match (xml.find(&open), xml.find(&close)) {
        (Some(a), Some(b)) if b > a => format!("{}{block}{}", &xml[..a], &xml[b + close.len()..]),
        _ => match xml.rfind("</vdd_settings>") {
            Some(end) => format!("{}{block}\n{}", &xml[..end], &xml[end..]),
            None => format!("{xml}\n{block}"),
        },
    }
}

/// The settings with one monitor whose only mode is the client's.
fn settings_for(original: Option<&str>, m: Mode) -> String {
    let hz = m.hz.round() as u32;
    let base = original.filter(|s| s.contains("<vdd_settings>")).map(str::to_string).unwrap_or_else(|| {
        "<?xml version='1.0' encoding='utf-8'?>\n<vdd_settings>\n<gpu><friendlyname>default</friendlyname></gpu>\n</vdd_settings>\n".to_string()
    });
    let xml = put_block(&base, "monitors", "<monitors><count>1</count></monitors>");
    let xml = put_block(&xml, "global", &format!("<global><g_refresh_rate>{hz}</g_refresh_rate></global>"));
    put_block(&xml, "resolutions", &format!("<resolutions><resolution><width>{}</width><height>{}</height><refresh_rate>{hz}</refresh_rate></resolution></resolutions>", m.w, m.h))
}

/// Settings file as before the session (or before a host that died), device off:
/// the virtual display is only there during a session.
fn vdd_put_back(v: &Vdd) -> Result<()> {
    let (backup, state) = (v.settings.with_extension(BACKUP_EXT), v.settings.with_extension(STATE_EXT));
    if let Ok(original) = std::fs::read_to_string(&backup) {
        if original == NO_FILE {
            let _ = std::fs::remove_file(&v.settings);
        } else {
            std::fs::write(&v.settings, original).context("cannot restore vdd_settings.xml")?;
        }
    }
    if v.enabled {
        set_enabled(&v.instance, false)?;
    }
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::remove_file(&state);
    Ok(())
}

/// At the host's start: no virtual display outside a session (one a dead host left
/// behind, or one VDD's installer switched on), and its settings file as it was.
pub fn startup_cleanup() {
    match find_vdd() {
        Ok(Some(v)) if v.enabled || v.settings.with_extension(BACKUP_EXT).exists() => match vdd_put_back(&v) {
            Ok(()) => {
                // Was it the only display (host died mid-session)? The real screens back on.
                wait_until(5, || vdd_output().is_none());
                back_to_saved_layout();
                tracing::info!("virtual display (VDD): switched off until a session needs it")
            }
            Err(e) => tracing::warn!("virtual display (VDD): switching it off: {e:#}"),
        },
        Ok(_) => {}
        Err(e) => tracing::debug!("virtual display (VDD): {e:#}"),
    }
}

fn wait_until(secs: u64, mut ok: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    ok()
}

/// A VDD display of the client's mode, main display at the origin, the others to
/// its right as they were. `None`: VDD is not installed.
/// `only` (Simple): the VDD display alone on the desktop, the real screens off;
/// otherwise (Double) beside them.
fn vdd_apply(w: u32, h: u32, fps: u32, only: bool) -> Result<Option<Changed>> {
    let to = Mode { w, h, hz: fps as f64 };
    if VDD_MODE.lock().unwrap().is_some_and(|m| same(m, to)) && *VDD_ONLY.lock().unwrap() == only {
        return Ok(None);
    }
    let Some(v) = find_vdd()? else { return Ok(None) };
    // From Simple to Double in the same session: the real screens back on first.
    if *VDD_ONLY.lock().unwrap() && !only {
        back_to_saved_layout();
        *VDD_ONLY.lock().unwrap() = false;
    }
    let backup = v.settings.with_extension(BACKUP_EXT);
    if let Some(dir) = v.settings.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    // The settings from before 2moon touched them (kept from a first change).
    if !backup.exists() {
        let original = std::fs::read_to_string(&v.settings).unwrap_or_else(|_| NO_FILE.to_string());
        std::fs::write(&backup, original).context("cannot back up vdd_settings.xml")?;
    }
    let original = std::fs::read_to_string(&backup).ok().filter(|s| s != NO_FILE);
    std::fs::write(&v.settings, settings_for(original.as_deref(), to)).context("cannot write vdd_settings.xml")?;
    let layout_before: Vec<Attached> = attached().into_iter().filter(|d| Some(&d.1) != vdd_output().as_ref()).collect();
    let from = layout_before.iter().find(|d| d.3).map(|d| Mode { w: d.6 as u32, h: d.7 as u32, hz: 60.0 }).unwrap_or(to);

    // (Re)start the device: VDD reads its settings when it starts.
    if v.enabled {
        set_enabled(&v.instance, false)?;
        wait_until(5, || vdd_output().is_none());
    }
    set_enabled(&v.instance, true)?;
    // Projection "PC screen only" (Win+P), remembered by Windows: the display is
    // there but not on the desktop. Extend it, or the client's RTSP request times out.
    if !wait_until(3, || vdd_output().is_some()) && vdd_detached() {
        tracing::info!("virtual display (VDD): present but not on the desktop (projection \"PC screen only\"?): extending the desktop");
        let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
        if r != 0 {
            tracing::warn!("virtual display (VDD): SetDisplayConfig(extend) failed ({r})");
        }
    }
    if !wait_until(8, || vdd_output().is_some()) {
        let _ = vdd_put_back(&Vdd { enabled: true, ..v });
        bail!("the VDD display did not come up");
    }
    let name = vdd_output().unwrap();
    // Its only mode should be the client's; ask for it in case Windows picked another.
    let wname = wide(&name);
    let mut dm = new_devmode();
    if unsafe { EnumDisplaySettingsW(PCWSTR(wname.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() && !same(mode_of(&dm), to) {
        if let Err(e) = set(&wname, to) {
            tracing::warn!("virtual display (VDD): {e:#}: the picture will be scaled");
        }
    }
    // Simple: the only display during the session, the real screens switched off.
    // Double: the main display, the real screens to its right as they were.
    *VDD_ONLY.lock().unwrap() = only;
    let alone = if only { only_display(&name, to) } else { Err(anyhow::anyhow!("Double: the real screens stay on")) };
    match alone {
        Ok(()) => {
            wait_until(3, || attached().iter().all(|d| d.1 == name));
            let now = attached();
            let mode = now.iter().find(|d| d.1 == name).map(|d| format!("{}x{}", d.6, d.7)).unwrap_or_default();
            tracing::info!("virtual display (VDD) {name} ({mode}) is now the only display; the other screens are off until the end of the session");
        }
        Err(e) => {
            if only {
                tracing::warn!("virtual display (VDD): cannot switch the other screens off: {e:#}");
            }
            // At least the main display, the others to its right as they were.
            let list = attached();
            if let Some(me) = list.iter().find(|d| d.1 == name) {
                let others: Vec<&Attached> = list.iter().filter(|d| d.1 != name).collect();
                let (left, top) = (others.iter().map(|d| d.4).min().unwrap_or(0), others.iter().map(|d| d.5).min().unwrap_or(0));
                let mut positions = vec![(me.0, 0.0, 0.0)];
                positions.extend(others.iter().map(|d| (d.0, (me.6 + d.4 - left) as f64, (d.5 - top) as f64)));
                if let Err(e) = place(&positions, me.0) {
                    tracing::warn!("virtual display (VDD): cannot make it the main display: {e:#}");
                }
            }
        }
    }
    // The client's scale, so the desktop looks as on its screen.
    if let Some(s) = super::client_scale() {
        match set_dpi_scale(&name, (s * 100.0).round() as u32) {
            Ok(()) => tracing::info!("virtual display (VDD): scale {:.0} % (the client's)", s * 100.0),
            Err(e) => tracing::warn!("virtual display (VDD): cannot set the client's scale: {e:#}"),
        }
    }
    *VDD_OUTPUT.lock().unwrap() = Some(name.clone());
    *VDD_MODE.lock().unwrap() = Some(to);

    let instance = v.instance.clone();
    let settings = v.settings.clone();
    let restore: super::Restore = Box::new(move || {
        *VDD_OUTPUT.lock().unwrap() = None;
        *VDD_MODE.lock().unwrap() = None;
        vdd_put_back(&Vdd { instance, enabled: true, settings })?;
        // The real displays can only be placed once Windows has removed the virtual one.
        if !wait_until(10, || vdd_output().is_none()) {
            bail!("the VDD display is still there after switching the device off");
        }
        // The real screens back on, as Windows has them saved.
        back_to_saved_layout();
        // The real displays where they were, the main one first.
        let list = attached();
        let positions: Vec<(u32, f64, f64)> = layout_before
            .iter()
            .filter_map(|b| list.iter().find(|d| d.1 == b.1).map(|d| (d.0, b.4 as f64, b.5 as f64)))
            .collect();
        let main = layout_before.iter().find(|b| b.3).and_then(|b| list.iter().find(|d| d.1 == b.1)).map(|d| d.0);
        if let Some(main) = main {
            place(&positions, main)?;
        }
        Ok(())
    });
    Ok(Some(Changed { output: "2moon (VDD)".into(), from, to, restore }))
}
