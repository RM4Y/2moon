//! Control stream server: ENet host on the control port. Decrypts client
//! messages (keep-alives, IDR requests, input) and notifies the client when
//! the session ends.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use moon_proto::control::{input, msg, termination, ControlCipher, Origin};
use rusty_enet as enet;
use tracing::{debug, info, warn};

use crate::input::Injector;
use crate::state::Host;

const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

struct Client {
    peer: enet::PeerID,
    cipher: ControlCipher,
    last_rx: Instant,
    session_gen: u64,
}

pub fn spawn(host: Arc<Host>, make_injector: Box<dyn Fn() -> Box<dyn Injector> + Send>) -> Result<()> {
    let sock = {
        let s = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
        s.set_only_v6(false)?;
        s.bind(&SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, host.cfg.control_port)).into())?;
        let u: std::net::UdpSocket = s.into();
        u.set_nonblocking(true)?;
        u
    };
    std::thread::Builder::new().name("control".into()).spawn(move || {
        if let Err(e) = run(host, sock, make_injector) {
            warn!("control server stopped: {e:#}");
        }
    })?;
    Ok(())
}

fn run(host: Arc<Host>, sock: std::net::UdpSocket, make_injector: Box<dyn Fn() -> Box<dyn Injector> + Send>) -> Result<()> {
    let mut enet_host = enet::Host::new(sock, enet::HostSettings { peer_limit: 4, channel_limit: 0x20, ..Default::default() }).map_err(|e| anyhow::anyhow!("enet: {e:?}"))?;
    info!("control stream on udp/{}", host.cfg.control_port);
    let mut client: Option<Client> = None;
    let mut injector: Option<Box<dyn Injector>> = None;
    let gen_rx = host.session_gen.subscribe();
    loop {
        while let Some(ev) = enet_host.service().map_err(|e| anyhow::anyhow!("enet service: {e:?}"))?.map(|e| e.no_ref()) {
            match ev {
                enet::EventNoRef::Connect { peer: pid, data } => {
                    let Some(session) = host.current_session() else {
                        warn!("control connection without a launched session; rejecting");
                        enet_host.peer_mut(pid).disconnect(0);
                        continue;
                    };
                    if !connect_data_ok(data, session.control_connect_data, session.rtsp_encrypted) {
                        warn!("control connection with wrong connect data ({data}); rejecting (the current client stays connected)");
                        enet_host.peer_mut(pid).disconnect(0);
                        continue;
                    }
                    if let Some(old) = client.take() {
                        enet_host.peer_mut(old.peer).disconnect(0);
                    }
                    let v2 = host.stream_params().encryption & 1 != 0;
                    info!("control client connected from {:?} (encryption v{})", enet_host.peer_mut(pid).address(), if v2 { 2 } else { 1 });
                    let id = pid;
                    let mut c = Client { peer: id, cipher: ControlCipher::new(session.rikey, v2, Origin::Host), last_rx: Instant::now(), session_gen: *gen_rx.borrow() };
                    // Tell the client whether the stream is HDR10 (with its metadata).
                    let hdr_msg = if host.hdr_active() {
                        info!("stream is HDR10 (SDR desktop with white at 203 nits)");
                        // Is the streamed display itself in HDR? Checked aside (kscreen-doctor, D-Bus...).
                        let output = host.cfg.kwin_output.clone();
                        std::thread::spawn(move || match crate::display::layout(&output).hdr.as_str() {
                            "on" => warn!("the streamed display is in HDR, but its picture is captured in 8-bit SDR: HDR content is clipped"),
                            "off" => info!("the streamed display is SDR (HDR off on it): the HDR10 stream carries the SDR desktop"),
                            "unsupported" => info!("the streamed display cannot be HDR: the HDR10 stream carries the SDR desktop"),
                            _ => {}
                        });
                        moon_media::hdr::HdrMetadata::message(true, Some(&moon_media::hdr::HdrMetadata::sdr_in_hdr10()))
                    } else {
                        moon_media::hdr::HdrMetadata::message(false, None)
                    };
                    let hdr = c.cipher.seal(msg::HDR_MODE, &hdr_msg);
                    let _ = enet_host.peer_mut(id).send(0, &enet::Packet::reliable(hdr.as_slice()));
                    client = Some(c);
                    if injector.is_none() {
                        injector = Some(make_injector());
                    }
                }
                enet::EventNoRef::Disconnect { peer: pid, .. } => {
                    if client.as_ref().map(|c| c.peer) == Some(pid) {
                        info!("control client disconnected; stopping stream");
                        client = None;
                        host.stop_stream();
                        if let Some(i) = injector.as_mut() {
                            i.reset();
                        }
                    }
                }
                enet::EventNoRef::Receive { peer: pid, packet, .. } => {
                    let Some(c) = client.as_mut().filter(|c| c.peer == pid) else { continue };
                    match c.cipher.open(packet.data()) {
                        Ok((t, payload)) => {
                            c.last_rx = Instant::now();
                            handle_message(&host, t, &payload, &mut injector);
                        }
                        Err(e) => debug!("dropping undecryptable control packet: {e}"),
                    }
                }
            }
        }

        // Rumble asked by games on the virtual gamepads -> client (GameStream message:
        // 4 unused bytes, then controller, low- and high-frequency motor, little-endian).
        if let (Some(c), Some(inj)) = (client.as_mut(), injector.as_mut()) {
            for (index, low, high) in inj.rumble() {
                debug!("rumble controller {index}: {low} / {high}");
                let mut p = vec![0u8; 4];
                for v in [index, low, high] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                let pkt = c.cipher.seal(msg::RUMBLE, &p);
                let _ = enet_host.peer_mut(c.peer).send(0, &enet::Packet::reliable(pkt.as_slice()));
            }
        }
        if let Some(c) = client.as_mut() {
            // The video encoder died for good: end the session rather than leave the
            // client on a frozen picture.
            if host.stream_failed() {
                warn!("the video stream failed; ending the session");
                host.set_session(None);
            }
            let gen = *gen_rx.borrow();
            let ended = gen != c.session_gen && host.current_session().is_none();
            if ended || c.last_rx.elapsed() > IDLE_TIMEOUT {
                if ended {
                    info!("session ended on the host; notifying client");
                    let term = c.cipher.seal(msg::TERMINATION, &termination::GRACEFUL.to_be_bytes());
                    let _ = enet_host.peer_mut(c.peer).send(0, &enet::Packet::reliable(term.as_slice()));
                    enet_host.flush();
                } else {
                    warn!("control client timed out");
                }
                enet_host.peer_mut(c.peer).disconnect_later(0);
                client = None;
                host.stop_stream();
                if let Some(i) = injector.as_mut() {
                    i.reset();
                }
            } else {
                c.session_gen = gen;
            }
        }
        enet_host.flush();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The connect data of a control connection: the one given in the RTSP SETUP reply.
/// Legacy clients may send 0; clients that got it over encrypted RTSP must send it,
/// so that nobody else can connect and push the real client out.
fn connect_data_ok(data: u32, expected: u32, required: bool) -> bool {
    data == expected || (!required && data == 0)
}

#[cfg(test)]
mod tests {
    use super::connect_data_ok;

    #[test]
    fn connect_data_required_after_encrypted_rtsp() {
        assert!(connect_data_ok(42, 42, true));
        assert!(!connect_data_ok(0, 42, true));
        assert!(!connect_data_ok(41, 42, true));
        // Legacy clients may still send 0.
        assert!(connect_data_ok(0, 42, false));
        assert!(!connect_data_ok(41, 42, false));
    }
}

fn handle_message(host: &Host, t: u16, payload: &[u8], injector: &mut Option<Box<dyn Injector>>) {
    match t {
        msg::INPUT_DATA => match input::Event::decode(payload) {
            Some(ev) => {
                host.input_events.fetch_add(1, Ordering::Relaxed);
                if let Some(i) = injector.as_mut() {
                    i.handle(&ev);
                }
            }
            None => debug!("unknown input packet ({} bytes, magic {:02x?})", payload.len(), payload.get(4..8)),
        },
        msg::INVALIDATE_REF_FRAMES if payload.len() >= 12 => {
            // { first u32 LE, reserved, last u32 LE, reserved[3] }
            let first = u32::from_le_bytes(payload[0..4].try_into().unwrap());
            let last = u32::from_le_bytes(payload[8..12].try_into().unwrap());
            debug!("client lost frames {first}..={last}: invalidating references");
            host.invalidate_ref_frames(first, last);
        }
        msg::REQUEST_IDR_FRAME | msg::INVALIDATE_REF_FRAMES => {
            debug!("client requested an IDR frame");
            host.request_idr();
        }
        msg::LTR_FRAME_ACK => {}
        msg::PERIODIC_PING | msg::START_A | msg::START_B | msg::LOSS_STATS | msg::FRAME_STATS => {}
        other => debug!("unhandled control message 0x{other:04x} ({} bytes)", payload.len()),
    }
}
