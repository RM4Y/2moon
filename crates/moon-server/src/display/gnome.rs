//! GNOME (Mutter): the `org.gnome.Mutter.DisplayConfig` D-Bus API, as GNOME
//! Settings uses it. Only modes the display offers can be chosen; the change is
//! "temporary" (not saved to monitors.xml, no confirmation dialog).

use std::collections::HashMap;

use anyhow::{Context, Result};
use ashpd::zbus;
use ashpd::wire::{OwnedVariant, Variant};

use super::{closest, same, Changed, Mode};

const DEST: &str = "org.gnome.Mutter.DisplayConfig";
const PATH: &str = "/org/gnome/Mutter/DisplayConfig";

type Props = HashMap<String, OwnedVariant>;
/// (connector, vendor, product, serial)
type MonitorId = (String, String, String, String);
/// (id, width, height, refresh, preferred scale, supported scales, properties)
type MonitorMode = (String, i32, i32, f64, f64, Vec<f64>, Props);
type Monitor = (MonitorId, Vec<MonitorMode>, Props);
/// (x, y, scale, transform, primary, monitors, properties)
type Logical = (i32, i32, f64, u32, bool, Vec<MonitorId>, Props);
type State = (u32, Vec<Monitor>, Vec<Logical>, Props);
/// Configuration sent back: (x, y, scale, transform, primary, [(connector, mode id, properties)]).
type LogicalConfig = (i32, i32, f64, u32, bool, Vec<(String, String, Props)>);

fn flag(p: &Props, k: &str) -> bool {
    p.get(k).is_some_and(|v| matches!(**v, Variant::Bool(true)))
}

fn block<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => tokio::task::block_in_place(|| h.block_on(f)),
        Err(_) => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(f),
    }
}

async fn state(c: &zbus::Connection) -> Result<State> {
    let m = c.call_method(Some(DEST), PATH, Some(DEST), "GetCurrentState", &()).await.context("GNOME display settings (Mutter DisplayConfig) unavailable")?;
    Ok(m.body().deserialize::<State>()?)
}

fn current_mode(m: &Monitor) -> Option<&MonitorMode> {
    m.1.iter().find(|x| flag(&x.6, "is-current"))
}

/// Apply the current layout with `connector` switched to `mode_id`.
async fn set(c: &zbus::Connection, connector: &str, mode_id: &str) -> Result<()> {
    let (serial, monitors, logical, _) = state(c).await?;
    let mut config: Vec<LogicalConfig> = Vec::new();
    for (x, y, mut scale, transform, primary, ids, _) in logical {
        let mut mons = Vec::new();
        for id in ids {
            let Some(mon) = monitors.iter().find(|m| m.0 == id) else { continue };
            let mode = if id.0 == connector {
                let mm = mon.1.iter().find(|m| m.0 == mode_id).context("mode not offered")?;
                // The scale must be one the new mode supports.
                if !mm.5.iter().any(|s| (s - scale).abs() < 1e-6) {
                    scale = mm.4;
                }
                mode_id.to_string()
            } else {
                current_mode(mon).map(|m| m.0.clone()).context("monitor without a current mode")?
            };
            mons.push((id.0.clone(), mode, Props::new()));
        }
        config.push((x, y, scale, transform, primary, mons));
    }
    // Method 1: temporary.
    c.call_method(Some(DEST), PATH, Some(DEST), "ApplyMonitorsConfig", &(serial, 1u32, config, Props::new())).await.context("Mutter refused the configuration")?;
    Ok(())
}

pub fn apply(want: &str, w: u32, h: u32, fps: u32) -> Result<Option<Changed>> {
    block(async move {
        let c = zbus::Connection::session().await?;
        let (_, monitors, logical, _) = state(&c).await?;
        // Default: the primary monitor (what the screen-cast portal usually offers first).
        let primary: Option<String> = logical.iter().find(|l| l.4).and_then(|l| l.5.first()).map(|id| id.0.clone());
        let mon = monitors
            .iter()
            .filter(|m| current_mode(m).is_some())
            .find(|m| if want.is_empty() { primary.as_deref().map(|p| m.0 .0 == p).unwrap_or(true) } else { m.0 .0.contains(want) })
            .with_context(|| format!("no active monitor matching '{want}'"))?;
        let connector = mon.0 .0.clone();
        let cur = current_mode(mon).unwrap();
        let mode = |m: &MonitorMode| Mode { w: m.1 as u32, h: m.2 as u32, hz: m.3 };
        let from = mode(cur);
        let from_id = cur.0.clone();
        let offered: Vec<(Mode, String)> = mon.1.iter().map(|m| (mode(m), m.0.clone())).collect();
        let Some((to, to_id)) = closest(&offered, w, h, fps) else {
            anyhow::bail!("'{connector}' has no {w}x{h} mode (GNOME only offers the display's own modes)");
        };
        if same(from, to) || to_id == from_id {
            return Ok(None);
        }
        set(&c, &connector, &to_id).await?;
        let output = connector.clone();
        let restore: super::Restore = Box::new(move || {
            block(async move {
                let c = zbus::Connection::session().await?;
                set(&c, &connector, &from_id).await
            })
        });
        Ok(Some(Changed { output, from, to, restore }))
    })
}

/// Connectors of the monitors GNOME knows now.
pub fn connectors() -> Result<Vec<String>> {
    block(async {
        let c = zbus::Connection::session().await?;
        Ok(state(&c).await?.1.into_iter().map(|m| m.0 .0).collect())
    })
}

/// Make the monitor that is not in `before` (the session's virtual monitor) the
/// primary one, at the top left, the others to its right as they were. Returns
/// its area as fractions of the desktop, for the absolute pointer.
pub fn place_new_first(before: &[String]) -> Result<((f64, f64, f64, f64), String)> {
    block(async move {
        let c = zbus::Connection::session().await?;
        // It appears once the capture has set its size.
        let t0 = std::time::Instant::now();
        let (serial, monitors, logical, props) = loop {
            let s = state(&c).await?;
            if s.1.iter().any(|m| !before.contains(&m.0 .0) && current_mode(m).is_some()) {
                break s;
            }
            anyhow::ensure!(t0.elapsed() < std::time::Duration::from_secs(5), "the virtual monitor did not show up in GNOME's display settings");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        // Layout mode 2: physical pixels; else logical (size / scale).
        let physical = props.get("layout-mode").is_some_and(|v| matches!(**v, Variant::U32(2)));
        let virt = monitors.iter().find(|m| !before.contains(&m.0 .0) && current_mode(m).is_some()).unwrap();
        let vmode = current_mode(virt).unwrap();
        let preferred = if vmode.5.iter().any(|s| (s - vmode.4).abs() < 1e-6) { vmode.4 } else { 1.0 };
        // The client's scale, so the desktop looks as on its screen: the nearest one
        // Mutter supports for this mode.
        let vscale = match super::client_scale() {
            Some(want) => vmode.5.iter().copied().min_by(|a, b| (a - want).abs().total_cmp(&(b - want).abs())).unwrap_or(preferred),
            None => preferred,
        };
        let size = |w: i32, h: i32, scale: f64| if physical { (w, h) } else { ((w as f64 / scale).round() as i32, (h as f64 / scale).round() as i32) };
        let (vw, vh) = size(vmode.1, vmode.2, vscale);
        let mut config: Vec<LogicalConfig> = vec![(0, 0, vscale, 0, true, vec![(virt.0 .0.clone(), vmode.0.clone(), Props::new())])];
        let others: Vec<&Logical> = logical.iter().filter(|l| !l.5.iter().any(|id| *id == virt.0)).collect();
        let (minx, miny) = (others.iter().map(|l| l.0).min().unwrap_or(0), others.iter().map(|l| l.1).min().unwrap_or(0));
        let (mut right, mut bottom) = (vw, vh);
        for (x, y, scale, transform, _, ids, _) in others {
            let mut mons = Vec::new();
            let mut extent = (0, 0);
            for id in ids {
                let Some(mon) = monitors.iter().find(|m| m.0 == *id) else { continue };
                let Some(mode) = current_mode(mon) else { continue };
                let (w, h) = size(mode.1, mode.2, *scale);
                extent = if transform % 2 == 1 { (h, w) } else { (w, h) };
                mons.push((id.0.clone(), mode.0.clone(), Props::new()));
            }
            let (nx, ny) = (x - minx + vw, y - miny);
            right = right.max(nx + extent.0);
            bottom = bottom.max(ny + extent.1);
            config.push((nx, ny, *scale, *transform, false, mons));
        }
        c.call_method(Some(DEST), PATH, Some(DEST), "ApplyMonitorsConfig", &(serial, 1u32, config, Props::new())).await.context("Mutter refused the layout with the virtual monitor")?;
        Ok(((0.0, 0.0, vw as f64 / right as f64, vh as f64 / bottom as f64), virt.0 .0.clone()))
    })
}

/// Layout mode 2: positions in physical pixels; else logical (size / scale).
fn physical_layout(props: &Props) -> bool {
    props.get("layout-mode").is_some_and(|v| matches!(**v, Variant::U32(2)))
}

/// Size of a monitor on the desktop with `scale` and `transform` (odd: turned).
fn desktop_size(mode: &MonitorMode, scale: f64, transform: u32, physical: bool) -> (i32, i32) {
    let (w, h) = if physical { (mode.1, mode.2) } else { ((mode.1 as f64 / scale).round() as i32, (mode.2 as f64 / scale).round() as i32) };
    if transform % 2 == 1 { (h, w) } else { (w, h) }
}

fn display_name(m: &Monitor) -> String {
    match m.2.get("display-name").map(|v| &**v) {
        Some(Variant::Str(s)) if !(**s).is_empty() => (**s).to_string(),
        _ => m.0 .0.clone(),
    }
}

/// The monitors on the desktop (`virt`, the session's virtual one, left out) and
/// the main one's mode in pixels.
pub fn physical(virt: Option<&str>) -> Result<super::PhysicalScreens> {
    let virt = virt.map(str::to_string);
    block(async move {
        let c = zbus::Connection::session().await?;
        let (_, monitors, logical, _) = state(&c).await?;
        let shown = |m: &&Monitor| Some(&m.0 .0) != virt.as_ref() && logical.iter().any(|l| l.5.contains(&m.0));
        let real: Vec<&Monitor> = monitors.iter().filter(shown).collect();
        let main = real.iter().find(|m| logical.iter().any(|l| l.4 && l.5.contains(&m.0))).or(real.first());
        let main = main.and_then(|m| current_mode(m)).map(|mm| {
            // Transforms 1, 3, 5 and 7 turn it by a quarter.
            let turned = logical.iter().any(|l| l.5.iter().any(|id| Some(id) == main.map(|m| &m.0)) && l.3 % 2 == 1);
            let (w, h) = if turned { (mm.2, mm.1) } else { (mm.1, mm.2) };
            Mode { w: w as u32, h: h as u32, hz: mm.3 }
        });
        Ok(super::PhysicalScreens { count: real.len() as u32, main })
    })
}

/// A real monitor as it was: (x, y, scale, transform, primary, connector, mode id).
pub type Placed = (i32, i32, f64, u32, bool, String, String);

/// Simple: the virtual monitor alone on the desktop (temporary configuration, not
/// saved); returns the real monitors as they were.
pub fn only_virtual(virt: &str) -> Result<Vec<Placed>> {
    let virt = virt.to_string();
    block(async move {
        let c = zbus::Connection::session().await?;
        let (serial, monitors, logical, _) = state(&c).await?;
        let vmon = monitors.iter().find(|m| m.0 .0 == virt).context("the virtual monitor is gone")?;
        let vmode = current_mode(vmon).context("the virtual monitor has no mode")?;
        let vlog = logical.iter().find(|l| l.5.contains(&vmon.0)).context("the virtual monitor is not on the desktop")?;
        let mut before = Vec::new();
        for l in &logical {
            for id in l.5.iter().filter(|id| id.0 != virt) {
                if let Some(mode) = monitors.iter().find(|m| m.0 == *id).and_then(current_mode) {
                    before.push((l.0, l.1, l.2, l.3, l.4, id.0.clone(), mode.0.clone()));
                }
            }
        }
        let config: Vec<LogicalConfig> = vec![(0, 0, vlog.2, vlog.3, true, vec![(virt.clone(), vmode.0.clone(), Props::new())])];
        c.call_method(Some(DEST), PATH, Some(DEST), "ApplyMonitorsConfig", &(serial, 1u32, config, Props::new())).await.context("Mutter refused the virtual monitor alone")?;
        Ok(before)
    })
}

/// The real monitors back as they were (those still connected).
pub fn put_back(before: Vec<Placed>) -> Result<()> {
    block(async move {
        let c = zbus::Connection::session().await?;
        let (serial, monitors, _, _) = state(&c).await?;
        let mut kept: Vec<Placed> = before.into_iter().filter(|p| monitors.iter().any(|m| m.0 .0 == p.5 && m.1.iter().any(|x| x.0 == p.6))).collect();
        if kept.is_empty() {
            return Ok(());
        }
        if !kept.iter().any(|p| p.4) {
            kept[0].4 = true;
        }
        let config: Vec<LogicalConfig> = kept.into_iter().map(|(x, y, scale, transform, primary, conn, mode)| (x, y, scale, transform, primary, vec![(conn, mode, Props::new())])).collect();
        c.call_method(Some(DEST), PATH, Some(DEST), "ApplyMonitorsConfig", &(serial, 1u32, config, Props::new())).await.context("Mutter refused the layout from before")?;
        Ok(())
    })
}

/// The monitors for the display menu; `virt` is the virtual monitor's connector.
/// Ids are positions in Mutter's list (stable during a session).
pub fn layout(virt: &str) -> Result<super::Layout> {
    block(async move {
        let c = zbus::Connection::session().await?;
        let (_, monitors, logical, props) = state(&c).await?;
        let physical = physical_layout(&props);
        let mut screens = Vec::new();
        for (i, m) in monitors.iter().enumerate() {
            let Some(mode) = current_mode(m) else { continue };
            let Some(l) = logical.iter().find(|l| l.5.contains(&m.0)) else { continue };
            let (w, h) = desktop_size(mode, l.2, l.3, physical);
            screens.push(super::Screen { id: i as u32 + 1, name: display_name(m), is_virtual: m.0 .0 == virt, main: l.4, x: l.0 as f64, y: l.1 as f64, w: w as f64, h: h as f64 });
        }
        let mine = |l: &&Logical| l.5.iter().any(|id| id.0 == virt);
        let mirror = logical.iter().filter(mine).any(|l| l.5.len() > 1);
        let virtual_main = logical.iter().filter(mine).any(|l| l.4);
        let scale = logical.iter().find(mine).map(|l| (l.2 * 100.0).round() as u32).unwrap_or(0);
        // The scales Mutter supports for the virtual monitor's mode.
        let mut scales: Vec<u32> = monitors.iter().find(|m| m.0 .0 == virt).and_then(current_mode).map(|m| m.5.iter().map(|s| (s * 100.0).round() as u32).collect()).unwrap_or_default();
        scales.dedup();
        // Monitor property "color-mode": 1 is BT.2100 (HDR); "supported-color-modes" lists the possible ones.
        let vprops = monitors.iter().find(|m| m.0 .0 == virt).map(|m| &m.2);
        let mode = vprops.and_then(|p| p.get("color-mode")).and_then(|v| u32::try_from(&**v).ok());
        let can = vprops.and_then(|p| p.get("supported-color-modes")).and_then(|v| <Vec<u32>>::try_from(v.try_clone().ok()?).ok()).is_some_and(|m| m.contains(&1));
        let hdr = super::hdr_word(can || mode == Some(1), mode == Some(1));
        Ok(super::Layout { supported: true, reason: String::new(), mirror, virtual_main, screens, scale, scales, hdr, ..Default::default()  })
    })
}

/// Mirror (the monitors share the virtual one's logical monitor, so they need a
/// mode of its size), or one logical monitor each at `positions` (`(id, x, y)`),
/// the main one at the origin. Returns the virtual monitor's area as fractions
/// of the desktop.
pub fn set_layout(virt: &str, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)]) -> Result<(f64, f64, f64, f64)> {
    set_layout_scaled(virt, mirror, virtual_main, positions, None)
}

/// [`set_layout`], with the virtual monitor at `vscale` (the nearest scale Mutter
/// supports for its mode) instead of its current one.
pub fn set_layout_scaled(virt: &str, mirror: bool, virtual_main: bool, positions: &[(u32, f64, f64)], vscale: Option<f64>) -> Result<(f64, f64, f64, f64)> {
    let (virt, positions) = (virt.to_string(), positions.to_vec());
    block(async move {
        let c = zbus::Connection::session().await?;
        let (serial, monitors, logical, props) = state(&c).await?;
        let physical = physical_layout(&props);
        let vmon = monitors.iter().find(|m| m.0 .0 == virt).context("the virtual monitor is gone")?;
        let vmode = current_mode(vmon).context("the virtual monitor has no mode")?;
        let vlog = logical.iter().find(|l| l.5.contains(&vmon.0)).context("the virtual monitor is not on the desktop")?;
        let vscale = vscale.map(|want| vmode.5.iter().copied().min_by(|a, b| (a - want).abs().total_cmp(&(b - want).abs())).unwrap_or(vlog.2));
        let in_use: Vec<(usize, &Monitor, &Logical)> = monitors
            .iter()
            .enumerate()
            .filter_map(|(i, m)| Some((i, m, logical.iter().find(|l| l.5.contains(&m.0))?)))
            .filter(|(_, m, _)| current_mode(m).is_some())
            .collect();
        let mut config: Vec<LogicalConfig> = Vec::new();
        let area;
        if mirror {
            let mut mons = vec![(virt.clone(), vmode.0.clone(), Props::new())];
            for (_, m, _) in in_use.iter().filter(|(_, m, _)| m.0 .0 != virt) {
                let offered: Vec<(Mode, String)> = m.1.iter().map(|x| (Mode { w: x.1 as u32, h: x.2 as u32, hz: x.3 }, x.0.clone())).collect();
                let (_, id) = closest(&offered, vmode.1 as u32, vmode.2 as u32, vmode.3.round() as u32)
                    .with_context(|| format!("« {} » n'a pas de mode {}×{} : GNOME ne recopie que des écrans de même définition", display_name(m), vmode.1, vmode.2))?;
                mons.push((m.0 .0.clone(), id, Props::new()));
            }
            config.push((0, 0, vscale.unwrap_or(vlog.2), 0, true, mons));
            area = (0.0, 0.0, 1.0, 1.0);
        } else {
            // (connector, mode id, scale, transform, x, y, w, h)
            let mut placed: Vec<(String, String, f64, u32, i32, i32, i32, i32)> = Vec::new();
            let mut right = 0;
            for (i, m, l) in &in_use {
                let mode = current_mode(m).unwrap();
                // A monitor leaving the mirror goes back to its preferred scale.
                let shared = l.5.len() > 1;
                let scale = if m.0 .0 == virt && vscale.is_some() {
                    vscale.unwrap()
                } else if shared && m.0 .0 != virt && mode.5.iter().any(|s| (s - mode.4).abs() < 1e-6) {
                    mode.4
                } else {
                    l.2
                };
                let transform = if shared { 0 } else { l.3 };
                let (w, h) = desktop_size(mode, scale, transform, physical);
                let (x, y) = match positions.iter().find(|p| p.0 == *i as u32 + 1) {
                    Some(p) => (p.1.round() as i32, p.2.round() as i32),
                    None if shared && m.0 .0 != virt => (right, 0),
                    None => (l.0, l.1),
                };
                right = right.max(x + w);
                placed.push((m.0 .0.clone(), mode.0.clone(), scale, transform, x, y, w, h));
            }
            let main = if virtual_main {
                placed.iter().position(|p| p.0 == virt)
            } else {
                let was = |p: &(String, String, f64, u32, i32, i32, i32, i32)| in_use.iter().any(|(_, m, l)| m.0 .0 == p.0 && l.4);
                placed.iter().position(|p| p.0 != virt && was(p)).or(placed.iter().position(|p| p.0 != virt))
            }
            .unwrap_or(0);
            // Mutter wants the desktop to start at 0,0.
            let (l, t) = (placed.iter().map(|p| p.4).min().unwrap_or(0), placed.iter().map(|p| p.5).min().unwrap_or(0));
            for (k, p) in placed.iter().enumerate() {
                config.push((p.4 - l, p.5 - t, p.2, p.3, k == main, vec![(p.0.clone(), p.1.clone(), Props::new())]));
            }
            let (r, b) = (placed.iter().map(|p| p.4 + p.6).max().unwrap_or(1), placed.iter().map(|p| p.5 + p.7).max().unwrap_or(1));
            let (bw, bh) = ((r - l).max(1) as f64, (b - t).max(1) as f64);
            let v = placed.iter().find(|p| p.0 == virt).context("the virtual monitor is gone")?;
            area = ((v.4 - l) as f64 / bw, (v.5 - t) as f64 / bh, v.6 as f64 / bw, v.7 as f64 / bh);
        }
        c.call_method(Some(DEST), PATH, Some(DEST), "ApplyMonitorsConfig", &(serial, 1u32, config, Props::new())).await.context("Mutter refused the layout")?;
        Ok(area)
    })
}
