//! Windows host: DXGI screen capture, WASAPI loopback audio, SendInput + ViGEm
//! input, apps started as the signed-in user, and the Windows service.

pub mod audio;
pub mod capture;
pub mod input;
pub mod mic;
pub mod service;
pub mod session;
pub mod tray;

use tracing::{info, warn};

/// Work in physical pixels everywhere, as DXGI does. Without it, Windows scales
/// what GetSystemMetrics and SendInput see for this process when a display is not
/// at 100 % (and the session's virtual display takes the client's scale, often
/// 150-200 %): absolute mouse positions then miss their target. Call it before
/// any window or coordinate is used.
///
/// Started by the service (SYSTEM), Windows refuses it (access denied: the
/// awareness is already fixed); `physical_pixels` covers the places that need it.
pub fn set_dpi_aware() {
    use windows::Win32::UI::HiDpi::{GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    if let Err(e) = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        // 0 unaware, 1 system aware, 2 per-monitor aware.
        let current = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) }.0;
        info!("host DPI awareness left as Windows set it ({current}; {e}): mouse coordinates are read in physical pixels anyway");
    }
}

/// Run `f` with this thread per-monitor DPI aware (physical pixels), whatever the
/// process's awareness, then put the thread's back.
pub fn physical_pixels<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let r = f();
    if !old.0.is_null() {
        unsafe { SetThreadDpiAwarenessContext(old) };
    } else {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| warn!("cannot read the screen in physical pixels: the mouse may be off on scaled displays"));
    }
    r
}

/// The hardware encoder family to use: the first of NVIDIA (NVENC), AMD (AMF) and
/// Intel (Quick Sync) whose H.264 encoder FFmpeg can open; "software" otherwise.
pub fn detect_encoder() -> String {
    for (family, vendor) in [("nvenc", "NVIDIA NVENC"), ("amf", "AMD AMF"), ("qsv", "Intel Quick Sync")] {
        match moon_media::ffenc::probe(&format!("h264_{family}")) {
            Ok(()) => {
                info!("video encoder: {vendor}");
                return family.into();
            }
            Err(e) => info!("{vendor}: {e:#}"),
        }
    }
    tracing::warn!("no hardware video encoder found: software H.264 (OpenH264)");
    "software".into()
}
