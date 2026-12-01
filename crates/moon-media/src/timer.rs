//! Fine timer resolution while streaming.
//!
//! Windows wakes threads every 15.6 ms by default: a wait with a timeout (condition
//! variables, the window's event loop) then overshoots a 120 Hz frame interval
//! (8.3 ms) and the stream falls to about 60 fps. Moonlight and Sunshine ask for
//! 1 ms during a stream; so do we. Nothing to do elsewhere.

/// Keeps a 1 ms timer resolution until dropped.
pub struct FineTimer(());

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

impl FineTimer {
    pub fn new() -> Self {
        #[cfg(windows)]
        unsafe {
            timeBeginPeriod(1);
        }
        Self(())
    }
}

impl Default for FineTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            timeEndPeriod(1);
        }
    }
}
