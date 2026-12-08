//! Display menu shown over the stream (shortcut + E): picture format, resolution and
//! frame rate of the stream (any host; the stream restarts), and on 2moon hosts:
//! mirror the host's screens, make the 2moon screen the main one, place each screen.
//! Everything is remembered: the stream choices in the settings, the screens per host
//! (put back at the start of each stream).

use moon_proto::screen::ScreenMode;
use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui::{self, pos2, vec2, Align, Color32, Layout, Rect, Sense, Stroke};
use serde::{Deserialize, Serialize};

use crate::screens::{self, Ratio};
use crate::theme as th;

/// What to do about the host's screens before a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// The host does not tell its screens: send no mode.
    NotAsked,
    /// It has screens and nothing was picked for it yet.
    Ask,
    Use(ScreenMode),
}

/// From the host's serverinfo and the mode saved for it.
pub fn launch_mode(info: Option<&crate::http::ServerInfo>, saved: Option<ScreenMode>) -> LaunchMode {
    match info.and_then(|i| i.physical_screens) {
        None => LaunchMode::NotAsked,
        Some(0) => LaunchMode::Use(ScreenMode::Simple),
        Some(_) => saved.map_or(LaunchMode::Ask, LaunchMode::Use),
    }
}

/// A Copy stream: the host's main screen (width, height, Hz) at its size, and the
/// client's frame rate capped by the screen's (0 Hz: not told).
pub fn copy_stream(main: (u32, u32, u32), fps: u32) -> (u32, u32, u32) {
    let (w, h, hz) = main;
    (w, h, if hz > 0 { fps.min(hz) } else { fps })
}

/// Picture format, resolution and frame rate of the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamChoice {
    /// « Cet écran »: the screen's own size and scale.
    pub match_screen: bool,
    /// The stream window is full screen (« Cet écran » then excludes a notch).
    pub fullscreen: bool,
    pub ratio: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Couleurs 4:4:4 (sharper text) and HDR exclude each other.
    pub yuv444: bool,
    pub hdr: bool,
    /// How the host uses its screens; None: it has none, or does not tell.
    pub screen_mode: Option<ScreenMode>,
    /// The host's main screen (width, height): the stream's size in Copy.
    pub copy_size: Option<(u32, u32)>,
}

/// A host's screen arrangement as the menu last applied it, kept in the settings.
/// Screens are known by name (ids change from one session to the next), positions
/// are relative to the 2moon screen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedLayout {
    pub mirror: bool,
    pub virtual_main: bool,
    pub screens: Vec<SavedScreen>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedScreen {
    pub name: String,
    #[serde(rename = "virtual")]
    pub is_virtual: bool,
    pub x: f64,
    pub y: f64,
}

impl SavedLayout {
    fn from_screens(mirror: bool, virtual_main: bool, screens: &[HostScreen]) -> Self {
        let (ox, oy) = screens.iter().find(|s| s.is_virtual).map(|v| (v.x, v.y)).unwrap_or((0.0, 0.0));
        Self { mirror, virtual_main, screens: screens.iter().map(|s| SavedScreen { name: s.name.clone(), is_virtual: s.is_virtual, x: s.x - ox, y: s.y - oy }).collect() }
    }

    /// What to send to the host to get this arrangement back on `now`, or None when it
    /// is already so (or the host has no display menu).
    pub fn to_apply(&self, now: &HostLayout) -> Option<(bool, bool, Vec<(u32, f64, f64)>)> {
        if !now.supported {
            return None;
        }
        let (ox, oy) = now.screens.iter().find(|s| s.is_virtual).map(|v| (v.x, v.y)).unwrap_or((0.0, 0.0));
        let positions: Vec<(u32, f64, f64)> = now
            .screens
            .iter()
            .filter_map(|s| {
                let saved = self.screens.iter().find(|k| if s.is_virtual { k.is_virtual } else { !k.is_virtual && k.name == s.name })?;
                Some((s.id, ox + saved.x, oy + saved.y))
            })
            .collect();
        let moved = positions.iter().any(|&(id, x, y)| now.screens.iter().any(|s| s.id == id && ((s.x - x).abs() > 0.5 || (s.y - y).abs() > 0.5)));
        (moved || self.mirror != now.mirror || self.virtual_main != now.virtual_main).then_some((self.mirror, self.virtual_main, positions))
    }

    /// No arrangement saved for this host: the 2moon screen is a secondary screen,
    /// to the right of the real ones, which keep their place and the main role.
    /// None when there is nothing to change (no real screen, or already so).
    pub fn secondary_default(now: &HostLayout) -> Option<(bool, bool, Vec<(u32, f64, f64)>)> {
        if !now.supported {
            return None;
        }
        let v = now.screens.iter().find(|s| s.is_virtual)?;
        let real: Vec<&HostScreen> = now.screens.iter().filter(|s| !s.is_virtual).collect();
        if real.is_empty() || (!now.virtual_main && !now.mirror) {
            return None;
        }
        let right = real.iter().map(|s| s.x + s.w).fold(f64::MIN, f64::max);
        let top = real.iter().map(|s| s.y).fold(f64::MAX, f64::min);
        let mut positions: Vec<(u32, f64, f64)> = real.iter().map(|s| (s.id, s.x, s.y)).collect();
        positions.push((v.id, right, top));
        Some((false, false, positions))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostScreen {
    pub id: u32,
    pub name: String,
    #[serde(rename = "virtual", default)]
    pub is_virtual: bool,
    #[serde(default)]
    pub main: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostLayout {
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub mirror: bool,
    #[serde(default)]
    pub virtual_main: bool,
    #[serde(default)]
    pub screens: Vec<HostScreen>,
    /// Scale of the 2moon screen's desktop (percent, 0: unknown) and those it can take.
    #[serde(default)]
    pub scale: u32,
    #[serde(default)]
    pub scales: Vec<u32>,
    /// HDR of the 2moon screen: "on", "off", "unsupported", "" (unknown).
    #[serde(default)]
    pub hdr: String,
    /// The session's screen mode as the host applied it ("simple", "double", "copy").
    #[serde(default)]
    pub mode: String,
    /// Simple asked, but the real screens mirror the 2moon one (macOS refused).
    #[serde(default)]
    pub simple_fallback: bool,
}

pub type Reply = Result<HostLayout, String>;

/// What the stream should do after drawing the menu.
pub enum Action {
    None,
    Close,
    Reload,
    /// `layout`: screens to apply and remember (None: the host has no display menu);
    /// `stream`: new stream choices (None: unchanged), the stream restarts with them.
    Apply { layout: Option<(bool, bool, Vec<(u32, f64, f64)>)>, saved: Option<SavedLayout>, stream: Option<StreamChoice> },
    /// Scale of the host's 2moon screen (percent), applied at once and remembered.
    Scale(u32),
}

enum State {
    Loading,
    Failed(String),
    Ready,
}

pub struct DisplayMenu {
    host_name: String,
    rx: Option<Receiver<Reply>>,
    state: State,
    layout: HostLayout,
    mirror: bool,
    virtual_main: bool,
    /// Screens with the positions being edited.
    screens: Vec<HostScreen>,
    /// Drawing frame kept while a screen is dragged: (host left, host top, scale).
    frozen: Option<(f64, f64, f64)>,
    applying: bool,
    /// (message, success)
    notice: Option<(String, bool)>,
    /// Stream choices being edited, and those of the running stream.
    stream: StreamChoice,
    stream_now: StreamChoice,
    /// This screen's scale (percent), to show next to the host's.
    client_scale: Option<u32>,
    /// A scale picked this frame, sent by `ui`.
    pending_scale: Option<u32>,
    /// The request under way is a scale change.
    scale_applying: bool,
}

impl DisplayMenu {
    pub fn new(host_name: String, rx: Receiver<Reply>, stream: StreamChoice, client_scale: Option<u32>) -> Self {
        Self { host_name, rx: Some(rx), state: State::Loading, layout: HostLayout::default(), mirror: false, virtual_main: true, screens: Vec::new(), frozen: None, applying: false, notice: None, stream_now: stream.clone(), stream, client_scale, pending_scale: None, scale_applying: false }
    }

    /// A request to the host is under way: its answer goes to `rx`.
    /// A scale change is under way (see [`Self::waiting`]).
    pub fn waiting_scale(&mut self, rx: Receiver<Reply>) {
        self.waiting(rx, true);
        self.scale_applying = true;
    }

    pub fn waiting(&mut self, rx: Receiver<Reply>, applying: bool) {
        self.rx = Some(rx);
        self.applying = applying;
        if !applying {
            self.state = State::Loading;
        }
        self.notice = None;
    }

    /// Take the host's answer, if there is one.
    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let reply = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("pas de réponse de l'hôte".into()),
        };
        self.rx = None;
        let was_applying = std::mem::take(&mut self.applying);
        match reply {
            Ok(l) => {
                self.mirror = l.mirror;
                self.virtual_main = l.virtual_main;
                self.screens = l.screens.clone();
                self.layout = l;
                self.state = State::Ready;
                if was_applying {
                    let msg = if self.layout.scale > 0 && self.scale_applying { format!("Échelle de l'hôte : {} %.", self.layout.scale) } else { "Disposition appliquée.".into() };
                    self.notice = Some((msg, true));
                }
                self.scale_applying = false;
            }
            Err(e) if was_applying => {
                self.scale_applying = false;
                self.notice = Some((e, false));
            }
            Err(e) => self.state = State::Failed(e),
        }
    }

    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Action {
        self.poll();
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let w = (ctx.content_rect().width() - 48.0).clamp(300.0, 620.0);
        let max_h = (ctx.content_rect().height() - 260.0).max(200.0);
        let mut action = Action::None;
        let r = egui::Modal::new(egui::Id::unique("2moon-display-menu"))
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(egui::Frame::new().fill(Color32::from_rgba_unmultiplied(18, 18, 21, 245)).stroke(Stroke::new(1.0, th::white(0.12))).corner_radius(22).inner_margin(32))
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = 10.0;
                th::eyebrow(ui, &format!("Écrans · {}", self.host_name), th::ACCENT);
                th::text(ui, "Gestion des écrans", th::display(if w < 420.0 { 26.0 } else { 32.0 }), th::TEXT);
                egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing.y = 10.0;
                    self.stream_editor(ui);
                    ui.add_space(10.0);
                    th::eyebrow(ui, "Écrans de l'hôte", th::MUTED);
                    match &self.state {
                        State::Loading => {
                            ui.add_space(8.0);
                            th::phases_spinner(ui, ui.input(|i| i.time) as f32);
                            th::text(ui, "Lecture des écrans de l'hôte…", th::body(15.0), th::MUTED);
                        }
                        State::Failed(e) => {
                            th::text(ui, format!("Impossible de lire les écrans de l'hôte : {e}"), th::body(15.0), th::WARN);
                        }
                        State::Ready if self.layout.mode == "copy" => {
                            th::text(ui, "Recopie : l'écran principal de l'hôte est diffusé tel quel.", th::body(15.0), th::MUTED);
                        }
                        State::Ready if !self.layout.supported => {
                            th::text(ui, &self.layout.reason, th::body(15.0), th::MUTED);
                        }
                        State::Ready => self.editor(ui),
                    }
                });
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 48.0), Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let ready = matches!(self.state, State::Ready) && self.layout.supported;
                    let restart = self.stream != self.stream_now;
                    if ready || restart {
                        let label = if self.applying { "Application…" } else if restart { "Appliquer et redémarrer" } else { "Appliquer" };
                        if th::button(ui, th::Btn::Accent, None, label, None, !self.busy()).clicked() {
                            action = Action::Apply {
                                layout: ready.then(|| (self.mirror, self.virtual_main, self.screens.iter().map(|s| (s.id, s.x, s.y)).collect())),
                                saved: ready.then(|| SavedLayout::from_screens(self.mirror, self.virtual_main, &self.screens)),
                                stream: restart.then(|| self.stream.clone()),
                            };
                        }
                    } else if matches!(self.state, State::Failed(_)) && th::button(ui, th::Btn::Light, None, "Réessayer", None, true).clicked() {
                        action = Action::Reload;
                    }
                    if th::button(ui, th::Btn::Outline, None, "Fermer", None, true).clicked() {
                        action = Action::Close;
                    }
                    if let Some((msg, ok)) = &self.notice {
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            th::text(ui, msg, th::body(14.0), if *ok { th::ACCENT } else { th::WARN });
                        });
                    }
                });
                th::text(ui, format!("{}+E ou Échap pour revenir au stream.", crate::window::SHORTCUT_LABEL), th::body(13.0), th::FAINT);
            });
        if let Some(p) = self.pending_scale.take() {
            if matches!(action, Action::None) {
                action = Action::Scale(p);
            }
        }
        if r.should_close() && matches!(action, Action::None) {
            action = Action::Close;
        }
        action
    }

    /// The stream's picture: resolution, format, frame rate and colours, as in the settings.
    fn stream_editor(&mut self, ui: &mut egui::Ui) {
        th::eyebrow(ui, "Image du stream", th::MUTED);
        let screen = screens::current(ui.ctx());
        let s = &mut self.stream;
        if let Some(mode) = s.screen_mode.as_mut() {
            let modes = [(ScreenMode::Simple, "Simple"), (ScreenMode::Double, "Double"), (ScreenMode::Copy, "Recopie")];
            let desc = match mode {
                ScreenMode::Simple => "Seul l'écran 2moon, ceux de l'hôte éteints.",
                ScreenMode::Double => "L'écran 2moon à côté de ceux de l'hôte.",
                ScreenMode::Copy => "L'écran de l'hôte tel quel.",
            };
            labelled(ui, "Écran de l'hôte", Some(desc), |ui| {
                th::segmented(ui, mode, &modes, false, 0.0);
            });
        }
        let copy = s.screen_mode == Some(ScreenMode::Copy);
        // Resolution first; its choices follow the format picked below.
        let options = screens::options(Ratio::from_setting(&s.ratio), screen);
        let opts: Vec<((u32, u32), &str)> = options.iter().map(|(r, l)| (*r, l.as_str())).collect();
        let mut res = if s.match_screen { screens::THIS_SCREEN } else { (s.width, s.height) };
        let imposed = s.copy_size.map(|(w, h)| format!("Imposée par l'écran de l'hôte ({w}x{h})")).unwrap_or_else(|| "Imposée par l'écran de l'hôte".to_string());
        let desc = if copy { Some(imposed) } else { screens::describe(screen) };
        labelled(ui, "Résolution", desc.as_deref(), |ui| {
            ui.add_enabled_ui(!copy, |ui| th::segmented(ui, &mut res, &opts, true, 0.0));
        });
        s.match_screen = res == screens::THIS_SCREEN;
        if !s.match_screen {
            (s.width, s.height) = res;
        }
        let before = s.ratio.clone();
        let ratios = screens::RATIOS.map(|(v, l)| (v.to_string(), l));
        labelled(ui, "Format d'image", None, |ui| {
            ui.add_enabled_ui(!copy, |ui| th::segmented(ui, &mut s.ratio, &ratios, false, 0.0));
        });
        // A new format: the nearest resolution of that format.
        let list: Vec<(u32, u32)> = screens::options(Ratio::from_setting(&s.ratio), screen).iter().map(|o| o.0).filter(|&r| r != screens::THIS_SCREEN).collect();
        if !s.match_screen && (s.ratio != before || !list.contains(&(s.width, s.height))) {
            if let Some((w, h)) = screens::closest(&list, (s.width, s.height)) {
                (s.width, s.height) = (w, h);
            }
        }
        if s.match_screen {
            if let Some((size, _)) = screens::this_screen(screen, s.fullscreen) {
                (s.width, s.height) = size;
            }
        }
        let note = screens::fps_note(screen, s.fps);
        labelled(ui, "Fréquence d'images", (!note.is_empty()).then_some(note.as_str()), |ui| {
            th::segmented(ui, &mut s.fps, &screens::FPS, true, 48.0);
        });
        // Couleurs: 4:2:0 (standard), 4:4:4 or HDR 10 bits, one at a time.
        let mut color = if s.hdr { 2u8 } else if s.yuv444 { 1 } else { 0 };
        let colors = [(0u8, "Standard"), (1, "4:4:4"), (2, "HDR")];
        let color_desc = "4:4:4 : texte plus net. HDR : 10 bits.";
        labelled(ui, "Couleurs", Some(color_desc), |ui| {
            th::segmented(ui, &mut color, &colors, false, 0.0);
        });
        (s.yuv444, s.hdr) = (color == 1, color == 2);
        self.hdr_note(ui);
        if self.stream != self.stream_now {
            th::text(ui, "Le stream redémarre (quelques secondes).", th::body(13.0), th::ACCENT);
        }
    }

    /// The host has other screens than the 2moon one (or they mirror it).
    fn has_other_screens(&self) -> bool {
        self.layout.mirror || self.screens.iter().any(|s| !s.is_virtual)
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        self.scale_row(ui);
        match self.layout.mode.as_str() {
            "simple" if self.layout.simple_fallback => {
                th::text(ui, "Le Mac ne permet pas d'éteindre son écran : il recopie l'écran 2moon.", th::body(13.0), th::FAINT);
                return;
            }
            "simple" => {
                th::text(ui, "Simple : les écrans de l'hôte sont éteints pendant la session.", th::body(13.0), th::FAINT);
                return;
            }
            _ => {}
        }
        if !self.has_other_screens() {
            th::text(ui, "Pas d'autre écran sur l'hôte.", th::body(13.0), th::FAINT);
            return;
        }
        // Mirroring the host's screens is the « Recopie » mode now, not a layout.
        if self.mirror {
            self.mirror = false;
            if overlapping(&self.screens) {
                arrange_in_row(&mut self.screens);
            }
        }
        let mirror = self.mirror;
        toggle(ui, "Être écran principal", "Barre des menus et nouvelles fenêtres.", &mut self.virtual_main, !mirror);
        ui.add_space(6.0);
        th::eyebrow(ui, "Disposition", th::MUTED);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 250.0), Sense::hover());
        ui.painter().rect(rect, 16.0, th::SURFACE, Stroke::new(1.0, th::BORDER), egui::StrokeKind::Inside);
        if mirror {
            self.paint_mirror(ui, rect);
            th::text(ui, "Recopie : pas de disposition.", th::body(13.0), th::FAINT);
        } else {
            self.paint_layout(ui, rect);
            th::text(ui, "Glissez les écrans pour les placer.", th::body(13.0), th::FAINT);
        }
    }

    /// Scale of the host's 2moon screen: applied as soon as it is picked.
    fn scale_row(&mut self, ui: &mut egui::Ui) {
        let here = self.client_scale.map(|p| format!("Cet écran : {p} %.")).unwrap_or_default();
        if self.layout.scales.is_empty() {
            labelled(ui, "Mise à l'échelle de l'hôte", Some(&format!("Pas réglable sur cet hôte. {here}")), |_| {});
            return;
        }
        let desc = format!("Retenue pour cet hôte. {here}");
        let labels: Vec<String> = self.layout.scales.iter().map(|p| format!("{p} %")).collect();
        let opts: Vec<(u32, &str)> = self.layout.scales.iter().copied().zip(labels.iter().map(String::as_str)).collect();
        let mut pick = self.layout.scale;
        let busy = self.busy();
        labelled(ui, "Mise à l'échelle de l'hôte", Some(&desc), |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                th::segmented(ui, &mut pick, &opts, true, 0.0);
            });
        });
        if pick != self.layout.scale {
            self.pending_scale = Some(pick);
        }
    }

    /// Under « Couleurs »: whether the host's 2moon screen is itself in HDR (information only).
    fn hdr_note(&self, ui: &mut egui::Ui) {
        if !matches!(self.state, State::Ready) {
            return;
        }
        let txt = match self.layout.hdr.as_str() {
            "on" => "↳ HDR de l'hôte : activé, capturé en SDR.",
            "off" => "↳ HDR de l'hôte : désactivé.",
            "unsupported" => "↳ HDR de l'hôte : non pris en charge.",
            _ => return,
        };
        th::text(ui, txt, th::body(13.0), th::MUTED);
    }

    /// Mirror: the 2moon screen alone, with the screens that copy it named below.
    fn paint_mirror(&self, ui: &egui::Ui, rect: Rect) {
        let Some(v) = self.screens.iter().find(|s| s.is_virtual) else { return };
        let area = rect.shrink2(vec2(24.0, 40.0));
        let scale = (area.width() as f64 / v.w).min(area.height() as f64 / v.h) as f32;
        let r = Rect::from_center_size(area.center() - vec2(0.0, 8.0), vec2(v.w as f32 * scale, v.h as f32 * scale));
        paint_screen(ui.painter(), r, v, true, false);
        let names: Vec<&str> = self.screens.iter().filter(|s| !s.is_virtual).map(|s| s.name.as_str()).collect();
        let txt = if names.is_empty() { "Aucun autre écran".to_string() } else { format!("Recopié sur : {}", names.join(", ")) };
        th::centered_text(ui.painter(), Rect::from_min_max(pos2(rect.left(), r.bottom() + 6.0), pos2(rect.right(), rect.bottom() - 4.0)), &txt, th::body(13.0), th::MUTED);
    }

    fn paint_layout(&mut self, ui: &mut egui::Ui, rect: Rect) {
        if self.screens.is_empty() {
            return;
        }
        let area = rect.shrink(28.0);
        // Host desktop -> canvas, fixed while a screen is dragged.
        let (left, top, scale) = self.frozen.unwrap_or_else(|| {
            let (l, t) = (self.screens.iter().map(|s| s.x).fold(f64::MAX, f64::min), self.screens.iter().map(|s| s.y).fold(f64::MAX, f64::min));
            let (r, b) = (self.screens.iter().map(|s| s.x + s.w).fold(f64::MIN, f64::max), self.screens.iter().map(|s| s.y + s.h).fold(f64::MIN, f64::max));
            let scale = (area.width() as f64 / (r - l)).min(area.height() as f64 / (b - t));
            // Centred in the canvas.
            let (cw, ch) = ((r - l) * scale, (b - t) * scale);
            (l - (area.width() as f64 - cw) / 2.0 / scale, t - (area.height() as f64 - ch) / 2.0 / scale, scale)
        });
        let to_canvas = |s: &HostScreen| Rect::from_min_size(area.min + vec2(((s.x - left) * scale) as f32, ((s.y - top) * scale) as f32), vec2((s.w * scale) as f32, (s.h * scale) as f32));
        let main_id = if self.virtual_main { self.screens.iter().find(|s| s.is_virtual).map(|s| s.id) } else { self.screens.iter().find(|s| !s.is_virtual && s.main).or(self.screens.iter().find(|s| !s.is_virtual)).map(|s| s.id) };
        let mut dragged = None;
        let mut released = None;
        for i in 0..self.screens.len() {
            let r = to_canvas(&self.screens[i]);
            let resp = ui.interact(r, ui.scope_id().with(("screen", self.screens[i].id)), Sense::drag());
            if resp.dragged() {
                let d = resp.drag_delta();
                self.screens[i].x += d.x as f64 / scale;
                self.screens[i].y += d.y as f64 / scale;
                dragged = Some(i);
            }
            if resp.drag_stopped() {
                released = Some(i);
            }
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
        }
        if dragged.is_some() {
            self.frozen = Some((left, top, scale));
        }
        if let Some(i) = released {
            snap(&mut self.screens, i, 24.0 / scale);
            self.frozen = None;
        }
        // Dragged screen on top.
        let mut order: Vec<usize> = (0..self.screens.len()).collect();
        if let Some(i) = dragged {
            order.retain(|&j| j != i);
            order.push(i);
        }
        let p = ui.painter_at(rect);
        for i in order {
            let s = &self.screens[i];
            paint_screen(&p, to_canvas(s), s, Some(s.id) == main_id, dragged == Some(i));
        }
    }
}

/// One screen: the 2moon logo on the virtual one, the host's name for the others;
/// a menu bar on the main one.
fn paint_screen(p: &egui::Painter, r: Rect, s: &HostScreen, main: bool, active: bool) {
    let border = if active || s.is_virtual { th::ACCENT } else { th::BORDER_STRONG };
    p.rect(r, 8.0, if active { th::SURFACE2 } else { th::alpha(th::SURFACE2, 0.9) }, Stroke::new(if s.is_virtual || active { 2.0 } else { 1.0 }, border), egui::StrokeKind::Inside);
    if main {
        let bar = Rect::from_min_size(r.min + vec2(3.0, 3.0), vec2(r.width() - 6.0, (r.height() * 0.07).clamp(4.0, 9.0)));
        p.rect_filled(bar, egui::CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 }, th::white(0.22));
    }
    if s.is_virtual {
        let h = (r.height() * 0.38).min(r.width() * 0.38 * 32.0 / 44.0);
        th::paint_logo(p, Rect::from_center_size(r.center(), vec2(h * 44.0 / 32.0, h)));
    } else {
        let size = format!("{}×{}", s.w.round(), s.h.round());
        let name = p.layout(s.name.clone(), th::semibold(13.0), th::TEXT, (r.width() - 12.0).max(20.0));
        let sz = p.layout_no_wrap(size, th::mono(11.0), th::MUTED);
        let total = name.size().y + 2.0 + sz.size().y;
        let y = r.center().y - total / 2.0;
        p.galley(pos2(r.center().x - name.size().x / 2.0, y), name.clone(), th::TEXT);
        p.galley(pos2(r.center().x - sz.size().x / 2.0, y + name.size().y + 2.0), sz, th::MUTED);
    }
}

/// A label (and its note) above its control.
fn labelled(ui: &mut egui::Ui, label: &str, desc: Option<&str>, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        th::text(ui, label, th::semibold(15.0), th::TEXT);
        if let Some(d) = desc {
            th::text(ui, d, th::body(13.0), th::MUTED);
        }
        ui.horizontal_wrapped(add);
    });
}

fn toggle(ui: &mut egui::Ui, label: &str, desc: &str, value: &mut bool, enabled: bool) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 70.0).max(120.0));
                ui.spacing_mut().item_spacing.y = 2.0;
                th::text(ui, label, th::semibold(16.0), if enabled { th::TEXT } else { th::FAINT });
                th::text(ui, desc, th::body(13.0), th::MUTED);
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                th::switch(ui, value);
            });
        });
    });
}

fn overlap(a: &HostScreen, b: &HostScreen) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn overlapping(s: &[HostScreen]) -> bool {
    (0..s.len()).any(|i| (i + 1..s.len()).any(|j| overlap(&s[i], &s[j])))
}

/// The 2moon screen first, the others in a row to its right, tops aligned.
fn arrange_in_row(s: &mut [HostScreen]) {
    s.sort_by_key(|x| !x.is_virtual);
    let mut x = 0.0;
    for sc in s.iter_mut() {
        sc.x = x;
        sc.y = 0.0;
        x += sc.w;
    }
}

/// After a drag: stick screen `i` to the nearest edges of the others within
/// `reach` (host units), and never leave it on top of another one.
fn snap(s: &mut [HostScreen], i: usize, reach: f64) {
    let me = s[i].clone();
    let mut best_x: Option<(f64, f64)> = None;
    let mut best_y: Option<(f64, f64)> = None;
    for (j, o) in s.iter().enumerate() {
        if j == i {
            continue;
        }
        for cx in [o.x + o.w, o.x - me.w, o.x, o.x + o.w - me.w] {
            let d = (cx - me.x).abs();
            if d <= reach && best_x.is_none_or(|b| d < b.0) {
                best_x = Some((d, cx));
            }
        }
        for cy in [o.y + o.h, o.y - me.h, o.y, o.y + o.h - me.h] {
            let d = (cy - me.y).abs();
            if d <= reach && best_y.is_none_or(|b| d < b.0) {
                best_y = Some((d, cy));
            }
        }
    }
    if let Some((_, x)) = best_x {
        s[i].x = x;
    }
    if let Some((_, y)) = best_y {
        s[i].y = y;
    }
    // Still on top of a screen: push it out on the side that moves it least.
    for _ in 0..4 {
        let Some(o) = s.iter().enumerate().find(|(j, o)| *j != i && overlap(&s[i], o)).map(|(_, o)| o.clone()) else { break };
        let me = &s[i];
        let moves = [(o.x + o.w - me.x, 0.0), (o.x - me.w - me.x, 0.0), (0.0, o.y + o.h - me.y), (0.0, o.y - me.h - me.y)];
        let (dx, dy) = moves.into_iter().min_by(|a, b| (a.0.abs() + a.1.abs()).total_cmp(&(b.0.abs() + b.1.abs()))).unwrap();
        s[i].x += dx;
        s[i].y += dy;
    }
    s[i].x = s[i].x.round();
    s[i].y = s[i].y.round();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_stream_follows_host_screen() {
        // Its size, and the client's rate capped by the screen's.
        assert_eq!(copy_stream((2560, 1440, 60), 120), (2560, 1440, 60));
        assert_eq!(copy_stream((2560, 1440, 144), 60), (2560, 1440, 60));
        // A screen that tells no rate: the client's.
        assert_eq!(copy_stream((1920, 1080, 0), 90), (1920, 1080, 90));
    }

    #[test]
    fn mode_change_restarts() {
        let a = StreamChoice { match_screen: false, fullscreen: false, ratio: "16:9".into(), width: 1920, height: 1080, fps: 60, yuv444: false, hdr: false, screen_mode: Some(ScreenMode::Double), copy_size: Some((2560, 1440)) };
        let b = StreamChoice { screen_mode: Some(ScreenMode::Copy), ..a.clone() };
        assert_ne!(a, b);
    }

    #[test]
    fn launch_mode_cases() {
        use moon_proto::screen::ScreenMode;
        let info = |n: Option<u32>| crate::http::ServerInfo { physical_screens: n, ..Default::default() };
        // A host that tells nothing (older 2moon, other hosts, native resolution off).
        assert_eq!(launch_mode(Some(&info(None)), Some(ScreenMode::Copy)), LaunchMode::NotAsked);
        assert_eq!(launch_mode(None, None), LaunchMode::NotAsked);
        // No screen: Simple, whatever was picked before.
        assert_eq!(launch_mode(Some(&info(Some(0))), Some(ScreenMode::Copy)), LaunchMode::Use(ScreenMode::Simple));
        assert_eq!(launch_mode(Some(&info(Some(1))), Some(ScreenMode::Double)), LaunchMode::Use(ScreenMode::Double));
        assert_eq!(launch_mode(Some(&info(Some(2))), None), LaunchMode::Ask);
    }

    fn sc(id: u32, x: f64, y: f64, w: f64, h: f64) -> HostScreen {
        HostScreen { id, name: String::new(), is_virtual: id == 1, main: false, x, y, w, h }
    }

    #[test]
    fn snaps_to_the_right_edge() {
        let mut s = vec![sc(1, 0.0, 0.0, 1920.0, 1080.0), sc(2, 1930.0, 15.0, 1440.0, 900.0)];
        snap(&mut s, 1, 30.0);
        assert_eq!((s[1].x, s[1].y), (1920.0, 0.0));
    }

    #[test]
    fn never_left_overlapping() {
        let mut s = vec![sc(1, 0.0, 0.0, 1920.0, 1080.0), sc(2, 1500.0, 300.0, 1440.0, 900.0)];
        snap(&mut s, 1, 10.0);
        assert!(!overlap(&s[0], &s[1]));
    }

    #[test]
    fn saved_layout_by_name() {
        let mut a = vec![sc(1, 0.0, 0.0, 1920.0, 1080.0), sc(2, 1920.0, 0.0, 1440.0, 900.0)];
        a[1].name = "DELL".into();
        let saved = SavedLayout::from_screens(false, true, &a);
        // Next session: other ids, the DELL put back to the right of the 2moon screen.
        let mut b = vec![sc(1, 0.0, 0.0, 1920.0, 1080.0), sc(7, -1440.0, 0.0, 1440.0, 900.0)];
        b[0].id = 9;
        b[1].name = "DELL".into();
        let now = HostLayout { supported: true, virtual_main: true, screens: b.clone(), ..Default::default() };
        let (_, _, pos) = saved.to_apply(&now).unwrap();
        assert!(pos.contains(&(7, 1920.0, 0.0)));
        b[1].x = 1920.0;
        assert!(saved.to_apply(&HostLayout { screens: b, ..now }).is_none());
    }

    #[test]
    fn row_after_mirror() {
        let mut s = vec![sc(2, 0.0, 0.0, 1440.0, 900.0), sc(1, 0.0, 0.0, 1920.0, 1080.0)];
        arrange_in_row(&mut s);
        assert!(s[0].is_virtual && s[1].x == 1920.0);
    }
}
