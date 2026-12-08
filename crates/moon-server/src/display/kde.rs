//! KDE Plasma (KWin): `kscreen-doctor`. A custom mode is added once per new
//! resolution (KWin keeps them), then selected. Virtual outputs (krfb-virtualmonitor)
//! accept any mode; real monitors may refuse modes they cannot display.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{run, same, Changed, Mode};

fn outputs() -> Result<Vec<Value>> {
    let v: Value = serde_json::from_str(&run("kscreen-doctor", &["-j"])?).context("kscreen-doctor -j: unexpected output")?;
    Ok(v["outputs"].as_array().cloned().unwrap_or_default())
}

fn modes(o: &Value) -> Vec<(Mode, String)> {
    o["modes"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .filter_map(|m| {
                    let mode = Mode { w: m["size"]["width"].as_u64()? as u32, h: m["size"]["height"].as_u64()? as u32, hz: m["refreshRate"].as_f64()? };
                    Some((mode, m["id"].as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// An exact mode (refresh rounded to the Hz).
fn exact(o: &Value, w: u32, h: u32, fps: u32) -> Option<(Mode, String)> {
    modes(o).into_iter().find(|(m, _)| m.w == w && m.h == h && m.hz.round() as u32 == fps)
}

fn set(output: &str, id: &str) -> Result<()> {
    run("kscreen-doctor", &[&format!("output.{output}.mode.{id}")])?;
    // The capture must start once KWin has switched.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if outputs()?.iter().any(|o| o["name"].as_str() == Some(output) && o["currentModeId"].as_str() == Some(id)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

pub fn apply(want: &str, w: u32, h: u32, fps: u32) -> Result<Option<Changed>> {
    let os = outputs()?;
    let o = os
        .iter()
        .filter(|o| o["enabled"].as_bool() == Some(true))
        .find(|o| want.is_empty() || o["name"].as_str().is_some_and(|n| n.contains(want)))
        .with_context(|| format!("no enabled output matching '{want}'"))?;
    let name = o["name"].as_str().unwrap_or_default().to_string();
    let cur_id = o["currentModeId"].as_str().unwrap_or_default().to_string();
    let from = modes(o).into_iter().find(|(_, id)| *id == cur_id).map(|(m, _)| m).context("no current mode")?;
    let (to, id) = match exact(o, w, h, fps) {
        Some(m) => m,
        None => {
            run("kscreen-doctor", &[&format!("output.{name}.addCustomMode.{w}.{h}.{}.full", fps * 1000)])?;
            let os = outputs()?;
            let o = os.iter().find(|o| o["name"].as_str() == Some(&name)).context("output disappeared")?;
            exact(o, w, h, fps).with_context(|| format!("'{name}' does not accept {w}x{h}@{fps}"))?
        }
    };
    if id == cur_id || same(from, to) {
        return Ok(None);
    }
    set(&name, &id)?;
    let output = name.clone();
    Ok(Some(Changed { output, from, to, restore: Box::new(move || set(&name, &cur_id)) }))
}

/// KWin creates its virtual outputs at 60 Hz whatever the stream asks: give the
/// session's one (the enabled output not in `before`) a custom mode at `fps`.
pub fn set_virtual_rate(before: &[String], fps: u32) -> Result<()> {
    let t0 = Instant::now();
    let (name, size) = loop {
        let os = outputs()?;
        let new = os.iter().find(|o| o["enabled"].as_bool() == Some(true) && o["name"].as_str().is_some_and(|n| !before.iter().any(|b| b == n)));
        if let Some(o) = new {
            let cur = o["currentModeId"].as_str().unwrap_or_default();
            if let Some((m, _)) = modes(o).into_iter().find(|(_, id)| id == cur) {
                break (o["name"].as_str().unwrap_or_default().to_string(), m);
            }
        }
        anyhow::ensure!(t0.elapsed() < Duration::from_secs(5), "the virtual output did not show up in kscreen-doctor");
        std::thread::sleep(Duration::from_millis(100));
    };
    if size.hz.round() as u32 == fps {
        return Ok(());
    }
    // The output goes away with the session: nothing to restore.
    if let Some(c) = apply(&name, size.w, size.h, fps)? {
        tracing::info!("virtual output {name}: {} -> {}", c.from, c.to);
    }
    Ok(())
}

/// Names of the outputs KWin knows now.
pub fn names() -> Result<Vec<String>> {
    Ok(outputs()?.iter().filter_map(|o| o["name"].as_str().map(String::from)).collect())
}

/// Make the enabled output that is not in `before` (the session's virtual output)
/// the primary one, at the top left, the others to its right as they were.
/// Returns its area as fractions of the desktop, for the absolute pointer.
pub fn place_new_first(before: &[String]) -> Result<((f64, f64, f64, f64), String)> {
    let t0 = Instant::now();
    let os = loop {
        let os = outputs()?;
        if os.iter().any(|o| o["enabled"].as_bool() == Some(true) && o["name"].as_str().is_some_and(|n| !before.iter().any(|b| b == n))) {
            break os;
        }
        anyhow::ensure!(t0.elapsed() < Duration::from_secs(5), "the virtual output did not show up in kscreen-doctor");
        std::thread::sleep(Duration::from_millis(100));
    };
    let size = logical_size;
    let enabled: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true)).collect();
    let virt = *enabled.iter().find(|o| o["name"].as_str().is_some_and(|n| !before.iter().any(|b| b == n))).unwrap();
    let vname = virt["name"].as_str().unwrap_or_default().to_string();
    let (vw, vh) = size(virt);
    let others: Vec<&&Value> = enabled.iter().filter(|o| o["name"].as_str() != Some(&vname)).collect();
    let (minx, miny) = (others.iter().map(|o| pos(o).0).min().unwrap_or(0), others.iter().map(|o| pos(o).1).min().unwrap_or(0));
    let mut args = vec![format!("output.{vname}.position.0,0")];
    let (mut right, mut bottom) = (vw, vh);
    for o in &others {
        let (x, y) = pos(o);
        let (nx, ny) = (x - minx + vw, y - miny);
        let (w, h) = size(o);
        right = right.max(nx + w);
        bottom = bottom.max(ny + h);
        args.push(format!("output.{}.position.{nx},{ny}", o["name"].as_str().unwrap_or_default()));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run("kscreen-doctor", &refs)?;
    // Plasma 6 orders outputs by priority; Plasma 5 has a primary output.
    if run("kscreen-doctor", &[&format!("output.{vname}.priority.1")]).is_err() {
        run("kscreen-doctor", &[&format!("output.{vname}.primary")])?;
    }
    Ok(((0.0, 0.0, vw as f64 / right.max(1) as f64, vh as f64 / bottom.max(1) as f64), vname))
}

/// Logical size: the mode's size divided by the scale, turned if rotated.
fn logical_size(o: &Value) -> (i64, i64) {
    let scale = o["scale"].as_f64().unwrap_or(1.0).max(0.1);
    let cur = o["currentModeId"].as_str().unwrap_or_default();
    let m = modes(o).into_iter().find(|(_, id)| id == cur).map(|(m, _)| m).unwrap_or(Mode { w: 0, h: 0, hz: 0.0 });
    let (w, h) = ((m.w as f64 / scale).round() as i64, (m.h as f64 / scale).round() as i64);
    // Rotation 2 and 8: left and right.
    if matches!(o["rotation"].as_u64(), Some(2) | Some(8)) { (h, w) } else { (w, h) }
}

fn pos(o: &Value) -> (i64, i64) {
    (o["pos"]["x"].as_i64().unwrap_or(0), o["pos"]["y"].as_i64().unwrap_or(0))
}

fn is_main(o: &Value) -> bool {
    o["priority"].as_u64() == Some(1) || o["primary"].as_bool() == Some(true)
}

/// The enabled outputs (`virt`, the session's virtual one, left out) and the main
/// one's mode in pixels, turned if rotated.
pub fn physical(virt: Option<&str>) -> Result<super::PhysicalScreens> {
    let os = outputs()?;
    let real: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true) && o["name"].as_str() != virt).collect();
    let main = real.iter().find(|o| is_main(o)).or(real.first()).and_then(|o| {
        let cur = o["currentModeId"].as_str()?;
        let m = modes(o).into_iter().find(|(_, id)| id == cur)?.0;
        Some(if matches!(o["rotation"].as_u64(), Some(2) | Some(8)) { Mode { w: m.h, h: m.w, hz: m.hz } } else { m })
    });
    Ok(super::PhysicalScreens { count: real.len() as u32, main })
}

/// Simple: switch off every enabled output but `virt`; returns those switched off.
pub fn only_virtual(virt: &str) -> Result<Vec<String>> {
    let names: Vec<String> = outputs()?.iter().filter(|o| o["enabled"].as_bool() == Some(true) && o["name"].as_str() != Some(virt)).filter_map(|o| o["name"].as_str().map(String::from)).collect();
    switch(&names, "disable")?;
    Ok(names)
}

/// Switch `names` back on.
pub fn enable(names: &[String]) -> Result<()> {
    switch(names, "enable")
}

fn switch(names: &[String], what: &str) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let args: Vec<String> = names.iter().map(|n| format!("output.{n}.{what}")).collect();
    run("kscreen-doctor", &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(())
}

/// Scales the outputs had before the menu mirrored them (KDE mirrors by giving
/// every output the virtual one's logical size, at the same place).
static SCALES: std::sync::Mutex<Vec<(String, f64)>> = std::sync::Mutex::new(Vec::new());

/// The outputs for the display menu; `virt` is the session's virtual output.
pub fn layout(virt: &str) -> Result<super::Layout> {
    let os = outputs()?;
    let enabled: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true)).collect();
    let v = enabled.iter().find(|o| o["name"].as_str() == Some(virt)).context("the virtual output is gone")?;
    let vpos = pos(v);
    let mut screens = Vec::new();
    for o in &enabled {
        let name = o["name"].as_str().unwrap_or_default();
        let (w, h) = logical_size(o);
        let (x, y) = pos(o);
        screens.push(super::Screen { id: o["id"].as_u64().unwrap_or(0) as u32, name: name.to_string(), is_virtual: name == virt, main: is_main(o), x: x as f64, y: y as f64, w: w as f64, h: h as f64 });
    }
    let mirror = enabled.len() > 1 && enabled.iter().all(|o| pos(o) == vpos);
    let scale = (v["scale"].as_f64().unwrap_or(1.0) * 100.0).round() as u32;
    // kscreen-doctor writes "hdr" only for outputs that can do HDR.
    let hdr = super::hdr_word(v.get("hdr").is_some(), v["hdr"].as_bool() == Some(true));
    Ok(super::Layout { supported: true, reason: String::new(), mirror, virtual_main: is_main(v), screens, scale, scales: super::KDE_SCALES.to_vec(), hdr, ..Default::default()  })
}

/// The virtual output's scale (1.0 = 100 %).
pub fn set_scale(virt: &str, scale: f64) -> Result<()> {
    run("kscreen-doctor", &[&format!("output.{virt}.scale.{scale}")]).map(|_| ())
}

/// Mirror, or place each output (`(id, x, y)`) with the main one at the origin.
/// Returns the virtual output's area as fractions of the desktop.
pub fn set_layout(virt: &str, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<(f64, f64, f64, f64)> {
    let os = outputs()?;
    let enabled: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true)).collect();
    let v = *enabled.iter().find(|o| o["name"].as_str() == Some(virt)).context("the virtual output is gone")?;
    let (vw, vh) = logical_size(v);
    let name = |o: &Value| o["name"].as_str().unwrap_or_default().to_string();
    let mut args: Vec<String> = Vec::new();
    if mirror {
        let mut saved = SCALES.lock().unwrap();
        args.push(format!("output.{virt}.position.0,0"));
        for o in enabled.iter().filter(|o| name(o) != virt) {
            if !saved.iter().any(|(n, _)| *n == name(o)) {
                saved.push((name(o), o["scale"].as_f64().unwrap_or(1.0)));
            }
            // Same logical width as the virtual output, at the same place.
            let cur = o["currentModeId"].as_str().unwrap_or_default();
            let mw = modes(o).into_iter().find(|(_, id)| id == cur).map(|(m, _)| m.w).unwrap_or(vw as u32);
            let scale = (mw as f64 / vw.max(1) as f64 * 100.0).round() / 100.0;
            args.push(format!("output.{}.scale.{scale}", name(o)));
            args.push(format!("output.{}.position.0,0", name(o)));
        }
    } else {
        // Back to their own scale first: their size depends on it.
        for (n, scale) in SCALES.lock().unwrap().drain(..) {
            if enabled.iter().any(|o| name(o) == n) {
                run("kscreen-doctor", &[&format!("output.{n}.scale.{scale}")])?;
            }
        }
        let os = outputs()?;
        let enabled: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true)).collect();
        let at = |o: &Value| positions.iter().find(|p| Some(p.0 as u64) == o["id"].as_u64()).map(|p| (p.1.round() as i64, p.2.round() as i64)).unwrap_or_else(|| pos(o));
        let main = if virtual_main { enabled.iter().find(|o| name(o) == virt) } else { enabled.iter().find(|o| name(o) != virt && is_main(o)).or(enabled.iter().find(|o| name(o) != virt)) };
        let (mx, my) = main.map(|o| at(o)).unwrap_or((0, 0));
        for o in &enabled {
            let (x, y) = at(o);
            args.push(format!("output.{}.position.{},{}", name(o), x - mx, y - my));
        }
        if let Some(m) = main {
            let m = name(m);
            if run("kscreen-doctor", &[&format!("output.{m}.priority.1")]).is_err() {
                run("kscreen-doctor", &[&format!("output.{m}.primary")])?;
            }
        }
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run("kscreen-doctor", &refs)?;
    if mirror {
        let _ = run("kscreen-doctor", &[&format!("output.{virt}.priority.1")]);
    }
    // The virtual output's share of the desktop, as it is now.
    let os = outputs()?;
    let enabled: Vec<&Value> = os.iter().filter(|o| o["enabled"].as_bool() == Some(true)).collect();
    let rect = |o: &Value| {
        let ((x, y), (w, h)) = (pos(o), logical_size(o));
        (x, y, x + w, y + h)
    };
    let (l, t) = (enabled.iter().map(|o| rect(o).0).min().unwrap_or(0), enabled.iter().map(|o| rect(o).1).min().unwrap_or(0));
    let (r, b) = (enabled.iter().map(|o| rect(o).2).max().unwrap_or(vw), enabled.iter().map(|o| rect(o).3).max().unwrap_or(vh));
    let v = enabled.iter().find(|o| name(o) == virt).map(|o| rect(o)).unwrap_or((0, 0, vw, vh));
    let (bw, bh) = ((r - l).max(1) as f64, (b - t).max(1) as f64);
    Ok(((v.0 - l) as f64 / bw, (v.1 - t) as f64 / bh, (v.2 - v.0) as f64 / bw, (v.3 - v.1) as f64 / bh))
}
