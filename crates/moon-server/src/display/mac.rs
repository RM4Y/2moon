//! macOS: a virtual display of the client's exact size and refresh rate
//! (`CGVirtualDisplay`, a private CoreGraphics API of macOS 11+) becomes the main
//! display. The real displays keep their resolution beside it, or mirror it when
//! the client asks (then the person at the Mac sees what the client sees). Without it, the captured display
//! switches to one of its own modes of that size, if it has one.
//!
//! The virtual display lives in a child process (`moon-server` started again with
//! [`CHILD_ARG`]): within one process, CoreGraphics only shows the first virtual
//! display it creates properly, and a fresh process per session avoids that. The
//! child applies its changes "for this app only" and stops when its standard input
//! closes, so if the host dies macOS removes the display and undoes everything.

use std::ffi::c_uint;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::ptr::NonNull;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CFBoolean, CFDictionary, CGSize};
use objc2_core_graphics::{
    kCGDisplayShowDuplicateLowResolutionModes, CGBeginDisplayConfiguration, CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration, CGConfigureDisplayMirrorOfDisplay, CGConfigureDisplayOrigin, CGConfigureDisplayWithDisplayMode, CGConfigureOption, CGDirectDisplayID, CGDisplayConfigRef,
    CGDisplayCopyAllDisplayModes, CGDisplayCopyDisplayMode, CGDisplayMode, CGError, CGGetActiveDisplayList, CGRestorePermanentDisplayConfiguration,
};
use tracing::{info, warn};

use super::{closest, same, Changed, Mode};

const VIRTUAL_NAME: &str = "2moon";

/// First argument that turns `moon-server` into the virtual display's process.
pub const CHILD_ARG: &str = "--2moon-virtual-display";

/// Host side: the process holding the session's virtual display.
struct Virtual {
    child: Child,
    /// Closing it tells the child to stop.
    stdin: Option<ChildStdin>,
    id: CGDirectDisplayID,
    /// Desktop rectangle in points: (left, top, width, height).
    bounds: (f64, f64, f64, f64),
    mode: Mode,
    mirror: bool,
    /// Simple: the real displays are switched off (or, `fallback`, mirror it).
    simple: bool,
    fallback: bool,
    /// Retina (2x): the desktop is laid out in points of two pixels.
    retina: bool,
    /// Lines the child writes after `ready` (answers to `layout`).
    replies: mpsc::Receiver<String>,
}

static VIRTUAL: Mutex<Option<Virtual>> = Mutex::new(None);

/// The session's virtual display, which the capture follows, and its desktop
/// rectangle in points (as the child sees it: this process's view may lag).
pub fn virtual_display() -> Option<(CGDirectDisplayID, (f64, f64, f64, f64))> {
    VIRTUAL.lock().unwrap().as_ref().map(|v| (v.id, v.bounds))
}

/// Point-for-pixel up to 1440p-ish sizes, Retina (2x) beyond: a 4K client gets a
/// desktop laid out like 1920x1080, as it would on a 4K screen.
fn hidpi(w: u32, h: u32, scale: Option<f64>) -> bool {
    let even = w.is_multiple_of(2) && h.is_multiple_of(2);
    match scale {
        // The client's own screen: Retina when it is (same desktop layout as there).
        Some(s) => s >= 1.5 && even,
        None => h >= 1800 && even,
    }
}

pub fn apply(want: &str, w: u32, h: u32, fps: u32, mode: moon_proto::screen::ScreenMode) -> Result<Option<Changed>> {
    let simple = mode == moon_proto::screen::ScreenMode::Simple;
    let to = Mode { w, h, hz: fps as f64 };
    // Same size and mode: keep it as it is (the display menu may have changed its layout).
    if VIRTUAL.lock().unwrap().as_ref().is_some_and(|v| same(v.mode, to) && v.simple == simple) {
        return Ok(None);
    }
    // A new size in the same session: start over with a new virtual display.
    teardown();
    let from = main_mode();
    // Simple: the real displays written down before they go off, for a host that dies.
    if simple {
        let real: Vec<String> = online_displays().iter().map(|d| d.to_string()).collect();
        if let Some(dir) = super::state_dir() {
            if let Err(e) = super::screens_off::record(&dir, &real) {
                warn!("virtual display: {e:#}");
            }
        }
    }
    match spawn(to, simple) {
        Ok(v) => {
            let how = match (v.simple, v.fallback) {
                (true, false) => ", the real ones are off",
                (true, true) => ", mirrored by the real ones (macOS refused to switch them off)",
                _ => "",
            };
            info!("virtual display {} of {to} is now the main display{how} (process {})", v.id, v.child.id());
            super::set_current_mode(mode, v.fallback);
            if v.simple && !v.fallback {
                watch_child(v.child.id());
            }
            *VIRTUAL.lock().unwrap() = Some(v);
            return Ok(Some(Changed {
                output: VIRTUAL_NAME.into(),
                from,
                to,
                restore: Box::new(|| {
                    teardown();
                    Ok(())
                }),
            }));
        }
        Err(e) => warn!("virtual display unavailable ({e:#}): changing the mode of the real display instead"),
    }
    physical(want, w, h, fps)
}

/// Mode of the main display, for the log.
fn main_mode() -> Mode {
    let (w, h, hz) = crate::mac::sck::display_mode(objc2_core_graphics::CGMainDisplayID());
    Mode { w: w as u32, h: h as u32, hz }
}

/// Start the child and wait for its display to be up and seen by ScreenCaptureKit.
fn spawn(mode: Mode, simple: bool) -> Result<Virtual> {
    let exe = std::env::current_exe().context("cannot find moon-server's own path")?;
    let mut child = Command::new(exe)
        .arg(CHILD_ARG)
        .arg(format!("{}x{}@{}", mode.w, mode.h, mode.hz))
        .arg(if simple { "simple" } else { "keep" })
        .arg(super::client_scale().map(|s| ((s * 100.0).round() as u32).to_string()).unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("cannot start the virtual display process")?;
    let stdout = child.stdout.take().context("no output from the virtual display process")?;
    let (tx, rx) = mpsc::channel();
    let (reply_tx, replies) = mpsc::channel();
    std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        let first = lines.next().and_then(|l| l.ok()).unwrap_or_default();
        let _ = tx.send(first);
        // Kept open until the child ends: it answers each `layout` with one line.
        for line in lines.map_while(|l| l.ok()) {
            if reply_tx.send(line).is_err() {
                break;
            }
        }
    });
    let stdin = child.stdin.take();
    let retina = hidpi(mode.w, mode.h, super::client_scale());
    let mut v = Virtual { child, stdin, id: 0, bounds: (0.0, 0.0, 0.0, 0.0), mode, mirror: false, simple, fallback: false, retina, replies };
    let result = (|| {
        let line = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("the virtual display process did not answer"))?;
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["ready", id, x, y, w, h, rest @ ..] => {
                let num = |s: &str| s.parse::<f64>().map_err(|_| anyhow!("unexpected answer: {line}"));
                v.id = id.parse().map_err(|_| anyhow!("unexpected answer: {line}"))?;
                v.bounds = (num(x)?, num(y)?, num(w)?, num(h)?);
                // `fallback`: Simple, but the real displays mirror it instead of going off.
                v.fallback = rest.contains(&"fallback");
                v.mirror = v.fallback;
            }
            ["error", ..] => bail!("{}", line.trim_start_matches("error").trim()),
            _ => bail!("the virtual display process stopped ({})", line.trim()),
        }
        // The capture lists displays through ScreenCaptureKit, which sees it a little later.
        let id = v.id;
        wait_for("ScreenCaptureKit to see the virtual display", || crate::mac::sck::displays().is_ok_and(|d| d.iter().any(|d| d.id == id)))
    })();
    match result {
        Ok(()) => Ok(v),
        Err(e) => {
            stop(v);
            Err(e)
        }
    }
}

/// Close the child's input and wait for it to go (killed after 3 s).
fn stop(mut v: Virtual) {
    drop(v.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match v.child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    warn!("virtual display process {} did not stop: killed", v.child.id());
    let _ = v.child.kill();
    let _ = v.child.wait();
}

/// Remove the virtual display: its process ends and macOS undoes its changes.
fn teardown() {
    if let Some(v) = VIRTUAL.lock().unwrap().take() {
        let simple = v.simple;
        stop(v);
        if simple {
            if let Some(dir) = super::state_dir() {
                super::screens_off::clear(&dir);
            }
        }
    }
}

/// Simple: if the virtual display's process dies on its own (killed), macOS keeps
/// the real displays off; this process switches them back on.
fn watch_child(pid: u32) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        let mut guard = VIRTUAL.lock().unwrap();
        // Stopped by the host, or replaced: nothing to watch any more.
        let Some(v) = guard.as_mut().filter(|v| v.child.id() == pid) else { return };
        if !matches!(v.child.try_wait(), Ok(Some(_))) {
            continue;
        }
        warn!("virtual display process {pid} ended on its own: switching the real displays back on");
        guard.take();
        drop(guard);
        if let Some(dir) = super::state_dir() {
            if startup_cleanup(&super::screens_off::read(&dir)) {
                super::screens_off::clear(&dir);
            }
        }
        return;
    });
}

/// Host start: switch back on the displays a Simple session left off (its host
/// died); macOS normally does it itself when the virtual display's process ends.
pub fn startup_cleanup(off: &[String]) -> bool {
    let ids: Vec<CGDirectDisplayID> = off.iter().filter_map(|s| s.parse().ok()).collect();
    if ids.is_empty() {
        return true;
    }
    match set_enabled(&ids, true, CGConfigureOption::ForSession) {
        Ok(()) => {
            info!("displays {ids:?} switched back on (left off by a host that stopped)");
            true
        }
        Err(e) => {
            warn!("displays {ids:?}: switching them back on: {e:#}");
            false
        }
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// Private CoreGraphics call (used by display utilities such as BetterDisplay):
    /// a display on or off as part of a configuration.
    fn CGSConfigureDisplayEnabled(config: CGDisplayConfigRef, display: CGDirectDisplayID, enabled: bool) -> CGError;
}

/// Switch `ids` on or off in one configuration.
fn set_enabled(ids: &[CGDirectDisplayID], on: bool, option: CGConfigureOption) -> Result<()> {
    configure_with(option, |cfg| {
        for &d in ids {
            check("CGSConfigureDisplayEnabled", unsafe { CGSConfigureDisplayEnabled(cfg, d, on) })?;
        }
        Ok(())
    })
}

/// Child side, Simple: the real displays off (for this process only: macOS puts
/// them back when it ends). Else they mirror the virtual one; Ok(false) then.
fn switch_off_others(id: CGDirectDisplayID) -> Result<(bool, Vec<CGDirectDisplayID>)> {
    let others: Vec<CGDirectDisplayID> = active_displays().into_iter().filter(|&d| d != id).collect();
    if others.is_empty() {
        return Ok((true, others));
    }
    let off = set_enabled(&others, false, CGConfigureOption::ForAppOnly).and_then(|()| wait_for("the real displays to go off", || active_displays().iter().all(|&d| d == id)));
    match off {
        Ok(()) => Ok((true, others)),
        Err(e) => {
            eprintln!("virtual display: cannot switch the real displays off ({e:#}): they mirror it instead");
            let _ = set_enabled(&others, true, CGConfigureOption::ForAppOnly);
            make_main(id, true)?;
            Ok((false, Vec::new()))
        }
    }
}

/// `moon-server --2moon-virtual-display WxH@HZ mirror|keep`: create the display,
/// answer `ready <id> <x> <y> <width> <height>` (or `error <why>`) on standard
/// output, then keep it until standard input closes.
pub fn child_main(spec: &str, layout: &str, scale: &str) -> ! {
    let mirror = layout == "mirror";
    let simple = layout == "simple";
    let scale = scale.parse::<u32>().ok().filter(|&p| p > 0).map(|p| p as f64 / 100.0);
    // The main display before ours: main again when the virtual one stops being it.
    let real_main = objc2_core_graphics::CGMainDisplayID();
    let made = parse_mode(spec).and_then(|m| objc2::rc::autoreleasepool(|_| create(m, mirror, scale)));
    let mut out = std::io::stdout();
    match made {
        Ok(display) => {
            let (off_ok, off) = if simple { switch_off_others(display.id).unwrap_or((false, Vec::new())) } else { (true, Vec::new()) };
            let b = objc2_core_graphics::CGDisplayBounds(display.id);
            let _ = writeln!(out, "ready {} {} {} {} {}{}", display.id, b.origin.x, b.origin.y, b.size.width, b.size.height, if off_ok { "" } else { " fallback" });
            let _ = out.flush();
            // Commands until the host closes its end, or dies:
            // `layout <mirror 0|1> <virtual main 0|1> [id:x:y ...]`, `scale <retina 0|1>`.
            for line in std::io::stdin().lock().lines().map_while(|l| l.ok()) {
                let r = match line.strip_prefix("scale ") {
                    Some(flag) => parse_mode(spec).and_then(|m| {
                        let retina = flag.trim() == "1";
                        objc2::rc::autoreleasepool(|_| apply_mode(&display._object, m, retina))?;
                        // Its size in points follows a moment later.
                        let points = if retina { m.w / 2 } else { m.w } as f64;
                        wait_for("the new scale", || (objc2_core_graphics::CGDisplayBounds(display.id).size.width - points).abs() < 0.5)
                    }),
                    None => parse_layout(&line).and_then(|(m, vm, pos)| relayout(display.id, real_main, m, vm, &pos)),
                };
                let _ = match r {
                    Ok(()) => {
                        let b = objc2_core_graphics::CGDisplayBounds(display.id);
                        writeln!(out, "ok {} {} {} {}", b.origin.x, b.origin.y, b.size.width, b.size.height)
                    }
                    Err(e) => writeln!(out, "error {e:#}"),
                };
                let _ = out.flush();
            }
            if !off.is_empty() {
                let _ = set_enabled(&off, true, CGConfigureOption::ForAppOnly);
            }
            CGRestorePermanentDisplayConfiguration();
            drop(display);
            std::process::exit(0)
        }
        Err(e) => {
            let _ = writeln!(out, "error {e:#}");
            let _ = out.flush();
            std::process::exit(1)
        }
    }
}

/// `layout <mirror> <virtual main> [id:x:y ...]`.
fn parse_layout(line: &str) -> Result<(bool, bool, Vec<(u32, f64, f64)>)> {
    let bad = || anyhow!("bad command '{line}'");
    let mut w = line.split_whitespace();
    if w.next() != Some("layout") {
        return Err(bad());
    }
    let flag = |s: Option<&str>| match s {
        Some("1") => Ok(true),
        Some("0") => Ok(false),
        _ => Err(bad()),
    };
    let (mirror, main) = (flag(w.next())?, flag(w.next())?);
    let pos = w
        .map(|p| {
            let mut f = p.split(':');
            let (id, x, y) = (f.next(), f.next(), f.next());
            Ok((id.and_then(|v| v.parse().ok()).ok_or_else(bad)?, x.and_then(|v| v.parse().ok()).ok_or_else(bad)?, y.and_then(|v| v.parse().ok()).ok_or_else(bad)?))
        })
        .collect::<Result<_>>()?;
    Ok((mirror, main, pos))
}

/// Child side: the real displays mirror the virtual one, or are placed at
/// `positions`; the main display (virtual or the real main one) goes to the origin.
fn relayout(id: CGDirectDisplayID, real_main: CGDirectDisplayID, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<()> {
    let others: Vec<CGDirectDisplayID> = online_displays().into_iter().filter(|&d| d != id).collect();
    if mirror {
        return configure(|cfg| unsafe {
            check("CGConfigureDisplayOrigin", CGConfigureDisplayOrigin(cfg, id, 0, 0))?;
            for &other in &others {
                check("CGConfigureDisplayMirrorOfDisplay", CGConfigureDisplayMirrorOfDisplay(cfg, other, id))?;
            }
            Ok(())
        });
    }
    let pos = |d: CGDirectDisplayID| {
        positions.iter().find(|p| p.0 == d).map(|p| (p.1, p.2)).unwrap_or_else(|| {
            let b = objc2_core_graphics::CGDisplayBounds(d);
            (b.origin.x, b.origin.y)
        })
    };
    let main = if virtual_main || others.is_empty() {
        id
    } else if others.contains(&real_main) {
        real_main
    } else {
        others[0]
    };
    let (mx, my) = pos(main);
    configure(|cfg| unsafe {
        for &d in std::iter::once(&id).chain(&others) {
            if d != id {
                check("CGConfigureDisplayMirrorOfDisplay", CGConfigureDisplayMirrorOfDisplay(cfg, d, objc2_core_graphics::kCGNullDirectDisplay))?;
            }
            let (x, y) = pos(d);
            check("CGConfigureDisplayOrigin", CGConfigureDisplayOrigin(cfg, d, (x - mx).round() as i32, (y - my).round() as i32))?;
        }
        Ok(())
    })
}

/// Displays connected, mirrored ones included.
fn online_displays() -> Vec<CGDirectDisplayID> {
    let mut ids = [0; 32];
    let mut n = 0;
    unsafe { objc2_core_graphics::CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    ids[..(n as usize).min(ids.len())].to_vec()
}

/// The real displays (the 2moon one left out) and the main one's mode in pixels.
pub fn physical_screens() -> Result<super::PhysicalScreens> {
    let virt = virtual_display().map(|v| v.0);
    let real: Vec<CGDirectDisplayID> = online_displays().into_iter().filter(|d| Some(*d) != virt).collect();
    let main = real.iter().copied().find(|d| objc2_core_graphics::CGDisplayIsMain(*d)).or(real.first().copied());
    let main = main.map(|d| {
        let (w, h, hz) = crate::mac::sck::display_mode(d);
        Mode { w: w as u32, h: h as u32, hz }
    });
    Ok(super::PhysicalScreens { count: real.len() as u32, main })
}

/// Host side: the displays and how they are laid out, for the client's menu.
pub fn layout() -> super::Layout {
    let guard = VIRTUAL.lock().unwrap();
    let Some(v) = guard.as_ref() else {
        return super::Layout { reason: "Pas d'écran virtuel dans cette session : activez « Résolution native » dans le panneau de l'hôte.".into(), ..Default::default() };
    };
    let mut n = 0;
    let names = screen_names();
    let screens = online_displays()
        .into_iter()
        .map(|d| {
            let b = objc2_core_graphics::CGDisplayBounds(d);
            let is_virtual = d == v.id;
            let name = if is_virtual {
                format!("Écran virtuel 2moon · {}×{}", v.mode.w, v.mode.h)
            } else if let Some((_, name)) = names.iter().find(|(id, _)| *id == d) {
                name.clone()
            } else if objc2_core_graphics::CGDisplayIsBuiltin(d) {
                "Écran intégré".to_string()
            } else {
                n += 1;
                format!("Écran {n}")
            };
            super::Screen { id: d, name, is_virtual, main: objc2_core_graphics::CGDisplayIsMain(d), x: b.origin.x, y: b.origin.y, w: b.size.width, h: b.size.height }
        })
        .collect();
    // macOS lays out a virtual display in pixels or, Retina, in points of two pixels.
    let scales = if v.mode.w.is_multiple_of(2) && v.mode.h.is_multiple_of(2) { vec![100, 200] } else { Vec::new() };
    super::Layout { supported: true, reason: String::new(), mirror: v.mirror, virtual_main: objc2_core_graphics::CGDisplayIsMain(v.id), screens, scale: if v.retina { 200 } else { 100 }, scales, hdr: String::new(), ..Default::default()  }
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

/// The names macOS gives the displays (« MacBook Air Display », « DELL U2720Q »…),
/// by display id. Mirrored displays but the first of their set are not listed.
fn screen_names() -> Vec<(CGDirectDisplayID, String)> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(cls) = AnyClass::get(c"NSScreen") else { return Vec::new() };
        let screens: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = msg_send![cls, screens];
        let Some(screens) = screens else { return Vec::new() };
        let key = objc2_foundation::NSString::from_str("NSScreenNumber");
        let mut out = Vec::new();
        for screen in screens.iter() {
            let has_name: bool = msg_send![&*screen, respondsToSelector: sel!(localizedName)];
            if !has_name {
                continue;
            }
            let desc: Option<Retained<AnyObject>> = msg_send![&*screen, deviceDescription];
            let Some(desc) = desc else { continue };
            let num: Option<Retained<AnyObject>> = msg_send![&*desc, objectForKey: &*key];
            let Some(num) = num else { continue };
            let id: c_uint = msg_send![&*num, unsignedIntValue];
            let name: Option<Retained<objc2_foundation::NSString>> = msg_send![&*screen, localizedName];
            if let Some(name) = name {
                out.push((id, name.to_string()));
            }
        }
        out
    })
}

/// Host side: Retina (200 %) or not (100 %) for the virtual display; same pixels.
pub fn set_scale(percent: u32) -> Result<()> {
    let mut guard = VIRTUAL.lock().unwrap();
    let v = guard.as_mut().context("no virtual display in this session")?;
    let retina = percent >= 150;
    anyhow::ensure!(!retina || (v.mode.w.is_multiple_of(2) && v.mode.h.is_multiple_of(2)), "Retina needs an even size");
    while v.replies.try_recv().is_ok() {}
    let stdin = v.stdin.as_mut().context("the virtual display process is stopping")?;
    writeln!(stdin, "scale {}", retina as u8).and_then(|_| stdin.flush()).context("the virtual display process is gone")?;
    let line = v.replies.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("the virtual display process did not answer"))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        ["ok", x, y, w, h] => {
            let num = |s: &str| s.parse::<f64>().map_err(|_| anyhow!("unexpected answer: {line}"));
            v.bounds = (num(x)?, num(y)?, num(w)?, num(h)?);
            v.retina = retina;
            *crate::mac::capture::CAPTURED_RECT.lock().unwrap() = Some(v.bounds);
            info!("display menu: virtual display {}, at {:?}", if retina { "Retina (200 %)" } else { "100 %" }, v.bounds);
            Ok(())
        }
        ["error", ..] => bail!("{}", line.trim_start_matches("error").trim()),
        _ => bail!("unexpected answer: {line}"),
    }
}

/// Host side: ask the child to change the layout, then follow the virtual
/// display's new place (capture rectangle, absolute pointer).
pub fn set_layout(mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<()> {
    let mut guard = VIRTUAL.lock().unwrap();
    let v = guard.as_mut().context("no virtual display in this session")?;
    while v.replies.try_recv().is_ok() {}
    let mut cmd = format!("layout {} {}", mirror as u8, virtual_main as u8);
    for (id, x, y) in positions {
        cmd.push_str(&format!(" {id}:{}:{}", x.round(), y.round()));
    }
    let stdin = v.stdin.as_mut().context("the virtual display process is stopping")?;
    writeln!(stdin, "{cmd}").and_then(|_| stdin.flush()).context("the virtual display process is gone")?;
    let line = v.replies.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("the virtual display process did not answer"))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        ["ok", x, y, w, h] => {
            let num = |s: &str| s.parse::<f64>().map_err(|_| anyhow!("unexpected answer: {line}"));
            v.bounds = (num(x)?, num(y)?, num(w)?, num(h)?);
            v.mirror = mirror;
            *crate::mac::capture::CAPTURED_RECT.lock().unwrap() = Some(v.bounds);
            info!("display layout: mirror {mirror}, virtual display main {virtual_main}, virtual display at {:?}", v.bounds);
            Ok(())
        }
        ["error", ..] => bail!("{}", line.trim_start_matches("error").trim()),
        _ => bail!("unexpected answer: {line}"),
    }
}

fn parse_mode(spec: &str) -> Result<Mode> {
    let bad = || anyhow!("bad mode '{spec}' (expected WIDTHxHEIGHT@HZ)");
    let (size, hz) = spec.split_once('@').ok_or_else(bad)?;
    let (w, h) = size.split_once('x').ok_or_else(bad)?;
    Ok(Mode { w: w.parse().map_err(|_| bad())?, h: h.parse().map_err(|_| bad())?, hz: hz.parse().map_err(|_| bad())? })
}

/// Child side: a virtual display, removed when this is dropped.
struct Display {
    _object: Retained<AnyObject>,
    _queue: DispatchRetained<DispatchQueue>,
    id: CGDirectDisplayID,
}

fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name).ok_or_else(|| anyhow!("{} is missing (macOS 11 or later needed)", name.to_string_lossy()))
}

/// Child side: create the display and make it the main one; it lives as long as
/// the returned object.
fn create(mode: Mode, mirror: bool, scale: Option<f64>) -> Result<Display> {
    let (w, h) = (mode.w, mode.h);
    let retina = hidpi(w, h, scale);
    let queue = DispatchQueue::new("moon.virtual-display", DispatchQueueAttr::SERIAL);
    let display = unsafe {
        let desc: Retained<AnyObject> = msg_send![class(c"CGVirtualDisplayDescriptor")?, new];
        // Callbacks (display removed) come on this queue.
        let q = &*queue as *const DispatchQueue as *mut AnyObject;
        let has_queue: bool = msg_send![&*desc, respondsToSelector: sel!(setQueue:)];
        if has_queue {
            let _: () = msg_send![&*desc, setQueue: q];
        } else {
            let _: () = msg_send![&*desc, setDispatchQueue: q];
        }
        let _: () = msg_send![&*desc, setName: &*objc2_foundation::NSString::from_str(VIRTUAL_NAME)];
        let _: () = msg_send![&*desc, setMaxPixelsWide: w as c_uint];
        let _: () = msg_send![&*desc, setMaxPixelsHigh: h as c_uint];
        // Physical size: 110 dpi, or 220 in Retina, like Apple's own screens.
        let ppi = if retina { 220.0 } else { 110.0 };
        let _: () = msg_send![&*desc, setSizeInMillimeters: CGSize { width: w as f64 / ppi * 25.4, height: h as f64 / ppi * 25.4 }];
        // Same identity every time: macOS keeps its settings for this display.
        let _: () = msg_send![&*desc, setVendorID: 0x2a2a as c_uint];
        let _: () = msg_send![&*desc, setProductID: 0x0001 as c_uint];
        let _: () = msg_send![&*desc, setSerialNum: 0x0001 as c_uint];

        let alloc: Allocated<AnyObject> = msg_send![class(c"CGVirtualDisplay")?, alloc];
        let display: Option<Retained<AnyObject>> = msg_send![alloc, initWithDescriptor: &*desc];
        let display = display.context("the virtual display was refused")?;

        apply_mode(&display, mode, retina)?;
        display
    };
    let id: CGDirectDisplayID = unsafe { msg_send![&*display, displayID] };
    let v = Display { _object: display, _queue: queue, id };

    let ready = (|| {
        wait_for("the virtual display to come up", || active_displays().contains(&id))?;
        make_main(id, mirror)
    })();
    if let Err(e) = ready {
        CGRestorePermanentDisplayConfiguration();
        return Err(e);
    }
    // Its mode reads 0x0 for a moment after the configuration.
    let size = || {
        let (pw, ph, _) = crate::mac::sck::display_mode(id);
        (pw as u32, ph as u32)
    };
    if wait_for("the virtual display's mode", || size() == (w, h)).is_err() {
        let (pw, ph) = size();
        eprintln!("virtual display is {pw}x{ph} instead of {w}x{h}: the picture will be scaled");
    }
    Ok(v)
}

/// Child side: the display's only mode, in Retina (points of two pixels) or not.
fn apply_mode(display: &AnyObject, mode: Mode, retina: bool) -> Result<()> {
    let (w, h) = (mode.w, mode.h);
    // In Retina, modes are in points: half the pixels.
    let (mw, mh) = if retina { (w / 2, h / 2) } else { (w, h) };
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class(c"CGVirtualDisplayMode")?, alloc];
        let m: Retained<AnyObject> = msg_send![alloc, initWithWidth: mw as c_uint, height: mh as c_uint, refreshRate: mode.hz];
        let settings: Retained<AnyObject> = msg_send![class(c"CGVirtualDisplaySettings")?, new];
        let _: () = msg_send![&*settings, setHiDPI: retina as c_uint];
        let _: () = msg_send![&*settings, setModes: &*objc2_foundation::NSArray::from_retained_slice(&[m])];
        let ok: bool = msg_send![display, applySettings: &*settings];
        if !ok {
            bail!("mode {mode} refused");
        }
    }
    Ok(())
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ok() {
        if Instant::now() >= deadline {
            bail!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn active_displays() -> Vec<CGDirectDisplayID> {
    let mut ids = [0; 32];
    let mut n = 0;
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    ids[..(n as usize).min(ids.len())].to_vec()
}

fn check(what: &str, e: CGError) -> Result<()> {
    if e != CGError::Success {
        bail!("{what} failed ({})", e.0);
    }
    Ok(())
}

/// Run one display configuration, applied for this process only.
fn configure(f: impl FnOnce(CGDisplayConfigRef) -> Result<()>) -> Result<()> {
    configure_with(CGConfigureOption::ForAppOnly, f)
}

fn configure_with(option: CGConfigureOption, f: impl FnOnce(CGDisplayConfigRef) -> Result<()>) -> Result<()> {
    let mut cfg: CGDisplayConfigRef = std::ptr::null_mut();
    check("CGBeginDisplayConfiguration", unsafe { CGBeginDisplayConfiguration(&mut cfg) })?;
    if let Err(e) = f(cfg) {
        unsafe { CGCancelDisplayConfiguration(cfg) };
        return Err(e);
    }
    check("CGCompleteDisplayConfiguration", unsafe { CGCompleteDisplayConfiguration(cfg, option) })
}

/// The virtual display at the origin (so main: menu bar, Dock, new windows). The
/// real displays either mirror it, or keep their mode and their arrangement, to
/// its right.
fn make_main(id: CGDirectDisplayID, mirror: bool) -> Result<()> {
    let others: Vec<CGDirectDisplayID> = active_displays().into_iter().filter(|&d| d != id).collect();
    let width = objc2_core_graphics::CGDisplayBounds(id).size.width;
    let bounds: Vec<_> = others.iter().map(|&d| objc2_core_graphics::CGDisplayBounds(d)).collect();
    let left = bounds.iter().map(|b| b.origin.x).fold(f64::INFINITY, f64::min);
    let top = bounds.iter().map(|b| b.origin.y).fold(f64::INFINITY, f64::min);
    configure(|cfg| unsafe {
        check("CGConfigureDisplayOrigin", CGConfigureDisplayOrigin(cfg, id, 0, 0))?;
        for (&other, b) in others.iter().zip(&bounds) {
            let r = if mirror {
                check("CGConfigureDisplayMirrorOfDisplay", CGConfigureDisplayMirrorOfDisplay(cfg, other, id))
            } else {
                let (x, y) = (width + b.origin.x - left, b.origin.y - top);
                check("CGConfigureDisplayOrigin", CGConfigureDisplayOrigin(cfg, other, x.round() as i32, y.round() as i32))
            };
            // The child has no log of its own: its error output goes to the host's.
            if let Err(e) = r {
                eprintln!("virtual display: display {other}: {e:#}");
            }
        }
        Ok(())
    })
}

/// No virtual display: give the captured real display a mode of the client's size.
fn physical(want: &str, w: u32, h: u32, fps: u32) -> Result<Option<Changed>> {
    // The display the capture picks: the n-th one ScreenCaptureKit lists, else the main one.
    let displays = crate::mac::sck::displays()?;
    let main = objc2_core_graphics::CGMainDisplayID();
    let id = match want.trim().parse::<usize>() {
        Ok(n) if n >= 1 => displays.get(n - 1).map(|d| d.id),
        _ => Some(main),
    }
    .ok_or_else(|| anyhow!("no display '{want}'"))?;

    let current = CGDisplayCopyDisplayMode(id);
    let (cw, ch, chz) = (CGDisplayMode::pixel_width(current.as_deref()), CGDisplayMode::pixel_height(current.as_deref()), CGDisplayMode::refresh_rate(current.as_deref()));
    let from = Mode { w: cw as u32, h: ch as u32, hz: chz };

    // Every mode, Retina ones included; keep those with the right point size.
    let modes = unsafe {
        let opts = CFDictionary::from_slices(&[kCGDisplayShowDuplicateLowResolutionModes], &[CFBoolean::new(true)]);
        CGDisplayCopyAllDisplayModes(id, Some(opts.as_opaque())).context("no display mode list")?
    };
    let retina = hidpi(w, h, super::client_scale());
    let (pw, ph) = if retina { (w / 2, h / 2) } else { (w, h) };
    let mut list: Vec<(Mode, usize)> = Vec::new();
    for i in 0..modes.count() {
        let m = unsafe { &*(modes.value_at_index(i) as *const CGDisplayMode) };
        let m = Some(m);
        if !CGDisplayMode::is_usable_for_desktop_gui(m) || (CGDisplayMode::width(m) as u32, CGDisplayMode::height(m) as u32) != (pw, ph) {
            continue;
        }
        // Some built-in screens report 0 Hz: count it as 60.
        let hz = match CGDisplayMode::refresh_rate(m) {
            r if r > 0.0 => r,
            _ => 60.0,
        };
        list.push((Mode { w: CGDisplayMode::pixel_width(m) as u32, h: CGDisplayMode::pixel_height(m) as u32, hz }, i as usize));
    }
    let Some((to, index)) = closest(&list, w, h, fps) else {
        info!("display {id} has no {w}x{h} mode: the picture is scaled");
        return Ok(None);
    };
    if same(from, to) {
        return Ok(None);
    }
    configure(|cfg| unsafe {
        let m = NonNull::new(modes.value_at_index(index as isize) as *mut CGDisplayMode).context("no mode")?;
        check("CGConfigureDisplayWithDisplayMode", CGConfigureDisplayWithDisplayMode(cfg, id, Some(m.as_ref()), None))
    })?;
    Ok(Some(Changed {
        output: format!("display {id}"),
        from,
        to,
        restore: Box::new(|| {
            CGRestorePermanentDisplayConfiguration();
            Ok(())
        }),
    }))
}
