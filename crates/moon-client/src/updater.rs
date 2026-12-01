//! Automatic updates from the 2moon releases on GitHub.
//!
//! The signed manifest (`latest.json` + `.sig`, see `moon_proto::update`) is checked
//! before anything else is read. On macOS the new dmg is downloaded, checked against
//! the manifest, then its app must carry the same code signature as the running one;
//! it is installed on request, while nothing streams. Elsewhere the update is shown
//! with a link to its page (Windows: the installer needs an administrator; Linux:
//! the packages belong to the package manager).
//!
//! Only https to GitHub is fetched. `MOON_UPDATE_BASE` (tests) points at another
//! folder holding the same files; signatures are checked all the same.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use moon_proto::update::{self, Manifest};
use tracing::{info, warn};

const REPO: &str = "https://github.com/RM4Y/2moon/releases";
/// Time between two checks.
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// First check after the start.
const FIRST: Duration = Duration::from_secs(8);

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// This build's entry in the manifest.
fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos-arm64"
    } else if cfg!(windows) {
        "windows-x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "linux-aarch64"
    } else {
        "linux-x86_64"
    }
}

#[derive(Debug, Clone, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// A newer version, to get from its page.
    Available(Manifest),
    Downloading(Manifest),
    /// Downloaded and checked (macOS): the app ready to install.
    Ready(Manifest, PathBuf),
    Installing,
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    started: Option<Instant>,
    last_check: Option<Instant>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl Updater {
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// Called every frame: checks at start and every few hours when `enabled`.
    pub fn tick(&mut self, rt: &tokio::runtime::Runtime, enabled: bool) {
        let started = *self.started.get_or_insert_with(Instant::now);
        let due = match self.last_check {
            None => started.elapsed() >= FIRST,
            Some(t) => t.elapsed() >= EVERY,
        };
        if enabled && due {
            self.check_now(rt);
        }
    }

    /// Check now (also from the settings' button).
    pub fn check_now(&mut self, rt: &tokio::runtime::Runtime) {
        use std::sync::atomic::Ordering;
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.last_check = Some(Instant::now());
        // A ready update stays ready.
        if matches!(self.state(), State::Ready(..) | State::Installing) {
            self.running.store(false, Ordering::SeqCst);
            return;
        }
        let (state, running) = (self.state.clone(), self.running.clone());
        *state.lock().unwrap() = State::Checking;
        rt.spawn(async move {
            let r = check_and_fetch(&state).await;
            if let Err(e) = r {
                warn!("update: {e:#}");
                *state.lock().unwrap() = State::Failed(format!("{e:#}"));
            }
            running.store(false, Ordering::SeqCst);
        });
    }

    /// One check now, waited for (command line).
    pub async fn run_check(&self) -> State {
        if let Err(e) = check_and_fetch(&self.state).await {
            *self.state.lock().unwrap() = State::Failed(format!("{e:#}"));
        }
        self.state()
    }

    /// macOS: replace the app with the downloaded one and restart (the caller quits).
    pub fn install(&self) -> Result<()> {
        let State::Ready(m, staged) = self.state() else { bail!("aucune mise à jour prête") };
        #[cfg(target_os = "macos")]
        {
            *self.state.lock().unwrap() = State::Installing;
            let r = mac::hand_over(&staged);
            if let Err(e) = &r {
                *self.state.lock().unwrap() = State::Failed(format!("{e:#}"));
            } else {
                info!("update: installing {}", m.version);
            }
            r
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (m, staged);
            bail!("installation automatique réservée à macOS")
        }
    }
}

/// The page of a version, to open in the browser.
pub fn page(m: &Manifest) -> String {
    if m.notes_url.starts_with(&format!("{REPO}/")) {
        m.notes_url.clone()
    } else {
        format!("{REPO}/tag/v{}", m.version)
    }
}

fn base() -> Option<String> {
    std::env::var("MOON_UPDATE_BASE").ok().map(|b| b.trim_end_matches('/').to_string())
}

async fn check_and_fetch(state: &Mutex<State>) -> Result<()> {
    let (manifest_url, sig_url) = match base() {
        Some(b) => (format!("{b}/latest.json"), format!("{b}/latest.json.sig")),
        None => (format!("{REPO}/latest/download/latest.json"), format!("{REPO}/latest/download/latest.json.sig")),
    };
    let json = get(&manifest_url, update::MAX_MANIFEST as u64).await.context("manifeste")?;
    let sig = get(&sig_url, 1024).await.context("signature")?;
    let m = update::verify_manifest(&json, &String::from_utf8_lossy(&sig), update::RELEASE_PUBLIC_KEY)?;
    if !update::is_newer(&m.version, CURRENT) {
        info!("update: {CURRENT} is up to date (latest {})", m.version);
        *state.lock().unwrap() = State::UpToDate;
        return Ok(());
    }
    info!("update: {} available (signature checked)", m.version);
    let installable = cfg!(target_os = "macos") && m.files.contains_key(platform()) && install_target().is_some();
    if !installable {
        *state.lock().unwrap() = State::Available(m);
        return Ok(());
    }
    *state.lock().unwrap() = State::Downloading(m.clone());
    let entry = &m.files[platform()];
    let url = match base() {
        Some(b) => format!("{b}/{}", entry.name),
        None => format!("{REPO}/download/v{}/{}", m.version, entry.name),
    };
    let data = get(&url, entry.size).await.context("téléchargement")?;
    update::verify_file(entry, &data)?;
    let dir = cache_dir()?;
    let dmg = dir.join(&entry.name);
    std::fs::write(&dmg, &data)?;
    #[cfg(target_os = "macos")]
    {
        let (version, dmg2) = (m.version.clone(), dmg.clone());
        let staged = tokio::task::spawn_blocking(move || mac::stage(&dmg2, &version)).await??;
        let _ = std::fs::remove_file(&dmg);
        info!("update: {} downloaded and checked, ready to install", m.version);
        *state.lock().unwrap() = State::Ready(m, staged);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = dmg;
    Ok(())
}

fn cache_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME")?;
    let d = Path::new(&home).join("Library/Caches/2moon/updates");
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// The installed app this process runs from (macOS bundle), if it can be replaced.
pub fn install_target() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    // .../2moon.app/Contents/MacOS/moon-client
    let app = exe.parent()?.parent()?.parent()?.to_path_buf();
    let writable = app.parent().is_some_and(|d| std::fs::metadata(d).is_ok_and(|m| !m.permissions().readonly()));
    (app.extension().is_some_and(|e| e == "app") && writable).then_some(app)
}

// ------------------------------------------------------------ https

/// Hosts the updater talks to: GitHub and its release downloads.
fn allowed(u: &url::Url) -> bool {
    if let Some(b) = base().and_then(|b| url::Url::parse(&b).ok()) {
        if u.origin() == b.origin() {
            return true;
        }
    }
    let host = u.host_str().unwrap_or("");
    u.scheme() == "https" && (host == "github.com" || host.ends_with(".githubusercontent.com"))
}

/// GET with redirects (at most 5), at most `limit` bytes.
async fn get(url: &str, limit: u64) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(600), get_inner(url, limit)).await.context("délai dépassé")?
}

async fn get_inner(url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut u = url::Url::parse(url)?;
    for _ in 0..6 {
        anyhow::ensure!(allowed(&u), "adresse refusée : {}", u.host_str().unwrap_or("?"));
        let host = u.host_str().context("adresse sans hôte")?.to_string();
        let port = u.port_or_known_default().context("port")?;
        let tcp = tokio::time::timeout(Duration::from_secs(15), tokio::net::TcpStream::connect((host.as_str(), port))).await.context("connexion trop lente")??;
        let io: Box<dyn crate::http::Conn> = if u.scheme() == "https" {
            let name = rustls::pki_types::ServerName::try_from(host.clone())?;
            Box::new(tls().connect(name, tcp).await.context("TLS")?)
        } else {
            Box::new(tcp)
        };
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
        tokio::spawn(conn);
        let path = match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_string(),
        };
        let req = hyper::Request::get(path)
            .header(hyper::header::HOST, &host)
            .header(hyper::header::USER_AGENT, format!("2moon-updater/{CURRENT}"))
            .header(hyper::header::ACCEPT, "*/*")
            .body(Empty::<Bytes>::new())?;
        let resp = sender.send_request(req).await?;
        let status = resp.status();
        if status.is_redirection() {
            let loc = resp.headers().get(hyper::header::LOCATION).and_then(|v| v.to_str().ok()).context("redirection sans destination")?;
            u = u.join(loc)?;
            continue;
        }
        anyhow::ensure!(status.is_success(), "HTTP {status}");
        let body = Limited::new(resp.into_body(), limit as usize).collect().await.map_err(|e| anyhow::anyhow!("réponse trop grande ou coupée : {e}"))?;
        return Ok(body.to_bytes().to_vec());
    }
    bail!("trop de redirections")
}

fn tls() -> tokio_rustls::TlsConnector {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("TLS versions").with_root_certificates(roots).with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

// ------------------------------------------------------------ macOS install

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::process::Command;

    fn run(cmd: &mut Command) -> Result<String> {
        let out = cmd.output().with_context(|| format!("{:?}", cmd.get_program()))?;
        anyhow::ensure!(out.status.success(), "{:?} : {}", cmd.get_program(), String::from_utf8_lossy(&out.stderr).trim());
        // codesign writes its answers on stderr.
        Ok(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    /// The code signing requirement of the running app: the new one must meet it
    /// (same certificate), or it is not installed.
    fn requirement(app: &Path) -> Result<String> {
        let out = run(Command::new("/usr/bin/codesign").args(["-d", "-r-"]).arg(app))?;
        let req = out.lines().find_map(|l| l.strip_prefix("designated => ")).context("exigence de signature introuvable")?.trim().to_string();
        anyhow::ensure!(!req.contains("cdhash"), "cette copie de 2moon n'est pas signée par un certificat : installez la mise à jour à la main");
        Ok(req)
    }

    fn check_signature(app: &Path, req: &str) -> Result<()> {
        run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(format!("-R={req}")).arg(app)).context("la mise à jour n'est pas signée comme 2moon")?;
        Ok(())
    }

    /// Mounts the checked dmg, checks the app inside and copies it next to the
    /// installed one (`.2moon-update.app`), ready to take its place.
    pub fn stage(dmg: &Path, version: &str) -> Result<PathBuf> {
        let target = install_target().context("2moon ne tourne pas depuis une application installée")?;
        let req = requirement(&target)?;
        let mnt = dmg.with_extension("mnt");
        let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", "-force"]).arg(&mnt).output();
        std::fs::create_dir_all(&mnt)?;
        run(Command::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(&mnt).arg(dmg))?;
        let r = (|| {
            let new = mnt.join("2moon.app");
            let v = run(Command::new("/usr/libexec/PlistBuddy").args(["-c", "Print CFBundleShortVersionString"]).arg(new.join("Contents/Info.plist")))?;
            anyhow::ensure!(v.trim() == version, "la version de l'application ({}) n'est pas celle annoncée ({version})", v.trim());
            check_signature(&new, &req)?;
            let staged = target.with_file_name(".2moon-update.app");
            let _ = std::fs::remove_dir_all(&staged);
            run(Command::new("/usr/bin/ditto").arg(&new).arg(&staged))?;
            check_signature(&staged, &req)?;
            Ok(staged)
        })();
        let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", "-force"]).arg(&mnt).output();
        let _ = std::fs::remove_dir(&mnt);
        r
    }

    fn quote(p: &Path) -> String {
        format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
    }

    /// Starts the helper that swaps the apps once this process has quit, restarts the
    /// host service if it ran and opens the new app. The old app comes back on failure.
    pub fn hand_over(staged: &Path) -> Result<()> {
        let target = install_target().context("application installée introuvable")?;
        check_signature(staged, &requirement(&target)?)?;
        let old = target.with_file_name(".2moon-old.app");
        let script = format!(
            r#"while kill -0 {pid} 2>/dev/null; do sleep 0.2; done
U=$(id -u); P="$HOME/Library/LaunchAgents/com.2moon.server.plist"; H=0
# The host service is stopped during the swap only if it runs from this app.
launchctl print gui/$U/com.2moon.server >/dev/null 2>&1 && grep -qF {app_plain}/Contents/MacOS/moon-server "$P" && H=1
[ $H = 1 ] && launchctl bootout gui/$U/com.2moon.server
rm -rf {old}
if mv {app} {old} && mv {staged} {app}; then rm -rf {old}; else [ -d {app} ] || mv {old} {app}; fi
[ $H = 1 ] && launchctl bootstrap gui/$U "$P"
open {app}
"#,
            pid = std::process::id(),
            app = quote(&target),
            app_plain = quote(&target),
            old = quote(&old),
            staged = quote(staged),
        );
        let path = cache_dir()?.join("install.sh");
        std::fs::write(&path, script)?;
        use std::os::unix::process::CommandExt;
        Command::new("/bin/sh").arg(&path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).process_group(0).spawn().context("lancement de l'installation")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_github_over_https() {
        let ok = |s: &str| allowed(&url::Url::parse(s).unwrap());
        assert!(ok("https://github.com/RM4Y/2moon/releases/latest/download/latest.json"));
        assert!(ok("https://release-assets.githubusercontent.com/x"));
        assert!(!ok("http://github.com/x"));
        assert!(!ok("https://github.com.evil.example/x"));
        assert!(!ok("https://evilgithubusercontent.com/x"));
        assert!(!ok("https://example.org/x"));
    }

    #[test]
    fn page_stays_on_the_repo() {
        let mut m = Manifest { version: "1.0.2".into(), notes_url: "https://github.com/RM4Y/2moon/releases/tag/v1.0.2".into(), files: Default::default() };
        assert_eq!(page(&m), "https://github.com/RM4Y/2moon/releases/tag/v1.0.2");
        m.notes_url = "https://evil.example/".into();
        assert_eq!(page(&m), "https://github.com/RM4Y/2moon/releases/tag/v1.0.2");
    }
}
