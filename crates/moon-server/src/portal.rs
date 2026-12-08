//! Screen capture on Wayland through the XDG desktop portal (ScreenCast)
//! and PipeWire. The first start shows the desktop's "share your screen"
//! dialog; the restore token is saved so later starts are silent.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, StartCastOptions};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use moon_media::frame::I420Frame;
use tracing::{info, warn};

use crate::capture::VideoSource;
use crate::pipewire::{PwCapture, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRX, SPA_VIDEO_FORMAT_RGBA, SPA_VIDEO_FORMAT_RGBX};

pub struct PortalCapture {
    pub pw: Mutex<PwCapture>,
    // Keeping the portal session alive keeps the screencast running.
    _session: Option<Session<Screencast>>,
    _proxy: Option<Screencast>,
    _kwin: Option<crate::kwin::KwinScreencast>,
    // Dropped after the PipeWire stream: removes the GNOME virtual monitor.
    _mutter: Option<crate::mutter::VirtualMonitor>,
}

impl PortalCapture {
    pub async fn open(state_dir: &Path, fps: u32) -> Result<Arc<Self>> {
        let token_path = state_dir.join("portal_restore_token");
        let token = std::fs::read_to_string(&token_path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let proxy = Screencast::new().await.context("xdg-desktop-portal ScreenCast is not available")?;
        let session = proxy.create_session(CreateSessionOptions::default()).await?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::EMBEDDED)
                    .set_sources(SourceType::MONITOR)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(token.as_deref()),
            )
            .await?
            .response()?;
        if token.is_none() {
            info!("Waiting for screen-sharing approval in the desktop's portal dialog...");
        }
        let streams = proxy.start(&session, None, StartCastOptions::default()).await?.response().context("screen sharing was refused")?;
        if let Some(t) = streams.restore_token() {
            if let Err(e) = std::fs::write(&token_path, t) {
                warn!("cannot save portal restore token: {e}");
            }
        }
        let stream = streams.streams().first().context("portal returned no stream")?;
        let node = stream.pipe_wire_node_id();
        info!("portal screencast: PipeWire node {node}, size {:?}", stream.size());
        let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
        let pw = PwCapture::connect(Some(fd), Some(node), fps, &[])?;
        Ok(Arc::new(Self { pw: Mutex::new(pw), _session: Some(session), _proxy: Some(proxy), _kwin: None, _mutter: None }))
    }

    /// Consume an existing PipeWire video node directly (no portal, no dialog).
    /// `node` is a numeric id or a substring of the node's `media.name`/`node.name`
    /// (e.g. `kwin-screencast`), resolved with `pw-dump`.
    pub fn from_node(node: &str, fps: u32) -> Result<Arc<Self>> {
        let id = match node.parse::<u32>() {
            Ok(id) => id,
            Err(_) => find_node(node)?,
        };
        info!("capturing PipeWire node {id} directly");
        let pw = PwCapture::connect(None, Some(id), fps, &[])?;
        Ok(Arc::new(Self { pw: Mutex::new(pw), _session: None, _proxy: None, _kwin: None, _mutter: None }))
    }

    /// Ask KWin for a dedicated screencast of an output (no dialog, works headless).
    /// `dmabuf`: (DRM fourcc, modifiers) the GPU path can import (empty: memory buffers).
    pub fn from_kwin(output: &str, fps: u32, dmabuf: &[(u32, Vec<u64>)]) -> Result<Arc<Self>> {
        let k = crate::kwin::KwinScreencast::start(output)?;
        let pw = PwCapture::connect(None, Some(k.node), fps, &spa_formats(dmabuf))?;
        Ok(Arc::new(Self { pw: Mutex::new(pw), _session: None, _proxy: None, _kwin: Some(k), _mutter: None }))
    }
}

/// Which compositor makes the session's virtual monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VirtualKind {
    /// KWin's `stream_virtual_output` (needs the KWin screencast permission).
    Kde,
    /// Mutter's `RecordVirtual`.
    Gnome,
}

/// The virtual monitor a stream asks for, and what to do if it cannot have it.
pub struct VirtualRequest {
    pub kind: VirtualKind,
    pub w: u32,
    pub h: u32,
    pub mode: moon_proto::screen::ScreenMode,
    /// Output whose mode changes instead (`--output`).
    pub output: String,
}

impl PortalCapture {
    /// A new monitor of the client's size, made primary, and its capture.
    fn open_virtual(v: &VirtualRequest, fps: u32, dmabuf: &[(u32, Vec<u64>)]) -> Result<Arc<Self>> {
        // A previous stream of this session in Simple: its screens back on first.
        crate::display::undo_simple();
        // The size and rate go to the compositor through the format negotiation.
        crate::pipewire::set_preferred(Some((v.w, v.h, fps)));
        let (cap, before) = match v.kind {
            VirtualKind::Kde => {
                let before = crate::display::kde::names().unwrap_or_default();
                let k = crate::kwin::KwinScreencast::start_virtual(v.w, v.h, crate::display::client_scale().unwrap_or(1.0))?;
                if let Err(e) = crate::display::kde::set_virtual_rate(&before, fps) {
                    warn!("virtual monitor: KWin keeps it at 60 Hz ({e:#}): the stream gets at most 60 fps instead of {fps}");
                }
                let pw = PwCapture::connect(None, Some(k.node), fps, &spa_formats(dmabuf))?;
                (Self { pw: Mutex::new(pw), _session: None, _proxy: None, _kwin: Some(k), _mutter: None }, before)
            }
            VirtualKind::Gnome => {
                let before = crate::display::gnome::connectors().unwrap_or_default();
                let m = crate::mutter::VirtualMonitor::start()?;
                let pw = PwCapture::connect(None, Some(m.node), fps, &spa_formats(dmabuf))?;
                (Self { pw: Mutex::new(pw), _session: None, _proxy: None, _kwin: None, _mutter: Some(m) }, before)
            }
        };
        let placed = match v.kind {
            VirtualKind::Kde => crate::display::kde::place_new_first(&before),
            VirtualKind::Gnome => crate::display::gnome::place_new_first(&before),
        };
        match placed {
            Ok((area, connector)) => {
                crate::uinput::set_abs_area(Some(area));
                if v.mode == moon_proto::screen::ScreenMode::Simple {
                    simple(v.kind, &connector);
                }
                crate::display::set_linux_virtual(Some((v.kind, connector)));
            }
            Err(e) => warn!("virtual monitor: cannot make it the main display: {e:#}"),
        }
        info!("virtual monitor {}x{}@{fps} ({:?})", v.w, v.h, v.kind);
        Ok(Arc::new(cap))
    }
}

/// Simple: the virtual monitor alone, the real ones off until the session ends.
fn simple(kind: VirtualKind, virt: &str) {
    let dir = crate::display::state_dir();
    let done = match kind {
        VirtualKind::Kde => crate::display::kde::only_virtual(virt).map(|names| {
            if let Some(dir) = &dir {
                if let Err(e) = crate::display::screens_off::record(dir, &names) {
                    warn!("Simple: {e:#}");
                }
            }
            crate::display::set_simple_undo(Box::new(move || {
                crate::display::kde::enable(&names)?;
                if let Some(dir) = &dir {
                    crate::display::screens_off::clear(dir);
                }
                Ok(())
            }));
        }),
        VirtualKind::Gnome => crate::display::gnome::only_virtual(virt).map(|before| crate::display::set_simple_undo(Box::new(move || crate::display::gnome::put_back(before)))),
    };
    match done {
        Ok(()) => {
            // The desktop is now the virtual monitor alone.
            crate::uinput::set_abs_area(Some((0.0, 0.0, 1.0, 1.0)));
            info!("Simple: virtual monitor {virt} alone, the real screens are off");
        }
        Err(e) => {
            crate::display::set_current_mode(moon_proto::screen::ScreenMode::Double, false);
            warn!("Simple: cannot switch the real screens off ({e:#}): they stay beside the virtual monitor");
        }
    }
}

/// (SPA video format, modifiers) for the (DRM fourcc, modifiers) the GPU path imports.
fn spa_formats(dmabuf: &[(u32, Vec<u64>)]) -> Vec<(u32, Vec<u64>)> {
    [SPA_VIDEO_FORMAT_BGRX, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_RGBX, SPA_VIDEO_FORMAT_RGBA]
        .into_iter()
        .filter_map(|f| {
            let fourcc = crate::pipewire::drm_fourcc(f)?;
            dmabuf.iter().find(|(c, _)| *c == fourcc).map(|(_, m)| (f, m.clone()))
        })
        .collect()
}

/// Diagnostics: capture a KWin output for `secs` seconds and print the frame rate
/// and the spread of the intervals between frames.
pub fn probe_capture(output: &str, secs: u64) -> Result<()> {
    // MOON_PROBE_SHM=1 measures the old memory-buffer capture.
    let dmabuf = if std::env::var_os("MOON_PROBE_SHM").is_some() {
        Vec::new()
    } else {
        let g = moon_media::glconv::GpuConverter::new()?;
        [moon_media::glconv::DRM_FORMAT_XRGB8888, moon_media::glconv::DRM_FORMAT_ARGB8888].into_iter().map(|f| (f, g.modifiers(f))).collect()
    };
    let cap = PortalCapture::from_kwin(output, 60, &dmabuf)?;
    let mut pw = cap.pw.lock().unwrap();
    let start = std::time::Instant::now();
    let mut times = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) {
        if let Some(at) = pw.next_arrival(Duration::from_millis(200)) {
            times.push(at);
        }
    }
    if !pw.is_dmabuf() {
        if let Some((nonzero, n)) = pw.with_frame(Duration::from_millis(500), |c| (c.data.iter().step_by(4099).filter(|b| **b != 0).count(), c.data.len() / 4099)) {
            println!("memory frame: {nonzero}/{n} sampled bytes non-zero");
        }
    }
    let gaps: Vec<f64> = times.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
    let mut sorted = gaps.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| sorted.get(((sorted.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(0.0);
    println!(
        "{} ({}) frames in {secs} s = {:.1} fps; interval ms: p1 {:.2} p50 {:.2} p90 {:.2} p99 {:.2} max {:.2}; >25 ms: {}",
        times.len(),
        if pw.is_dmabuf() { "DMA-BUF" } else { "memory" },
        times.len() as f64 / secs as f64,
        pct(0.01),
        pct(0.5),
        pct(0.9),
        pct(0.99),
        pct(1.0),
        gaps.iter().filter(|g| **g > 25.0).count()
    );
    Ok(())
}

/// Find the first video output node whose name contains `pattern`.
fn find_node(pattern: &str) -> Result<u32> {
    let out = std::process::Command::new("pw-dump").output().context("running pw-dump")?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).context("parsing pw-dump output")?;
    for o in v.as_array().into_iter().flatten() {
        let props = &o["info"]["props"];
        let class = props["media.class"].as_str().unwrap_or("");
        let names = [props["media.name"].as_str().unwrap_or(""), props["node.name"].as_str().unwrap_or(""), props["node.description"].as_str().unwrap_or("")];
        if class.contains("Video") && class.contains("Output") || class == "Video/Source" {
            if names.iter().any(|n| n.contains(pattern)) {
                if let Some(id) = o["id"].as_u64() {
                    return Ok(id as u32);
                }
            }
        }
    }
    anyhow::bail!("no PipeWire video node matching '{pattern}' (see `pw-dump` / `pw-cli ls Node`)")
}

/// Video source reading frames from a PipeWire stream.
pub struct PipeWireSource {
    /// Shared capture (portal / PipeWire node, opened at startup), or the one this
    /// source opened for its stream (KWin).
    cap: Option<Arc<PortalCapture>>,
    /// KWin output to capture for each stream (`None`: use the shared capture).
    kwin_output: Option<String>,
    /// Virtual monitor to create at `start` (else: the capture above).
    virtual_request: Option<VirtualRequest>,
    /// The capture is a virtual monitor's.
    is_virtual: bool,
    warned: bool,
    filled: bool,
}

impl PipeWireSource {
    pub fn new(cap: Arc<PortalCapture>) -> Self {
        Self { cap: Some(cap), kwin_output: None, virtual_request: None, is_virtual: false, warned: false, filled: false }
    }

    /// Capture a KWin output, from `start` (one screencast per stream).
    pub fn kwin(output: String) -> Self {
        Self { cap: None, kwin_output: Some(output), virtual_request: None, is_virtual: false, warned: false, filled: false }
    }

    /// Capture a new virtual monitor of the client's size instead; if the compositor
    /// cannot make one, switch the display's mode and capture as without it.
    pub fn with_virtual(mut self, v: VirtualRequest) -> Self {
        self.virtual_request = Some(v);
        self
    }

    fn cap(&self) -> Result<&Arc<PortalCapture>> {
        self.cap.as_ref().context("screen capture not started")
    }
}

impl Drop for PipeWireSource {
    fn drop(&mut self) {
        if self.is_virtual {
            crate::pipewire::set_preferred(None);
            crate::uinput::set_abs_area(None);
            crate::display::set_linux_virtual(None);
        }
    }
}

impl VideoSource for PipeWireSource {
    fn name(&self) -> &'static str {
        if self.kwin_output.is_some() {
            "kwin-screencast"
        } else {
            "pipewire-portal"
        }
    }

    fn start(&mut self, fps: u32, dmabuf: &[(u32, Vec<u64>)]) -> Result<()> {
        if let Some(v) = self.virtual_request.take() {
            match PortalCapture::open_virtual(&v, fps, dmabuf) {
                Ok(cap) => {
                    self.cap = Some(cap);
                    self.kwin_output = None;
                    self.is_virtual = true;
                }
                Err(e) => {
                    crate::pipewire::set_preferred(None);
                    warn!("virtual monitor unavailable, changing the display's mode instead: {e:#}");
                    crate::display::apply(&v.output, v.w, v.h, fps, v.mode);
                }
            }
        }
        if self.is_virtual {
            // Fall through to the wait for the format below.
        } else if let Some(output) = &self.kwin_output {
            // A fresh screencast negotiates the client's frame rate and the
            // output's current refresh rate, and stops when the stream ends.
            self.cap = None;
            self.cap = Some(PortalCapture::from_kwin(output, fps, dmabuf)?);
        } else {
            // Shared portal / PipeWire node capture: switch it to DMA-BUFs when the
            // GPU path can take them (Hyprland, GNOME, Sway... offer them), back to
            // memory buffers when it cannot.
            let want = !spa_formats(dmabuf).is_empty();
            let cap = self.cap()?.clone();
            let mut pw = cap.pw.lock().unwrap();
            if pw.is_dmabuf() != want {
                pw.renegotiate(fps, &spa_formats(dmabuf))?;
            } else {
                return Ok(());
            }
        }
        // Let the format negotiation finish so the encoder picks the right path.
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) {
            if self.cap()?.pw.lock().unwrap().format().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn wait_frame(&mut self, _due: Instant, deadline: Instant) -> bool {
        match self.cap() {
            Ok(c) => c.pw.lock().unwrap().wait_new(deadline),
            Err(_) => false,
        }
    }

    fn pending_arrival(&mut self) -> Option<Instant> {
        self.cap().ok()?.pw.lock().unwrap().pending_arrival()
    }

    fn wait_arrival_after(&mut self, after: Instant, deadline: Instant) -> bool {
        match self.cap() {
            Ok(c) => c.pw.lock().unwrap().wait_arrival_after(after, deadline),
            Err(_) => false,
        }
    }

    fn pictures_received(&self) -> Option<u64> {
        Some(self.cap().ok()?.pw.lock().unwrap().frames())
    }

    fn source_fps(&self) -> Option<f64> {
        let f = self.cap().ok()?.pw.lock().unwrap().format()?;
        let (n, d) = f.max_framerate;
        Some(if d == 0 { 0.0 } else { n as f64 / d as f64 })
    }

    fn is_dmabuf(&self) -> bool {
        self.cap().map(|c| c.pw.lock().unwrap().is_dmabuf()).unwrap_or(false)
    }

    fn with_dmabuf(&mut self, f: &mut dyn FnMut(&moon_media::glconv::DmabufFrame, u64) -> Result<()>) -> Option<Result<()>> {
        let cap = self.cap().ok()?.clone();
        let mut pw = cap.pw.lock().unwrap();
        pw.with_dmabuf(|frame, generation| f(frame, generation))
    }

    fn grab_hdr10(&mut self, out: &mut moon_media::hdr::P010Frame, w: usize, h: usize) -> Result<()> {
        let have_previous = out.width == w && out.height == h && self.filled;
        let wait = if have_previous { Duration::ZERO } else { Duration::from_millis(100) };
        let cap = self.cap()?.clone();
        let mut pw = cap.pw.lock().unwrap();
        let got = pw.with_frame(wait, |c| {
            let rgb = matches!(c.format.format, SPA_VIDEO_FORMAT_RGBX | SPA_VIDEO_FORMAT_RGBA);
            out.from_rgb32_scaled(&c.data, c.format.width as usize, c.format.height as usize, c.stride, rgb, w, h);
        });
        if got.is_some() {
            self.filled = true;
        } else if out.width != w || out.height != h {
            *out = moon_media::hdr::P010Frame::new(w, h);
        }
        Ok(())
    }

    fn grab(&mut self, out: &mut I420Frame, w: usize, h: usize) -> Result<()> {
        let have_previous = out.width == w && out.height == h && self.filled;
        // The compositor only sends frames when the screen changes: never stall the
        // encoder waiting for one once we have a picture; re-encode the previous one.
        let wait = if have_previous { Duration::ZERO } else { Duration::from_millis(100) };
        let cap = self.cap()?.clone();
        let mut pw = cap.pw.lock().unwrap();
        let got = pw.with_frame(wait, |c| {
            let rgb = matches!(c.format.format, SPA_VIDEO_FORMAT_RGBX | SPA_VIDEO_FORMAT_RGBA);
            out.from_rgb32_scaled(&c.data, c.format.width as usize, c.format.height as usize, c.stride, rgb, w, h);
        });
        if got.is_some() {
            self.filled = true;
        } else if !have_previous {
            if !self.warned {
                warn!("no frame from PipeWire yet (state: {})", pw.state());
                self.warned = true;
            }
            if out.width != w || out.height != h {
                let (csc, yuv444) = (out.csc, out.yuv444);
                *out = I420Frame::with_format(w, h, yuv444);
                out.csc = csc;
            }
        }
        Ok(())
    }
}
