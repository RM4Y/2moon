//! RTSP negotiation server (OPTIONS, DESCRIBE, SETUP, ANNOUNCE, PLAY).

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use moon_proto::rtsp::{enc, sdp_attributes, Message};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};

use crate::state::{Host, LaunchSession};
use crate::stream::StreamParams;

const SESSION_ID: &str = "DEADBEEFCAFE";
/// A request must arrive within this time, and fit in this many bytes.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST: usize = 1 << 20;

pub async fn run(host: Arc<Host>) -> Result<()> {
    let l = crate::state::listen_any(host.cfg.rtsp_port).await?;
    info!("RTSP on :{}", host.cfg.rtsp_port);
    loop {
        let (sock, peer) = l.accept().await?;
        let _ = sock.set_nodelay(true);
        let host = host.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(host, sock, Some(peer.ip())).await {
                debug!("RTSP connection {peer}: {e:#}");
            }
        });
    }
}

/// Whether a plain (unencrypted) RTSP request may touch `session`: never when the
/// client was told to encrypt (anyone could otherwise read the ping secret or change
/// the stream), and only from the client's address otherwise (`peer`: None through
/// the remote access tunnel, whose clients all encrypt).
fn plain_allowed(session: &LaunchSession, peer: Option<IpAddr>) -> bool {
    let canonical = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    !session.rtsp_encrypted && peer.is_none_or(|p| canonical(p) == canonical(session.client_ip))
}

/// One RTSP request on `sock` (a TCP connection from `peer`, or a stream of the
/// remote access tunnel: `peer` None).
pub async fn connection(host: Arc<Host>, mut sock: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin, peer: Option<IpAddr>) -> Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = tokio::time::timeout(READ_TIMEOUT, sock.read(&mut tmp)).await.map_err(|_| anyhow::anyhow!("RTSP request too slow"))??;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        anyhow::ensure!(buf.len() <= MAX_REQUEST, "RTSP request too large");
        if enc::is_encrypted(&buf) {
            let Some(sess) = host.current_session() else { return Ok(()) };
            let Some((seq, plain, _)) = enc::open(&sess.rikey, &buf, false).map_err(|e| anyhow::anyhow!(e))? else { continue };
            let Some((req, _)) = Message::parse(&plain).map_err(|e| anyhow::anyhow!(e))? else {
                anyhow::bail!("truncated encrypted RTSP request");
            };
            let resp = handle(&host, &req);
            sock.write_all(&enc::seal(&sess.rikey, seq, true, &resp.encode())).await?;
            sock.shutdown().await?;
            return Ok(());
        }
        if let Some((req, _)) = Message::parse(&buf).map_err(|e| anyhow::anyhow!(e))? {
            if let Some(sess) = host.current_session().filter(|s| !plain_allowed(s, peer)) {
                warn!("plain RTSP {} refused from {}: the session expects {}", req.method().unwrap_or("?"), peer.map_or("the remote access tunnel".into(), |p| p.to_string()), if sess.rtsp_encrypted { "encrypted RTSP" } else { "its client's address" });
                let r = Message::response(403, "Forbidden").header("CSeq", req.cseq().unwrap_or(0));
                sock.write_all(&r.encode()).await?;
                sock.shutdown().await?;
                return Ok(());
            }
            let resp = handle(&host, &req);
            sock.write_all(&resp.encode()).await?;
            // Clients read the response until the connection closes: one request per connection.
            sock.shutdown().await?;
            return Ok(());
        }
    }
}

fn handle(host: &Host, req: &Message) -> Message {
    let method = req.method().unwrap_or("");
    let target = req.target().unwrap_or("");
    debug!("RTSP {method} {target}");
    let cseq = req.cseq().unwrap_or(0);
    let ok = || Message::response(200, "OK").header("CSeq", cseq);
    let Some(session) = host.current_session() else {
        warn!("RTSP {method} without a launched session");
        return Message::response(503, "Service Unavailable").header("CSeq", cseq);
    };
    match method {
        "OPTIONS" => ok(),
        "DESCRIBE" => {
            // Advertise control-stream encryption v2 and the audio layouts we can encode.
            let mut sdp = String::new();
            sdp.push_str("a=x-ss-general.featureFlags:0\r\n");
            sdp.push_str("a=x-ss-general.encryptionSupported:5\r\n");
            sdp.push_str("a=x-ss-general.encryptionRequested:1\r\n");
            for l in [moon_media::opus::StreamLayout::stereo(), moon_media::opus::StreamLayout::surround51(), moon_media::opus::StreamLayout::surround71()] {
                sdp.push_str(&format!("a=fmtp:97 surround-params={}\r\n", l.to_sdp()));
            }
            // Codec support markers understood by clients.
            if host.cfg.hevc {
                sdp.push_str("sprop-parameter-sets=AAAAAU\r\n");
            }
            if host.cfg.av1 {
                sdp.push_str("a=rtpmap:98 AV1/90000\r\n");
            }
            // Reference frame invalidation (direct NVENC): clients then ask for several references.
            if host.cfg.rfi && matches!(host.cfg.encoder.as_str(), "auto" | "nvenc") {
                sdp.push_str("a=x-nv-video[0].refPicInvalidation:1\r\n");
            }
            // 2moon extension: the client may send its microphone (ignored by other clients).
            if let Some(port) = host.mic_port() {
                sdp.push_str(&format!("a={}:{port}\r\n", moon_proto::audio::mic::SDP_ATTRIBUTE));
            }
            ok().header("Content-Type", "application/sdp").with_body(sdp.into_bytes())
        }
        "SETUP" => {
            let (port, extra): (u16, Option<(&str, String)>) = if target.contains("streamid=audio") {
                (host.cfg.audio_port, Some(("X-SS-Ping-Payload", String::from_utf8_lossy(&session.ss_ping_payload).into_owned())))
            } else if target.contains("streamid=video") {
                (host.cfg.video_port, Some(("X-SS-Ping-Payload", String::from_utf8_lossy(&session.ss_ping_payload).into_owned())))
            } else if target.contains("streamid=control") {
                (host.cfg.control_port, Some(("X-SS-Connect-Data", session.control_connect_data.to_string())))
            } else {
                return Message::response(404, "Not Found").header("CSeq", cseq);
            };
            let mut r = ok().header("Session", format!("{SESSION_ID};timeout = 90")).header("Transport", format!("server_port={port}"));
            if let Some((k, v)) = extra {
                r = r.header(k, v);
            }
            r
        }
        "ANNOUNCE" => {
            let a = sdp_attributes(&String::from_utf8_lossy(&req.body));
            let num = |k: &str, d: u32| a.get(k).and_then(|v| v.trim().parse::<i64>().ok()).map(|v| v.max(0) as u32).unwrap_or(d);
            let mut p = StreamParams {
                width: num("x-nv-video[0].clientViewportWd", session.width),
                height: num("x-nv-video[0].clientViewportHt", session.height),
                fps: num("x-nv-video[0].maxFPS", session.fps),
                packet_size: num("x-nv-video[0].packetSize", 1392),
                bitrate_kbps: num("x-nv-vqos[0].bw.maximumBitrateKbps", 10_000),
                min_fec_packets: num("x-nv-vqos[0].fec.minRequiredFecPackets", 2),
                fec_percent: 20,
                video_format: num("x-nv-vqos[0].bitStreamFormat", 0),
                audio_channels: num("x-nv-audio.surround.numChannels", 2),
                audio_packet_ms: num("x-nv-aqos.packetDuration", 5),
                encryption: num("x-ss-general.encryptionEnabled", 0),
                encoder: host.cfg.encoder.clone(),
                max_ref_frames: num("x-nv-video[0].maxNumReferenceFrames", 1),
                csc_mode: num("x-nv-video[0].encoderCscMode", 0),
                nvenc_preset: host.nvenc_preset(),
                yuv444: num("x-ss-video[0].chromaSamplingType", 0) == 1,
                hdr: num("x-nv-video[0].dynamicRangeMode", 0) == 1,
            };
            if let Some(cb) = a.get("x-ml-video.configuredBitrateKbps").and_then(|v| v.trim().parse::<u32>().ok()) {
                if cb > 0 {
                    p.bitrate_kbps = cb;
                }
            }
            // Make sure the dimensions are even (4:2:0 chroma).
            p.width &= !1;
            p.height &= !1;
            info!("stream requested: {}x{}@{} {} kbps, packet {} B, codec {}, colour {:?}, audio {}ch/{}ms, encryption flags {}", p.width, p.height, p.fps, p.bitrate_kbps, p.packet_size, p.video_format, moon_media::frame::Csc::from_mode(p.csc_mode), p.audio_channels, p.audio_packet_ms, p.encryption);
            host.set_stream_params(p);
            ok().header("Session", SESSION_ID)
        }
        "PLAY" => match host.start_stream() {
            Ok(()) => ok().header("Session", SESSION_ID),
            Err(e) => {
                warn!("cannot start stream: {e:#}");
                Message::response(500, "Internal Server Error").header("CSeq", cseq)
            }
        },
        "TEARDOWN" => {
            host.stop_stream();
            ok()
        }
        _ => Message::response(501, "Not Implemented").header("CSeq", cseq),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(encrypted: bool) -> LaunchSession {
        LaunchSession { app_id: 1, width: 1920, height: 1080, fps: 60, rikey: [0; 16], rikeyid: 0, client_ip: [192, 168, 1, 20].into(), ss_ping_payload: [b'a'; 16], control_connect_data: 7, rtsp_encrypted: encrypted, mirror_host_screen: false }
    }

    #[test]
    fn plain_rtsp_only_for_legacy_clients_from_their_address() {
        let client: IpAddr = [192, 168, 1, 20].into();
        let other: IpAddr = [192, 168, 1, 66].into();
        // The session negotiated encrypted RTSP: plain requests are refused, whoever sends them.
        assert!(!plain_allowed(&session(true), Some(client)));
        assert!(!plain_allowed(&session(true), None));
        // Legacy client: from its address only (IPv4-mapped IPv6 included).
        assert!(plain_allowed(&session(false), Some(client)));
        assert!(plain_allowed(&session(false), Some("::ffff:192.168.1.20".parse().unwrap())));
        assert!(!plain_allowed(&session(false), Some(other)));
    }
}
