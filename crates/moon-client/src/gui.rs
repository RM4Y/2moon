//! Graphical client: host list (mDNS + saved hosts), pairing, app list,
//! settings, and the stream itself rendered as a GPU texture.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, pos2, vec2, Align, Color32, Key, Layout, Rect, RichText, Sense, Stroke, Vec2};
use moon_media::encoder::Codec;
use moon_proto::control::input::{self as inp, Event as In};
use moon_proto::xml::App as HostApp;
use serde::{Deserialize, Serialize};

use crate::control::{ControlEvent, ControlSender};
use crate::http::{GsClient, ServerInfo};
use crate::rtsp::StreamConfig;
use crate::session::{Session, SessionOptions, Stats};
use crate::store::{KnownHost, Store};
use crate::theme::{self as th, Look, Scene};
use crate::video_gl::VideoView;

// Host mode (the host of this computer, through its admin API).
#[path = "host_ui.rs"]
mod host_ui;

// ---------------------------------------------------------------- settings

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Resolution « Cet écran »: the size and scale of the screen the window is on,
    /// taken at each launch (`width`/`height` then follow it).
    pub match_screen: bool,
    /// Picture format the resolutions are offered in: "native" (this screen's), "16:9", "4:3".
    pub ratio: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Scale of the host's desktop in percent; 0: automatic (this screen's with « Cet écran »).
    pub scale: u32,
    pub bitrate_kbps: u32,
    /// "auto", "h264", "hevc", "av1"
    pub codec: String,
    pub audio_channels: u32,
    pub hw_decode: bool,
    pub fullscreen: bool,
    pub quit_app_on_exit: bool,
    pub show_stats: bool,
    /// Wait for the display refresh before presenting (no tearing, +1 frame of latency on X11).
    pub vsync: bool,
    /// Send the microphone to the host (2moon hosts only).
    pub mic: bool,
    /// Which microphone (input device id); None = the system default.
    pub mic_device: Option<String>,
    /// 4:4:4 chroma when available (sharper text, more bandwidth).
    pub yuv444: bool,
    /// Accept HDR (10-bit) streams, tone-mapped to this SDR window.
    pub hdr: bool,
    /// While the stream has focus, the system's shortcuts (Windows/Super key,
    /// Alt+Tab, Alt+F4…) go to the host instead of this computer.
    pub capture_shortcuts: bool,
    /// Minimum latency: no frame pacing, each decoded frame is shown at once
    /// (may stutter when frames arrive in bursts, e.g. over Wi-Fi).
    pub min_latency: bool,
    /// The app shows its Host mode (this computer's host) rather than the client.
    pub host_mode: bool,
    /// Screens arranged with the display menu, by host (`HostRef::key`): put back at
    /// the start of each stream.
    pub display_layouts: std::collections::BTreeMap<String, crate::display_menu::SavedLayout>,
    /// Screen mode picked for a host that has screens (Simple, Double, Copy), by host
    /// (`HostRef::key`): asked at the first stream, changed in the display menu.
    pub display_modes: std::collections::BTreeMap<String, moon_proto::screen::ScreenMode>,
    /// Scale picked in the display menu for a host's 2moon screen (percent), by host
    /// (`HostRef::key`): sent at launch instead of this screen's.
    pub host_scales: std::collections::BTreeMap<String, u32>,
    /// Check GitHub for new versions (signed; installed on request).
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { match_screen: true, ratio: "native".into(), width: 1920, height: 1080, fps: 60, scale: 0, bitrate_kbps: 20_000, codec: "auto".into(), audio_channels: 2, hw_decode: true, fullscreen: false, quit_app_on_exit: false, show_stats: false, vsync: false, mic: false, mic_device: None, yuv444: false, hdr: false, capture_shortcuts: true, min_latency: false, host_mode: false, display_layouts: Default::default(), display_modes: Default::default(), host_scales: Default::default(), auto_update: true }
    }
}

impl Settings {
    fn load(store: &Store) -> Self {
        let mut s: Self = std::fs::read_to_string(store.dir.join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        // 4:4:4 and HDR exclude each other (older versions let both be set; HDR won).
        if s.hdr {
            s.yuv444 = false;
        }
        s
    }
    fn save(&self, store: &Store) {
        let _ = std::fs::write(store.dir.join("settings.json"), serde_json::to_string_pretty(self).unwrap_or_default());
    }
    fn codec(&self) -> Option<Codec> {
        match self.codec.as_str() {
            "h264" => Some(Codec::H264),
            "hevc" => Some(Codec::Hevc),
            "av1" => Some(Codec::Av1),
            _ => None,
        }
    }
    /// Reasonable default bitrate: 20 Mbit/s for 1080p60 in H.264, scaled with the resolution and
    /// frame rate, plus 50 % for 4:4:4 (twice the colour samples) and 25 % for HDR (10-bit),
    /// less for HEVC (×0.7) and AV1 (×0.6). Codec "auto": the H.264 value, adjusted to
    /// the codec picked when the stream starts.
    fn suggested_bitrate(&self) -> u32 {
        let px = (self.width * self.height) as f64 / (1920.0 * 1080.0);
        let mut f = px * (self.fps as f64 / 60.0).sqrt();
        f *= self.codec().map_or(1.0, crate::session::codec_bitrate_factor);
        if self.hdr {
            f *= 1.25;
        } else if self.yuv444 {
            f *= 1.5;
        }
        ((20_000.0 * f) / 1000.0).round() as u32 * 1000
    }
}

// ---------------------------------------------------------------- hosts

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostRef {
    name: String,
    address: String,
    port: u16,
}

impl HostRef {
    fn key(&self) -> String {
        format!("{}:{}", self.address, self.port)
    }
}

#[derive(Debug, Clone, Default)]
struct HostStatus {
    online: bool,
    info: Option<ServerInfo>,
    checked: Option<Instant>,
}

enum Msg {
    Paired(HostRef, Result<KnownHost>),
    Apps(HostRef, Result<Vec<HostApp>>),
    /// Box art of an app (`cover_key`), decoded; None when the host has none.
    Cover(String, Option<egui::ColorImage>),
    Started(HostRef, Box<Result<Session>>),
    Quit(Result<()>),
    /// This computer's host has no account yet: show Host mode to create it.
    HostSetupNeeded,
}

enum Screen {
    Home,
    Pairing { host: HostRef, pin: String },
    Apps { host: HostRef, apps: Option<Vec<HostApp>>, error: Option<String> },
    Settings,
    Connecting { host: HostRef, since: Instant },
    /// First stream to a host that has screens: Simple, Double or Copy?
    ChooseScreenMode { host: HostRef, app_id: u32 },
    Streaming,
}

/// State a stream shortcut just changed, shown in the middle of the screen.
#[derive(Clone, Copy)]
enum Notice {
    Mouse { captured: bool },
    Mic { muted: bool },
    /// +M with no microphone sent in this stream.
    NoMic,
}

struct Stream {
    session: Session,
    host: HostRef,
    /// The app streamed (to start it again with other settings).
    app_id: u32,
    /// Relative mouse wanted (on by default; +Z toggles it).
    want_capture: bool,
    /// Relative mouse in effect: wanted and the window focused.
    captured: bool,
    fullscreen: bool,
    pressed: HashSet<u16>,
    /// Shortcut just used (+Z mouse, +M microphone): shown in the middle for 2 s.
    notice: Option<(Notice, Instant)>,
    /// (window start, frames presented at start, fps over the last window)
    fps_window: (Instant, u64, f64),
    /// The same for the frames received from the host: (at start, fps).
    recv_window: (u64, f64),
    /// Last focus state written to the log (diagnostics).
    dbg_focus: Option<bool>,
}

pub struct GuiApp {
    /// Always Some until drop (see `Drop for GuiApp`).
    rt: Option<tokio::runtime::Runtime>,
    store: Store,
    settings: Settings,
    screen: Screen,
    discovered: Arc<Mutex<Vec<HostRef>>>,
    status: Arc<Mutex<HashMap<String, HostStatus>>>,
    targets: Arc<Mutex<Vec<(HostRef, Option<Vec<u8>>, Option<String>)>>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    toast: Option<(String, Instant)>,
    updater: crate::updater::Updater,
    manual: String,
    stream: Option<Stream>,
    /// Mouse sent straight from the event loop while captured (see `FastMouse`).
    fast_mouse: Arc<FastMouse>,
    /// GPU video output (shared with the decode thread).
    video: VideoView,
    look: Look,
    /// Home: the "add a host" panel is open.
    show_add: bool,
    /// Settings: section to scroll to, and where each section was last frame.
    settings_jump: Option<usize>,
    section_tops: [f32; 4],
    /// Section picked in the side nav (shown as current until the user scrolls),
    /// and the settings scrolled to the bottom last frame.
    settings_pick: Option<usize>,
    settings_bottom: bool,
    /// Height of the pairing / connecting dialog last frame (to place it).
    dialog_h: f32,
    /// Microphones of this machine, listed when the settings open.
    mics: Option<Vec<moon_media::audio_io::InputDevice>>,
    /// Host waiting for the "forget this device?" confirmation.
    confirm_forget: Option<HostRef>,
    /// App box art by `cover_key`: None = the host has none.
    covers: HashMap<String, Option<egui::TextureHandle>>,
    /// System shortcut capture for this window (None: not possible here / not set up yet).
    keygrab: Option<crate::keygrab::KeyGrab>,
    keygrab_tried: bool,
    /// Host mode: pages and data of this computer's host.
    host: host_ui::HostPanel,
    /// Display menu over the stream (shortcut + E).
    display_menu: Option<crate::display_menu::DisplayMenu>,
    /// App of the stream being started.
    launching_app: u32,
    /// The stream restarts (display menu): keep the window's full screen state.
    restart_fullscreen: Option<bool>,
}

fn cover_key(h: &HostRef, app_id: u32) -> String {
    format!("{}#{app_id}", h.key())
}

pub fn run(store: Store) -> Result<()> {
    let vsync = Settings::load(&store).vsync;
    let opts = eframe::NativeOptions {
        viewport: {
            let vp = egui::ViewportBuilder::default().with_title("2moon").with_inner_size([1180.0, 760.0]).with_min_inner_size([640.0, 400.0]).with_app_id("2moon");
            // Title bar / taskbar icon (the .exe icon itself is embedded by build.rs).
            match eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
                Ok(icon) => vp.with_icon(icon),
                Err(_) => vp,
            }
        },
        glow_options: eframe::egui_glow::GlowConfiguration { vsync, ..Default::default() },
        ..Default::default()
    };
    let fast = Arc::new(FastMouse::default());
    let event_loop = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build().map_err(|e| anyhow::anyhow!("cannot open the window: {e}"))?;
    let f = fast.clone();
    let app = eframe::create_native("2moon", opts, Box::new(move |cc| Ok(Box::new(GuiApp::new(cc, store, f)))), &event_loop);
    event_loop.run_app(&mut FastInputLoop { app, fast, mods: Default::default() }).map_err(|e| anyhow::anyhow!("cannot open the window: {e}"))
}

/// `--gl-check` (Windows installer): tests the OpenGL renderer in a hidden window.
/// Exit 0: OK; 3: no OpenGL 2.0 (the installer adds Mesa); 4: other error; 5: timeout.
pub fn gl_check() -> i32 {
    // A window that never comes up must not block the installer.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(20));
        std::process::exit(5);
    });
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("2moon").with_inner_size([64.0, 64.0]).with_visible(false),
        ..Default::default()
    };
    // The app is only created once egui_glow has its context (and checked the version).
    let r = eframe::run_native(
        "2moon-gl-check",
        opts,
        Box::new(|cc| {
            if cc.gl.is_some() {
                std::process::exit(0);
            }
            Err("no OpenGL context".into())
        }),
    );
    let msg = match r {
        Ok(()) => return 4,
        Err(e) => e.to_string(),
    };
    eprintln!("{msg}");
    let m = msg.to_lowercase();
    if m.contains("opengl") || m.contains("glutin") || m.contains("wgl") {
        3
    } else {
        4
    }
}

/// While the mouse is captured, input goes to the host straight from the event loop,
/// not once per drawn frame through egui.
#[derive(Default)]
pub struct FastMouse(Mutex<FastMouseState>);

#[derive(Default)]
struct FastMouseState {
    /// Some while the stream has the mouse captured.
    ctl: Option<ControlSender>,
    /// Sub-pixel motion not sent yet (the compositor may report fractional deltas).
    rest: (f64, f64),
    /// Keys sent down through this path, released when capture ends.
    pressed: HashSet<u16>,
    /// A stream is on screen: shortcut modifiers + letter are our shortcuts.
    armed: bool,
    /// Shortcuts pressed, for the interface: (letter of the active layout, key, modifiers).
    shortcuts: Vec<(char, u16, u8)>,
    /// To wake the interface up when a shortcut comes in.
    egui: Option<egui::Context>,
}

/// Letters of our shortcuts (Ctrl+Alt+Shift+…, Ctrl+Option+Cmd+… on macOS): quit, mouse capture, fullscreen, stats, mic, display menu.
const SHORTCUT_LETTERS: [char; 6] = ['q', 'z', 'f', 's', 'm', 'e'];

impl FastMouse {
    /// Shortcuts are recognised (and kept from the host) only while a stream is shown.
    fn arm(&self, on: bool) {
        let mut st = self.0.lock().unwrap();
        st.armed = on;
        if !on {
            st.shortcuts.clear();
        }
    }

    fn set_egui(&self, ctx: egui::Context) {
        self.0.lock().unwrap().egui = Some(ctx);
    }

    /// A shortcut-modifiers+`letter` press (`letter`: what the key gives in the active layout,
    /// so Q is Q on AZERTY too). True: it is one of ours, taken from the event loop.
    fn shortcut(&self, letter: char, vk: u16, modifiers: u8) -> bool {
        let mut st = self.0.lock().unwrap();
        if !st.armed || !SHORTCUT_LETTERS.contains(&letter) {
            tracing::info!("{}+{letter}: not a shortcut here (stream shown: {})", crate::window::SHORTCUT_LABEL, st.armed);
            return false;
        }
        tracing::info!("shortcut {}+{letter} recognised", crate::window::SHORTCUT_LABEL);
        st.shortcuts.push((letter, vk, modifiers));
        if let Some(c) = &st.egui {
            c.request_repaint();
        }
        true
    }

    fn take_shortcuts(&self) -> Vec<(char, u16, u8)> {
        std::mem::take(&mut self.0.lock().unwrap().shortcuts)
    }

    fn set(&self, ctl: Option<ControlSender>) {
        let mut st = self.0.lock().unwrap();
        if let Some(old) = st.ctl.take() {
            for vk in st.pressed.drain() {
                old.input(&In::Key { down: false, vk, modifiers: 0 });
            }
        }
        st.pressed.clear();
        st.ctl = ctl;
        st.rest = (0.0, 0.0);
    }

    /// A physical key while captured. `shortcut`: the shortcut modifiers held, presses are left
    /// to the interface (its shortcuts); releases of keys sent here always go out here.
    fn key(&self, vk: u16, down: bool, repeat: bool, modifiers: u8, shortcut: bool) -> bool {
        let mut st = self.0.lock().unwrap();
        let Some(ctl) = st.ctl.clone() else { return false };
        if down {
            if shortcut && !st.pressed.contains(&vk) {
                return false;
            }
            // No auto-repeat: the host repeats held keys itself.
            if !repeat && st.pressed.insert(vk) {
                ctl.input(&In::Key { down: true, vk, modifiers });
            }
            true
        } else if st.pressed.remove(&vk) {
            ctl.input(&In::Key { down: false, vk, modifiers });
            true
        } else {
            false
        }
    }

    /// Sends the events if the mouse is captured; false: let egui have them.
    fn handle(&self, evs: &[In]) -> bool {
        let st = self.0.lock().unwrap();
        let Some(ctl) = &st.ctl else { return false };
        for ev in evs {
            ctl.input(ev);
        }
        true
    }

    fn motion(&self, dx: f64, dy: f64) -> bool {
        let mut st = self.0.lock().unwrap();
        let Some(ctl) = st.ctl.clone() else { return false };
        let (x, y) = (st.rest.0 + dx, st.rest.1 + dy);
        let (ix, iy) = (x.trunc(), y.trunc());
        st.rest = (x - ix, y - iy);
        if ix != 0.0 || iy != 0.0 {
            ctl.input(&In::MouseRel { dx: ix.clamp(-32768.0, 32767.0) as i16, dy: iy.clamp(-32768.0, 32767.0) as i16 });
        }
        true
    }
}

/// eframe's application with captured mouse input taken off the event loop first.
struct FastInputLoop<'a> {
    app: eframe::EframeWinitApplication<'a>,
    fast: Arc<FastMouse>,
    mods: winit::keyboard::ModifiersState,
}

impl winit::application::ApplicationHandler<eframe::UserEvent> for FastInputLoop<'_> {
    fn resumed(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        crate::screens::scan(el);
        self.app.resumed(el);
    }

    fn window_event(&mut self, el: &winit::event_loop::ActiveEventLoop, id: winit::window::WindowId, event: winit::event::WindowEvent) {
        use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
        // Screens may have been plugged, unplugged or changed meanwhile.
        if matches!(event, WindowEvent::Focused(true) | WindowEvent::ScaleFactorChanged { .. }) {
            crate::screens::scan(el);
        }
        let fast = match &event {
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => Some(inp::BUTTON_LEFT),
                    MouseButton::Right => Some(inp::BUTTON_RIGHT),
                    MouseButton::Middle => Some(inp::BUTTON_MIDDLE),
                    MouseButton::Back => Some(inp::BUTTON_X1),
                    MouseButton::Forward => Some(inp::BUTTON_X2),
                    MouseButton::Other(_) => None,
                };
                b.is_some_and(|b| self.fast.handle(&[In::MouseButton { down: *state == ElementState::Pressed, button: b }]))
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * 120.0) as i32, (y * 120.0) as i32),
                    MouseScrollDelta::PixelDelta(p) => ((p.x * 2.0) as i32, (p.y * 2.0) as i32),
                };
                let mut evs = Vec::with_capacity(2);
                if y != 0 {
                    evs.push(In::Scroll { amount: y.clamp(-32768, 32767) as i16 });
                }
                if x != 0 {
                    evs.push(In::HScroll { amount: x.clamp(-32768, 32767) as i16 });
                }
                self.fast.handle(&evs)
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                tracing::debug!("modifiers: {:?}", self.mods);
                false
            }
            WindowEvent::Focused(f) => {
                tracing::info!("window focus: {f}");
                false
            }
            WindowEvent::KeyboardInput { event: k, is_synthetic: false, .. } => match k.physical_key {
                winit::keyboard::PhysicalKey::Code(code) => crate::window::keycode_to_vk(code).is_some_and(|vk| {
                    let m = self.mods;
                    let bits = (m.shift_key() as u8) * inp::MOD_SHIFT | (m.control_key() as u8) * inp::MOD_CTRL | (m.alt_key() as u8) * inp::MOD_ALT | (m.super_key() as u8) * inp::MOD_META;
                    let shortcut = crate::window::shortcut_held(m);
                    let pressed = k.state == ElementState::Pressed;
                    // Diagnostics: only keys pressed with at least two of Ctrl / Alt / Shift / Cmd.
                    if pressed && (m.control_key() as u8 + m.alt_key() as u8 + m.shift_key() as u8 + m.super_key() as u8) >= 2 {
                        tracing::info!("combo key {code:?} (vk {vk:#04x}) mods {m:?} layout letter {:?} logical {:?}", crate::window::layout_letter(k), k.logical_key);
                    }
                    // Our shortcuts by the letter of the active layout: Ctrl+Alt is AltGr on
                    // Windows, the logical key egui gets is then empty and it falls back to
                    // the QWERTY position.
                    if shortcut && pressed && !k.repeat && crate::window::layout_letter(k).is_some_and(|l| self.fast.shortcut(l, vk, bits)) {
                        return true;
                    }
                    self.fast.key(vk, pressed, k.repeat, bits, shortcut)
                }),
                _ => false,
            },
            _ => false,
        };
        if !fast {
            self.app.window_event(el, id, event);
        }
    }

    fn device_event(&mut self, el: &winit::event_loop::ActiveEventLoop, id: winit::event::DeviceId, event: winit::event::DeviceEvent) {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event {
            if self.fast.motion(delta.0, delta.1) {
                return;
            }
        }
        self.app.device_event(el, id, event);
    }

    fn new_events(&mut self, el: &winit::event_loop::ActiveEventLoop, cause: winit::event::StartCause) {
        self.app.new_events(el, cause);
    }

    fn user_event(&mut self, el: &winit::event_loop::ActiveEventLoop, event: eframe::UserEvent) {
        self.app.user_event(el, event);
    }

    fn about_to_wait(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.about_to_wait(el);
    }

    fn suspended(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.suspended(el);
    }

    fn exiting(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.exiting(el);
    }

    fn memory_warning(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.memory_warning(el);
    }
}

fn client_for(store: &Store, h: &HostRef) -> GsClient {
    let mut c = GsClient::new(&h.address, h.port, store.identity.clone());
    if let Some(k) = store.find(&h.address, h.port) {
        c.server_cert = moon_proto::crypto::pem_decode_cert(&k.server_cert_pem).ok();
        c = c.with_remote(k.remote_id.as_deref());
    }
    c
}

impl Drop for GuiApp {
    fn drop(&mut self) {
        // The GUI runs inside `#[tokio::main]`: dropping a runtime there panics.
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl GuiApp {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("tokio runtime")
    }

    fn new(cc: &eframe::CreationContext<'_>, store: Store, fast_mouse: Arc<FastMouse>) -> Self {
        let mut look = Look::new(&cc.egui_ctx);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime");
        let (tx, rx) = mpsc::channel();
        let mut settings = Settings::load(&store);
        // Always open on the Client side (Host only when its account is still to be created).
        settings.host_mode = false;
        look.set_host_mode(false, false);
        fast_mouse.set_egui(cc.egui_ctx.clone());
        let app = Self {
            rt: Some(rt),
            store,
            settings,
            screen: Screen::Home,
            discovered: Default::default(),
            status: Default::default(),
            targets: Default::default(),
            tx,
            rx,
            toast: None,
            updater: Default::default(),
            manual: String::new(),
            stream: None,
            fast_mouse,
            video: VideoView::default(),
            look,
            show_add: false,
            settings_jump: None,
            section_tops: [f32::MAX; 4],
            settings_pick: None,
            settings_bottom: false,
            dialog_h: 520.0,
            mics: None,
            confirm_forget: None,
            covers: HashMap::new(),
            keygrab: None,
            keygrab_tried: false,
            display_menu: None,
            launching_app: 0,
            restart_fullscreen: None,
            host: Default::default(),
        };
        app.start_discovery(cc.egui_ctx.clone());
        // The host of this computer was just installed (no account yet): open Host mode
        // so the account is created here rather than in a browser.
        if !app.settings.host_mode {
            let (tx, ctx) = (app.tx.clone(), cc.egui_ctx.clone());
            let port = crate::host_api::HostApi::local().map(|a| a.port()).unwrap_or(crate::host_api::DEFAULT_ADMIN_PORT);
            app.rt().spawn(async move {
                if crate::host_api::setup_required(port).await == Some(true) {
                    let _ = tx.send(Msg::HostSetupNeeded);
                    ctx.request_repaint();
                }
            });
        }
        let mut app = app;
        if let Ok(target) = std::env::var("MOON_GUI_AUTOLAUNCH") {
            let (address, port) = crate::split_host_port(&target);
            let h = HostRef { name: address.clone(), address, port };
            app.launch(&cc.egui_ctx, h, std::env::var("MOON_GUI_APP").ok().and_then(|a| a.parse().ok()).unwrap_or(1));
        }
        app.start_polling(cc.egui_ctx.clone());
        app
    }

    /// Browse `_nvstream._tcp` continuously (this computer's own host left out).
    fn start_discovery(&self, ctx: egui::Context) {
        let found = self.discovered.clone();
        std::thread::spawn(move || {
            let Ok(mdns) = mdns_sd::ServiceDaemon::new() else { return };
            let Ok(rx) = mdns.browse("_nvstream._tcp.local.") else { return };
            while let Ok(ev) = rx.recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
                    let addrs = info.get_addresses();
                    // This computer's own host (Host mode): not a computer to play on.
                    if is_this_computer(addrs.iter().map(|a| a.to_ip_addr())) {
                        continue;
                    }
                    // Prefer IPv4, then global IPv6.
                    let addr = addrs.iter().find(|a| a.is_ipv4()).or_else(|| addrs.iter().next());
                    let Some(addr) = addr else { continue };
                    let name = info.get_fullname().trim_end_matches("._nvstream._tcp.local.").to_string();
                    let h = HostRef { name, address: addr.to_string(), port: info.get_port() };
                    let mut f = found.lock().unwrap();
                    match f.iter_mut().find(|x| x.name == h.name && x.port == h.port) {
                        // Same host seen again: switch to IPv4 when it shows up.
                        Some(x) if !x.address.contains('.') && h.address.contains('.') => {
                            x.address = h.address;
                            ctx.request_repaint();
                        }
                        Some(_) => {}
                        None => {
                            f.push(h);
                            ctx.request_repaint();
                        }
                    }
                }
            }
        });
    }

    /// Refresh every host's serverinfo every few seconds.
    fn start_polling(&self, ctx: egui::Context) {
        let (targets, status, identity) = (self.targets.clone(), self.status.clone(), self.store.identity.clone());
        self.rt().spawn(async move {
            loop {
                let list = targets.lock().unwrap().clone();
                let mut tasks = Vec::new();
                for (h, cert, remote) in list {
                    let mut c = GsClient::new(&h.address, h.port, identity.clone()).with_remote(remote.as_deref());
                    c.server_cert = cert;
                    tasks.push(tokio::spawn(async move { (h.key(), tokio::time::timeout(Duration::from_secs(3), c.server_info()).await.ok().and_then(|r| r.ok())) }));
                }
                for t in tasks {
                    if let Ok((k, info)) = t.await {
                        let mut s = status.lock().unwrap();
                        let e = s.entry(k).or_default();
                        e.online = info.is_some();
                        if info.is_some() {
                            e.info = info;
                        }
                        e.checked = Some(Instant::now());
                    }
                }
                ctx.request_repaint();
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    fn saved_hosts(&self) -> Vec<HostRef> {
        self.store
            .hosts
            .iter()
            .map(|k| HostRef { name: if k.name.trim().is_empty() { k.address.clone() } else { k.name.clone() }, address: k.address.clone(), port: k.http_port })
            .collect()
    }

    /// Hosts to query: the saved ones and every host found on the network (even those
    /// shown under a saved entry: their uuid is what tells them apart).
    fn poll_hosts(&self) -> Vec<HostRef> {
        let mut v = self.saved_hosts();
        for d in self.discovered.lock().unwrap().iter() {
            if !v.iter().any(|h| h.key() == d.key()) {
                v.push(d.clone());
            }
        }
        v
    }

    /// Hosts shown on the home screen: a host found on the network is left out when it
    /// is already saved (same address, same name, or the same host by its uuid, e.g. one
    /// added by its remote access code).
    fn all_hosts(&self) -> Vec<HostRef> {
        let mut v = self.saved_hosts();
        let status = self.status.lock().unwrap();
        let uuid_of = |h: &HostRef| status.get(&h.key()).and_then(|s| s.info.as_ref()).map(|i| i.uuid.clone()).filter(|u| !u.is_empty());
        for d in self.discovered.lock().unwrap().iter() {
            let same_uuid = uuid_of(d).is_some_and(|u| self.store.hosts.iter().any(|k| k.uuid.eq_ignore_ascii_case(&u)));
            if !same_uuid && !v.iter().any(|h| h.key() == d.key() || (h.name == d.name && h.port == d.port)) {
                v.push(d.clone());
            }
        }
        v
    }

    /// Keep the remote access code of paired hosts (sent by the host over HTTPS).
    fn learn_remote_ids(&mut self) {
        let status = self.status.lock().unwrap();
        let mut changed = false;
        // A host added by its code and now seen on the local network: use its local
        // address (direct, faster) and keep the code for when it is out of reach.
        let found: Vec<(String, HostRef)> = self
            .discovered
            .lock()
            .unwrap()
            .iter()
            .filter_map(|d| status.get(&d.key()).and_then(|s| s.info.as_ref()).map(|i| (i.uuid.clone(), d.clone())))
            .filter(|(u, _)| !u.is_empty())
            .collect();
        for k in &mut self.store.hosts {
            if moon_tunnel::parse_id(&k.address).is_none() {
                continue;
            }
            if let Some((_, d)) = found.iter().find(|(u, _)| u.eq_ignore_ascii_case(&k.uuid)) {
                tracing::info!("{} found on the local network at {}: direct connection, remote access as a fallback", k.name, d.address);
                if k.remote_id.is_none() {
                    k.remote_id = Some(k.address.clone());
                }
                k.address = d.address.clone();
                k.http_port = d.port;
                changed = true;
            }
        }
        for k in &mut self.store.hosts {
            let key = format!("{}:{}", k.address, k.http_port);
            if let Some(id) = status.get(&key).and_then(|s| s.info.as_ref()).filter(|i| i.paired).and_then(|i| i.remote_id.clone()) {
                if k.remote_id.as_ref() != Some(&id) {
                    k.remote_id = Some(id);
                    changed = true;
                }
            }
        }
        drop(status);
        if changed {
            let _ = self.store.save();
        }
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn is_paired(&self, h: &HostRef) -> bool {
        self.store.find(&h.address, h.port).is_some()
    }

    // ------------------------------------------------------------ actions

    fn start_pairing(&mut self, h: HostRef) {
        let pin = format!("{:04}", rand::random::<u16>() % 10000);
        let mut c = client_for(&self.store, &h);
        c.server_cert = None;
        let (tx, p, hr) = (self.tx.clone(), pin.clone(), h.clone());
        let device = crate::device_name();
        self.rt().spawn(async move {
            let r = async {
                c.pair(&p, &device).await?;
                let info = c.server_info().await?;
                Ok(KnownHost {
                    name: info.hostname.clone(),
                    uuid: info.uuid.clone(),
                    address: c.host.clone(),
                    http_port: c.http_port,
                    server_cert_pem: moon_proto::crypto::pem_encode_cert(c.server_cert.as_ref().unwrap()),
                    remote_id: info.remote_id.clone().or_else(|| c.remote.map(|r| r.to_string())),
                })
            }
            .await;
            let _ = tx.send(Msg::Paired(hr, r));
        });
        self.screen = Screen::Pairing { host: h, pin };
    }

    fn open_apps(&mut self, h: HostRef) {
        let c = client_for(&self.store, &h);
        let (tx, hr) = (self.tx.clone(), h.clone());
        self.rt().spawn(async move {
            let r = c.app_list().await;
            let _ = tx.send(Msg::Apps(hr, r));
        });
        self.screen = Screen::Apps { host: h, apps: None, error: None };
    }

    /// Download and decode the box art of every app (kept until replaced, so no flicker on refresh).
    fn fetch_covers(&self, h: &HostRef, apps: &[HostApp]) {
        for a in apps {
            let c = client_for(&self.store, h);
            let (tx, key, id) = (self.tx.clone(), cover_key(h, a.id), a.id);
            self.rt().spawn(async move {
                let img = match c.app_asset(id).await {
                    Ok(Some(bytes)) => tokio::task::spawn_blocking(move || {
                        let rgba = image::load_from_memory(&bytes).ok()?.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
                    })
                    .await
                    .ok()
                    .flatten(),
                    _ => None,
                };
                let _ = tx.send(Msg::Cover(key, img));
            });
        }
    }

    fn launch(&mut self, ctx: &egui::Context, h: HostRef, app_id: u32) {
        if self.host_launch_mode(&h) == crate::display_menu::LaunchMode::Ask {
            self.screen = Screen::ChooseScreenMode { host: h, app_id };
            return;
        }
        self.launch_after(ctx, h, app_id, None);
    }

    /// The host's screens as its serverinfo last told them, and the mode saved for it.
    fn host_launch_mode(&self, h: &HostRef) -> crate::display_menu::LaunchMode {
        let info = self.status.lock().unwrap().get(&h.key()).and_then(|s| s.info.clone());
        crate::display_menu::launch_mode(info.as_ref(), self.settings.display_modes.get(&h.key()).copied())
    }

    /// The host's main screen (width, height), for a Copy stream.
    fn host_main_screen(&self, h: &HostRef) -> Option<(u32, u32)> {
        self.status.lock().unwrap().get(&h.key()).and_then(|s| s.info.as_ref()?.main_screen).map(|(w, h, _)| (w, h))
    }

    /// Start a stream, once `previous` (the stream it replaces) is stopped.
    fn launch_after(&mut self, ctx: &egui::Context, h: HostRef, app_id: u32, previous: Option<Session>) {
        self.launching_app = app_id;
        // « Cet écran »: the screen the window is on, as it is now.
        let mut scale_percent = 0;
        if self.settings.match_screen {
            let fullscreen = self.restart_fullscreen.unwrap_or(self.settings.fullscreen);
            if let Some(((w, h), pct)) = crate::screens::this_screen(crate::screens::current(ctx), fullscreen) {
                (self.settings.width, self.settings.height) = (w, h);
                scale_percent = pct;
            }
        }
        if self.settings.scale > 0 {
            scale_percent = self.settings.scale;
        }
        // A scale picked in the display menu for this host wins.
        if let Some(&p) = self.settings.host_scales.get(&h.key()) {
            scale_percent = p;
        }
        // Copy: the host's main screen as it is, at its size (the settings stay as they are).
        let screen_mode = match self.host_launch_mode(&h) {
            crate::display_menu::LaunchMode::Use(m) => Some(m),
            _ => None,
        };
        let copy_main = self.status.lock().unwrap().get(&h.key()).and_then(|s| s.info.as_ref()?.main_screen).filter(|_| screen_mode == Some(moon_proto::screen::ScreenMode::Copy));
        if copy_main.is_some() {
            scale_percent = 0;
        }
        let s = &self.settings;
        let (width, height, fps) = copy_main.map(|m| crate::display_menu::copy_stream(m, s.fps)).unwrap_or((s.width, s.height, s.fps));
        let stream = StreamConfig {
            width,
            height,
            fps,
            bitrate_kbps: s.bitrate_kbps,
            audio_channels: s.audio_channels,
            audio_mask: match s.audio_channels {
                6 => 0x3f,
                8 => 0x63f,
                _ => 0x3,
            },
            ..StreamConfig::default()
        };
        let opts = SessionOptions { stream, app_id: Some(app_id), audio_output: true, decode: true, codec: s.codec(), hw_decode: s.hw_decode, mic: s.mic, mic_device: s.mic_device.clone(), yuv444: s.yuv444, hdr: s.hdr, zero_copy: Some(self.video.zero_copy_flag()), screen_mode, scale_percent, bitrate_follows_codec: s.codec().is_none() && s.bitrate_kbps == s.suggested_bitrate() };
        // Decoded YUV frames go straight to the GPU renderer: no CPU colour conversion.
        let generation = self.video.reset(s.fps, !s.min_latency);
        let (view, sink_ctx) = (self.video.clone(), ctx.clone());
        let sink = Box::new(move |f: crate::session::Decoded<'_>, index: u32| {
            view.put(generation, f, index);
            sink_ctx.request_repaint();
        });
        let c = client_for(&self.store, &h);
        let (tx, hr) = (self.tx.clone(), h.clone());
        self.rt().spawn(async move {
            if let Some(p) = previous {
                let _ = tokio::task::spawn_blocking(move || p.stop()).await;
            }
            let r = Session::start(&c, opts, sink).await;
            let _ = tx.send(Msg::Started(hr, Box::new(r)));
        });
        self.screen = Screen::Connecting { host: h, since: Instant::now() };
    }

    fn quit_app(&mut self, h: &HostRef) {
        let c = client_for(&self.store, h);
        let tx = self.tx.clone();
        self.rt().spawn(async move {
            let _ = tx.send(Msg::Quit(c.cancel().await));
        });
    }

    fn end_stream(&mut self, ctx: &egui::Context, why: Option<String>) {
        self.display_menu = None;
        self.fast_mouse.set(None);
        self.fast_mouse.arm(false);
        if let Some(g) = self.keygrab.as_mut() {
            g.set(false, None);
        }
        if let Some(st) = self.stream.take() {
            for vk in st.pressed.iter() {
                st.session.control.input(&In::Key { down: false, vk: *vk, modifiers: 0 });
            }
            let quit = self.settings.quit_app_on_exit;
            let c = client_for(&self.store, &st.host);
            let summary = st.session.stats.summary();
            tracing::info!("stream ended: {summary}");
            if let Some(l) = st.session.stats.latency.overall() {
                let net = st.session.control.rtt_ms() as f64 / 2.0;
                tracing::info!("latency: {:.1} ms on average over {} frames = host {:.1} + network {:.1} + client {:.1} (of which decoded, waiting to be drawn {:.1})", l.host_ms + net + l.client_ms, l.frames, l.host_ms, net, l.client_ms, l.wait_ms);
            }
            std::thread::spawn(move || st.session.stop());
            self.video.reset(60, true);
            if quit {
                self.rt().spawn(async move {
                    let _ = c.cancel().await;
                });
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Title("2moon".into()));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        // The decoder was what asked for repaints: without this the window keeps
        // showing the last video frame until the next input event.
        ctx.request_repaint();
        if let Some(w) = why {
            self.toast(w);
        }
        self.screen = Screen::Home;
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Paired(h, Ok(k)) => {
                    let name = k.name.clone();
                    let _ = self.store.upsert(k);
                    self.toast(format!("Appairé avec {name}"));
                    self.open_apps(h);
                }
                Msg::Paired(_, Err(e)) => {
                    self.toast(format!("Échec de l'appairage : {e:#}"));
                    self.screen = Screen::Home;
                }
                Msg::Apps(h, r) => {
                    if let Screen::Apps { host, apps, error } = &mut self.screen {
                        if *host == h {
                            match r {
                                Ok(a) => {
                                    *apps = Some(a.clone());
                                    self.fetch_covers(&h, &a);
                                }
                                Err(e) => *error = Some(format!("{e:#}")),
                            }
                        }
                    }
                }
                Msg::Started(h, r) => match *r {
                    Ok(session) => {
                        let fullscreen = self.restart_fullscreen.take().unwrap_or(self.settings.fullscreen);
                        if fullscreen {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                        }
                        self.restore_display_layout(ctx, &h);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("2moon — {}", h.name)));
                        self.stream = Some(Stream {
                            session,
                            host: h,
                            app_id: self.launching_app,
                            want_capture: true,
                            captured: false,
                            fullscreen,
                            pressed: HashSet::new(),
                            notice: None,
                            fps_window: (Instant::now(), 0, 0.0),
                            recv_window: (0, 0.0),
                            dbg_focus: None,
                        });
                        self.screen = Screen::Streaming;
                    }
                    Err(e) => {
                        if self.restart_fullscreen.take() == Some(true) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                        }
                        self.toast(format!("Impossible de démarrer le stream : {e:#}"));
                        self.screen = Screen::Home;
                    }
                },
                Msg::Cover(key, img) => {
                    let tex = img.map(|i| ctx.load_texture(format!("cover {key}"), i, egui::TextureOptions::LINEAR));
                    self.covers.insert(key, tex);
                }
                Msg::Quit(r) => match r {
                    Ok(()) => self.toast("Application fermée sur l'hôte"),
                    Err(e) => self.toast(format!("Échec : {e:#}")),
                },
                Msg::HostSetupNeeded => {
                    // Not while streaming; not saved, the next start shows the usual mode.
                    if self.stream.is_none() && !self.settings.host_mode {
                        self.settings.host_mode = true;
                        self.look.set_host_mode(true, true);
                        self.host.show_section(host_ui::HostTab::Session);
                        self.host.dirty_all();
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- UI

impl eframe::App for GuiApp {
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl {
            self.video.destroy(gl);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_messages(&ctx);
        // Keep the host poller's target list current (not while streaming: this runs every frame).
        if !matches!(self.screen, Screen::Streaming) {
            let list: Vec<(HostRef, Option<Vec<u8>>, Option<String>)> = self
                .poll_hosts()
                .into_iter()
                .map(|h| {
                    let k = self.store.find(&h.address, h.port);
                    let cert = k.and_then(|k| moon_proto::crypto::pem_decode_cert(&k.server_cert_pem).ok());
                    (h, cert, k.and_then(|k| k.remote_id.clone()))
                })
                .collect();
            *self.targets.lock().unwrap() = list;
            self.learn_remote_ids();
            let rt = self.rt.as_ref().expect("tokio runtime");
            self.updater.tick(rt, self.settings.auto_update);
        }

        if matches!(self.screen, Screen::Streaming) {
            if !self.keygrab_tried {
                self.keygrab_tried = true;
                use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
                match (frame.display_handle(), frame.window_handle()) {
                    (Ok(d), Ok(w)) => self.keygrab = crate::keygrab::KeyGrab::new(d.as_raw(), w.as_raw()),
                    (d, w) => tracing::warn!("no window handle for shortcut capture (display: {:?}, window: {:?})", d.err(), w.err()),
                }
                tracing::info!("system shortcut capture: {}", if self.keygrab.is_some() { "set up" } else { "not possible" });
            }
            self.stream_ui(ui, &ctx);
            return;
        }

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let full = ui.max_rect();
            let host_mode = self.settings.host_mode;
            let scene = match self.screen {
                _ if host_mode => Scene::Home,
                Screen::Home => Scene::Home,
                Screen::Pairing { .. } | Screen::Connecting { .. } | Screen::ChooseScreenMode { .. } => Scene::Centered,
                _ => Scene::Side,
            };
            self.look.paint_backdrop(ui.painter(), full, scene);
            if scene == Scene::Centered {
                self.dialog_ui(ui, full);
                return;
            }
            let header = Rect::from_min_size(full.min, vec2(full.width(), 76.0));
            self.header_ui(ui, header);
            let body = Rect::from_min_max(pos2(full.left(), header.bottom()), full.max);
            // Content fades in once the moons have swapped places.
            let fade = self.look.content_opacity();
            let body = body.translate(vec2(0.0, self.look.content_offset()));
            let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
            bui.multiply_opacity(fade);
            if host_mode {
                self.host_ui(&mut bui, body, &ctx);
                return;
            }
            match &self.screen {
                Screen::Home => self.home_ui(&mut bui),
                Screen::Apps { host, apps, error } => {
                    let (host, apps, error) = (host.clone(), apps.clone(), error.clone());
                    self.apps_ui(&mut bui, &ctx, host, apps, error);
                }
                Screen::Settings => self.settings_ui(&mut bui, body),
                _ => {}
            }
        });

        self.forget_dialog(&ctx);

        if let Some((msg, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(4) {
                egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0]).show(&ctx, |ui| {
                    egui::Frame::new().fill(th::SURFACE).stroke(Stroke::new(1.0, th::BORDER)).corner_radius(255).inner_margin(egui::Margin::symmetric(18, 12)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            th::phase(ui, 14.0, 2, th::ACCENT);
                            ui.label(RichText::new(msg).font(th::body(14.0)).color(th::TEXT2));
                        });
                    });
                });
                ctx.request_repaint_after(Duration::from_millis(200));
            } else {
                self.toast = None;
            }
        }
    }
}

/// A centred column of at most `max_w` (side padding 40, 20 when narrow); `add` gets its width.
fn column<R>(ui: &mut egui::Ui, max_w: f32, add: impl FnOnce(&mut egui::Ui, f32) -> R) -> R {
    let avail = ui.available_width();
    let pad = if avail < 800.0 { 20.0 } else { 40.0 };
    let w = (avail - 2.0 * pad).min(max_w).max(200.0);
    let side = ((avail - w) / 2.0).max(0.0);
    let spacing = ui.spacing().item_spacing;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(side);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = spacing;
            ui.set_width(w);
            add(ui, w)
        })
        .inner
    })
    .inner
}

/// Lay `items` out in a grid of equal columns (CSS `repeat(auto-fill, minmax(min_w, 1fr))`).
fn grid<T>(ui: &mut egui::Ui, items: &[T], min_w: f32, gap: f32, mut cell: impl FnMut(&mut egui::Ui, &T)) {
    let w = ui.available_width();
    let cols = (((w + gap) / (min_w + gap)).floor() as usize).max(1);
    let cw = (w - gap * (cols - 1) as f32) / cols as f32;
    for row in items.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for it in row {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.set_width(cw);
                    cell(ui, it);
                });
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
    }
}

/// Bold label with an optional muted description under it.
fn label_desc(ui: &mut egui::Ui, label: &str, desc: Option<&str>) {
    ui.spacing_mut().item_spacing.y = 2.0;
    th::text(ui, label, th::semibold(15.0), th::TEXT);
    if let Some(d) = desc {
        th::text(ui, d, th::body(13.0), th::MUTED);
    }
}

/// One settings row (padding 22×28, divider under it unless last).
fn row(ui: &mut egui::Ui, last: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().inner_margin(egui::Margin::symmetric(28, 22)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
        add(ui);
    });
    if !last {
        th::rule(ui, th::DIVIDER);
    }
}

/// Height of `label_desc` at width `w`.
fn label_desc_height(ui: &egui::Ui, label: &str, desc: Option<&str>, w: f32) -> f32 {
    let p = ui.painter();
    let mut h = p.layout(label.into(), th::semibold(15.0), th::TEXT, w).size().y;
    if let Some(d) = desc {
        h += 2.0 + p.layout(d.into(), th::body(13.0), th::MUTED, w).size().y;
    }
    h
}

/// Label (+ description) on the left, `right` (of natural size `right_size`) on the right,
/// both vertically centred; stacked when too narrow.
fn split_row(ui: &mut egui::Ui, right_size: Vec2, label: &str, desc: Option<&str>, right: impl FnOnce(&mut egui::Ui)) {
    let w = ui.available_width();
    if right_size.x + 24.0 + 180.0 > w {
        label_desc(ui, label, desc);
        ui.add_space(6.0);
        right(ui);
        return;
    }
    let lw = w - right_size.x - 24.0;
    let lh = label_desc_height(ui, label, desc, lw);
    let h = lh.max(right_size.y);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(lw, h), Layout::top_down(Align::Min), |ui| {
            ui.set_width(lw);
            ui.add_space((h - lh) / 2.0);
            label_desc(ui, label, desc);
        });
        ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::right_to_left(Align::Center), |ui| {
            ui.set_height(h);
            right(ui);
        });
    });
}

fn seg_row<T: PartialEq + Clone>(ui: &mut egui::Ui, last: bool, label: &str, value: &mut T, opts: &[(T, &str)], mono: bool, min_w: f32) {
    row(ui, last, |ui| {
        let labels: Vec<&str> = opts.iter().map(|o| o.1).collect();
        let sw = th::segmented_width(ui, &labels, mono, min_w);
        split_row(ui, vec2(sw, 50.0), label, None, |ui| {
            th::segmented(ui, value, opts, mono, min_w);
        });
    });
}

/// Picture format, then the resolutions this screen offers in it (min to max).
fn resolution_rows(ui: &mut egui::Ui, s: &mut Settings) {
    use crate::screens::{self, Ratio, THIS_SCREEN};
    let screen = screens::current(ui.ctx());
    let before = s.ratio.clone();
    let ratios = screens::RATIOS.map(|(v, l)| (v.to_string(), l));
    seg_row(ui, false, "Format d'image", &mut s.ratio, &ratios, false, 0.0);
    let options = screens::options(Ratio::from_setting(&s.ratio), screen);
    let list: Vec<(u32, u32)> = options.iter().map(|o| o.0).filter(|&r| r != THIS_SCREEN).collect();
    // New format, or a size this screen does not offer: the closest one it does.
    if !s.match_screen && (s.ratio != before || !list.contains(&(s.width, s.height))) {
        if let Some((w, h)) = screens::closest(&list, (s.width, s.height)) {
            (s.width, s.height) = (w, h);
        }
    }
    let opts: Vec<((u32, u32), &str)> = options.iter().map(|(r, l)| (*r, l.as_str())).collect();
    let desc = screens::describe(screen);
    let mut res = if s.match_screen { THIS_SCREEN } else { (s.width, s.height) };
    row(ui, false, |ui| {
        let names: Vec<&str> = opts.iter().map(|o| o.1).collect();
        let sw = th::segmented_width(ui, &names, true, 0.0);
        split_row(ui, vec2(sw, 50.0), "Résolution", desc.as_deref(), |ui| {
            th::segmented(ui, &mut res, &opts, true, 0.0);
        });
    });
    s.match_screen = res == THIS_SCREEN;
    (s.width, s.height) = match (s.match_screen, screens::this_screen(screen, s.fullscreen)) {
        (true, Some((size, _))) => size,
        _ if s.match_screen => (s.width, s.height),
        _ => res,
    };
}

/// Frame rate, with what this screen can show of it.
fn fps_row(ui: &mut egui::Ui, s: &mut Settings) {
    let note = crate::screens::fps_note(crate::screens::current(ui.ctx()), s.fps);
    row(ui, false, |ui| {
        let labels: Vec<&str> = crate::screens::FPS.iter().map(|o| o.1).collect();
        let sw = th::segmented_width(ui, &labels, true, 52.0);
        split_row(ui, vec2(sw, 50.0), "Images par seconde", (!note.is_empty()).then_some(note.as_str()), |ui| {
            th::segmented(ui, &mut s.fps, &crate::screens::FPS, true, 52.0);
        });
    });
}

/// Scale of the host's desktop (0: automatic, that of this screen with « Cet écran »).
const SCALES: [(u32, &str); 6] = [(0, "Auto"), (100, "100 %"), (125, "125 %"), (150, "150 %"), (175, "175 %"), (200, "200 %")];

fn scale_row(ui: &mut egui::Ui, s: &mut Settings) {
    let before = s.scale;
    row(ui, false, |ui| {
        let labels: Vec<&str> = SCALES.iter().map(|o| o.1).collect();
        let sw = th::segmented_width(ui, &labels, true, 0.0);
        split_row(ui, vec2(sw, 50.0), "Mise à l'échelle", Some("Taille de l'interface de l'hôte. Auto : comme cet écran."), |ui| {
            th::segmented(ui, &mut s.scale, &SCALES, true, 0.0);
        });
    });
    // A new choice here replaces those made per host in the display menu.
    if s.scale != before {
        s.host_scales.clear();
    }
}

enum UpdateAction {
    Install,
    Open(String),
}

/// On the home screen: a new version, ready to install (macOS) or to download.
fn update_card(ui: &mut egui::Ui, state: &crate::updater::State) -> Option<UpdateAction> {
    use crate::updater::State;
    let (title, desc, button, action) = match state {
        State::Ready(m, _) => (format!("2moon {} est prête", m.version), "Téléchargée et vérifiée. 2moon redémarre pour l'installer.", "Installer et redémarrer", UpdateAction::Install),
        State::Available(m) => (format!("2moon {} est disponible", m.version), "Signature vérifiée.", "Voir la version", UpdateAction::Open(crate::updater::page(m))),
        _ => return None,
    };
    let mut clicked = false;
    th::card(th::ACCENT).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                th::text(ui, &title, th::semibold(16.0), th::TEXT);
                th::text(ui, desc, th::body(13.0), th::MUTED);
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clicked = th::button(ui, th::Btn::Light, None, button, None, true).clicked();
            });
        });
    });
    ui.add_space(16.0);
    clicked.then_some(action)
}

/// The app's version and where updates stand; true when « Rechercher » is clicked.
fn version_row(ui: &mut egui::Ui, state: &crate::updater::State) -> bool {
    use crate::updater::{State, CURRENT};
    let status = match state {
        State::Idle => String::new(),
        State::Checking => " · recherche…".into(),
        State::UpToDate => " · à jour".into(),
        State::Available(m) => format!(" · {} disponible", m.version),
        State::Downloading(m) => format!(" · téléchargement de {}…", m.version),
        State::Ready(m, _) => format!(" · {} prête (voir l'accueil)", m.version),
        State::Installing => " · installation…".into(),
        State::Failed(e) => format!(" · échec : {}", e.chars().take(80).collect::<String>()),
    };
    let desc = format!("2moon {CURRENT}{status}");
    let mut clicked = false;
    row(ui, true, |ui| {
        split_row(ui, vec2(150.0, 44.0), "Version", Some(&desc), |ui| {
            let busy = matches!(state, State::Checking | State::Downloading(_) | State::Installing);
            clicked = th::button(ui, th::Btn::Outline, None, "Rechercher", Some(150.0), !busy).clicked();
        });
    });
    clicked
}

fn toggle_row(ui: &mut egui::Ui, last: bool, label: &str, desc: &str, value: &mut bool) {
    row(ui, last, |ui| {
        split_row(ui, vec2(52.0, 30.0), label, (!desc.is_empty()).then_some(desc), |ui| {
            th::switch(ui, value).on_hover_text(label);
        });
    });
}

/// A settings section: panel with a phase glyph + title header. Records where it is for the side nav.
fn section(ui: &mut egui::Ui, idx: usize, title: &str, tops: &mut [f32; 4], jump: &mut Option<usize>, add: impl FnOnce(&mut egui::Ui)) {
    let r = th::panel()
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::new().inner_margin(egui::Margin::symmetric(28, 20)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    th::phase(ui, 18.0, idx as u8, th::ACCENT);
                    ui.add_space(4.0);
                    ui.label(RichText::new(title).font(th::display(20.0)).color(th::TEXT));
                });
            });
            th::rule(ui, th::DIVIDER);
            add(ui);
        })
        .response
        .rect;
    tops[idx] = r.top();
    if *jump == Some(idx) {
        ui.scroll_to_rect(r, Some(Align::TOP));
        *jump = None;
    }
    ui.add_space(32.0);
}

/// Section a side nav shows as current: the one clicked until the user scrolls;
/// else, scrolled to the bottom (`bottom`: the view's bottom edge), the last one in
/// view; else the last one whose top went past `line`.
pub(super) fn nav_active(ui: &egui::Ui, tops: &[f32], line: f32, bottom: Option<f32>, pick: &mut Option<usize>) -> usize {
    if ui.input(|i| i.smooth_scroll_delta != Vec2::ZERO || i.pointer.is_decidedly_dragging()) {
        *pick = None;
    }
    if let Some(p) = *pick {
        return p;
    }
    let mut active = 0;
    for (i, top) in tops.iter().enumerate() {
        if *top <= line || bottom.is_some_and(|b| *top < b - 40.0) {
            active = i;
        }
    }
    active
}

/// The scroll area shows its end.
pub(super) fn scrolled_to_bottom<R>(out: &egui::scroll_area::ScrollAreaOutput<R>) -> bool {
    out.content_size.y > out.inner_rect.height() + 1.0 && out.state.clamped_offset().y + out.inner_rect.height() >= out.content_size.y - 2.0
}

const SECTIONS: [&str; 4] = ["Vidéo", "Audio et micro", "Affichage", "Session"];

/// The Client / Host switch of the header (a two-button radio group, as in the design):
/// Client in bone white, Host in the accent. True when the mode changed.
fn mode_switch(ui: &mut egui::Ui, r: Rect, host: &mut bool) -> bool {
    let p = ui.painter();
    p.rect(r, 14.0, th::alpha(th::BG, 0.6), Stroke::new(1.0, th::white(0.14)), egui::StrokeKind::Inside);
    let inner = r.shrink(4.0);
    let half = (inner.width() - 4.0) / 2.0;
    let mut changed = false;
    for (i, (label, is_host)) in [("Client", false), ("Hôte", true)].into_iter().enumerate() {
        let br = Rect::from_min_size(pos2(inner.left() + i as f32 * (half + 4.0), inner.top()), vec2(half, inner.height()));
        let resp = ui.interact(br, ui.scope_id().with(("mode", i)), Sense::click());
        let on = *host == is_host;
        let (bg, fg, dot) = match (on, is_host) {
            (true, false) => (th::TEXT, th::BG, th::BG),
            (true, true) => (th::ACCENT, th::BG, th::BG),
            (false, false) => (Color32::TRANSPARENT, th::MUTED, th::TEXT),
            (false, true) => (Color32::TRANSPARENT, th::MUTED, th::ACCENT),
        };
        let p = ui.painter();
        if on {
            p.rect_filled(br, 10.0, bg);
        } else if resp.hovered() {
            p.rect_filled(br, 10.0, th::white(0.06));
        }
        let g = p.layout_no_wrap(label.into(), th::semibold(14.0), fg);
        let x = br.center().x - (g.size().x + 22.0) / 2.0;
        p.circle_filled(pos2(x + 7.0, br.center().y), 6.0, dot);
        p.galley(pos2(x + 22.0, br.center().y - g.size().y / 2.0), g, fg);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            *host = is_host;
            changed = true;
        }
    }
    changed
}

impl GuiApp {
    fn header_ui(&mut self, ui: &mut egui::Ui, r: Rect) {
        let p = ui.painter();
        p.rect_filled(r, 0.0, th::alpha(th::BG, 0.45));
        p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0, th::white(0.08)));
        let narrow = r.width() < 800.0;
        let pad = if narrow { 20.0 } else { 40.0 };
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(pad, 0.0))).layout(Layout::left_to_right(Align::Center)));
        ui.spacing_mut().item_spacing.x = 8.0;

        // Logo (the mode's moon in front).
        let host_mode = self.settings.host_mode;
        let word = ui.painter().layout_no_wrap("2moon".into(), th::display(24.0), th::TEXT);
        let (lr, logo) = ui.allocate_exact_size(vec2(54.0 + 12.0 + word.size().x, 44.0), Sense::click());
        th::paint_logo_mode(ui.painter(), Rect::from_min_size(pos2(lr.left(), lr.center().y - 18.0), vec2(54.0, 36.0)), host_mode);
        ui.painter().galley(pos2(lr.left() + 66.0, lr.center().y - word.size().y / 2.0), word, th::TEXT);
        if logo.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            if host_mode {
                self.host.show_section(host_ui::HostTab::Session);
            } else {
                self.screen = Screen::Home;
            }
        }
        ui.add_space(if narrow { 16.0 } else { 36.0 });

        // Client / Host switch, on the right.
        let mut to_host = host_mode;
        let tr = Rect::from_min_max(pos2(r.right() - pad - 236.0, r.center().y - 25.0), pos2(r.right() - pad, r.center().y + 25.0));
        if mode_switch(&mut ui, tr, &mut to_host) {
            self.settings.host_mode = to_host;
            self.settings.save(&self.store);
            self.look.set_host_mode(to_host, true);
            self.host.dirty_all();
        }
        if host_mode {
            return;
        }

        // Tabs.
        let on_settings = matches!(self.screen, Screen::Settings);
        for (label, active, to_settings) in [("Ordinateurs", !on_settings, false), ("Réglages", on_settings, true)] {
            let font = if active { th::semibold(15.0) } else { th::body(15.0) };
            let g = ui.painter().layout_no_wrap(label.into(), font, Color32::PLACEHOLDER);
            let (tr, resp) = ui.allocate_exact_size(vec2(g.size().x + 28.0, 44.0), Sense::click());
            let col = if active || resp.hovered() { th::TEXT } else { th::MUTED };
            ui.painter().galley(tr.center() - g.size() / 2.0, g, col);
            if active {
                ui.painter().rect_filled(Rect::from_min_max(pos2(tr.left(), tr.bottom() - 2.0), tr.max), 0.0, th::ACCENT);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !active {
                self.screen = if to_settings { Screen::Settings } else { Screen::Home };
                self.mics = None;
            }
        }

        // Right side: what is going on.
        let s = &self.settings;
        let summary = format!("{}×{} · {} ips · {} Mbit/s", s.width, s.height, s.fps, s.bitrate_kbps / 1000);
        let searching = matches!(self.screen, Screen::Home);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Room for the Client / Host switch.
            ui.add_space(236.0 + 24.0);
            if searching {
                if r.width() >= 1240.0 {
                    let g = th::spaced(ui, "RECHERCHE SUR LE RÉSEAU LOCAL", th::mono(12.0), th::TEXT2, 0.5);
                    let (tr, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                    ui.painter().galley(tr.min, g, th::TEXT2);
                    th::phase(ui, 14.0, 1, th::ACCENT);
                }
            } else if r.width() >= 1040.0 {
                let g = ui.painter().layout_no_wrap(summary, th::mono(13.0), th::TEXT);
                let (cr, _) = ui.allocate_exact_size(g.size() + vec2(24.0, 16.0), Sense::hover());
                ui.painter().rect(cr, 10.0, th::SURFACE, Stroke::new(1.0, th::BORDER), egui::StrokeKind::Inside);
                ui.painter().galley(cr.center() - g.size() / 2.0, g, th::TEXT);
            }
        });
    }

    fn home_ui(&mut self, ui: &mut egui::Ui) {
        let mut update_action = None;
        self.home_inner(ui, &mut update_action);
        match update_action {
            Some(UpdateAction::Install) => match self.updater.install() {
                // The helper waits for this app to quit, swaps it and opens the new one.
                Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.toast = Some((format!("Mise à jour : {e:#}"), Instant::now())),
            },
            Some(UpdateAction::Open(url)) => host_ui::open_url(&url),
            None => {}
        }
    }

    fn home_inner(&mut self, ui: &mut egui::Ui, update_action: &mut Option<UpdateAction>) {
        let hosts = self.all_hosts();
        let status = self.status.lock().unwrap().clone();
        let mut action: Option<(u8, HostRef)> = None;
        let t = self.look.t();
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            column(ui, 1120.0, |ui, w| {
                ui.add_space(40.0);
                *update_action = update_card(ui, &self.updater.state());
                // "Add a host" toggle, right-aligned.
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 48.0), Layout::right_to_left(Align::Center), |ui| {
                    let open = self.show_add;
                    let turn = ui.ctx().animate_bool_with_time(egui::Id::unique("add-turn"), open, 0.2) * std::f32::consts::FRAC_PI_4;
                    let b = th::button(ui, th::Btn::Outline, Some(th::Icon::Plus(turn)), "Ajouter un hôte", None, true);
                    if open {
                        ui.painter().rect_stroke(b.rect, 12.0, Stroke::new(1.0, th::ACCENT), egui::StrokeKind::Inside);
                    }
                    if b.clicked() {
                        self.show_add = !open;
                    }
                });
                ui.add_space(32.0);

                if self.show_add {
                    let fr = egui::Frame::new().fill(Color32::from_rgba_unmultiplied(38, 38, 44, 190)).corner_radius(18).inner_margin(28).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let iw = ui.available_width();
                        let intro = |ui: &mut egui::Ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            th::text(ui, "Ajouter un hôte manuellement", th::display(22.0), th::TEXT);
                            th::text(ui, "Le code d'accès à distance de l'hôte.", th::body(14.0), th::MUTED);
                        };
                        let mut form = |ui: &mut egui::Ui| {
                            ui.horizontal(|ui| {
                                let bw = 196.0;
                                let r = th::text_input(ui, &mut self.manual, "", (ui.available_width() - bw - 10.0).max(160.0));
                                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                let add = th::button(ui, th::Btn::OutlineStrong, None, "Ajouter et appairer", Some(bw), true).clicked();
                                if (add || enter) && !self.manual.trim().is_empty() {
                                    let h = match moon_tunnel::parse_id(self.manual.trim()) {
                                        // Remote access code: the host is known by it.
                                        Some(id) => HostRef { name: "Hôte distant".into(), address: id.to_string(), port: 47989 },
                                        None => {
                                            let (addr, port) = crate::split_host_port(self.manual.trim());
                                            HostRef { name: addr.clone(), address: addr, port }
                                        }
                                    };
                                    action = Some((1, h));
                                    self.manual.clear();
                                }
                            });
                        };
                        if iw < 760.0 {
                            intro(ui);
                            ui.add_space(12.0);
                            form(ui);
                        } else {
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(vec2(iw * 0.36, 0.0), Layout::top_down(Align::Min), intro);
                                ui.add_space(14.0);
                                form(ui);
                            });
                        }
                    });
                    let path = th::rounded_path(fr.response.rect.shrink(0.5), 18.0);
                    ui.painter().extend(egui::Shape::dashed_line(&path, Stroke::new(1.0, th::BORDER_STRONG), 6.0, 4.0));
                    ui.add_space(32.0);
                }

                if hosts.is_empty() {
                    th::card(th::white(0.12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            th::phases_spinner(ui, t);
                            ui.add_space(6.0);
                            th::text(ui, "Recherche d'hôtes 2moon sur le réseau local…", th::body(15.0), th::TEXT2);
                        });
                    });
                    ui.add_space(20.0);
                }
                grid(ui, &hosts, 340.0, 20.0, |ui, h| {
                    let st = status.get(&h.key()).cloned().unwrap_or_default();
                    if let Some(a) = self.host_card(ui, h, &st) {
                        action = Some((a, h.clone()));
                    }
                });

                // Shortcuts reminder.
                ui.add_space(28.0);
                th::rule(ui, th::DIVIDER);
                ui.add_space(16.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(18.0, 10.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        th::eyebrow(ui, "Pendant le stream", th::TEXT2);
                        ui.add_space(12.0);
                        for k in crate::window::SHORTCUT_KEYS {
                            th::kbd(ui, k, false);
                        }
                        ui.label(RichText::new("+").font(th::body(13.0)).color(th::MUTED));
                    });
                    for (k, what) in [("Q", "accueil"), ("Z", "libérer / capturer la souris"), ("F", "plein écran"), ("S", "statistiques"), ("M", "couper le micro"), ("E", "gestion des écrans")] {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            th::kbd(ui, k, false);
                            ui.label(RichText::new(what).font(th::body(13.0)).color(th::MUTED));
                        });
                    }
                });
                ui.add_space(40.0);
                let _ = w;
            });
        });
        match action {
            Some((0, h)) => self.open_apps(h),
            Some((1, h)) => {
                self.show_add = false;
                self.start_pairing(h)
            }
            Some((2, h)) => self.confirm_forget = Some(h),
            _ => {}
        }
    }

    /// Forget a host: drop the pairing on the host (best effort) and remove it from this client.
    fn forget(&mut self, h: HostRef) {
        let c = client_for(&self.store, &h);
        self.rt().spawn(async move {
            let _ = c.https_get("/unpair", &[], Duration::from_secs(3)).await;
        });
        self.store.hosts.retain(|k| !(k.address == h.address && k.http_port == h.port));
        let _ = self.store.save();
        let prefix = format!("{}#", h.key());
        self.covers.retain(|k, _| !k.starts_with(&prefix));
        self.toast(format!("{} oublié", h.name));
    }

    /// "Do you really want to forget this device?"
    fn forget_dialog(&mut self, ctx: &egui::Context) {
        let Some(h) = self.confirm_forget.clone() else { return };
        let w = (ctx.content_rect().width() - 48.0).clamp(240.0, 500.0);
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::unique("forget-host"))
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(egui::Frame::new().fill(Color32::from_rgba_unmultiplied(18, 18, 21, 245)).stroke(Stroke::new(1.0, th::white(0.12))).corner_radius(22).inner_margin(32))
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = 10.0;
                th::eyebrow(ui, &format!("Oublier · {}", h.name), th::WARN);
                th::text(ui, "Voulez-vous vraiment oublier cet appareil ?", th::display(if w < 400.0 { 26.0 } else { 32.0 }), th::TEXT);
                th::text(ui, format!("{} ({}:{}) sera retiré de la liste et son appairage supprimé. Il faudra l'appairer de nouveau avec un code PIN pour s'y connecter.", h.name, h.address, h.port), th::body(15.0), th::MUTED);
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 48.0), Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if th::button(ui, th::Btn::Light, None, "Oublier", None, true).clicked() {
                        choice = Some(true);
                    }
                    if th::button(ui, th::Btn::Outline, None, "Annuler", None, true).clicked() {
                        choice = Some(false);
                    }
                });
            });
        if r.should_close() && choice.is_none() {
            choice = Some(false);
        }
        match choice {
            Some(true) => {
                self.confirm_forget = None;
                self.forget(h);
            }
            Some(false) => self.confirm_forget = None,
            None => {}
        }
    }

    /// One host card; returns 0 = open, 1 = pair, 2 = forget.
    fn host_card(&self, ui: &mut egui::Ui, h: &HostRef, st: &HostStatus) -> Option<u8> {
        let paired = self.is_paired(h);
        let in_game = st.online && st.info.as_ref().is_some_and(|i| i.busy && i.current_game != 0);
        let mut action = None;
        th::card(if in_game { th::ACCENT } else { th::white(0.12) }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                th::icon_tile(ui, |p, r| th::paint_monitor(p, r, th::TEXT));
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| match (st.checked, st.online) {
                    (None, _) => th::pill(ui, th::PillKind::Outline(th::FAINT), 0, "…"),
                    (_, false) => th::pill(ui, th::PillKind::Outline(th::MUTED), 0, "HORS LIGNE"),
                    _ if in_game => th::pill(ui, th::PillKind::Filled(th::ACCENT), 3, "EN JEU"),
                    _ => th::pill(ui, th::PillKind::Outline(th::TEXT), 2, "EN LIGNE"),
                });
            });
            ui.add_space(14.0);
            ui.add(egui::Label::new(RichText::new(&h.name).font(th::display(36.0)).color(th::TEXT)).truncate());
            let addr = if moon_tunnel::parse_id(&h.address).is_some() { "accès à distance".to_string() } else { format!("{}:{}", h.address, h.port) };
            ui.label(RichText::new(addr).font(th::mono(14.0)).color(th::MUTED));
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (icon, txt, col) = match (paired, in_game) {
                    (true, true) => (th::Icon::Check, "Appairé · session en cours", th::TEXT2),
                    (true, false) => (th::Icon::Check, "Appairé", th::TEXT2),
                    (false, _) => (th::Icon::Lock, "Pas encore appairé", th::MUTED),
                };
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                th::paint_icon(ui.painter(), icon, r, col);
                ui.label(RichText::new(txt).font(th::body(14.0)).color(col));
            });
            ui.add_space(14.0);
            th::rule(ui, th::white(0.08));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let full = ui.available_width();
                if paired {
                    let forget_w = 108.0;
                    if th::button(ui, th::Btn::Accent, Some(th::Icon::Play), "Ouvrir", Some(full - forget_w - 10.0), st.online).clicked() {
                        action = Some(0);
                    }
                    if th::button(ui, th::Btn::Outline, None, "Oublier", Some(forget_w), true).on_hover_text("Supprimer cet hôte de la liste").clicked() {
                        action = Some(2);
                    }
                } else if th::button(ui, th::Btn::Light, None, "Appairer", Some(full), st.online).clicked() {
                    action = Some(1);
                }
            });
        });
        action
    }

    fn apps_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, host: HostRef, apps: Option<Vec<HostApp>>, error: Option<String>) {
        let current = self.status.lock().unwrap().get(&host.key()).and_then(|s| s.info.clone()).map(|i| i.current_game).unwrap_or(0);
        let s = &self.settings;
        let audio = match s.audio_channels {
            6 => "5.1",
            8 => "7.1",
            _ => "stéréo",
        };
        let summary = format!("{}×{} · {} ips · {} Mbit/s · codec {} · audio {audio}", s.width, s.height, s.fps, s.bitrate_kbps / 1000, s.codec);
        let t = self.look.t();
        let mut launch = None;
        let mut quit = false;
        let mut back = false;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            column(ui, 1120.0, |ui, w| {
                ui.add_space(28.0);
                back = th::button(ui, th::Btn::Ghost, Some(th::Icon::Back), "Ordinateurs", None, true).clicked();
                ui.add_space(28.0);
                th::eyebrow(ui, "Applications", th::ACCENT);
                th::text(ui, &host.name, th::display((w / 12.0).clamp(36.0, 64.0)), th::TEXT);
                th::text(ui, summary, th::mono(13.0), th::MUTED);
                ui.add_space(32.0);
                if let Some(e) = &error {
                    th::card(th::WARN).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        th::text(ui, "Impossible de lire la liste des applications", th::semibold(15.0), th::WARN);
                        th::text(ui, e, th::mono(13.0), th::TEXT2);
                    });
                    return;
                }
                let Some(apps) = &apps else {
                    ui.horizontal(|ui| {
                        th::phases_spinner(ui, t);
                        ui.label(RichText::new("Chargement des applications…").font(th::body(15.0)).color(th::TEXT2));
                    });
                    return;
                };
                let covers = &self.covers;
                let cols_w = if w < 600.0 { 140.0 } else { 180.0 };
                grid(ui, apps, cols_w, 24.0, |ui, a| {
                    let running = current == a.id;
                    let cw = ui.available_width();
                    // 2:3 box art; click to launch / resume.
                    let (r, resp) = ui.allocate_exact_size(vec2(cw, cw * 1.5), Sense::click());
                    let hover = resp.hovered();
                    let r = if hover { r.translate(vec2(0.0, -3.0)) } else { r };
                    let p = ui.painter();
                    if hover {
                        p.rect_filled(r.translate(vec2(0.0, 10.0)).shrink(6.0), 16.0, Color32::from_black_alpha(110));
                    }
                    match covers.get(&cover_key(&host, a.id)).and_then(|t| t.as_ref()) {
                        Some(tex) => {
                            // Fill the frame (crop the overflow) whatever the art's aspect.
                            let [tw, th_] = tex.size().map(|v| v as f32);
                            let (ta, fa) = (tw / th_.max(1.0), 2.0 / 3.0);
                            let uv = if ta > fa {
                                let u = fa / ta;
                                Rect::from_min_max(pos2(0.5 - u / 2.0, 0.0), pos2(0.5 + u / 2.0, 1.0))
                            } else {
                                let v = ta / fa;
                                Rect::from_min_max(pos2(0.0, 0.5 - v / 2.0), pos2(1.0, 0.5 + v / 2.0))
                            };
                            egui::Image::new((tex.id(), r.size())).uv(uv).corner_radius(14).paint_at(ui, r);
                        }
                        None => {
                            p.rect_filled(r, 14.0, th::SURFACE2);
                            th::paint_gamepad(p, Rect::from_center_size(r.center() - vec2(0.0, r.height() * 0.12), Vec2::splat(r.width() * 0.3)), th::MUTED);
                            let g = p.layout(a.title.clone(), th::display((cw / 8.0).clamp(16.0, 24.0)), th::TEXT, r.width() - 28.0);
                            p.galley(pos2(r.center().x - g.size().x / 2.0, r.center().y + r.height() * 0.06), g, th::TEXT);
                        }
                    }
                    let border = if running {
                        Stroke::new(2.0, th::ACCENT)
                    } else if hover {
                        Stroke::new(1.0, th::white(0.45))
                    } else {
                        Stroke::new(1.0, th::white(0.1))
                    };
                    p.rect_stroke(r, 14.0, border, egui::StrokeKind::Inside);
                    if hover {
                        p.rect_filled(r, 14.0, Color32::from_black_alpha(70));
                        let c = r.center();
                        p.circle_filled(c, 28.0, th::ACCENT);
                        th::paint_icon(p, th::Icon::Play, Rect::from_center_size(c + vec2(2.0, 0.0), Vec2::splat(22.0)), th::BG);
                    }
                    if running {
                        let mut pui = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink(10.0)).layout(Layout::left_to_right(Align::Min)));
                        th::pill(&mut pui, th::PillKind::Filled(th::ACCENT), 3, "EN COURS");
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if running { "Reprendre" } else { "Lancer" }).clicked() {
                        launch = Some(a.id);
                    }
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(RichText::new(&a.title).font(th::semibold(15.0)).color(if running { th::ACCENT } else { th::TEXT })).truncate());
                    if running {
                        ui.add_space(4.0);
                        if th::button(ui, th::Btn::Outline, None, "Quitter", Some(cw), true).on_hover_text("Fermer l'application sur l'hôte").clicked() {
                            quit = true;
                        }
                    }
                });
                ui.add_space(40.0);
            });
        });
        if back {
            self.screen = Screen::Home;
        }
        if let Some(id) = launch {
            self.launch(ctx, host.clone(), id);
        }
        if quit {
            self.quit_app(&host);
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, body: Rect) {
        let before = self.settings.clone();
        let avail = body.width();
        let pad = if avail < 800.0 { 20.0 } else { 40.0 };
        let w = (avail - 2.0 * pad).min(1120.0);
        let x0 = body.center().x - w / 2.0;
        let side = avail >= 900.0;
        let main_left = if side { x0 + 220.0 + 48.0 } else { x0 };
        let main_w = x0 + w - main_left;

        // Side navigation: one moon phase per section, new moon to full moon.
        if side {
            let active = nav_active(ui, &self.section_tops, body.top() + 160.0, self.settings_bottom.then_some(body.bottom()), &mut self.settings_pick);
            let nav = Rect::from_min_max(pos2(x0, body.top() + 64.0 + 150.0), pos2(x0 + 220.0, body.bottom()));
            let mut nui = ui.new_child(egui::UiBuilder::new().max_rect(nav).layout(Layout::top_down(Align::Min)));
            nui.spacing_mut().item_spacing.y = 2.0;
            for (i, label) in SECTIONS.iter().enumerate() {
                let on = i == active;
                let (r, resp) = nui.allocate_exact_size(vec2(220.0, 44.0), Sense::click());
                let p = nui.painter();
                if on {
                    p.rect_filled(r, 10.0, th::SURFACE);
                } else if resp.hovered() {
                    p.rect_filled(r, 10.0, th::white(0.04));
                }
                th::paint_phase(p, pos2(r.left() + 20.0, r.center().y), 6.5, i as u8, if on { th::ACCENT } else { th::FAINT });
                let col = if on || resp.hovered() { th::TEXT } else { th::MUTED };
                p.text(pos2(r.left() + 40.0, r.center().y), egui::Align2::LEFT_CENTER, *label, th::body(15.0), col);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.settings_jump = Some(i);
                    self.settings_pick = Some(i);
                }
            }
        }

        let scroll = Rect::from_min_max(pos2(main_left, body.top()), body.max);
        let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(scroll).layout(Layout::top_down(Align::Min)));
        let mics = self.mics.get_or_insert_with(moon_media::audio_io::input_devices).clone();
        let update = self.updater.state();
        let mut check = false;
        let (s, tops, jump) = (&mut self.settings, &mut self.section_tops, &mut self.settings_jump);
        let out = egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut sui, |ui| {
            ui.set_width(main_w);
            ui.add_space(110.0);
            th::eyebrow(ui, "Configuration", th::ACCENT);
            ui.add_space(2.0);
            th::text(ui, "Réglages du stream", th::display((main_w / 10.5).clamp(40.0, 72.0)), th::TEXT);
            ui.add_space(48.0);

            section(ui, 0, SECTIONS[0], tops, jump, |ui| {
                resolution_rows(ui, s);
                fps_row(ui, s);
                scale_row(ui, s);
                row(ui, false, |ui| bitrate_row(ui, s));
                let codecs = [("auto".to_string(), "Automatique"), ("h264".to_string(), "H.264"), ("hevc".to_string(), "HEVC"), ("av1".to_string(), "AV1")];
                seg_row(ui, false, "Codec", &mut s.codec, &codecs, false, 0.0);
                // One or the other: 10-bit 4:4:4 is not part of the protocol.
                let (was444, washdr) = (s.yuv444, s.hdr);
                toggle_row(ui, false, "Couleurs 4:4:4", "Texte plus net. Désactive le HDR.", &mut s.yuv444);
                toggle_row(ui, false, "HDR / 10 bits", "HEVC ou AV1. Désactive le 4:4:4.", &mut s.hdr);
                if s.yuv444 && !was444 {
                    s.hdr = false;
                } else if s.hdr && !washdr {
                    s.yuv444 = false;
                }
                let gpu_help = if cfg!(windows) {
                    "NVDEC ou D3D11VA."
                } else if cfg!(target_os = "macos") {
                    "VideoToolbox."
                } else {
                    "NVDEC ou VAAPI."
                };
                toggle_row(ui, true, "Décodage GPU", gpu_help, &mut s.hw_decode);
            });
            section(ui, 1, SECTIONS[1], tops, jump, |ui| {
                seg_row(ui, false, "Canaux audio", &mut s.audio_channels, &[(2, "Stéréo"), (6, "5.1"), (8, "7.1")], false, 64.0);
                row(ui, true, |ui| mic_choice(ui, s, &mics));
            });
            section(ui, 2, SECTIONS[2], tops, jump, |ui| {
                toggle_row(ui, false, "Plein écran au démarrage", "", &mut s.fullscreen);
                toggle_row(ui, false, "Statistiques pendant le stream", &format!("{}+S pendant le stream.", crate::window::SHORTCUT_LABEL), &mut s.show_stats);
                toggle_row(ui, false, "Capturer les raccourcis système", "Alt+Tab, Alt+F4… vont à l'hôte.", &mut s.capture_shortcuts);
                // One choice for how frames reach the screen (the two flags contradict each other).
                let mut mode = if s.vsync { 2u8 } else if s.min_latency { 1 } else { 0 };
                let opts = [(0u8, "Fluide"), (1, "Latence minimale"), (2, "Sans déchirement")];
                let desc = match mode {
                    1 => "Sans régulation. Peut saccader en Wi-Fi.",
                    2 => "V-Sync, une image de latence en plus.",
                    _ => "Images régulées, très peu de latence.",
                };
                row(ui, true, |ui| {
                    let labels: Vec<&str> = opts.iter().map(|o| o.1).collect();
                    let sw = th::segmented_width(ui, &labels, false, 0.0);
                    split_row(ui, vec2(sw, 50.0), "Affichage des images", Some(desc), |ui| {
                        th::segmented(ui, &mut mode, &opts, false, 0.0);
                    });
                });
                (s.min_latency, s.vsync) = (mode == 1, mode == 2);
            });
            section(ui, 3, SECTIONS[3], tops, jump, |ui| {
                toggle_row(ui, false, "Quitter l'application sur l'hôte", "À la fin du stream.", &mut s.quit_app_on_exit);
                toggle_row(ui, false, "Mises à jour automatiques", "Signées par 2moon, vérifiées avant l'installation.", &mut s.auto_update);
                if version_row(ui, &update) {
                    check = true;
                }
            });

            // Keyboard shortcuts.
            let keys: [(&[&str], &str); 6] = [
                (&[crate::window::SHORTCUT_KEYS[0], crate::window::SHORTCUT_KEYS[1], crate::window::SHORTCUT_KEYS[2], "Q"], "Revenir à l'accueil"),
                (&["…", "Z"], "Libérer / capturer la souris"),
                (&["…", "F"], "Plein écran"),
                (&["…", "S"], "Statistiques"),
                (&["…", "M"], "Couper le micro"),
                (&["…", "E"], "Gestion des écrans"),
            ];
            grid(ui, &keys, 200.0, 12.0, |ui, (ks, what)| {
                egui::Frame::new().stroke(Stroke::new(1.0, th::BORDER)).corner_radius(14).inner_margin(18).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for k in ks.iter() {
                            th::kbd(ui, k, ks.len() == 2 && *k != "…");
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(*what).font(th::body(14.0)).color(th::TEXT2));
                });
            });
            ui.add_space(48.0);
        });
        self.settings_bottom = scrolled_to_bottom(&out);
        if check {
            let rt = self.rt.as_ref().expect("tokio runtime");
            self.updater.check_now(rt);
        }
        // The bitrate follows the other options while it is the advised one.
        let s = &mut self.settings;
        if before.bitrate_kbps == before.suggested_bitrate() && s.bitrate_kbps == before.bitrate_kbps {
            s.bitrate_kbps = s.suggested_bitrate();
        }
        if format!("{:?}", before) != format!("{:?}", self.settings) {
            self.settings.save(&self.store);
        }
    }

    /// Pairing and connecting: a dialog under the moon, no header.
    fn dialog_ui(&mut self, ui: &mut egui::Ui, full: Rect) {
        let w = (full.width() - 32.0).min(560.0);
        let top = (full.height() - self.dialog_h - 32.0).min(full.height() * 0.3).max(24.0);
        let r = Rect::from_min_max(pos2(full.center().x - w / 2.0, full.top() + top), pos2(full.center().x + w / 2.0, full.bottom()));
        let mut dui = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)));
        let t = self.look.t();
        let title_size = if w < 480.0 { 32.0 } else { 40.0 };
        let mut cancel = false;
        let mut picked: Option<moon_proto::screen::ScreenMode> = None;
        let copy_size = match &self.screen {
            Screen::ChooseScreenMode { host, .. } => self.host_main_screen(host),
            _ => None,
        };
        let mut dialog_h = self.dialog_h;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut dui, |ui| {
            let frame = egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(18, 18, 21, 199))
                .stroke(Stroke::new(1.0, th::white(0.12)))
                .corner_radius(22)
                .inner_margin(36)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 10.0;
                    let waiting = |ui: &mut egui::Ui, msg: &str| {
                        egui::Frame::new().fill(th::SURFACE2).corner_radius(12).inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                th::phases_spinner(ui, t);
                                ui.add_space(6.0);
                                ui.label(RichText::new(msg).font(th::body(14.0)).color(th::TEXT2));
                            });
                        });
                    };
                    match &self.screen {
                        Screen::Pairing { host, pin } => {
                            th::eyebrow(ui, &format!("Appairage · {}", host.name), th::ACCENT);
                            th::text(ui, "Saisissez ce code sur l'hôte", th::display(title_size), th::TEXT);
                            th::text(
                                ui,
                                format!("Ouvrez l'interface de l'hôte ({}) — panneau d'administration 2moon — et entrez le code PIN ci-dessous pour autoriser cet appareil.", host.address),
                                th::body(15.0),
                                th::MUTED,
                            );
                            ui.add_space(18.0);
                            let (pr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 108.0), Sense::hover());
                            let bw = (pr.width() - 3.0 * 12.0) / 4.0;
                            for (i, d) in pin.chars().take(4).enumerate() {
                                let b = Rect::from_min_size(pr.min + vec2(i as f32 * (bw + 12.0), 0.0), vec2(bw, 108.0));
                                ui.painter().rect(b, 16.0, th::BG, Stroke::new(1.0, th::BORDER_STRONG), egui::StrokeKind::Inside);
                                th::centered_text(ui.painter(), b, &d.to_string(), th::display(64.0), th::TEXT);
                            }
                            ui.add_space(18.0);
                            waiting(ui, "En attente de la confirmation de l'hôte…");
                            ui.add_space(18.0);
                            ui.allocate_ui_with_layout(vec2(ui.available_width(), 48.0), Layout::right_to_left(Align::Center), |ui| {
                                cancel = th::button(ui, th::Btn::Outline, None, "Annuler", None, true).clicked();
                            });
                        }
                        Screen::Connecting { host, since } => {
                            let s = &self.settings;
                            th::eyebrow(ui, &format!("Connexion · {} s", since.elapsed().as_secs()), th::ACCENT);
                            th::text(ui, &host.name, th::display(title_size), th::TEXT);
                            th::text(ui, format!("{}×{} · {} ips · {} Mbit/s", s.width, s.height, s.fps, s.bitrate_kbps / 1000), th::mono(14.0), th::MUTED);
                            ui.add_space(18.0);
                            waiting(ui, "Démarrage de la session sur l'hôte…");
                        }
                        Screen::ChooseScreenMode { host, .. } => {
                            use moon_proto::screen::ScreenMode;
                            th::eyebrow(ui, "Écrans de l'hôte", th::ACCENT);
                            th::text(ui, format!("Comment utiliser l'écran de {} ?", host.name), th::display(title_size), th::TEXT);
                            ui.add_space(12.0);
                            let copy = match copy_size {
                                Some((w, h)) => format!("Vous voyez l'écran de l'hôte tel quel, à sa résolution ({w}x{h})."),
                                None => "Vous voyez l'écran de l'hôte tel quel, à sa résolution.".to_string(),
                            };
                            let choices = [
                                (ScreenMode::Simple, "Simple écran", "Seul l'écran 2moon est utilisé. Les écrans de l'hôte s'éteignent pendant la session."),
                                (ScreenMode::Double, "Double écran", "L'écran 2moon s'ajoute à côté de ceux de l'hôte."),
                                (ScreenMode::Copy, "Recopie", copy.as_str()),
                            ];
                            let w = ui.available_width();
                            ui.spacing_mut().item_spacing.y = 8.0;
                            for (mode, label, note) in choices {
                                if th::choice(ui, w, false, label, Some(note)).clicked() {
                                    picked = Some(mode);
                                }
                            }
                            ui.add_space(6.0);
                            th::text(ui, format!("Modifiable ensuite dans le menu des écrans ({}+E).", crate::window::SHORTCUT_LABEL), th::body(13.0), th::MUTED);
                            ui.add_space(12.0);
                            ui.allocate_ui_with_layout(vec2(ui.available_width(), 48.0), Layout::right_to_left(Align::Center), |ui| {
                                cancel = th::button(ui, th::Btn::Outline, None, "Annuler", None, true).clicked();
                            });
                        }
                        _ => {}
                    }
                });
            dialog_h = frame.response.rect.height();
        });
        self.dialog_h = dialog_h;
        if let (Some(mode), Screen::ChooseScreenMode { host, app_id }) = (picked, &self.screen) {
            let (host, app_id) = (host.clone(), *app_id);
            self.settings.display_modes.insert(host.key(), mode);
            self.settings.save(&self.store);
            let ctx = ui.ctx().clone();
            self.launch(&ctx, host, app_id);
        } else if cancel {
            self.screen = Screen::Home;
        }
    }
}

/// Microphone: off, the system default, or one of this machine's microphones.
fn mic_choice(ui: &mut egui::Ui, s: &mut Settings, mics: &[moon_media::audio_io::InputDevice]) {
    label_desc(ui, "Micro envoyé à l'hôte", Some(&format!("Hôtes 2moon. {}+M pour le couper.", crate::window::SHORTCUT_LABEL)));
    ui.add_space(6.0);
    ui.spacing_mut().item_spacing.y = 6.0;
    let w = ui.available_width();
    let mut pick: Option<(bool, Option<String>)> = None;
    if th::choice(ui, w, !s.mic, "Désactivé", None).clicked() {
        pick = Some((false, None));
    }
    if th::choice(ui, w, s.mic && s.mic_device.is_none(), "Micro par défaut du système", None).clicked() {
        pick = Some((true, None));
    }
    for m in mics {
        let on = s.mic && s.mic_device.as_deref() == Some(m.id.as_str());
        if th::choice(ui, w, on, &m.label, None).on_hover_text(&m.id).clicked() {
            pick = Some((true, Some(m.id.clone())));
        }
    }
    // A chosen microphone that is not plugged in right now stays visible.
    if let Some(id) = s.mic_device.clone().filter(|id| !mics.iter().any(|m| &m.id == id)) {
        th::choice(ui, w, s.mic, &id, Some("non branché · le micro par défaut sera utilisé"));
    }
    if let Some((on, dev)) = pick {
        s.mic = on;
        if on {
            s.mic_device = dev;
        }
    }
}

/// Bitrate: big value, "advised" chip, log slider.
fn bitrate_row(ui: &mut egui::Ui, s: &mut Settings) {
    let w = ui.available_width();
    let left = |ui: &mut egui::Ui| label_desc(ui, "Débit vidéo", Some("Plus haut = plus net. Le conseil suit les autres réglages."));
    let mut right = |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
        let mbps = s.bitrate_kbps / 1000;
        let sugg = s.suggested_bitrate();
        ui.horizontal(|ui| {
            let g1 = ui.painter().layout_no_wrap(mbps.to_string(), th::display(40.0), th::TEXT);
            let g2 = ui.painter().layout_no_wrap("Mbit/s".into(), th::mono(14.0), th::MUTED);
            let (r, _) = ui.allocate_exact_size(vec2(g1.size().x + 8.0 + g2.size().x, g1.size().y), Sense::hover());
            let base = r.top() + g1.size().y;
            ui.painter().galley(r.min, g1.clone(), th::TEXT);
            ui.painter().galley(pos2(r.left() + g1.size().x + 8.0, base - g2.size().y - 6.0), g2, th::MUTED);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if sugg == s.bitrate_kbps { format!("conseillé : {}", sugg / 1000) } else { format!("conseillé : {} · appliquer", sugg / 1000) };
                let g = ui.painter().layout_no_wrap(label, th::mono(13.0), th::TEXT2);
                let (cr, resp) = ui.allocate_exact_size(g.size() + vec2(24.0, 18.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(cr, 18.0, th::white(0.05));
                }
                ui.painter().extend(egui::Shape::dashed_line(&th::rounded_path(cr.shrink(0.5), cr.height() / 2.0), Stroke::new(1.0, Color32::from_rgb(0x52, 0x52, 0x5B)), 4.0, 3.0));
                ui.painter().galley(cr.center() - g.size() / 2.0, g, th::TEXT2);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    s.bitrate_kbps = sugg;
                }
            });
        });
        let mut v = s.bitrate_kbps as f32 / 1000.0;
        if th::slider_log(ui, &mut v, 2.0, 150.0).changed() {
            s.bitrate_kbps = (v * 1000.0) as u32;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("2").font(th::mono(12.0)).color(th::MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new("150 Mbit/s").font(th::mono(12.0)).color(th::MUTED)));
        });
    };
    if w < 620.0 {
        left(ui);
        ui.add_space(8.0);
        right(ui);
    } else {
        ui.horizontal_top(|ui| {
            let lw = (w * 0.33).max(180.0);
            ui.allocate_ui_with_layout(vec2(lw, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(lw);
                left(ui);
            });
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.set_width(w - lw - 24.0);
                right(ui);
            });
        });
    }
}

impl GuiApp {

    // ------------------------------------------------------------ streaming

    fn stream_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Display menu open: keyboard and mouse stay here, not on the host.
        let menu_open = self.display_menu.is_some();
        let mut toggle_menu = false;
        let Some(st) = self.stream.as_mut() else {
            self.screen = Screen::Home;
            return;
        };
        // Session events.
        let mut ended: Option<String> = None;
        while let Ok(ev) = st.session.control_events.try_recv() {
            match ev {
                ControlEvent::Terminated(code) => ended = Some(format!("L'hôte a terminé la session (0x{code:08x})")),
                ControlEvent::Message(0x010e, payload) => {
                    if let Some((enabled, m)) = moon_media::hdr::HdrMetadata::parse(&payload) {
                        tracing::info!("host HDR mode: {}", if enabled { "on" } else { "off" });
                        if enabled {
                            self.video.set_hdr(m);
                        }
                    }
                }
                ControlEvent::Disconnected => ended = Some("Connexion à l'hôte perdue".into()),
                _ => {}
            }
        }
        let size = self.video.size();
        if st.fps_window.0.elapsed() >= Duration::from_secs(1) {
            let secs = st.fps_window.0.elapsed().as_secs_f64();
            let n = self.video.presented();
            let r = st.session.stats.frames_received.load(Ordering::Relaxed);
            st.recv_window = (r, r.saturating_sub(st.recv_window.0) as f64 / secs);
            st.fps_window = (Instant::now(), n, n.saturating_sub(st.fps_window.1) as f64 / secs);
        }

        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
        let video = if size[0] > 0 {
            let (sw, sh) = (size[0] as f32, size[1] as f32);
            let scale = (rect.width() / sw).min(rect.height() / sh);
            egui::Rect::from_center_size(rect.center(), Vec2::new(sw * scale, sh * scale))
        } else {
            rect
        };
        if size[0] > 0 {
            // Snap to whole pixels so the video is not resampled more than needed.
            let ppp = ctx.pixels_per_point();
            let snap = |p: egui::Pos2| egui::pos2((p.x * ppp).round() / ppp, (p.y * ppp).round() / ppp);
            self.video.paint(ui.painter(), egui::Rect::from_min_max(snap(video.min), snap(video.max)));
            // Frame pacing: a frame of a burst still waits, show it on time.
            if let Some(d) = self.video.next_due() {
                ctx.request_repaint_after(d);
            }
        } else {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "En attente de la première image…", th::body(18.0), th::MUTED);
        }
        if let Some((n, t)) = st.notice.filter(|(_, t)| t.elapsed() < NOTICE_TIME) {
            paint_notice(ui.painter(), rect, n, t.elapsed());
            ctx.request_repaint();
        }
        if self.settings.show_stats {
            let mic = match (st.session.mic_active, st.session.mic_muted.load(Ordering::Relaxed)) {
                (false, _) => "",
                (true, true) => " · micro coupé",
                (true, false) => " · micro",
            };
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = (rect.width() - 56.0).max(200.0);
            let fmt = |font, color| egui::TextFormat { font_id: font, color, ..Default::default() };
            let (bold, plain) = (fmt(th::mono_bold(13.0), th::ACCENT), fmt(th::mono(13.0), th::TEXT));
            // Received / asked, then shown: tells whether the host or this screen limits the rate.
            job.append(&format!("{:.0} ips", st.recv_window.1), 0.0, bold.clone());
            job.append(&format!(" / {} · affichées {:.0}", self.settings.fps, st.fps_window.2), 0.0, plain.clone());
            if let Some(l) = st.session.stats.latency.last() {
                let net = st.session.control.rtt_ms() as f64 / 2.0;
                job.append(&format!("\n{:.1} ms", l.host_ms + net + l.client_ms), 0.0, bold.clone());
                job.append(&format!(" · hôte {:.1} · réseau {:.1} · client {:.1}", l.host_ms, net, l.client_ms), 0.0, plain.clone());
            }
            job.append(&format!("\n{}{mic}", short_stats(&st.session.stats)), 0.0, plain);
            let p = ui.painter();
            let g = p.layout_job(job);
            let bg = Rect::from_min_size(rect.left_top() + vec2(12.0, 12.0), g.size() + vec2(28.0, 20.0));
            p.rect(bg, 12.0, th::alpha(th::BG, 0.78), Stroke::new(1.0, th::ACCENT), egui::StrokeKind::Inside);
            p.galley(bg.min + vec2(14.0, 10.0), g, th::TEXT);
        }
        // Make sure the whole area receives pointer input.
        let _ = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        // The host's cursor is drawn in the video: hide ours over it (and always
        // when captured). Set every frame, or egui would show it again.
        let over_video = ctx.input(|i| i.pointer.latest_pos()).is_some_and(|p| video.contains(p));
        if !menu_open && (st.captured || (over_video && size[0] > 0)) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        for f in self.video.take_shown() {
            st.session.stats.latency.shown(f.index, f.decoded, f.at);
        }

        // Input forwarding.
        let (events, focused) = ctx.input(|i| (i.events.clone(), i.viewport().focused.unwrap_or(true)));
        if st.dbg_focus != Some(focused) {
            tracing::info!("stream focus (egui): {focused}, shortcut capture setting: {}, keygrab available: {}", self.settings.capture_shortcuts, self.keygrab.is_some());
            st.dbg_focus = Some(focused);
        }
        let ctl = st.session.control.clone();
        st.session.input_focus.store(focused, Ordering::Relaxed);
        if let Some(g) = self.keygrab.as_mut() {
            g.set(focused && self.settings.capture_shortcuts && !menu_open, Some(&ctl));
        }
        let mut exit = false;
        if (!focused || menu_open) && !st.pressed.is_empty() {
            release_all(st, &ctl);
        }
        // Relative mouse (what games need) whenever the stream window has the focus,
        // released when it loses it and taken again when it comes back.
        let capture = st.want_capture && focused && !menu_open;
        if capture != st.captured {
            st.captured = capture;
            self.fast_mouse.set(capture.then(|| ctl.clone()));
            ctx.send_viewport_cmd(cursor_grab(capture));
        }
        // Our shortcuts (Ctrl+Alt+Shift+…, Ctrl+Option+Cmd+… on macOS), recognised in the event loop by the letter of the
        // active keyboard layout (Ctrl+Alt+Maj+Q is the Q key on AZERTY too).
        self.fast_mouse.arm(true);
        for (letter, vk, modifiers) in self.fast_mouse.take_shortcuts() {
            tracing::info!("shortcut {letter} applied");
            match letter {
                'q' => exit = true,
                'z' => {
                    release_all(st, &ctl);
                    st.want_capture = !st.want_capture;
                    st.captured = st.want_capture;
                    self.fast_mouse.set(st.captured.then(|| ctl.clone()));
                    ctx.send_viewport_cmd(cursor_grab(st.captured));
                    st.notice = Some((Notice::Mouse { captured: st.want_capture }, Instant::now()));
                }
                'f' => {
                    st.fullscreen = !st.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(st.fullscreen));
                }
                's' => self.settings.show_stats = !self.settings.show_stats,
                'e' => toggle_menu = true,
                'm' if st.session.mic_active => {
                    let m = !st.session.mic_muted.load(Ordering::Relaxed);
                    st.session.mic_muted.store(m, Ordering::Relaxed);
                    st.notice = Some((Notice::Mic { muted: m }, Instant::now()));
                }
                // Not ours here (no microphone): the host gets the key.
                _ => {
                    if letter == 'm' {
                        st.notice = Some((Notice::NoMic, Instant::now()));
                    }
                    if st.pressed.insert(vk) {
                        ctl.input(&In::Key { down: true, vk, modifiers });
                    }
                }
            }
        }
        for ev in events.into_iter().filter(|_| !menu_open) {
            match ev {
                egui::Event::Key { key, physical_key, pressed, repeat, modifiers } => {
                    // Forwarded to the host: the physical key (the host applies its own layout).
                    let k = physical_key.unwrap_or(key);
                    // Every key by physical position, modifiers included; no auto-repeat
                    // (the host repeats held keys itself).
                    if repeat {
                        continue;
                    }
                    if let Some(vk) = egui_key_to_vk(k) {
                        if pressed {
                            st.pressed.insert(vk);
                        } else if !st.pressed.remove(&vk) {
                            continue;
                        }
                        ctl.input(&In::Key { down: pressed, vk, modifiers: mod_bits(modifiers) });
                    }
                }
                egui::Event::PointerMoved(pos) if !st.captured && size[0] > 0 => {
                    if video.contains(pos) {
                        let x = ((pos.x - video.min.x) / video.width() * size[0] as f32) as i16;
                        let y = ((pos.y - video.min.y) / video.height() * size[1] as f32) as i16;
                        ctl.input(&In::MouseAbs { x, y, width: size[0] as i16, height: size[1] as i16 });
                    }
                }
                egui::Event::MouseMoved(d) if st.captured => {
                    let (dx, dy) = (d.x.round() as i32, d.y.round() as i32);
                    if dx != 0 || dy != 0 {
                        ctl.input(&In::MouseRel { dx: dx.clamp(-32768, 32767) as i16, dy: dy.clamp(-32768, 32767) as i16 });
                    }
                }
                egui::Event::PointerButton { button, pressed, .. } => {
                    let b = match button {
                        egui::PointerButton::Primary => inp::BUTTON_LEFT,
                        egui::PointerButton::Secondary => inp::BUTTON_RIGHT,
                        egui::PointerButton::Middle => inp::BUTTON_MIDDLE,
                        egui::PointerButton::Extra1 => inp::BUTTON_X1,
                        egui::PointerButton::Extra2 => inp::BUTTON_X2,
                    };
                    ctl.input(&In::MouseButton { down: pressed, button: b });
                }
                egui::Event::MouseWheel { unit, delta, .. } => {
                    let scale = match unit {
                        egui::MouseWheelUnit::Line => 120.0,
                        egui::MouseWheelUnit::Page => 360.0,
                        egui::MouseWheelUnit::Point => 2.0,
                    };
                    let (x, y) = ((delta.x * scale) as i32, (delta.y * scale) as i32);
                    if y != 0 {
                        ctl.input(&In::Scroll { amount: y.clamp(-32768, 32767) as i16 });
                    }
                    if x != 0 {
                        ctl.input(&In::HScroll { amount: x.clamp(-32768, 32767) as i16 });
                    }
                }
                _ => {}
            }
        }
        if exit || ended.is_some() {
            self.end_stream(ctx, ended);
            return;
        }
        if toggle_menu {
            self.toggle_display_menu(ctx);
        }
        self.display_menu_frame(ctx);
    }

    /// Open the display menu (asking the host for its displays), or close it.
    fn toggle_display_menu(&mut self, ctx: &egui::Context) {
        if self.display_menu.take().is_some() {
            return;
        }
        let Some(st) = self.stream.as_ref() else { return };
        let rx = self.display_request(ctx, None);
        let s = &self.settings;
        // The mode selector: only for a host that has screens.
        let has_screens = self.status.lock().unwrap().get(&st.host.key()).and_then(|i| i.info.as_ref()?.physical_screens).is_some_and(|n| n > 0);
        let screen_mode = match self.host_launch_mode(&st.host) {
            crate::display_menu::LaunchMode::Use(m) if has_screens => Some(m),
            _ => None,
        };
        let copy_size = self.host_main_screen(&st.host);
        let choice = crate::display_menu::StreamChoice { match_screen: s.match_screen, fullscreen: st.fullscreen, ratio: s.ratio.clone(), width: s.width, height: s.height, fps: s.fps, yuv444: s.yuv444, hdr: s.hdr, screen_mode, copy_size };
        let here = crate::screens::this_screen(crate::screens::current(ctx), false).map(|(_, p)| p);
        self.display_menu = Some(crate::display_menu::DisplayMenu::new(st.host.name.clone(), rx, choice, here));
    }

    /// Ask the host for its layout, or to apply one; the answer comes on the receiver.
    fn display_request(&self, ctx: &egui::Context, apply: Option<(bool, bool, Vec<(u32, f64, f64)>)>) -> std::sync::mpsc::Receiver<crate::display_menu::Reply> {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(st) = self.stream.as_ref() {
            let c = client_for(&self.store, &st.host);
            let ctx = ctx.clone();
            self.rt().spawn(async move {
                let r = match apply {
                    Some((mirror, main, pos)) => c.apply_display_layout(mirror, main, &pos).await,
                    None => c.display_layout().await,
                };
                let _ = tx.send(r.map_err(|e| format!("{e:#}")));
                ctx.request_repaint();
            });
        }
        rx
    }

    fn display_menu_frame(&mut self, ctx: &egui::Context) {
        let Some(menu) = self.display_menu.as_mut() else { return };
        match menu.ui(ctx) {
            crate::display_menu::Action::None => {}
            crate::display_menu::Action::Close => self.display_menu = None,
            crate::display_menu::Action::Reload => {
                let rx = self.display_request(ctx, None);
                if let Some(m) = self.display_menu.as_mut() {
                    m.waiting(rx, false);
                }
            }
            crate::display_menu::Action::Scale(pct) => {
                if let Some(st) = self.stream.as_ref() {
                    self.settings.host_scales.insert(st.host.key(), pct);
                    self.settings.save(&self.store);
                    let (tx, rx) = std::sync::mpsc::channel();
                    let c = client_for(&self.store, &st.host);
                    let ctx = ctx.clone();
                    self.rt().spawn(async move {
                        let _ = tx.send(c.set_display_scale(pct).await.map_err(|e| format!("{e:#}")));
                        ctx.request_repaint();
                    });
                    if let Some(m) = self.display_menu.as_mut() {
                        m.waiting_scale(rx);
                    }
                }
            }
            crate::display_menu::Action::Apply { layout, saved, stream } => {
                if let (Some(sv), Some(st)) = (saved, self.stream.as_ref()) {
                    self.settings.display_layouts.insert(st.host.key(), sv);
                }
                if let (Some(c), Some(st)) = (&stream, self.stream.as_ref()) {
                    if let Some(m) = c.screen_mode {
                        self.settings.display_modes.insert(st.host.key(), m);
                    }
                }
                if let Some(c) = &stream {
                    let s = &mut self.settings;
                    // The bitrate follows when it was the advised one.
                    let follow = s.bitrate_kbps == s.suggested_bitrate();
                    (s.match_screen, s.ratio, s.width, s.height, s.fps, s.yuv444, s.hdr) = (c.match_screen, c.ratio.clone(), c.width, c.height, c.fps, c.yuv444, c.hdr && !c.yuv444);
                    if follow {
                        s.bitrate_kbps = s.suggested_bitrate();
                    }
                }
                self.settings.save(&self.store);
                if stream.is_some() {
                    // The screens are put back from the settings once it has started.
                    self.restart_stream(ctx);
                } else if let Some(l) = layout {
                    let rx = self.display_request(ctx, Some(l));
                    if let Some(m) = self.display_menu.as_mut() {
                        m.waiting(rx, true);
                    }
                }
            }
        }
    }

    /// Start the stream again (same host and app) with the current settings.
    fn restart_stream(&mut self, ctx: &egui::Context) {
        let Some(st) = self.stream.take() else { return };
        self.display_menu = None;
        self.fast_mouse.set(None);
        self.fast_mouse.arm(false);
        if let Some(g) = self.keygrab.as_mut() {
            g.set(false, None);
        }
        for vk in st.pressed.iter() {
            st.session.control.input(&In::Key { down: false, vk: *vk, modifiers: 0 });
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
        tracing::info!("stream restarts at {}x{}@{}", self.settings.width, self.settings.height, self.settings.fps);
        self.restart_fullscreen = Some(st.fullscreen);
        self.launch_after(ctx, st.host, st.app_id, Some(st.session));
    }

    /// Put back the screens arranged last time with the menu for this host, once the
    /// host has made its 2moon screen (a few seconds after the stream starts). With
    /// nothing saved, the 2moon screen becomes a secondary screen beside the real ones.
    fn restore_display_layout(&self, ctx: &egui::Context, h: &HostRef) {
        // Simple and Copy: no real screen beside the 2moon one to arrange.
        if matches!(self.host_launch_mode(h), crate::display_menu::LaunchMode::Use(m) if m != moon_proto::screen::ScreenMode::Double) {
            return;
        }
        let saved = self.settings.display_layouts.get(&h.key()).cloned();
        let c = client_for(&self.store, h);
        let ctx = ctx.clone();
        self.rt().spawn(async move {
            for attempt in 0..8 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Ok(now) = c.display_layout().await else { continue };
                if !now.supported {
                    return;
                }
                // No 2moon screen yet: wait for it (a host without one: apply anyway at the end).
                if !now.screens.iter().any(|s| s.is_virtual) && attempt < 7 {
                    continue;
                }
                let todo = match &saved {
                    Some(saved) => saved.to_apply(&now),
                    None => crate::display_menu::SavedLayout::secondary_default(&now),
                };
                if let Some((mirror, main, pos)) = todo {
                    match c.apply_display_layout(mirror, main, &pos).await {
                        Ok(_) if saved.is_some() => tracing::info!("display layout put back as saved"),
                        Ok(_) => tracing::info!("2moon screen set as a secondary screen"),
                        Err(e) => tracing::warn!("display layout not put back: {e:#}"),
                    }
                    ctx.request_repaint();
                }
                return;
            }
        });
    }
}


const NOTICE_TIME: Duration = Duration::from_secs(2);

/// The notice of a stream shortcut: a card in the middle of the screen, fading out
/// at the end of its 2 seconds.
fn paint_notice(p: &egui::Painter, screen: Rect, n: Notice, age: Duration) {
    let left = NOTICE_TIME.saturating_sub(age).as_secs_f32();
    let a = (left / 0.3).min(age.as_secs_f32() / 0.12).clamp(0.0, 1.0);
    let (title, key, sub, col, ph) = match n {
        Notice::Mouse { captured: true } => ("Souris capturée", 'Z', "les mouvements vont à l'hôte", th::ACCENT, 3),
        Notice::Mouse { captured: false } => ("Souris libérée", 'Z', "le pointeur peut quitter la fenêtre", th::TEXT2, 0),
        Notice::Mic { muted: false } => ("Micro actif", 'M', "l'hôte reçoit votre micro", th::ACCENT, 3),
        Notice::Mic { muted: true } => ("Micro coupé", 'M', "l'hôte ne reçoit plus votre micro", th::WARN, 0),
        Notice::NoMic => ("Micro non envoyé", 'M', "à activer dans Réglages › Audio et micro", th::MUTED, 0),
    };
    let fade = |c: Color32| c.gamma_multiply(a);
    let tg = p.layout_no_wrap(title.into(), th::display(26.0), fade(th::TEXT));
    let sg = p.layout_no_wrap(format!("{}+{key} · {sub}", crate::window::SHORTCUT_LABEL), th::body(14.0), fade(th::MUTED));
    let w = tg.size().x.max(sg.size().x) + 64.0;
    let card = Rect::from_center_size(screen.center(), vec2(w.max(280.0), 22.0 + 40.0 + tg.size().y + 6.0 + sg.size().y + 22.0));
    p.rect(card, 22.0, fade(th::alpha(th::BG, 0.88)), Stroke::new(1.0, fade(th::alpha(col, 0.6))), egui::StrokeKind::Inside);
    let mut y = card.top() + 22.0;
    th::paint_phase(p, pos2(card.center().x, y + 14.0), 14.0, ph, fade(col));
    y += 40.0;
    p.galley(pos2(card.center().x - tg.size().x / 2.0, y), tg.clone(), fade(th::TEXT));
    y += tg.size().y + 6.0;
    p.galley(pos2(card.center().x - sg.size().x / 2.0, y), sg, fade(th::MUTED));
}

/// Decoder, then losses only when there are some.
fn short_stats(s: &Stats) -> String {
    let mut out = s.decoder.lock().unwrap().to_string();
    let n = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    for (label, v) in [("perdues", n(&s.frames_lost)), ("jetées", n(&s.frames_dropped))] {
        if v > 0 {
            out.push_str(&format!(" · {label} {v}"));
        }
    }
    out
}

fn mod_bits(m: egui::Modifiers) -> u8 {
    (m.shift as u8) * inp::MOD_SHIFT | (m.ctrl as u8) * inp::MOD_CTRL | (m.alt as u8) * inp::MOD_ALT | (m.mac_cmd as u8) * inp::MOD_META
}

/// Mouse capture. On Windows winit cannot lock the cursor, so it is confined to the
/// window; relative motion comes from raw input either way.
fn cursor_grab(on: bool) -> egui::ViewportCommand {
    egui::ViewportCommand::CursorGrab(match on {
        false => egui::CursorGrab::None,
        true if cfg!(windows) => egui::CursorGrab::Confined,
        true => egui::CursorGrab::Locked,
    })
}

fn release_all(st: &mut Stream, ctl: &ControlSender) {
    for vk in st.pressed.drain() {
        ctl.input(&In::Key { down: false, vk, modifiers: 0 });
    }
}

/// Map an egui key (physical position when available) to a Windows virtual-key code.
fn egui_key_to_vk(k: Key) -> Option<u16> {
    use Key::*;
    let letters = [A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z];
    if let Some(i) = letters.iter().position(|&c| c == k) {
        return Some(0x41 + i as u16);
    }
    let digits = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
    if let Some(i) = digits.iter().position(|&c| c == k) {
        return Some(0x30 + i as u16);
    }
    let fkeys = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20, F21, F22, F23, F24];
    if let Some(i) = fkeys.iter().position(|&c| c == k) {
        return Some(0x70 + i as u16);
    }
    Some(match k {
        Backspace => 0x08,
        Tab => 0x09,
        Enter => 0x0D,
        Escape => 0x1B,
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Insert => 0x2D,
        Delete => 0x2E,
        Semicolon | Colon => 0xBA,
        Equals | Plus => 0xBB,
        Comma => 0xBC,
        Minus => 0xBD,
        Period => 0xBE,
        Slash | Questionmark => 0xBF,
        Backtick => 0xC0,
        OpenBracket | OpenCurlyBracket => 0xDB,
        Backslash | Pipe => 0xDC,
        CloseBracket | CloseCurlyBracket => 0xDD,
        Quote => 0xDE,
        // Modifiers, left and right apart (AltGr is the right Alt).
        ShiftLeft => 0xA0,
        ShiftRight => 0xA1,
        ControlLeft => 0xA2,
        ControlRight => 0xA3,
        AltLeft => 0xA4,
        AltRight => 0xA5,
        SuperLeft => 0x5B,
        SuperRight => 0x5C,
        Menu => 0x5D,
        // Lock and system keys.
        CapsLock => 0x14,
        NumLock => 0x90,
        ScrollLock => 0x91,
        PrintScreen => 0x2C,
        Pause => 0x13,
        Clear => 0x0C,
        // `<>` left of W on AZERTY / ISO keyboards.
        IntlBackslash => 0xE2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn keys_by_position() {
        use super::egui_key_to_vk as vk;
        use eframe::egui::Key;
        assert_eq!(vk(Key::AltRight), Some(0xA5)); // AltGr
        assert_eq!(vk(Key::AltLeft), Some(0xA4));
        assert_eq!(vk(Key::ShiftRight), Some(0xA1));
        assert_eq!(vk(Key::ControlRight), Some(0xA3));
        assert_eq!(vk(Key::IntlBackslash), Some(0xE2)); // < > on AZERTY
        assert_eq!(vk(Key::CapsLock), Some(0x14));
        assert_eq!(vk(Key::F24), Some(0x87));
        assert_eq!(vk(Key::Q), Some(0x51));
    }

    #[test]
    fn suggested_bitrate_follows_options() {
        let mut s = Settings::default();
        assert_eq!(s.suggested_bitrate(), 20_000);
        s.yuv444 = true;
        assert_eq!(s.suggested_bitrate(), 30_000);
        s.yuv444 = false;
        s.hdr = true;
        assert_eq!(s.suggested_bitrate(), 25_000);
        (s.width, s.height, s.fps, s.hdr) = (3840, 2160, 60, false);
        assert_eq!(s.suggested_bitrate(), 80_000);
        s.codec = "hevc".into();
        assert_eq!(s.suggested_bitrate(), 56_000);
        s.codec = "av1".into();
        assert_eq!(s.suggested_bitrate(), 48_000);
        s.codec = "h264".into();
        assert_eq!(s.suggested_bitrate(), 80_000);
    }
}

/// True when one of these addresses belongs to this computer.
fn is_this_computer(addrs: impl Iterator<Item = std::net::IpAddr>) -> bool {
    let mine: Vec<std::net::IpAddr> = if_addrs::get_if_addrs().map(|l| l.into_iter().map(|i| i.ip()).collect()).unwrap_or_default();
    addrs.into_iter().any(|a| a.is_loopback() || mine.contains(&a))
}
