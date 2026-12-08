//! HTTP/HTTPS client side of the GameStream API (serverinfo, pairing,
//! applist, launch/resume/cancel).

use moon_proto::screen::ScreenMode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use moon_proto::crypto::{self, Identity};
use moon_proto::pairing::{ClientPairing, HashAlgo};
use moon_proto::xml;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;
use tracing::debug;

/// Every official client sends this fixed unique id; hosts tell clients apart by certificate.
pub const UNIQUE_ID: &str = "0123456789ABCDEF";

#[derive(Debug, Clone, Default)]
pub struct ServerInfo {
    pub hostname: String,
    pub uuid: String,
    pub app_version: String,
    pub https_port: u16,
    pub http_port: u16,
    pub paired: bool,
    pub current_game: u32,
    pub codec_support: u32,
    pub busy: bool,
    pub local_ip: String,
    /// 2moon remote access code (given to paired clients only).
    pub remote_id: Option<String>,
    /// 2moon hosts: their real screens (0: none, the host is headless); None: not
    /// told (other hosts, native resolution off, not paired).
    pub physical_screens: Option<u32>,
    /// Their main screen (width, height, Hz), the size a Copy stream has.
    pub main_screen: Option<(u32, u32, u32)>,
}

impl ServerInfo {
    pub fn version_major(&self) -> u32 {
        self.app_version.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(7)
    }

    /// Hosts with the extended protocol use a negative fourth version component.
    pub fn is_extended(&self) -> bool {
        self.app_version.split('.').nth(3).map(|v| v.starts_with('-')).unwrap_or(false)
    }

    fn parse(doc: &str) -> Result<Self> {
        let p = xml::parse(doc)?;
        let num = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok());
        Ok(Self {
            hostname: p.get("hostname").unwrap_or("").to_string(),
            uuid: p.get("uniqueid").unwrap_or("").to_string(),
            app_version: p.require("appversion")?.to_string(),
            https_port: num("HttpsPort").unwrap_or(47984) as u16,
            http_port: num("ExternalPort").unwrap_or(47989) as u16,
            paired: p.get("PairStatus") == Some("1"),
            current_game: num("currentgame").unwrap_or(0),
            codec_support: num("ServerCodecModeSupport").unwrap_or(1),
            busy: p.get("state").map(|s| s.ends_with("_SERVER_BUSY")).unwrap_or(false),
            local_ip: p.get("LocalIP").unwrap_or("").to_string(),
            remote_id: p.get("MoonRemoteId").filter(|s| moon_tunnel::parse_id(s).is_some()).map(String::from),
            physical_screens: num("MoonPhysicalScreens"),
            main_screen: p.get("MoonMainScreen").and_then(parse_screen),
        })
    }
}

/// `WxH@HZ`.
fn parse_screen(s: &str) -> Option<(u32, u32, u32)> {
    let (size, hz) = s.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, hz.parse().ok()?))
}

#[derive(Debug, Clone)]
pub struct LaunchParams {
    pub app_id: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub rikey: [u8; 16],
    pub rikeyid: u32,
    pub audio_channels: u32,
    /// 2moon extension: how the host uses its own screens (ignored by other hosts);
    /// None: not sent.
    pub screen_mode: Option<ScreenMode>,
    /// Scale of this screen in percent (2moon hosts make their virtual display look
    /// the same); 0: not sent.
    pub scale_percent: u32,
}

pub struct GsClient {
    /// Address or name of the host, or its remote access code (then always through the tunnel).
    pub host: String,
    pub http_port: u16,
    pub https_port: u16,
    pub identity: Identity,
    pub server_cert: Option<Vec<u8>>,
    /// Remote access code: used when the host cannot be reached directly.
    pub remote: Option<moon_tunnel::HostId>,
    /// The tunnel the last connection went through (None: direct).
    route: std::sync::Mutex<Option<Arc<moon_tunnel::ClientTunnel>>>,
}

impl Clone for GsClient {
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            http_port: self.http_port,
            https_port: self.https_port,
            identity: self.identity.clone(),
            server_cert: self.server_cert.clone(),
            remote: self.remote,
            route: std::sync::Mutex::new(self.route.lock().unwrap().clone()),
        }
    }
}

/// Either a TCP connection or a stream of the remote access tunnel.
pub trait Conn: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static> Conn for T {}

/// Hosts recently found unreachable directly (by address): go straight to the tunnel for a while.
static DIRECT_FAILED: std::sync::Mutex<Vec<(String, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
const DIRECT_RETRY: Duration = Duration::from_secs(30);

impl GsClient {
    pub fn new(host: &str, http_port: u16, identity: Identity) -> Self {
        let remote = moon_tunnel::parse_id(host);
        Self { host: host.to_string(), http_port, https_port: http_port.wrapping_sub(5), identity, server_cert: None, remote, route: Default::default() }
    }

    /// Use remote access (code `id`) when the host cannot be reached directly.
    pub fn with_remote(mut self, id: Option<&str>) -> Self {
        if let Some(id) = id.and_then(moon_tunnel::parse_id) {
            self.remote = Some(id);
        }
        self
    }

    /// Remote access only: the host is known by its code, not by an address.
    fn remote_only(&self) -> bool {
        moon_tunnel::parse_id(&self.host).is_some()
    }

    /// The tunnel the last request went through, if any (the stream must use it too).
    pub fn tunnel(&self) -> Option<Arc<moon_tunnel::ClientTunnel>> {
        self.route.lock().unwrap().clone()
    }

    /// Connect to TCP `port` of the host: directly, else through the remote access tunnel.
    pub async fn connect(&self, port: u16) -> Result<Box<dyn Conn>> {
        let Some(id) = self.remote else {
            let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((self.host.as_str(), port))).await.context("connection timed out")??;
            let _ = tcp.set_nodelay(true);
            return Ok(Box::new(tcp));
        };
        let recently_failed = {
            let mut f = DIRECT_FAILED.lock().unwrap();
            f.retain(|(_, t)| t.elapsed() < DIRECT_RETRY);
            f.iter().any(|(h, _)| *h == self.host)
        };
        if !self.remote_only() && !recently_failed {
            match tokio::time::timeout(Duration::from_millis(1500), TcpStream::connect((self.host.as_str(), port))).await {
                Ok(Ok(tcp)) => {
                    let _ = tcp.set_nodelay(true);
                    *self.route.lock().unwrap() = None;
                    return Ok(Box::new(tcp));
                }
                _ => {
                    debug!("{} not reachable directly: remote access", self.host);
                    DIRECT_FAILED.lock().unwrap().push((self.host.clone(), std::time::Instant::now()));
                }
            }
        }
        let t = moon_tunnel::tunnel(id).await?;
        let io = t.open_tcp(port).await?;
        *self.route.lock().unwrap() = Some(t);
        Ok(Box::new(io))
    }

    fn query(path: &str, params: &[(&str, String)]) -> String {
        let uuid = hex::encode(crypto::random_bytes::<16>());
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        q.append_pair("uniqueid", UNIQUE_ID).append_pair("uuid", &uuid);
        for (k, v) in params {
            q.append_pair(k, v);
        }
        format!("{path}?{}", q.finish())
    }

    fn host_header(&self, port: u16) -> String {
        if self.host.contains(':') {
            format!("[{}]:{port}", self.host)
        } else {
            format!("{}:{port}", self.host)
        }
    }

    async fn request<S>(io: S, host: String, path: String, timeout: Duration) -> Result<String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (_, body) = Self::request_raw(io, host, path, timeout).await?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    async fn request_raw<S>(io: S, host: String, path: String, timeout: Duration) -> Result<(u16, Bytes)>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = hyper::Request::get(path).header("Host", host).body(Empty::<Bytes>::new())?;
        let fut = async {
            let res = sender.send_request(req).await?;
            let status = res.status().as_u16();
            let body = res.into_body().collect().await?.to_bytes();
            Ok::<_, anyhow::Error>((status, body))
        };
        tokio::time::timeout(timeout, fut).await.context("HTTP request timed out")?
    }

    pub async fn http_get(&self, path: &str, params: &[(&str, String)], timeout: Duration) -> Result<String> {
        let tcp = self.connect(self.http_port).await?;
        let pq = Self::query(path, params);
        debug!("GET http {path}");
        Self::request(tcp, self.host_header(self.http_port), pq, timeout).await
    }

    pub async fn https_get(&self, path: &str, params: &[(&str, String)], timeout: Duration) -> Result<String> {
        let (_, body) = self.https_get_raw(path, params, timeout).await?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    async fn https_get_raw(&self, path: &str, params: &[(&str, String)], timeout: Duration) -> Result<(u16, Bytes)> {
        let cfg = self.tls_config()?;
        let tcp = self.connect(self.https_port).await?;
        let name = ServerName::try_from(self.host.clone()).unwrap_or_else(|_| ServerName::try_from("localhost").unwrap().to_owned());
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.context("TLS handshake")?;
        debug!("GET https {path}");
        Self::request_raw(tls, self.host_header(self.https_port), Self::query(path, params), timeout).await
    }

    /// Box art of an app (PNG); `None` if the host has none.
    pub async fn app_asset(&self, app_id: u32) -> Result<Option<Bytes>> {
        let params = [("appid", app_id.to_string()), ("AssetType", "2".into()), ("AssetIdx", "0".into())];
        let (status, body) = self.https_get_raw("/appasset", &params, Duration::from_secs(10)).await?;
        Ok((status == 200 && !body.is_empty()).then_some(body))
    }

    fn tls_config(&self) -> Result<rustls::ClientConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Ok(rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCert { pinned: self.server_cert.clone(), provider }))
            .with_client_auth_cert(
                vec![CertificateDer::from(self.identity.cert_der.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.identity.key_pkcs8_der())),
            )?)
    }

    /// Query serverinfo over HTTPS when we have a pinned certificate (that is the only
    /// way to learn the pair status), falling back to HTTP.
    pub async fn server_info(&self) -> Result<ServerInfo> {
        if self.server_cert.is_some() {
            if let Ok(doc) = self.https_get("/serverinfo", &[], Duration::from_secs(5)).await {
                if let Ok(info) = ServerInfo::parse(&doc) {
                    return Ok(info);
                }
            }
        }
        let doc = self.http_get("/serverinfo", &[], Duration::from_secs(5)).await?;
        let mut info = ServerInfo::parse(&doc)?;
        info.paired = false;
        Ok(info)
    }

    /// Run the full PIN pairing exchange. On success the host certificate is pinned.
    pub async fn pair(&mut self, pin: &str, device_name: &str) -> Result<()> {
        let info = self.server_info().await?;
        self.https_port = info.https_port;
        let algo = HashAlgo::for_server_major(info.version_major());
        let mut p = ClientPairing::new(algo, pin);
        let long = Duration::from_secs(130);
        let short = Duration::from_secs(10);
        let base = |extra: Vec<(&'static str, String)>| {
            let mut v = vec![("devicename", device_name.to_string()), ("updateState", "1".to_string())];
            v.extend(extra);
            v
        };

        // 1. exchange certificates (the host waits for its operator to type the PIN)
        let doc = self
            .http_get("/pair", &base(vec![("phrase", "getservercert".into()), ("salt", hex::encode(p.salt)), ("clientcert", hex::encode(self.identity.cert_pem()))]), long)
            .await?;
        let r = xml::parse(&doc)?;
        if r.get("paired") != Some("1") {
            bail!("host refused pairing (already pairing with another device?)");
        }
        let plaincert = r.get("plaincert").filter(|s| !s.is_empty()).context("host sent no certificate (pairing already in progress?)")?;
        let server_cert = crypto::pem_decode_cert(&String::from_utf8(hex::decode(plaincert)?)?)?;
        p.set_server_cert(server_cert.clone());

        let fail = |this: &Self| {
            let this_host = this.host.clone();
            let port = this.http_port;
            let id = this.identity.clone();
            let remote = this.remote;
            tokio::spawn(async move {
                let mut c = GsClient::new(&this_host, port, id);
                c.remote = remote;
                let _ = c.http_get("/unpair", &[], Duration::from_secs(3)).await;
            });
        };

        // 2. our challenge
        let doc = self.http_get("/pair", &base(vec![("clientchallenge", hex::encode(p.encrypted_client_challenge()))]), short).await?;
        let r = xml::parse(&doc)?;
        if r.get("paired") != Some("1") {
            fail(self);
            bail!("host rejected client challenge");
        }
        let resp = hex::decode(r.require("challengeresponse")?)?;
        let scr = p.on_challenge_response(&self.identity, &resp)?;

        // 3. answer the host challenge
        let doc = self.http_get("/pair", &base(vec![("serverchallengeresp", hex::encode(scr))]), short).await?;
        let r = xml::parse(&doc)?;
        if r.get("paired") != Some("1") {
            fail(self);
            bail!("host rejected challenge response");
        }
        let secret = hex::decode(r.require("pairingsecret")?)?;
        if let Err(e) = p.on_pairing_secret(&secret) {
            fail(self);
            bail!("host authentication failed (wrong PIN or MITM): {e}");
        }

        // 4. reveal our secret
        let doc = self.http_get("/pair", &base(vec![("clientpairingsecret", hex::encode(p.client_pairing_secret(&self.identity)))]), short).await?;
        let r = xml::parse(&doc)?;
        if r.get("paired") != Some("1") {
            fail(self);
            bail!("host rejected our pairing secret (wrong PIN?)");
        }

        // 5. confirm over the authenticated channel
        self.server_cert = Some(server_cert);
        let doc = self.https_get("/pair", &base(vec![("phrase", "pairchallenge".into())]), short).await?;
        if xml::parse(&doc)?.get("paired") != Some("1") {
            self.server_cert = None;
            bail!("pairing challenge over HTTPS failed");
        }
        Ok(())
    }

    pub async fn app_list(&self) -> Result<Vec<xml::App>> {
        let doc = self.https_get("/applist", &[], Duration::from_secs(10)).await?;
        Ok(xml::parse_apps(&doc)?)
    }

    /// Start (or resume) a session. Returns the RTSP session URL.
    pub async fn launch(&self, lp: &LaunchParams, resume: bool) -> Result<String> {
        // surroundAudioInfo = channel mask << 16 | channel count (stereo: 0x3 << 16 | 2)
        let mask: u32 = match lp.audio_channels {
            6 => 0x3f,
            8 => 0x63f,
            _ => 0x3,
        };
        let params = vec![
            ("appid", lp.app_id.to_string()),
            ("mode", format!("{}x{}x{}", lp.width, lp.height, lp.fps)),
            ("additionalStates", "1".into()),
            ("sops", "0".into()),
            ("rikey", hex::encode(lp.rikey)),
            ("rikeyid", (lp.rikeyid as i32).to_string()),
            ("localAudioPlayMode", "0".into()),
            ("surroundAudioInfo", ((mask << 16) | lp.audio_channels).to_string()),
            ("remoteControllersBitmap", "0".into()),
            // We support encrypted RTSP (rtspenc://).
            ("corever", "1".into()),
            ("gcmap", "0".into()),
            ("2moonScale", lp.scale_percent.to_string()),
        ];
        let mut params = params;
        if let Some(m) = lp.screen_mode {
            params.push(("2moonScreen", m.as_str().into()));
        }
        let path = if resume { "/resume" } else { "/launch" };
        let doc = self.https_get(path, &params, Duration::from_secs(60)).await?;
        let r = xml::parse(&doc)?;
        let ok_tag = if resume { "resume" } else { "gamesession" };
        if r.get(ok_tag).map(|v| v == "0").unwrap_or(true) {
            bail!("host refused to {}", if resume { "resume" } else { "launch" });
        }
        Ok(r.get("sessionUrl0").unwrap_or("").to_string())
    }

    /// The host's displays during the session (2moon hosts).
    pub async fn display_layout(&self) -> Result<crate::display_menu::HostLayout> {
        Self::layout_reply(self.https_get_raw("/2moon/displays", &[], Duration::from_secs(10)).await?)
    }

    /// Mirror or not, virtual display main or not, positions `(id, x, y)`; returns the new layout.
    pub async fn apply_display_layout(&self, mirror: bool, main: bool, positions: &[(u32, f64, f64)]) -> Result<crate::display_menu::HostLayout> {
        let pos = positions.iter().map(|(id, x, y)| format!("{id}:{}:{}", x.round(), y.round())).collect::<Vec<_>>().join(";");
        let params = [("mirror", (mirror as u8).to_string()), ("main", (main as u8).to_string()), ("pos", pos)];
        Self::layout_reply(self.https_get_raw("/2moon/displays/apply", &params, Duration::from_secs(20)).await?)
    }

    /// Scale of the streamed display's desktop, in percent; returns the new layout.
    pub async fn set_display_scale(&self, percent: u32) -> Result<crate::display_menu::HostLayout> {
        let (status, body) = self.https_get_raw("/2moon/displays/scale", &[("pct", percent.to_string())], Duration::from_secs(20)).await?;
        if status == 404 {
            bail!("cet hôte ne sait pas encore changer d'échelle (mettez-le à jour)");
        }
        Self::layout_reply((status, body))
    }

    fn layout_reply((status, body): (u16, Bytes)) -> Result<crate::display_menu::HostLayout> {
        if status == 404 {
            bail!("cet hôte ne gère pas les écrans (mettez-le à jour)");
        }
        let l: crate::display_menu::HostLayout = serde_json::from_slice(&body).context("réponse inattendue de l'hôte")?;
        if status != 200 {
            bail!("{}", if l.reason.is_empty() { format!("erreur {status} de l'hôte") } else { l.reason });
        }
        Ok(l)
    }

    pub async fn cancel(&self) -> Result<()> {
        let doc = self.https_get("/cancel", &[], Duration::from_secs(10)).await?;
        xml::parse(&doc)?;
        Ok(())
    }
}

/// Accept exactly the certificate pinned during pairing (or anything while not yet paired).
#[derive(Debug)]
struct PinnedCert {
    pinned: Option<Vec<u8>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCert {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        match &self.pinned {
            Some(p) if p.as_slice() != end.as_ref() => Err(rustls::Error::General("server certificate does not match the paired one".into())),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod moon_screen_tests {
    use super::ServerInfo;

    #[test]
    fn parse_moon_screens() {
        let doc = |extra: &str| format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><root status_code=\"200\"><appversion>7.1.431.-1</appversion>{extra}</root>");
        let i = ServerInfo::parse(&doc("<MoonPhysicalScreens>2</MoonPhysicalScreens><MoonMainScreen>4096x2304@60</MoonMainScreen>")).unwrap();
        assert_eq!(i.physical_screens, Some(2));
        assert_eq!(i.main_screen, Some((4096, 2304, 60)));
        let i = ServerInfo::parse(&doc("")).unwrap();
        assert_eq!(i.physical_screens, None);
        assert_eq!(i.main_screen, None);
    }
}
