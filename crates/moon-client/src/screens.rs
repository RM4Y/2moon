//! This computer's screens and the stream resolutions offered for each picture
//! format: from a small size (min) up to what the screen shows (max).

use std::sync::Mutex;

/// A screen as the event loop sees it, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// Current desktop size (on a Mac, the "looks like" size times the scale).
    pub current: (u32, u32),
    /// The screen's own definition: its largest mode.
    pub native: (u32, u32),
    /// Scale factor of the desktop (2.0 on Retina / 200 %).
    pub scale: f64,
    /// What a full screen window gets, in pixels: `current` without the strip of a
    /// notched Mac's camera housing (macOS keeps full screen windows below it).
    pub full: (u32, u32),
    /// Refresh rate in Hz (0: unknown). A stream faster than this is decoded but
    /// not all of its pictures are shown.
    pub hz: u32,
}

static SCREENS: Mutex<Vec<Screen>> = Mutex::new(Vec::new());

/// Remember the screens (the primary one first).
pub fn set(screens: Vec<Screen>) {
    *SCREENS.lock().unwrap() = screens;
}

/// The screen whose desktop is `current` pixels (the one the window is on), else
/// the primary one.
pub fn find(current: Option<(u32, u32)>) -> Option<Screen> {
    let list = SCREENS.lock().unwrap();
    current.and_then(|c| list.iter().find(|s| s.current == c)).or(list.first()).copied()
}

/// Read the screens from the event loop.
pub fn scan(el: &winit::event_loop::ActiveEventLoop) {
    let primary = el.primary_monitor();
    let mut list: Vec<(bool, Screen)> = el
        .available_monitors()
        .map(|m| {
            let size = m.size();
            let current = (size.width, size.height);
            let native = m.video_modes().map(|v| (v.size().width, v.size().height)).max_by_key(|&(w, h)| w as u64 * h as u64).filter(|&(w, h)| w > 0 && h > 0).unwrap_or(current);
            let hz = m.refresh_rate_millihertz().map(|r| (r + 500) / 1000).unwrap_or(0);
            let full = below_notch(&m, current, m.scale_factor());
            (primary.as_ref() == Some(&m), Screen { current, native, scale: m.scale_factor(), full, hz })
        })
        .filter(|(_, s)| s.current.0 > 0 && s.current.1 > 0)
        .collect();
    list.sort_by_key(|(p, _)| !p);
    set(list.into_iter().map(|(_, s)| s).collect());
}

/// The screen the window of `ctx` is on (by its desktop size in pixels), else the primary one.
pub fn current(ctx: &eframe::egui::Context) -> Option<Screen> {
    let size = ctx.input(|i| {
        let v = i.viewport();
        let ppp = v.native_pixels_per_point.unwrap_or(1.0);
        v.monitor_size.map(|m| ((m.x * ppp).round() as u32, (m.y * ppp).round() as u32))
    });
    find(size)
}

/// Choice « Cet écran »: exactly the screen's desktop (size and scale) at launch.
pub const THIS_SCREEN: (u32, u32) = (0, 0);

/// What « Cet écran » stands for: size in pixels (in full screen, what a full screen
/// window really gets) and scale in percent.
pub fn this_screen(screen: Option<Screen>, fullscreen: bool) -> Option<((u32, u32), u32)> {
    screen.map(|s| (if fullscreen { s.full } else { s.current }, (s.scale * 100.0).round() as u32))
}

/// The resolution choices with their labels: « Cet écran » first, then `choices`.
pub fn options(ratio: Ratio, screen: Option<Screen>) -> Vec<((u32, u32), String)> {
    let mut v = vec![(THIS_SCREEN, "Cet écran".to_string())];
    v.extend(choices(ratio, screen).into_iter().map(|(w, h)| ((w, h), format!("{w}×{h}"))));
    v
}

/// « Écran détecté : … » under the resolution.
pub fn describe(screen: Option<Screen>) -> Option<String> {
    let s = screen?;
    let (w, h) = s.current;
    let ratio = ratio_name(w, h).map(|n| format!(" ({n})")).unwrap_or_default();
    let notch = if s.full != s.current { format!(" · plein écran : {}×{}", s.full.0, s.full.1) } else { String::new() };
    Some(format!("Écran : {w}×{h}{ratio}, {:.0} %{notch}.", s.scale * 100.0))
}

/// Picture formats offered: (setting, label).
pub const RATIOS: [(&str, &str); 3] = [("native", "Natif"), ("16:9", "16:9"), ("4:3", "4:3")];

/// Frame rates offered. The host goes up to 240 (encoder) and makes its virtual
/// display at that rate; the real limit is usually the screens' refresh rates.
pub const FPS: [(u32, &str); 7] = [(30, "30"), (60, "60"), (90, "90"), (120, "120"), (144, "144"), (165, "165"), (240, "240")];

/// What limits `fps` on this side: the client screen's refresh rate.
pub fn fps_note(screen: Option<Screen>, fps: u32) -> String {
    match screen.map(|s| s.hz).filter(|&hz| hz > 0) {
        Some(hz) if fps > hz + 1 => format!("Écran : {hz} Hz, affiche {hz} ips au plus."),
        Some(hz) => format!("Écran : {hz} Hz."),
        None => String::new(),
    }
}

/// The screen without the top strip a full screen window leaves out (notch).
#[cfg(target_os = "macos")]
fn below_notch(m: &winit::monitor::MonitorHandle, current: (u32, u32), scale: f64) -> (u32, u32) {
    use winit::platform::macos::MonitorHandleExtMacOS;
    let Some(ptr) = m.ns_screen() else { return current };
    // NSScreen.safeAreaInsets (macOS 12+), in points.
    let screen = ptr as *mut objc2::runtime::AnyObject;
    let insets: objc2_foundation::NSEdgeInsets = unsafe {
        let responds: bool = objc2::msg_send![&*screen, respondsToSelector: objc2::sel!(safeAreaInsets)];
        if !responds {
            return current;
        }
        objc2::msg_send![&*screen, safeAreaInsets]
    };
    let top = (insets.top * scale).round() as u32;
    // Even sizes: the encoders need them.
    (current.0, current.1.saturating_sub(top) & !1)
}

#[cfg(not(target_os = "macos"))]
fn below_notch(_: &winit::monitor::MonitorHandle, current: (u32, u32), _: f64) -> (u32, u32) {
    current
}

/// Picture format of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ratio {
    /// The screen's own shape.
    Native,
    R16x9,
    R4x3,
}

impl Ratio {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "16:9" => Ratio::R16x9,
            "4:3" => Ratio::R4x3,
            _ => Ratio::Native,
        }
    }
}

const R16X9: [(u32, u32); 6] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3200, 1800), (3840, 2160)];
const R4X3: [(u32, u32); 6] = [(800, 600), (1024, 768), (1280, 960), (1600, 1200), (2048, 1536), (2880, 2160)];

/// At most this many choices (they must fit on one line).
const MAX_CHOICES: usize = 5;

fn even(x: f64) -> u32 {
    ((x / 2.0).round() as u32 * 2).max(2)
}

/// The largest `rw`:`rh` picture that fits in `screen`.
fn fit(screen: (u32, u32), rw: u32, rh: u32) -> (u32, u32) {
    let (sw, sh) = (screen.0 as f64, screen.1 as f64);
    let k = (sw / rw as f64).min(sh / rh as f64);
    (even(rw as f64 * k), even(rh as f64 * k))
}

/// Keep the first (min), the last (max) and evenly spread ones in between.
fn thin(list: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    if list.len() <= MAX_CHOICES {
        return list;
    }
    let last = list.len() - 1;
    let mut out: Vec<(u32, u32)> = (0..MAX_CHOICES).map(|i| list[(i * last + (MAX_CHOICES - 1) / 2) / (MAX_CHOICES - 1)]).collect();
    out.dedup();
    out
}

/// Resolutions offered for `ratio` on `screen` (None: screen unknown), smallest first.
pub fn choices(ratio: Ratio, screen: Option<Screen>) -> Vec<(u32, u32)> {
    // What the screen shows now (a scaled mode may exceed the panel's own definition).
    let native = screen.map(|s| if s.current.0 as u64 * s.current.1 as u64 > s.native.0 as u64 * s.native.1 as u64 { s.current } else { s.native });
    let standard = |list: &[(u32, u32)], rw: u32, rh: u32| -> Vec<(u32, u32)> {
        let Some(n) = native else { return thin(list.to_vec()) };
        let max = fit(n, rw, rh);
        let mut v: Vec<(u32, u32)> = list.iter().copied().filter(|&(w, h)| w < max.0 && h < max.1).collect();
        v.push(max);
        thin(v)
    };
    match ratio {
        Ratio::R16x9 => standard(&R16X9, 16, 9),
        Ratio::R4x3 => standard(&R4X3, 4, 3),
        Ratio::Native => {
            let Some((nw, nh)) = native else { return thin(R16X9.to_vec()) };
            // Fractions of the screen's definition, from about 720 lines up.
            let mut v: Vec<(u32, u32)> = [1.0 / 2.0, 2.0 / 3.0, 3.0 / 4.0, 5.0 / 6.0]
                .iter()
                .map(|k| (even(nw as f64 * k), even(nh as f64 * k)))
                .filter(|&(_, h)| h >= 700)
                .collect();
            v.push((nw, nh));
            v.dedup();
            thin(v)
        }
    }
}

/// The choice closest to `want` (by number of lines).
pub fn closest(list: &[(u32, u32)], want: (u32, u32)) -> Option<(u32, u32)> {
    list.iter().copied().min_by_key(|&(_, h)| (h as i64 - want.1 as i64).abs())
}

/// "16:10", "21:9"… for a size, when it is close to a usual format.
pub fn ratio_name(w: u32, h: u32) -> Option<&'static str> {
    let r = w as f64 / h.max(1) as f64;
    [(16.0 / 9.0, "16:9"), (16.0 / 10.0, "16:10"), (4.0 / 3.0, "4:3"), (3.0 / 2.0, "3:2"), (64.0 / 27.0, "21:9"), (32.0 / 9.0, "32:9"), (5.0 / 4.0, "5:4")].iter().find(|(x, _)| (r - x).abs() / x < 0.02).map(|(_, n)| *n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scr(w: u32, h: u32) -> Option<Screen> {
        Some(Screen { current: (w, h), native: (w, h), scale: 1.0, full: (w, h), hz: 60 })
    }

    #[test]
    fn full_hd_screen() {
        assert_eq!(choices(Ratio::R16x9, scr(1920, 1080)), vec![(1280, 720), (1600, 900), (1920, 1080)]);
        assert_eq!(choices(Ratio::R4x3, scr(1920, 1080)), vec![(800, 600), (1024, 768), (1280, 960), (1440, 1080)]);
        assert_eq!(choices(Ratio::Native, scr(1920, 1080)), vec![(1280, 720), (1440, 810), (1600, 900), (1920, 1080)]);
    }

    #[test]
    fn macbook_air() {
        // 2560x1664 panel: native choices keep its shape, max is the panel.
        let c = choices(Ratio::Native, scr(2560, 1664));
        assert_eq!(c.first(), Some(&(1280, 832)));
        assert_eq!(c.last(), Some(&(2560, 1664)));
        assert_eq!(choices(Ratio::R16x9, scr(2560, 1664)).last(), Some(&(2560, 1440)));
        assert_eq!(ratio_name(2560, 1600), Some("16:10"));
    }

    #[test]
    fn four_k_and_ultrawide() {
        assert_eq!(choices(Ratio::R16x9, scr(3840, 2160)).len(), MAX_CHOICES);
        let c = choices(Ratio::R16x9, scr(3840, 2160));
        assert_eq!((c[0], c[MAX_CHOICES - 1]), ((1280, 720), (3840, 2160)));
        assert_eq!(choices(Ratio::Native, scr(3440, 1440)).last(), Some(&(3440, 1440)));
        assert_eq!(ratio_name(3440, 1440), Some("21:9"));
    }

    #[test]
    fn scaled_mac_desktop() {
        // macOS "More space": desktop of 3420x2224 pixels on a 2560x1664 panel.
        let s = Some(Screen { current: (3420, 2224), native: (2560, 1664), scale: 2.0, full: (3420, 2148), hz: 60 });
        assert_eq!(choices(Ratio::Native, s).last(), Some(&(3420, 2224)));
        assert_eq!(this_screen(s, false), Some(((3420, 2224), 200)));
        // Full screen on a notched Mac: below the camera housing, no black bars.
        assert_eq!(this_screen(s, true), Some(((3420, 2148), 200)));
    }

    #[test]
    fn fps_note_names_the_limit() {
        assert!(fps_note(scr(1920, 1080), 120).contains("60 Hz"));
        assert!(fps_note(scr(1920, 1080), 60).starts_with("Écran : 60 Hz."));
    }

    #[test]
    fn unknown_screen_and_closest() {
        assert_eq!(choices(Ratio::R16x9, None).len(), MAX_CHOICES);
        let c = choices(Ratio::R4x3, scr(1920, 1080));
        assert_eq!(closest(&c, (1920, 1080)), Some((1440, 1080)));
    }
}
