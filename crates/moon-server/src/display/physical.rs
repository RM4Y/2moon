//! The host's real screens, as they are outside a session: told to 2moon clients in
//! serverinfo so they can ask Simple / Double / Copy before launching. Taken before
//! the session changes anything, and kept while it runs (in Simple the screens are
//! off, yet the host still has them).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::Mode;

/// Real screens on the desktop (the 2moon virtual one left out) and the main one's
/// mode in pixels; `main` is None when the system does not tell it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicalScreens {
    pub count: u32,
    pub main: Option<Mode>,
}

/// The last reading and when it was taken.
pub struct Snapshots {
    every: Duration,
    last: Mutex<Option<(Instant, PhysicalScreens)>>,
}

impl Snapshots {
    pub const fn new(every: Duration) -> Self {
        Self { every, last: Mutex::new(None) }
    }

    /// During a session: the reading taken before it. Otherwise read again when
    /// older than `every`. None: never read (the system would not say).
    pub fn get_with(&self, in_session: bool, now: impl FnOnce() -> Result<PhysicalScreens>) -> Option<PhysicalScreens> {
        let mut last = self.last.lock().unwrap();
        let stale = last.as_ref().is_none_or(|(at, _)| at.elapsed() >= self.every);
        if !in_session && stale {
            match now() {
                Ok(p) => *last = Some((Instant::now(), p)),
                Err(e) => tracing::debug!("host screens: {e:#}"),
            }
        }
        last.as_ref().map(|(_, p)| *p)
    }

    fn take_with(&self, now: impl FnOnce() -> Result<PhysicalScreens>) {
        match now() {
            Ok(p) => *self.last.lock().unwrap() = Some((Instant::now(), p)),
            Err(e) => tracing::warn!("host screens: {e:#}"),
        }
    }
}

static SNAPSHOTS: Snapshots = Snapshots::new(Duration::from_secs(10));

/// A stream has changed the screens (virtual display, screens off): readings wait
/// until the session's end puts them back.
static FROZEN: AtomicBool = AtomicBool::new(false);

/// The host's real screens for serverinfo (see [`Snapshots::get_with`]).
pub fn snapshot() -> Option<PhysicalScreens> {
    SNAPSHOTS.get_with(FROZEN.load(Ordering::Relaxed), super::physical_screens_now)
}

/// At the start of a stream, before it changes any screen: read them now, then keep
/// that reading until [`end_session`]. A restarted stream keeps the first reading.
pub fn begin_session() {
    if !FROZEN.swap(true, Ordering::Relaxed) {
        SNAPSHOTS.take_with(super::physical_screens_now);
    }
}

/// A stream changed the screens: the reading stays the one from before.
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_frozen() -> bool {
    FROZEN.load(Ordering::Relaxed)
}

/// The screens are back as they were: read them again from now on.
pub fn end_session() {
    FROZEN.store(false, Ordering::Relaxed);
}

/// The serverinfo fields: the count, and the main screen's size as the stream can
/// have it (within what the encoders take).
pub fn moon_fields(p: &PhysicalScreens) -> Vec<(&'static str, String)> {
    let mut v = vec![("MoonPhysicalScreens", p.count.to_string())];
    if let Some(m) = p.main.filter(|_| p.count > 0) {
        let (w, h) = moon_proto::screen::fit_encoder(m.w, m.h);
        let hz = if m.hz >= 1.0 { m.hz.round() as u32 } else { 60 };
        v.push(("MoonMainScreen", format!("{w}x{h}@{hz}")));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn screens(count: u32) -> PhysicalScreens {
        PhysicalScreens { count, main: (count > 0).then_some(Mode { w: 2560, h: 1440, hz: 60.0 }) }
    }

    #[test]
    fn snapshot_frozen_during_session() {
        let s = Snapshots::new(Duration::from_secs(10));
        assert_eq!(s.get_with(false, || Ok(screens(1))).unwrap().count, 1);
        // Screens switched off by the session: still one.
        assert_eq!(s.get_with(true, || Ok(screens(0))).unwrap().count, 1);
    }

    #[test]
    fn snapshot_refreshes_when_idle() {
        let s = Snapshots::new(Duration::ZERO);
        assert_eq!(s.get_with(false, || Ok(screens(1))).unwrap().count, 1);
        assert_eq!(s.get_with(false, || Ok(screens(2))).unwrap().count, 2);
    }

    #[test]
    fn snapshot_unknown_when_unreadable() {
        let s = Snapshots::new(Duration::ZERO);
        assert!(s.get_with(false, || anyhow::bail!("no display server")).is_none());
    }

    #[test]
    fn serverinfo_fields() {
        let p = PhysicalScreens { count: 2, main: Some(Mode { w: 5120, h: 2880, hz: 59.94 }) };
        assert_eq!(moon_fields(&p), vec![("MoonPhysicalScreens", "2".to_string()), ("MoonMainScreen", "4096x2304@60".to_string())]);
        assert_eq!(moon_fields(&screens(0)), vec![("MoonPhysicalScreens", "0".to_string())]);
    }
}
