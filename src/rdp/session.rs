//! One RDP connection to KRDP, run on its own thread with IronRDP's blocking API.

use std::io::{self, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use ironrdp_connector::{ClientConnector, ConnectionOutcome, Credentials, DesktopSize};
use ironrdp_egfx::client::GraphicsPipelineClient;
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use tokio::sync::mpsc::Sender;

use super::egfx::{
    AckGate, ForwardDecoder, FrameEvent, FrameTracker, GfxEvent, GfxHandler, MAX_UNACKED,
};
use super::input::to_operation;
use super::protocol::{ClientMsg, ErrorCode, Login, ServerMsg};
use super::tls;

type Gate = AckGate<GraphicsPipelineClient>;
type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;
type Framed = ironrdp_blocking::Framed<TlsStream>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounds how long pending input waits while the screen is idle.
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How often video pacing (fps, browser ack latency) is logged.
const STATS_INTERVAL: Duration = Duration::from_secs(10);
const LOGIN_FAILED: &str = "Đăng nhập thất bại hoặc phiên bị ngắt";

/// A failure the browser should see, with the code it maps to.
struct Failure(ErrorCode, String);

impl<E: std::fmt::Display> From<(ErrorCode, E)> for Failure {
    fn from((code, e): (ErrorCode, E)) -> Self {
        Failure(code, e.to_string())
    }
}

pub fn run(
    target: &str,
    fingerprint: &str,
    handshake_timeout: Duration,
    login: Login,
    events: Sender<ServerMsg>,
    input: Receiver<ClientMsg>,
) {
    match session(
        target,
        fingerprint,
        handshake_timeout,
        login,
        &events,
        &input,
    ) {
        Ok(()) => tracing::info!("rdp session closed"),
        Err(Failure(code, detail)) => {
            tracing::warn!(?code, %detail, "rdp session failed");
            let detail = match code {
                ErrorCode::SessionEnded | ErrorCode::AuthFailed => LOGIN_FAILED.to_string(),
                _ => detail,
            };
            let _ = events.blocking_send(ServerMsg::Error { code, detail });
        }
    }
}

fn connector_config(login: Login) -> ironrdp_connector::Config {
    ironrdp_connector::Config {
        // KRDP streams the physical monitor and announces its real size via ResetGraphics.
        desktop_size: DesktopSize {
            width: 1920,
            height: 1080,
        },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        // KRDP authenticates through PAM after connecting; it does not need CredSSP.
        enable_credssp: false,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: login.user,
            password: login.pass,
        },
        domain: None,
        client_build: 0,
        client_name: "rdp-gateway".into(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: true,
        // Accelerated target = straight (non-premultiplied) RGBA, which is what ImageData expects.
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
    }
}

struct NoNetwork;

impl sspi::network_client::NetworkClient for NoNetwork {
    fn send(&self, _request: &sspi::NetworkRequest) -> sspi::Result<Vec<u8>> {
        Err(sspi::Error::new(
            sspi::ErrorKind::NoAuthenticatingAuthority,
            "no KDC: CredSSP is disabled",
        ))
    }
}

fn is_cert_mismatch(e: &io::Error) -> bool {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|e| matches!(e, rustls::Error::InvalidCertificate(_)))
}

fn tls_upgrade(tcp: TcpStream, fingerprint: &str) -> Result<(TlsStream, Vec<u8>), Failure> {
    let server_name = rustls::pki_types::ServerName::try_from("krdp").expect("static name");
    let conn = rustls::ClientConnection::new(tls::client_config(fingerprint), server_name)
        .map_err(|e| (ErrorCode::SessionEnded, e))?;
    let mut stream = rustls::StreamOwned::new(conn, tcp);
    // Flushing drives the handshake, so the pinned verifier has run when this returns.
    if let Err(e) = stream.flush() {
        let code = if is_cert_mismatch(&e) {
            ErrorCode::CertMismatch
        } else {
            ErrorCode::SessionEnded
        };
        return Err(Failure(code, e.to_string()));
    }
    let cert = stream
        .conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or_else(|| Failure(ErrorCode::SessionEnded, "no peer certificate".into()))?;
    let key = tls::server_public_key(cert).map_err(|e| (ErrorCode::SessionEnded, e))?;
    Ok((stream, key))
}

fn connect_tcp(target: &str) -> Result<TcpStream, Failure> {
    let unreachable =
        |e: &dyn std::fmt::Display| Failure(ErrorCode::TargetUnreachable, e.to_string());
    let addr = target
        .to_socket_addrs()
        .map_err(|e| unreachable(&e))?
        .next()
        .ok_or_else(|| unreachable(&"no address"))?;
    let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| unreachable(&e))?;
    let _ = tcp.set_nodelay(true);
    Ok(tcp)
}

fn session(
    target: &str,
    fingerprint: &str,
    handshake_timeout: Duration,
    login: Login,
    events: &Sender<ServerMsg>,
    input: &Receiver<ClientMsg>,
) -> Result<(), Failure> {
    let tcp = connect_tcp(target)?;
    let socket = tcp
        .try_clone()
        .map_err(|e| (ErrorCode::TargetUnreachable, e))?;
    let started = std::time::Instant::now();
    socket
        .set_read_timeout(Some(handshake_timeout))
        .and_then(|()| socket.set_write_timeout(Some(handshake_timeout)))
        .map_err(|e| (ErrorCode::TargetUnreachable, e))?;
    // A handshake step failing after the timeout means the target accepted TCP but never answered.
    let handshake_failed = |e: &dyn std::fmt::Display| {
        let code = if started.elapsed() >= handshake_timeout {
            ErrorCode::TargetUnreachable
        } else {
            ErrorCode::SessionEnded
        };
        Failure(code, e.to_string())
    };
    let client_addr = tcp
        .local_addr()
        .map_err(|e| (ErrorCode::TargetUnreachable, e))?;

    let tracker = Arc::new(Mutex::new(FrameTracker::new()));
    let (gfx_tx, gfx_rx) = std::sync::mpsc::channel();
    let egfx = GraphicsPipelineClient::new(
        Box::new(GfxHandler {
            tracker: tracker.clone(),
            events: gfx_tx,
        }),
        Some(Box::new(ForwardDecoder(tracker.clone()))),
    );
    let drdynvc = ironrdp_dvc::DrdynvcClient::new().with_dynamic_channel(AckGate::new(egfx));
    let mut connector =
        ClientConnector::new(connector_config(login), client_addr).with_static_channel(drdynvc);

    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector)
        .map_err(|e| handshake_failed(&e))?;
    let (tls_stream, server_public_key) = tls_upgrade(framed.into_inner_no_leftover(), fingerprint)
        .map_err(|Failure(code, detail)| match code {
            ErrorCode::CertMismatch => Failure(code, detail),
            _ => handshake_failed(&detail),
        })?;
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = ironrdp_blocking::Framed::new(tls_stream);
    let outcome = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        "krdp".into(),
        server_public_key,
        None,
    )
    .map_err(|e| handshake_failed(&e))?;
    let ConnectionOutcome::Connected(result) = outcome else {
        return Err(Failure(
            ErrorCode::SessionEnded,
            "server redirection is not supported".into(),
        ));
    };
    let (width, height) = (result.desktop_size.width, result.desktop_size.height);
    tracing::info!(width, height, "rdp connected");
    let _ = events.blocking_send(ServerMsg::DesktopSize { width, height });

    let mut image = DecodedImage::new(
        ironrdp_graphics::image_processing::PixelFormat::RgbA32,
        width,
        height,
    );
    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();

    socket
        .set_read_timeout(Some(POLL_INTERVAL))
        .and_then(|()| socket.set_write_timeout(None))
        .map_err(|e| (ErrorCode::SessionEnded, e))?;
    let mut db = ironrdp_input::Database::new();
    let mut reported_dvc_error = false;
    let mut last_stats = std::time::Instant::now();
    let ended = |e: &dyn std::fmt::Display| Failure(ErrorCode::SessionEnded, e.to_string());

    loop {
        if last_stats.elapsed() >= STATS_INTERVAL {
            let mut t = tracker.lock().expect("tracker");
            let s = t.take_stats();
            let secs = last_stats.elapsed().as_secs_f64();
            tracing::info!(
                fps = format!("{:.1}", f64::from(s.frames) / secs),
                mbit_s = format!("{:.1}", s.bytes as f64 * 8.0 / secs / 1e6),
                ack_ms = format!("{:.0}", s.mean_ack_ms),
                unacked = t.unacked(),
                "video stats"
            );
            last_stats = std::time::Instant::now();
        }

        // Browser → KRDP: input and frame acknowledgements.
        let mut ops = Vec::new();
        loop {
            match input.try_recv() {
                Ok(ClientMsg::FrameDecoded { frame_id }) => {
                    let acks = {
                        let mut t = tracker.lock().expect("tracker");
                        let mut acks = t.browser_decoded(frame_id);
                        acks.extend(t.acks_due());
                        acks
                    };
                    for id in acks {
                        send_ack(&mut stage, &mut framed, id).map_err(|e| ended(&e))?;
                    }
                }
                Ok(msg) => {
                    match msg {
                        ClientMsg::Key { scancode, down } => {
                            tracing::debug!(scancode = %format!("{scancode:#06x}"), down, "key")
                        }
                        ClientMsg::Focus { focused } => tracing::debug!(focused, "page focus"),
                        _ => {}
                    }
                    ops.extend(to_operation(msg));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutdown(&stage, &mut framed);
                    return Ok(());
                }
            }
        }
        if !ops.is_empty() {
            let events_in = db.apply(ops);
            let outputs = stage
                .process_fastpath_input(&mut image, &events_in)
                .map_err(|e| ended(&e))?;
            write_frames(&mut framed, outputs).map_err(|e| ended(&e))?;
        }

        // EGFX → browser.
        while let Ok(event) = gfx_rx.try_recv() {
            let msg = match event {
                GfxEvent::Size(w, h) => ServerMsg::DesktopSize {
                    width: w,
                    height: h,
                },
                GfxEvent::Frame(FrameEvent::Video { frame_id, data }) => {
                    let due = tracker.lock().expect("tracker").acks_due();
                    for id in due {
                        send_ack(&mut stage, &mut framed, id).map_err(|e| ended(&e))?;
                    }
                    ServerMsg::Video { frame_id, data }
                }
                GfxEvent::Frame(FrameEvent::AckNow(frame_id)) => {
                    send_ack(&mut stage, &mut framed, frame_id).map_err(|e| ended(&e))?;
                    continue;
                }
            };
            if events.blocking_send(msg).is_err() {
                shutdown(&stage, &mut framed);
                return Ok(());
            }
        }

        // KRDP → us. Paused while the browser is MAX_UNACKED frames behind: KRDP then waits for acks.
        if tracker.lock().expect("tracker").unacked() >= MAX_UNACKED {
            std::thread::sleep(POLL_INTERVAL);
            continue;
        }
        let (action, payload) = match framed.read_pdu() {
            Ok(pdu) => pdu,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => return Err(ended(&e)),
        };
        let outputs = match stage.process(&mut image, action, &payload, None) {
            Ok(outputs) => outputs,
            Err(e) => {
                // KRDP talks on dynamic channels we do not open; those PDUs are not fatal.
                if !reported_dvc_error {
                    tracing::warn!(error = %e, "ignoring undecodable pdu");
                    reported_dvc_error = true;
                }
                continue;
            }
        };
        for out in outputs {
            let msg = match out {
                ActiveStageOutput::ResponseFrame(frame) => {
                    framed.write_all(&frame).map_err(|e| ended(&e))?;
                    continue;
                }
                ActiveStageOutput::PointerBitmap(p) => ServerMsg::Cursor {
                    width: p.width,
                    height: p.height,
                    hotspot_x: p.hotspot_x,
                    hotspot_y: p.hotspot_y,
                    rgba: p.bitmap_data.clone(),
                },
                ActiveStageOutput::PointerDefault => ServerMsg::CursorDefault,
                ActiveStageOutput::PointerHidden => ServerMsg::CursorHidden,
                ActiveStageOutput::Terminate(reason) => {
                    return Err(Failure(ErrorCode::SessionEnded, format!("{reason:?}")));
                }
                _ => continue,
            };
            if events.blocking_send(msg).is_err() {
                shutdown(&stage, &mut framed);
                return Ok(());
            }
        }
    }
}

fn send_ack(stage: &mut ActiveStage, framed: &mut Framed, frame_id: u32) -> anyhow::Result<()> {
    let Some(mut channel) = stage.get_dvc_mut::<Gate>() else {
        return Ok(());
    };
    let channel_id = channel.channel_id();
    let messages = channel.processor_mut().ack(frame_id);
    let svc =
        ironrdp_dvc::encode_dvc_messages(channel_id, messages, ironrdp_svc::ChannelFlags::empty())
            .context("encode frame ack")?;
    let bytes = stage.encode_dvc_messages(svc).context("wrap frame ack")?;
    framed.write_all(&bytes).context("write frame ack")?;
    Ok(())
}

fn write_frames(framed: &mut Framed, outputs: Vec<ActiveStageOutput>) -> io::Result<()> {
    for out in outputs {
        if let ActiveStageOutput::ResponseFrame(frame) = out {
            framed.write_all(&frame)?;
        }
    }
    Ok(())
}

fn shutdown(stage: &ActiveStage, framed: &mut Framed) {
    if let Ok(outputs) = stage.graceful_shutdown() {
        let _ = write_frames(framed, outputs);
    }
}
