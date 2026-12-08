// Windows: a GUI application (no console window behind the interface); the
// command-line modes attach to the console they were started from.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use moon_client::http::GsClient;
use moon_client::rtsp::StreamConfig;
use moon_client::session::{Session, SessionOptions};
use moon_client::store::{KnownHost, Store};

#[derive(Parser)]
#[command(name = "moon-client", about = "2moon: game streaming client")]
struct Args {
    /// Directory holding the client identity and known hosts.
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    /// Without a command, the graphical interface opens.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Pair with a host using a PIN (type the same PIN on the host).
    Pair {
        host: String,
        #[arg(long)]
        pin: Option<String>,
    },
    /// List the applications of a paired host.
    List { host: String },
    /// Show host information.
    Info { host: String },
    /// Find GameStream hosts on the local network (mDNS).
    Discover {
        #[arg(long, default_value_t = 3)]
        seconds: u64,
    },
    /// Quit the running application on the host.
    Quit { host: String },
    /// Look for a new version of 2moon (signed); macOS: download it, and with
    /// --install, install it and restart 2moon.
    Update {
        #[arg(long)]
        install: bool,
    },
    /// Debug: launch, negotiate RTSP and dump raw UDP packets for a few seconds.
    Probe {
        host: String,
        #[arg(long, default_value = "probe-dump")]
        out: PathBuf,
        #[arg(long, default_value_t = 5)]
        seconds: u64,
    },
    /// Stream an application from a paired host.
    Stream {
        host: String,
        /// Application id (default: first app).
        #[arg(long)]
        app: Option<u32>,
        #[arg(long, default_value_t = 1920)]
        width: u32,
        #[arg(long, default_value_t = 1080)]
        height: u32,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        /// Video bitrate in kbit/s.
        #[arg(long, default_value_t = 20000)]
        bitrate: u32,
        /// Audio channels (2, 6 or 8).
        #[arg(long, default_value_t = 2)]
        audio_channels: u32,
        /// No window and no audio output: receive and decode for N seconds, print stats.
        #[arg(long)]
        headless: bool,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Quit the app on the host when the stream window closes.
        #[arg(long)]
        quit_on_exit: bool,
        /// Video codec: auto, h264, hevc or av1.
        #[arg(long, default_value = "auto")]
        codec: String,
        /// Decode on the CPU even if a GPU decoder is available.
        #[arg(long)]
        software_decode: bool,
        /// Headless only: send a scripted sequence of input events (for tests).
        #[arg(long)]
        test_input: bool,
        /// Send this computer's default microphone to the host (2moon hosts only).
        #[arg(long)]
        mic: bool,
        /// Ask for 4:4:4 chroma (sharper text) if the host and this computer support it.
        #[arg(long)]
        yuv444: bool,
        /// Accept HDR (10-bit HEVC / AV1), shown tone-mapped to SDR.
        #[arg(long)]
        hdr: bool,
        /// 2moon hosts: how the host uses its own screens: simple (the 2moon screen
        /// alone), double (beside the host's), copy (the host's main screen as it is).
        #[arg(long, value_parser = |s: &str| moon_proto::screen::ScreenMode::parse(s).ok_or("simple, double or copy"))]
        screen: Option<moon_proto::screen::ScreenMode>,
    },
}

/// Split `host[:port]` (IPv6 in brackets) into address + HTTP port.
pub fn split_host(s: &str) -> (String, u16) {
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((h, p)) = rest.split_once(']') {
            return (h.to_string(), p.trim_start_matches(':').parse().unwrap_or(47989));
        }
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse().unwrap_or(47989)),
        _ => (s.to_string(), 47989),
    }
}

fn client_for(store: &Store, host: &str) -> GsClient {
    let (addr, port) = split_host(host);
    let mut c = GsClient::new(&addr, port, store.identity.clone());
    if let Some(k) = store.find(&addr, port) {
        c.host = k.address.clone();
        c.http_port = k.http_port;
        c.server_cert = moon_proto::crypto::pem_decode_cert(&k.server_cert_pem).ok();
        c = c.with_remote(k.remote_id.as_deref());
    }
    c
}

/// Log file of the Windows interface (no arguments: nothing to print to).
fn gui_log_file() -> Option<std::fs::File> {
    if !cfg!(windows) || std::env::args().len() > 1 {
        return None;
    }
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("2moon");
    std::fs::create_dir_all(&dir).ok()?;
    let log = dir.join("client.log");
    let _ = std::fs::rename(&log, dir.join("client.old.log"));
    std::fs::File::create(log).ok()
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(process_id: u32) -> i32;
}

#[tokio::main]
async fn main() -> Result<()> {
    // Internal: the Windows installer checks OpenGL with it (see gui::gl_check).
    if std::env::args().nth(1).as_deref() == Some("--gl-check") {
        std::process::exit(moon_client::gui::gl_check());
    }
    #[cfg(windows)]
    if std::env::args().len() > 1 {
        // ATTACH_PARENT_PROCESS: print to the console that started us.
        unsafe { AttachConsole(u32::MAX) };
    }
    let filter = || tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    // Windows, started from the Start menu: no console, so the log goes to
    // %LOCALAPPDATA%\2moon\client.log (previous run kept as client.old.log).
    match gui_log_file() {
        Some(f) => tracing_subscriber::fmt().with_env_filter(filter()).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init(),
        None => tracing_subscriber::fmt().with_env_filter(filter()).init(),
    }
    tracing::info!("2moon client {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    let args = Args::parse();
    let mut store = Store::load(args.state_dir.unwrap_or_else(Store::default_dir))?;

    let Some(cmd) = args.cmd else {
        return moon_client::gui::run(store);
    };
    match cmd {
        Cmd::Pair { host, pin } => {
            let mut c = client_for(&store, &host);
            c.server_cert = None;
            let pin = pin.unwrap_or_else(|| format!("{:04}", rand::random::<u16>() % 10000));
            println!("Enter PIN {pin} on the host to pair...");
            let device = moon_client::device_name();
            c.pair(&pin, &device).await?;
            let info = c.server_info().await?;
            store.upsert(KnownHost {
                name: info.hostname.clone(),
                uuid: info.uuid.clone(),
                address: c.host.clone(),
                http_port: c.http_port,
                server_cert_pem: moon_proto::crypto::pem_encode_cert(c.server_cert.as_ref().unwrap()),
                remote_id: info.remote_id.clone().or_else(|| c.remote.map(|r| r.to_string())),
            })?;
            println!("Paired with {} (paired status reported by host: {})", info.hostname, info.paired);
        }
        Cmd::List { host } => {
            let c = client_for(&store, &host);
            c.server_cert.as_ref().context("not paired with this host")?;
            for a in c.app_list().await? {
                println!("{}\t{}", a.id, a.title);
            }
        }
        Cmd::Info { host } => {
            let c = client_for(&store, &host);
            println!("{:#?}", c.server_info().await?);
        }
        Cmd::Probe { host, out, seconds } => {
            let c = client_for(&store, &host);
            moon_client::probe::run(&c, &out, seconds).await?;
        }
        Cmd::Update { install } => {
            use moon_client::updater::{State, Updater, CURRENT};
            let u = Updater::default();
            match u.run_check().await {
                State::UpToDate => println!("2moon {CURRENT} est à jour"),
                State::Available(m) => println!("2moon {} est disponible : {}", m.version, moon_client::updater::page(&m)),
                State::Ready(m, path) => {
                    println!("2moon {} téléchargée et vérifiée ({})", m.version, path.display());
                    if install {
                        u.install()?;
                        println!("installation : 2moon redémarre");
                    }
                }
                State::Failed(e) => anyhow::bail!("mise à jour : {e}"),
                s => println!("{s:?}"),
            }
        }
        Cmd::Discover { seconds } => {
            let mdns = mdns_sd::ServiceDaemon::new()?;
            let rx = mdns.browse("_nvstream._tcp.local.")?;
            let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
            let mut seen = std::collections::HashSet::new();
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                if let Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) = rx.recv_timeout(left) {
                    let addrs: Vec<String> = info.get_addresses().iter().map(|a| a.to_string()).collect();
                    if seen.insert(info.get_fullname().to_string()) {
                        println!("{}\t{}\tport {}", info.get_fullname().trim_end_matches("._nvstream._tcp.local."), addrs.join(","), info.get_port());
                    }
                }
            }
            let _ = mdns.shutdown();
        }
        Cmd::Stream { host, app, width, height, fps, bitrate, audio_channels, headless, seconds, quit_on_exit, test_input, codec, software_decode, mic, yuv444, hdr, screen } => {
            use moon_media::encoder::Codec;
            let codec = match codec.to_lowercase().as_str() {
                "auto" => None,
                "h264" | "avc" => Some(Codec::H264),
                "hevc" | "h265" => Some(Codec::Hevc),
                "av1" => Some(Codec::Av1),
                other => anyhow::bail!("unknown codec {other}"),
            };
            let c = client_for(&store, &host);
            c.server_cert.as_ref().context("not paired with this host (run `pair` first)")?;
            let stream = StreamConfig {
                width,
                height,
                fps,
                bitrate_kbps: bitrate,
                audio_channels,
                audio_mask: match audio_channels {
                    6 => 0x3f,
                    8 => 0x63f,
                    _ => 0x3,
                },
                ..StreamConfig::default()
            };
            let opts = SessionOptions { stream, app_id: app, audio_output: !headless, decode: true, codec, hw_decode: !software_decode, mic, mic_device: None, yuv444, hdr, zero_copy: None, screen_mode: screen, scale_percent: 0, bitrate_follows_codec: false };
            if headless {
                let first = std::sync::Arc::new(std::sync::Mutex::new(None::<(usize, usize, u32)>));
                let f2 = first.clone();
                // Debug: MOON_DUMP_FRAME=file.ppm saves the 120th decoded picture (with --software-decode).
                let dump = std::env::var_os("MOON_DUMP_FRAME");
                let mut count = 0u32;
                let session = Session::start(&c, opts, Box::new(move |d: moon_client::session::Decoded<'_>, _| {
                    match d {
                        moon_client::session::Decoded::Cpu(p) => {
                            f2.lock().unwrap().get_or_insert((p.width, p.height, p.y[p.y.len() / 2] as u32));
                            count += 1;
                            if let (Some(path), 120) = (&dump, count) {
                                let mut rgb = vec![0u32; p.width * p.height];
                                p.to_xrgb(&mut rgb);
                                let mut out = format!("P6\n{} {}\n255\n", p.width, p.height).into_bytes();
                                out.extend(rgb.iter().flat_map(|px| [(px >> 16) as u8, (px >> 8) as u8, *px as u8]));
                                let _ = std::fs::write(path, out);
                            }
                        }
                        moon_client::session::Decoded::Cpu16(p) => {
                            f2.lock().unwrap().get_or_insert((p.width, p.height, (p.y[p.y.len() / 2] >> 6) as u32));
                        }
                        _ => {}
                    }
                }))
                .await?;
                if test_input {
                    use moon_proto::control::input::{self as inp, Event as In};
                    let ctl = session.control.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        let evs = [
                            In::Key { down: true, vk: 0x41, modifiers: inp::MOD_SHIFT },
                            In::Key { down: false, vk: 0x41, modifiers: inp::MOD_SHIFT },
                            In::MouseRel { dx: 12, dy: -7 },
                            In::MouseAbs { x: 640, y: 360, width: 1280, height: 720 },
                            In::MouseButton { down: true, button: inp::BUTTON_LEFT },
                            In::MouseButton { down: false, button: inp::BUTTON_LEFT },
                            In::Scroll { amount: -120 },
                            In::HScroll { amount: 120 },
                            In::Text("2moon".into()),
                            In::Gamepad(inp::Gamepad { index: 0, active_mask: 1, buttons: inp::pad::A, left_trigger: 0, right_trigger: 200, ls_x: 1000, ls_y: -1000, rs_x: 0, rs_y: 0 }),
                        ];
                        for e in &evs {
                            ctl.input(e);
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        println!("sent {} input events", evs.len());
                    });
                }
                let t = std::time::Instant::now();
                while t.elapsed() < std::time::Duration::from_secs(seconds) {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    if let Ok(moon_client::control::ControlEvent::Terminated(code)) = session.control_events.try_recv() {
                        println!("host terminated the session (0x{code:08x})");
                        break;
                    }
                }
                let fps = session.stats.frames_decoded.load(std::sync::atomic::Ordering::Relaxed) as f64 / t.elapsed().as_secs_f64();
                println!("codec {:?}; {}", session.codec, session.stats.summary());
                println!("decode rate {fps:.1} fps; first picture {:?}", first.lock().unwrap());
                session.stop();
            } else {
                let (el, slot) = moon_client::window::make_event_loop()?;
                let s2 = slot.clone();
                let mut session = Session::start(&c, opts, Box::new(move |d: moon_client::session::Decoded<'_>, _| s2.put(d))).await?;
                let proxy = moon_client::window::proxy(&slot);
                let events = std::mem::replace(&mut session.control_events, std::sync::mpsc::channel().1);
                std::thread::spawn(move || {
                    while let Ok(ev) = events.recv() {
                        match ev {
                            moon_client::control::ControlEvent::Terminated(code) => {
                                let _ = proxy.send_event(moon_client::window::UserEvent::SessionEnded(format!("host ended the session (0x{code:08x})")));
                            }
                            moon_client::control::ControlEvent::Disconnected => {
                                let _ = proxy.send_event(moon_client::window::UserEvent::SessionEnded("control stream disconnected".into()));
                                break;
                            }
                            _ => {}
                        }
                    }
                });
                let title = format!("2moon — {}", c.host);
                let mut app = moon_client::window::App::new(title, width, height, slot, session.control.clone(), session.stats.clone());
                el.run_app(&mut app)?;
                if let Some(why) = &app.exit_reason {
                    println!("{why}");
                }
                println!("{}", session.stats.summary());
                session.stop();
                if quit_on_exit {
                    c.cancel().await?;
                }
            }
        }
        Cmd::Quit { host } => {
            client_for(&store, &host).cancel().await?;
            println!("Session ended");
        }
    }
    Ok(())
}
