# Mode d'écran de l'hôte (Simple / Double / Recopie) — plan de mise en œuvre

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal :** l'hôte qui a un écran physique est utilisé en Simple, Double ou
Recopie selon le choix du client. Le choix est demandé une fois, mémorisé par
hôte et modifiable dans le menu des écrans.

**Architecture :** l'hôte publie dans `/serverinfo` ses écrans physiques, relevés
hors session. Le client choisit le mode avant le lancement et l'envoie dans
`2moonScreen`. Dans `start_stream`, l'hôte applique le mode système par système :
VDD sous Windows, processus enfant CoreGraphics sous macOS, sortie virtuelle
KWin ou Mutter sous Linux.

**Tech Stack :** Rust (workspace `crates/`), egui (client), windows-rs, objc2 /
CoreGraphics, kscreen-doctor, Mutter D-Bus (zbus).

**Spec :** `docs/superpowers/specs/2026-12-08-mode-ecran-design.md`

## Global Constraints

- Valeurs du protocole : paramètre `2moonScreen` = `simple` | `double` | `copy` ;
  champs serverinfo `MoonPhysicalScreens` (entier) et `MoonMainScreen`
  (`LxH@Hz`), envoyés aux clients appairés en HTTPS seulement, et seulement si
  « Résolution native » est disponible et active.
- `2moonScreen` absent : comportement actuel (Windows = Simple, macOS/Linux = Double).
- Hôte avec 0 écran physique : toujours Simple, quel que soit le mode reçu.
- Le relevé des écrans est pris **hors session** et gelé pendant une session.
- Taille en Recopie : pixels réels de l'écran principal, ramenés à **4096 au plus
  de chaque côté** en gardant le format (choix du plan pour « ce que l'encodeur
  accepte » : la limite commune aux encodeurs H.264, HEVC et AV1 visés), avec
  largeur et hauteur paires.
- Texte d'interface en français, comme le reste du client.
- Commits en français, sans ligne `Co-Authored-By` ni mention d'IA (règle du
  dépôt) ; on ne pousse pas.
- Compilation **ARM seulement** sur ce Mac. Rémy compile le x86_64 (Windows et
  Linux) sur un autre PC.
  - macOS arm64 : `~/.cargo/bin/cargo build --workspace` et `~/.cargo/bin/cargo test --workspace`
    (2 échecs déjà connus : test `nvdec`, test clavier libxkbcommon).
  - Linux aarch64 (compile le code KDE/GNOME) :
    `LINUX_ARCH=aarch64 WINDOWS=0 MACOS=0 scripts/package-release.sh <version>` dans
    Docker/Colima, avec un `DOCKER_CONFIG` temporaire et `DOCKER_HOST=~/.colima/default/docker.sock`
    (le trousseau Docker est cassé sur ce Mac).
  - Le code Windows n'est pas compilé ici.

## Review Focus

1. **Redémarrage du stream en Simple** : `/serverinfo` doit encore annoncer
   ≥ 1 écran alors qu'ils sont éteints (relevé gelé). Test : `snapshot_frozen_during_session` (tâche 2).
2. **Hôte headless qui reçoit `double` ou `copy`** (client qui a mémorisé un choix
   avant qu'on débranche l'écran) : il doit faire Simple. Test :
   `effective_mode_headless_is_simple` (tâche 3) ; côté client, `launch_mode`
   avec 0 écran → Simple (tâche 7).
3. **Écran 5K en Recopie** : 5120x2880 doit devenir 4096x2304. Test :
   `fit_encoder_caps_5k` (tâche 1).
4. **Vieux client ou Moonlight** (sans `2moonScreen`) : l'hôte garde le
   comportement actuel. Test : `screen_mode_absent_is_default` (tâche 3).
5. **Écrans restés éteints après plantage** : au démarrage, l'hôte rallume ceux
   qu'il a notés sur disque. Test : `screens_off_file_roundtrip` (tâche 5),
   plus vérification manuelle par OS (tâches 4, 5 et 6).

---

### Task 1 : type commun `ScreenMode`

**Files :**
- Create : `crates/moon-proto/src/screen.rs`
- Modify : `crates/moon-proto/src/lib.rs` (ajouter `pub mod screen;`)

**Interfaces :**
- Produces : `moon_proto::screen::ScreenMode { Simple, Double, Copy }`
  (`Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize`,
  `#[serde(rename_all = "lowercase")]`), `ScreenMode::as_str(self) -> &'static str`
  (`"simple"`, `"double"`, `"copy"`), `ScreenMode::parse(s: &str) -> Option<ScreenMode>`.
  `moon_proto::screen::fit_encoder(w: u32, h: u32) -> (u32, u32)`.

- [ ] **Step 1 : tests**
  ```rust
  #[test] fn parse_roundtrip() { for m in [ScreenMode::Simple, ScreenMode::Double, ScreenMode::Copy] { assert_eq!(ScreenMode::parse(m.as_str()), Some(m)); } assert_eq!(ScreenMode::parse("mirror"), None); }
  #[test] fn fit_encoder_caps_5k() { assert_eq!(fit_encoder(5120, 2880), (4096, 2304)); }
  #[test] fn fit_encoder_keeps_small() { assert_eq!(fit_encoder(2560, 1440), (2560, 1440)); }
  #[test] fn fit_encoder_portrait_even() { let (w, h) = fit_encoder(2160, 5000); assert_eq!(h, 4096); assert_eq!(w % 2, 0); assert_eq!(w, 1768); }
  ```
- [ ] **Step 2 :** `~/.cargo/bin/cargo test -p moon-proto screen` → échec (module absent).
- [ ] **Step 3 :** écrire le module. `fit_encoder` : facteur = min(1, 4096/max(w,h)), arrondi
  de chaque côté à l'entier pair inférieur.
- [ ] **Step 4 :** relancer → PASS.
- [ ] **Step 5 :** commit `Protocole : type ScreenMode (simple, double, recopie)`.

### Task 2 : hôte, relevé des écrans physiques et `/serverinfo`

**Files :**
- Create : `crates/moon-server/src/display/physical.rs` (relevé gelé, partie commune)
- Modify : `crates/moon-server/src/display/mod.rs` (fonction par OS), `display/mac.rs`,
  `display/win32.rs`, `display/kde.rs`, `display/gnome.rs`, `crates/moon-server/src/http.rs:299-331`,
  `crates/moon-server/src/state.rs` (prendre le relevé au début de `start_stream`)

**Interfaces :**
- Produces :
  - `display::PhysicalScreens { count: u32, main: Option<Mode> }` (taille en pixels réels, Hz).
  - `display::physical_screens_now() -> Result<PhysicalScreens>` par OS : macOS = écrans
    en ligne moins l'écran virtuel 2moon (pixels de `CGDisplayModeGetPixelWidth/Height`) ;
    Windows = écrans attachés au bureau moins le VDD, principal = celui marqué primaire ;
    KDE = sorties `enabled` de `kscreen-doctor -j` ; GNOME = moniteurs actifs de
    `GetCurrentState` ; autres Linux (Sway, Hyprland, X11) = `count: 1`, `main: None`.
  - `display::physical::snapshot(in_session: bool) -> PhysicalScreens` : hors session, relit
    au plus toutes les 10 s ; en session, renvoie le dernier relevé sans relire.
  - `display::physical::take_snapshot()` : relevé forcé, appelé au début de
    `start_stream` **avant** tout changement d'écran **si aucun stream ne tourne déjà**
    (un redémarrage garde le relevé d'origine).

- [ ] **Step 1 : tests** dans `physical.rs`, avec une source injectable
  (`fn snapshot_with(in_session, now: impl FnOnce() -> Result<PhysicalScreens>)`) :
  - `snapshot_frozen_during_session` : relevé à 1 écran, puis `in_session = true` et source
    qui renverrait 0 → on lit toujours `count == 1`.
  - `snapshot_refreshes_when_idle` : hors session, après expiration du délai, la nouvelle
    valeur est prise.
  - `serverinfo_fields` (dans `http.rs` tests) : `PhysicalScreens { count: 2, main: Some(Mode { w: 5120, h: 2880, hz: 60.0 }) }`
    → `MoonPhysicalScreens` = `2`, `MoonMainScreen` = `4096x2304@60` ; `count: 0`
    → `MoonPhysicalScreens` = `0` et pas de `MoonMainScreen`.
- [ ] **Step 2 :** `~/.cargo/bin/cargo test -p moon-server physical serverinfo` → échec.
- [ ] **Step 3 :** implémenter le relevé, puis dans `server_info` ajouter les deux champs
  (via `fit_encoder`) seulement si `ctx.https && paired && host.native_resolution_available() && host.settings.get().native_resolution`.
  Hz arrondi à l'entier.
- [ ] **Step 4 :** tests PASS ; `~/.cargo/bin/cargo build --workspace` OK.
- [ ] **Step 5 :** vérif manuelle Mac : `curl -sk` du serverinfo HTTPS impossible sans
  certificat client. Vérifier plutôt avec le client (tâche 8) ou par une ligne `debug!`.
- [ ] **Step 6 :** commit `Hôte : écrans physiques annoncés dans serverinfo (relevé hors session)`.

### Task 3 : hôte, mode reçu au lancement et aiguillage dans `start_stream`

**Files :**
- Modify : `crates/moon-server/src/state.rs:49-51` (champ) et `:346-376` (aiguillage),
  `crates/moon-server/src/http.rs:436`, `crates/moon-server/src/rtsp.rs:195` (test),
  `crates/moon-server/src/display/mod.rs` (`apply`, `Layout`), `crates/moon-server/src/portal.rs:95-140`

**Interfaces :**
- Consumes : `ScreenMode`, `display::physical::snapshot`.
- Produces :
  - `LaunchSession.screen_mode: Option<ScreenMode>` (remplace `mirror_host_screen`).
    `None` = paramètre absent.
  - `state::effective_mode(asked: Option<ScreenMode>, physical: u32) -> ScreenMode` :
    `physical == 0` → Simple ; `None` → Simple sous Windows, Double ailleurs ; sinon le mode demandé.
  - `display::apply(want, w, h, fps, mode: ScreenMode)` (remplace `mirror: bool`) ;
    `VirtualRequest.mode: ScreenMode` (remplace `mirror`) ; `mac::apply(…, mode)`,
    `win32::apply(…, mode)`.
  - `Layout.mode: String` (`"simple"|"double"|"copy"`) et `Layout.simple_fallback: bool`.
  - `display::current_mode()` / `set_current_mode(ScreenMode, fallback: bool)` : un static
    lu par `layout()`.

- [ ] **Step 1 : tests** (`state.rs`, module de test) :
  - `screen_mode_absent_is_default` : `effective_mode(None, 1)` = Double sur macOS/Linux, Simple sur Windows (`cfg!`).
  - `effective_mode_headless_is_simple` : `effective_mode(Some(Copy), 0) == Simple` et `effective_mode(Some(Double), 0) == Simple`.
  - `effective_mode_keeps_choice` : `effective_mode(Some(Copy), 2) == Copy`.
  - `launch_parses_screen` (`http.rs` tests) : `2moonScreen=copy` → `Some(Copy)` ; absent → `None` ; `2moonScreen=bidon` → `None`.
- [ ] **Step 2 :** lancer les tests → échec.
- [ ] **Step 3 :** implémenter. Dans `start_stream` : `let mode = effective_mode(session.screen_mode, snapshot.count)`.
  En **Copy** : `virtual_kind = None` et pas d'appel à `display::apply`, ce qui donne la
  capture de l'écran principal telle quelle. Sinon, chemin actuel avec `mode`.
  `set_current_mode(mode, false)` (le repli macOS le corrige ensuite). `2moonMirror` n'est plus lu.
- [ ] **Step 4 :** tests PASS, build workspace OK.
- [ ] **Step 5 :** commit `Hôte : mode d'écran demandé au lancement (2moonScreen)`.

### Task 4 : hôte Windows, Simple / Double / Copy

**Files :**
- Modify : `crates/moon-server/src/display/win32.rs:65-130` (`apply`), `:236-300` (`only_display`), `:596-610` (`startup_cleanup`)

**Interfaces :**
- Consumes : `win32::apply(want, w, h, fps, mode: ScreenMode)` (tâche 3), `PhysicalScreens`.

- [ ] **Step 1 :** dans `apply`, raccourci « l'écran a déjà la taille » (`fc4de44`) seulement
  si `mode == Double`, ou si `mode == Simple` et qu'il n'y a qu'**un** écran physique
  (`physical::snapshot(true).count == 1`).
- [ ] **Step 2 :** `vdd_apply(w, h, fps, only: bool)` : `only_display` n'est appelé que si `only`
  (Simple). En Double, le VDD est placé à droite des écrans réels (bureau étendu) sans les
  éteindre. La restauration actuelle (`back_to_saved_layout`) reste valable pour les deux.
- [ ] **Step 3 :** Copy n'arrive pas ici (tâche 3) : rien à faire. Vérifier que `capture_target`
  renvoie bien l'écran principal quand aucun VDD n'est actif.
- [ ] **Step 4 :** `~/.cargo/bin/cargo build --workspace` sur le Mac (le code Windows n'est
  pas compilé ici). Noter dans le message de commit : « non compilé pour Windows ».
- [ ] **Step 5 : à tester sur le PC Windows** (liste à reporter dans la note de session) :
  Simple avec 2 écrans → seul le VDD est actif, et les écrans reviennent à la fin ;
  Double → VDD à droite et écrans allumés ; Copy → écran principal, sans VDD ;
  hôte tué en Simple → les écrans reviennent au redémarrage du service.
- [ ] **Step 6 :** commit `Hôte Windows : écran 2moon seul (Simple) ou à côté (Double)`.

### Task 5 : hôte macOS, Simple par `CGSConfigureDisplayEnabled` avec repli

**Files :**
- Modify : `crates/moon-server/src/display/mac.rs` (`spawn`, `child_main`, `create`, `make_main`, `layout`)
- Create : `crates/moon-server/src/display/screens_off.rs` (fichier commun des écrans éteints, sert aussi à la tâche 6)
- Modify : `crates/moon-server/src/display/mod.rs` (`startup_cleanup` pour tous les OS), `crates/moon-server/src/main.rs:248` (appel sans `cfg(windows)`)

**Interfaces :**
- Produces :
  - `screens_off::record(state_dir: &Path, ids: &[String]) -> Result<()>`,
    `screens_off::take(state_dir: &Path) -> Vec<String>` (lit puis supprime),
    `screens_off::clear(state_dir: &Path)`. Fichier `screens-off.json` dans le dossier d'état de l'hôte.
  - Argument du processus enfant : `simple|keep|mirror` (au lieu de `mirror|keep`).
  - `display::startup_cleanup(state_dir: &Path)` sur tous les OS (Windows garde aussi sa
    remise en place du VDD).

- [ ] **Step 1 : test** `screens_off_file_roundtrip` : `record(dir, ["1", "2"])`, puis `take(dir) == ["1","2"]`,
  puis `take(dir)` vide (dossier temporaire du test).
- [ ] **Step 2 :** test → échec ; implémenter `screens_off.rs` ; test → PASS.
- [ ] **Step 3 :** dans l'enfant, en `simple` : après `make_main`, déclarer
  `CGSConfigureDisplayEnabled(cfg: CGDisplayConfigRef, display: CGDirectDisplayID, enabled: bool) -> CGError`
  (`extern "C"`, framework CoreGraphics / SkyLight, symbole privé) ; l'appeler avec `false` pour
  chaque écran réel dans un `configure(…)` (option `kCGConfigureForSession`) ; attendre avec
  `wait_for` (3 s) qu'ils ne soient plus dans `active_displays()`. En cas d'échec : `relayout(…, mirror = true, …)`
  et réponse `fallback` au parent ; `warn!` dans le journal.
- [ ] **Step 4 :** côté parent, avant de lancer l'enfant en Simple, `screens_off::record` des ids
  réels ; à l'arrêt (`stop`/`teardown`), l'enfant les réactive avant de détruire l'écran
  virtuel, puis `screens_off::clear`. `set_current_mode(Simple, fallback)` selon la réponse.
- [ ] **Step 5 :** `startup_cleanup` macOS : pour chaque id lu par `take`, s'il est hors ligne,
  le réactiver (`CGSConfigureDisplayEnabled(…, true)`).
- [ ] **Step 6 :** build + tests du workspace OK.
- [ ] **Step 7 : vérification sur le Mac, avec l'accord de Rémy** (cela éteint son écran) :
  lancer un stream en Simple depuis le client local. L'écran réel doit s'éteindre et l'image
  reste dans le stream. Arrêter le stream : l'écran revient. Puis tuer l'hôte (`kill -9`)
  en Simple et regarder si macOS rallume seul l'écran ; sinon le redémarrage de
  l'hôte doit le faire. Ne laisser **aucun** écran virtuel de test actif à la fin.
- [ ] **Step 8 :** commit `Hôte macOS : mode Simple (écrans réels éteints, repli en recopie)`.

### Task 6 : hôte KDE et GNOME, Simple

**Files :**
- Modify : `crates/moon-server/src/portal.rs:136-140`, `crates/moon-server/src/display/kde.rs`,
  `crates/moon-server/src/display/gnome.rs`, `crates/moon-server/src/display/mod.rs` (`startup_cleanup` Linux)

**Interfaces :**
- Consumes : `VirtualRequest.mode`, `screens_off::{record, take, clear}`, `remember_layout(Restore)`.
- Produces : `kde::only_virtual(virt: &str) -> Result<Vec<String>>` (sorties éteintes) et
  `kde::enable(names: &[String]) -> Result<()>` ; `gnome::only_virtual(virt: &str) -> Result<()>`
  (`ApplyMonitorsConfig` méthode 1 = temporaire, seul `virt` dans les moniteurs logiques).

- [ ] **Step 1 :** dans `open_virtual`, après `place_new_first`, si `mode == Simple` : KDE →
  `screens_off::record`, `only_virtual`, `remember_layout` d'une fermeture qui appelle `enable` puis
  `clear` ; GNOME → `only_virtual` et `remember_layout` qui réapplique la config d'avant (relue par
  `GetCurrentState` avant le changement). Le message actuel « mirroring is macOS only » disparaît.
- [ ] **Step 2 :** `startup_cleanup` Linux : sous KDE, `kde::enable(&screens_off::take(dir))`.
- [ ] **Step 3 :** build du workspace sur le Mac, puis compilation Linux aarch64 (commande des
  Global Constraints) : elle doit passer sans erreur dans `display/kde.rs`, `display/gnome.rs` et `portal.rs`.
- [ ] **Step 4 : à tester sur le PC Linux** : KDE Simple avec écran branché → l'écran s'éteint,
  puis revient en fin de session et après `kill -9` suivi d'un redémarrage de l'hôte ;
  GNOME, même chose, et vérifier si Mutter rallume seul l'écran quand l'hôte meurt.
- [ ] **Step 5 :** commit `Hôte KDE/GNOME : mode Simple (écrans réels éteints pendant la session)`.

### Task 7 : client, protocole et décision au lancement

**Files :**
- Modify : `crates/moon-client/src/http.rs:24-65` (`ServerInfo`), `:70-82` et `:379` (`LaunchParams`),
  `crates/moon-client/src/session.rs:184` et `:281`, `crates/moon-client/src/probe.rs:25`,
  `crates/moon-client/src/main.rs:105` et `:243-267` (option CLI), `crates/moon-client/src/gui.rs:33-75` (`Settings`)

**Interfaces :**
- Produces :
  - `ServerInfo.physical_screens: Option<u32>` (absent → `None` : hôte qui n'annonce rien),
    `ServerInfo.main_screen: Option<(u32, u32, u32)>` (L, H, Hz).
  - `LaunchParams.screen_mode: Option<ScreenMode>` et `SessionOptions.screen_mode: Option<ScreenMode>`
    (remplacent `mirror_host_screen`). `None` : `2moonScreen` n'est pas envoyé.
  - `Settings.display_modes: BTreeMap<String, ScreenMode>` (clé `HostRef::key()`).
  - `fn launch_mode(info: Option<&ServerInfo>, saved: Option<ScreenMode>) -> LaunchMode` dans
    `crates/moon-client/src/display_menu.rs`, avec
    `enum LaunchMode { NotAsked, Ask, Use(ScreenMode) }`.
    `physical_screens` None → NotAsked ; Some(0) → Use(Simple) ; Some(n ≥ 1) + saved → Use(saved) ; sinon Ask.
  - CLI `--screen simple|double|copy` à la place de `--mirror-host-screen`.

- [ ] **Step 1 : tests**
  - `parse_moon_screens` (`http.rs`) : un XML avec `<MoonPhysicalScreens>2</MoonPhysicalScreens><MoonMainScreen>4096x2304@60</MoonMainScreen>`
    → `physical_screens == Some(2)`, `main_screen == Some((4096, 2304, 60))` ; sans ces champs → `None`, `None`.
  - `launch_mode_cases` (`display_menu.rs`) : les 4 cas ci-dessus, dont `Some(0)` avec `saved = Some(Copy)` → `Use(Simple)`.
- [ ] **Step 2 :** tests → échec ; implémenter ; tests → PASS.
- [ ] **Step 3 :** `GsClient::launch` envoie `("2moonScreen", m.as_str())` si `Some`, et plus `2moonMirror`.
- [ ] **Step 4 :** build + tests workspace.
- [ ] **Step 5 :** commit `Client : mode d'écran envoyé au lancement, écrans de l'hôte lus dans serverinfo`.

### Task 8 : client, question au premier lancement et résolution imposée en Recopie

**Files :**
- Modify : `crates/moon-client/src/gui.rs` (`enum Screen`, `launch`, `launch_after:840-890`, dessin des écrans)

**Interfaces :**
- Consumes : `launch_mode`, `Settings.display_modes`, l'état de l'hôte (`status[h.key()].info`).
- Produces : `Screen::ChooseScreenMode { host: HostRef, app_id: u32 }`.

- [ ] **Step 1 :** dans `launch` (et pas dans `launch_after`, que les redémarrages utilisent) : `Ask`
  → passer à `Screen::ChooseScreenMode` ; le choix mémorise `display_modes[key]`, sauvegarde les
  réglages, puis appelle `launch`.
- [ ] **Step 2 :** l'écran de choix, avec le thème existant (`th::`). Titre
  « Comment utiliser l'écran de {hôte} ? », trois cartes avec ces textes :
  **Simple écran** « Seul l'écran 2moon est utilisé. Les écrans de l'hôte s'éteignent pendant la session. »
  **Double écran** « L'écran 2moon s'ajoute à côté de ceux de l'hôte. »
  **Recopie** « Vous voyez l'écran de l'hôte tel quel, à sa résolution ({L}x{H}). »
  Sous les cartes : « Modifiable ensuite dans le menu des écrans (Ctrl+Alt+Maj+E). »
  (« ⌃⌥⌘E » sur Mac), et un bouton Annuler qui revient à l'écran précédent.
- [ ] **Step 3 :** dans `launch_after`, après le calcul de la taille : si le mode est `Use(Copy)` et
  que `main_screen` est `Some((w, h, _))`, alors `stream.width/height = (w, h)` et
  `scale_percent = 0` (les réglages du client ne sont **pas** modifiés). Passer
  `screen_mode` dans `SessionOptions`.
- [ ] **Step 4 :** `restore_display_layout` ne fait rien hors Double.
- [ ] **Step 5 :** build + tests ; vérif manuelle sur le Mac avec l'hôte local (relancer
  l'hôte via LaunchAgent après installation) : la première connexion pose la question, la
  deuxième non ; Recopie démarre à la taille de l'écran du Mac.
- [ ] **Step 6 :** commit `Client : choix Simple / Double / Recopie à la première connexion`.

### Task 9 : client, sélecteur dans le menu des écrans

**Files :**
- Modify : `crates/moon-client/src/display_menu.rs` (`StreamChoice`, `HostLayout`, `editor:367-392`,
  `stream_editor:311-360`), `crates/moon-client/src/gui.rs` (traitement de `Action::Apply`, autour de 2503)

**Interfaces :**
- Produces : `StreamChoice.screen_mode: Option<ScreenMode>` (`None` : hôte sans
  écran, ou qui n'annonce rien) ; `HostLayout.mode: String`, `HostLayout.simple_fallback: bool`
  (désérialisés avec `#[serde(default)]`).

- [ ] **Step 1 : test** `mode_change_restarts` : deux `StreamChoice` identiques, sauf `screen_mode`
  (`Double` puis `Copy`), sont différents. Cela suffit pour que la logique de
  redémarrage existante (`self.stream != self.stream_now`) se déclenche.
- [ ] **Step 2 :** test → échec ; ajouter le champ ; test → PASS.
- [ ] **Step 3 :** dans `editor`, remplacer l'interrupteur « Recopie écran » par
  `th::segmented` « Écran de l'hôte » : Simple / Double / Recopie. Il est caché si
  `screen_mode` est `None`. « Être écran principal » et le schéma de placement ne
  s'affichent qu'en Double. Si `simple_fallback` : note « Le Mac ne permet pas d'éteindre son écran : il recopie l'écran 2moon. »
- [ ] **Step 4 :** dans `stream_editor`, en Recopie : « Résolution » et « Format d'image »
  sont grisés (`enabled = false`), avec la description « Imposée par l'écran de l'hôte ({L}x{H}) ».
- [ ] **Step 5 :** dans `gui.rs`, à l'application : mémoriser `display_modes[key]`, puis redémarrer
  comme pour un changement de résolution (`launch_after`, qui relit le mode mémorisé).
  `SavedLayout` envoie toujours `mirror = false`.
- [ ] **Step 6 :** build + tests ; vérif manuelle Mac : Double → Recopie → Simple depuis le
  menu, avec un redémarrage à chaque fois et le bon mode affiché.
- [ ] **Step 7 :** commit `Client : sélecteur Simple / Double / Recopie dans le menu des écrans`.

### Task 10 : fin

- [ ] `~/.cargo/bin/cargo build --workspace` et `~/.cargo/bin/cargo test --workspace` → tout passe
  (hors les 2 échecs connus), aucun nouvel avertissement.
- [ ] Compilation ARM complète : dmg macOS arm64 et paquets Linux aarch64 avec `scripts/package-release.sh`
  (`LINUX_ARCH=aarch64 WINDOWS=0`). Pas de x86_64 : Rémy s'en occupe sur l'autre PC.
- [ ] Mettre à jour `/Users/remyhad/Documents/2moon/07-session-2026-11-25-resolution-ecran-virtuel.md` :
  commits, ce qui est testé sur le Mac, et les listes « à tester sur Windows / Linux » des tâches 4 et 6.
- [ ] Commit du spec et du plan (`docs/superpowers/`), puis s'arrêter : pas de push sans accord.
