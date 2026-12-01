//! Native resolution: during a session the display takes the client's mode, then gets its own back.
//! Backends: KDE (`kscreen-doctor`), GNOME (Mutter D-Bus), Sway / Hyprland / wlroots,
//! X11 (`xrandr`), Windows (`ChangeDisplaySettingsExW`), macOS (a virtual display of
//! the client's size, else `CGConfigureDisplayWithDisplayMode`).
//! Without a matching mode nothing changes and the picture is scaled.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

/// Scale factor of the client's screen, in percent (200: Retina / 2x), sent by 2moon
/// clients at launch so the virtual display looks exactly like it; 0 = unknown.
static CLIENT_SCALE: AtomicU32 = AtomicU32::new(0);

pub fn set_client_scale(percent: u32) {
    CLIENT_SCALE.store(percent.min(400), Ordering::Relaxed);
}

/// The client's scale (1.0 = 100 %), if it sent one.
pub fn client_scale() -> Option<f64> {
    match CLIENT_SCALE.load(Ordering::Relaxed) {
        0 => None,
        p => Some(p as f64 / 100.0),
    }
}

use anyhow::Result;
use tracing::{info, warn};

#[cfg(target_os = "linux")]
pub(crate) mod gnome;
#[cfg(target_os = "linux")]
pub(crate) mod kde;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{child_main, virtual_display, CHILD_ARG};
#[cfg(target_os = "linux")]
mod wlroots;
#[cfg(windows)]
mod win32;
#[cfg(windows)]
pub use win32::{capture_target, startup_cleanup};
#[cfg(target_os = "linux")]
mod x11;

/// A display of the host, for the client's display menu. Desktop coordinates in
/// points (macOS) with the main display at the origin.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Screen {
    pub id: u32,
    pub name: String,
    #[serde(rename = "virtual")]
    pub is_virtual: bool,
    pub main: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// What the client's display menu shows and can change.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct Layout {
    /// False: the menu only shows `reason`.
    pub supported: bool,
    pub reason: String,
    /// The real displays mirror the virtual one.
    pub mirror: bool,
    /// The virtual display is the main one (menu bar, new windows).
    pub virtual_main: bool,
    pub screens: Vec<Screen>,
    /// Scale of the virtual display's desktop, in percent (0: unknown).
    pub scale: u32,
    /// Scales it can take (percent); empty: it cannot be changed here.
    pub scales: Vec<u32>,
    /// HDR of the streamed display: "on", "off", "unsupported" (it cannot be
    /// HDR), "" (not known on this system).
    pub hdr: String,
}

/// HDR state of the streamed display, as `Layout::hdr`.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub fn hdr_word(supported: bool, on: bool) -> String {
    (if !supported { "unsupported" } else if on { "on" } else { "off" }).to_string()
}

/// Scales offered for KDE (it accepts any).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const KDE_SCALES: [u32; 8] = [100, 125, 150, 175, 200, 225, 250, 300];

/// Where the other screens go when the streamed one changes size from `old` to
/// `new` (w, h): those to its right or below move with its edge.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn shifted(screens: &[Screen], old: (f64, f64), new: (f64, f64)) -> Vec<(u32, f64, f64)> {
    let Some(v) = screens.iter().find(|s| s.is_virtual) else { return Vec::new() };
    let (dx, dy) = (new.0 - old.0, new.1 - old.1);
    screens
        .iter()
        .map(|s| {
            if s.is_virtual {
                return (s.id, s.x, s.y);
            }
            let x = if s.x >= v.x + old.0 - 0.5 { s.x + dx } else { s.x };
            let y = if s.y >= v.y + old.1 - 0.5 { s.y + dy } else { s.y };
            (s.id, x.round(), y.round())
        })
        .collect()
}

/// Change the scale of the streamed display's desktop (display menu): interface
/// bigger or smaller, same definition.
pub fn set_scale(output: &str, percent: u32) -> Result<()> {
    anyhow::ensure!((50..=400).contains(&percent), "échelle {percent} % hors limites");
    #[cfg(target_os = "macos")]
    {
        let _ = output;
        mac::set_scale(percent)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = output;
        linux_set_scale(percent)
    }
    #[cfg(windows)]
    {
        win32::set_scale(output, percent)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (output, percent);
        anyhow::bail!("la mise à l'échelle depuis le menu n'est pas possible sur cet hôte")
    }
}

#[cfg(target_os = "linux")]
fn linux_set_scale(percent: u32) -> Result<()> {
    let v = LINUX_VIRTUAL.lock().unwrap().clone();
    let Some((kind, name)) = v else { anyhow::bail!("no virtual monitor in this session") };
    let l = linux_layout()?;
    let virt = l.screens.iter().find(|s| s.is_virtual).ok_or_else(|| anyhow::anyhow!("the virtual monitor is gone"))?;
    let (old, new) = (l.scale.max(1) as f64, percent as f64);
    let size = (virt.w * old / new, virt.h * old / new);
    let positions = shifted(&l.screens, (virt.w, virt.h), size);
    let area = match kind {
        crate::portal::VirtualKind::Gnome => gnome::set_layout_scaled(&name, l.mirror, l.virtual_main, &positions, Some(new / 100.0))?,
        crate::portal::VirtualKind::Kde => {
            kde::set_scale(&name, new / 100.0)?;
            kde::set_layout(&name, l.mirror, l.virtual_main, &positions)?
        }
    };
    crate::uinput::set_abs_area(Some(area));
    info!("display menu: virtual monitor at scale {percent} %");
    Ok(())
}


/// The host's displays during the session: the one streamed (virtual display, or
/// the captured one on Windows) is flagged `virtual`.
pub fn layout(output: &str) -> Layout {
    let r: Result<Layout> = {
        #[cfg(target_os = "macos")]
        {
            let _ = output;
            Ok(mac::layout())
        }
        #[cfg(windows)]
        {
            win32::layout(output)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = output;
            linux_layout()
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        {
            let _ = output;
            anyhow::bail!("not supported on this system")
        }
    };
    r.unwrap_or_else(|e| Layout { reason: format!("Impossible de lire les écrans de l'hôte : {e:#}"), ..Default::default() })
}

/// Mirror or not, streamed display main or not, and the position of each display
/// (`(id, x, y)`; displays left out keep theirs).
pub fn set_layout(output: &str, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = output;
        mac::set_layout(mirror, virtual_main, positions)
    }
    #[cfg(windows)]
    {
        win32::set_layout(output, mirror, virtual_main, positions)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = output;
        linux_set_layout(mirror, virtual_main, positions)
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = (output, mirror, virtual_main, positions);
        anyhow::bail!("not supported on this system")
    }
}

/// Linux: the session's virtual monitor (GNOME or KDE) and its connector.
#[cfg(target_os = "linux")]
static LINUX_VIRTUAL: Mutex<Option<(crate::portal::VirtualKind, String)>> = Mutex::new(None);

#[cfg(target_os = "linux")]
pub fn set_linux_virtual(v: Option<(crate::portal::VirtualKind, String)>) {
    *LINUX_VIRTUAL.lock().unwrap() = v;
}

#[cfg(target_os = "linux")]
fn linux_layout() -> Result<Layout> {
    let v = LINUX_VIRTUAL.lock().unwrap().clone();
    match v {
        Some((crate::portal::VirtualKind::Gnome, name)) => gnome::layout(&name),
        Some((crate::portal::VirtualKind::Kde, name)) => kde::layout(&name),
        None => Ok(Layout {
            reason: "Pas d'écran virtuel dans cette session. Sous Linux, la gestion des écrans demande GNOME ou KDE Plasma (Wayland) et « Résolution native » activée dans le panneau de l'hôte.".into(),
            ..Default::default()
        }),
    }
}

#[cfg(target_os = "linux")]
fn linux_set_layout(mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<()> {
    let v = LINUX_VIRTUAL.lock().unwrap().clone();
    let area = match v {
        Some((crate::portal::VirtualKind::Gnome, name)) => gnome::set_layout(&name, mirror, virtual_main, positions)?,
        Some((crate::portal::VirtualKind::Kde, name)) => kde::set_layout(&name, mirror, virtual_main, positions)?,
        None => anyhow::bail!("no virtual monitor in this session"),
    };
    crate::uinput::set_abs_area(Some(area));
    Ok(())
}

/// How to put the displays back as they were before the display menu changed them.
static LAYOUT_RESTORE: Mutex<Option<Restore>> = Mutex::new(None);

/// Keep `restore` if it is the session's first layout change (the original layout).
#[allow(dead_code)]
pub(crate) fn remember_layout(restore: Restore) {
    let mut r = LAYOUT_RESTORE.lock().unwrap();
    if r.is_none() {
        *r = Some(restore);
    }
}

/// A display mode: size and refresh rate (Hz).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    pub hz: f64,
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}@{}", self.w, self.h, (self.hz * 100.0).round() / 100.0)
    }
}

/// Puts the display back the way it was.
pub type Restore = Box<dyn FnOnce() -> Result<()> + Send>;

/// What a backend did: the display it changed and how to undo it.
pub struct Changed {
    pub output: String,
    pub from: Mode,
    pub to: Mode,
    pub restore: Restore,
}

/// Among `modes`, the one of the client's size whose refresh rate is closest to `fps`.
pub fn closest<T: Clone>(modes: &[(Mode, T)], w: u32, h: u32, fps: u32) -> Option<(Mode, T)> {
    modes.iter().filter(|(m, _)| m.w == w && m.h == h).min_by(|a, b| (a.0.hz - fps as f64).abs().total_cmp(&(b.0.hz - fps as f64).abs())).cloned()
}

/// Same mode, give or take the rounding of refresh rates.
pub fn same(a: Mode, b: Mode) -> bool {
    a.w == b.w && a.h == b.h && (a.hz - b.hz).abs() < 0.5
}

struct Saved {
    output: String,
    from: Mode,
    restore: Restore,
}

static SAVED: Mutex<Option<Saved>> = Mutex::new(None);

#[cfg(target_os = "linux")]
fn backend_apply(want: &str, w: u32, h: u32, fps: u32) -> Result<Option<Changed>> {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let desktop = env("XDG_CURRENT_DESKTOP").to_uppercase();
    let wayland = !env("WAYLAND_DISPLAY").is_empty() || env("XDG_SESSION_TYPE") == "wayland";
    if !wayland && !env("DISPLAY").is_empty() {
        return x11::apply(want, w, h, fps);
    }
    if !env("HYPRLAND_INSTANCE_SIGNATURE").is_empty() {
        return wlroots::hyprland(want, w, h, fps);
    }
    if !env("SWAYSOCK").is_empty() {
        return wlroots::sway(want, w, h, fps);
    }
    if desktop.contains("KDE") {
        return kde::apply(want, w, h, fps);
    }
    if desktop.contains("GNOME") || desktop.contains("UBUNTU") {
        return gnome::apply(want, w, h, fps);
    }
    // Unknown desktop: try what is installed.
    match kde::apply(want, w, h, fps) {
        Ok(r) => Ok(r),
        Err(_) => wlroots::wlr_randr(want, w, h, fps),
    }
}

#[cfg(windows)]
fn backend_apply(want: &str, w: u32, h: u32, fps: u32) -> Result<Option<Changed>> {
    win32::apply(want, w, h, fps)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn backend_apply(_: &str, _: u32, _: u32, _: u32) -> Result<Option<Changed>> {
    anyhow::bail!("not supported on this system")
}

/// Switch the captured display (`--output`, empty = the one captured by default)
/// to `w`×`h`@`fps`. The first change of a session remembers the mode to restore.
/// `mirror` (macOS): the real displays mirror the virtual one instead of keeping
/// their own resolution.
pub fn apply(want: &str, w: u32, h: u32, fps: u32, mirror: bool) {
    let fps = fps.clamp(24, 360);
    #[cfg(target_os = "macos")]
    let changed = mac::apply(want, w, h, fps, mirror);
    #[cfg(not(target_os = "macos"))]
    let changed = {
        let _ = mirror;
        backend_apply(want, w, h, fps)
    };
    match changed {
        Ok(Some(c)) => {
            info!("native resolution: '{}' {} -> {}", c.output, c.from, c.to);
            let mut saved = SAVED.lock().unwrap();
            match saved.as_ref() {
                // Already changed earlier in this session: keep the original mode to restore.
                Some(s) if s.output == c.output => {}
                _ => *saved = Some(Saved { output: c.output, from: c.from, restore: c.restore }),
            }
        }
        Ok(None) => {}
        Err(e) => warn!("native resolution: {e:#}"),
    }
}

/// Give the display its mode from before the session (no-op if nothing changed).
pub fn restore() {
    if let Some(r) = LAYOUT_RESTORE.lock().unwrap().take() {
        match r() {
            Ok(()) => info!("display layout: back as before the session"),
            Err(e) => warn!("display layout: restoring: {e:#}"),
        }
    }
    let Some(s) = SAVED.lock().unwrap().take() else { return };
    match (s.restore)() {
        Ok(()) => info!("native resolution: '{}' back to {}", s.output, s.from),
        Err(e) => warn!("native resolution: restoring '{}' to {}: {e:#}", s.output, s.from),
    }
}

/// Run a command line tool, failing with its error output.
#[cfg(target_os = "linux")]
pub(crate) fn run(cmd: &str, args: &[&str]) -> Result<String> {
    use anyhow::Context;
    let out = std::process::Command::new(cmd).args(args).output().with_context(|| format!("{cmd} is not available"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { err.into_owned() };
        anyhow::bail!("{cmd} {}: {}", args.join(" "), msg.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_follow_a_rescaled_screen() {
        let sc = |id, is_virtual, x, w| Screen { id, name: String::new(), is_virtual, main: false, x, y: 0.0, w, h: 1080.0 };
        // 2moon screen 1920 wide at 100 %, a screen to its right: at 200 % it is 960 wide.
        let s = vec![sc(1, true, 0.0, 1920.0), sc(2, false, 1920.0, 1440.0)];
        assert_eq!(shifted(&s, (1920.0, 1080.0), (960.0, 540.0)), vec![(1, 0.0, 0.0), (2, 960.0, 0.0)]);
    }
}
