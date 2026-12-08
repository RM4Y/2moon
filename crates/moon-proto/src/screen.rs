//! How a 2moon host uses its own screens during a stream, as the client asks it
//! (`2moonScreen` at launch).

use serde::{Deserialize, Serialize};

/// Simple: the 2moon screen alone, the host's screens off. Double: the 2moon screen
/// beside the host's. Copy: the host's main screen streamed as it is, at its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenMode {
    Simple,
    Double,
    Copy,
}

impl ScreenMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ScreenMode::Simple => "simple",
            ScreenMode::Double => "double",
            ScreenMode::Copy => "copy",
        }
    }

    pub fn parse(s: &str) -> Option<ScreenMode> {
        [ScreenMode::Simple, ScreenMode::Double, ScreenMode::Copy].into_iter().find(|m| m.as_str() == s)
    }
}

/// Largest side every encoder 2moon uses takes (H.264, HEVC and AV1).
pub const ENCODER_MAX_SIDE: u32 = 4096;

/// `w`x`h` brought within [`ENCODER_MAX_SIDE`], same shape, even sides.
pub fn fit_encoder(w: u32, h: u32) -> (u32, u32) {
    let k = (ENCODER_MAX_SIDE as f64 / w.max(h).max(1) as f64).min(1.0);
    let even = |v: u32| ((v as f64 * k).floor() as u32) & !1;
    (even(w), even(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_roundtrip() {
        for m in [ScreenMode::Simple, ScreenMode::Double, ScreenMode::Copy] {
            assert_eq!(ScreenMode::parse(m.as_str()), Some(m));
        }
        assert_eq!(ScreenMode::parse("mirror"), None);
    }

    #[test]
    fn fit_encoder_caps_5k() {
        assert_eq!(fit_encoder(5120, 2880), (4096, 2304));
    }

    #[test]
    fn fit_encoder_keeps_small() {
        assert_eq!(fit_encoder(2560, 1440), (2560, 1440));
    }

    #[test]
    fn fit_encoder_portrait_even() {
        let (w, h) = fit_encoder(2160, 5000);
        assert_eq!(h, 4096);
        assert_eq!(w % 2, 0);
        assert_eq!(w, 1768);
    }
}
