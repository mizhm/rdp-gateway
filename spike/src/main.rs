//! THROWAWAY SPIKE: measure fps when the browser draws KRDP's H.264 straight to a canvas.
//! IronRDP connects to KRDP, the EGFX channel's H.264 decoder is replaced by one that forwards
//! each access unit over a WebSocket, and the page decodes it with WebCodecs.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use anyhow::Context as _;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::Router;
use ironrdp_connector::{ClientConnector, ConnectionOutcome, Credentials, DesktopSize};
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_egfx::decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStageBuilder, ActiveStageOutput};
use tokio::sync::mpsc;

const TARGET: &str = "127.0.0.1:3389";

enum Out {
    Size(u16, u16),
    H264(Vec<u8>),
    Error(String),
}

/// Browser input, decoded from the WebSocket.
enum Input {
    Move(u16, u16),
    Button(u8, bool),
    Wheel(i16),
    Key(u16, bool),
}

fn parse_input(b: &[u8]) -> Option<Input> {
    let u16le = |i: usize| b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    match *b.first()? {
        1 => Some(Input::Move(u16le(1)?, u16le(3)?)),
        2 => Some(Input::Button(*b.get(1)?, *b.get(2)? != 0)),
        3 => Some(Input::Wheel(u16le(1)? as i16)),
        4 => Some(Input::Key(u16le(1)?, *b.get(3)? != 0)),
        _ => None,
    }
}

fn to_operation(i: Input) -> ironrdp_input::Operation {
    use ironrdp_input::{MouseButton, MousePosition, Operation, Scancode, WheelRotations};
    match i {
        Input::Move(x, y) => Operation::MouseMove(MousePosition { x, y }),
        Input::Button(b, down) => {
            let b = match b {
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                _ => MouseButton::Left,
            };
            if down { Operation::MouseButtonPressed(b) } else { Operation::MouseButtonReleased(b) }
        }
        Input::Wheel(units) => Operation::WheelRotations(WheelRotations { is_vertical: true, rotation_units: units }),
        Input::Key(code, down) => {
            let sc = Scancode::from_u16(code);
            if down { Operation::KeyPressed(sc) } else { Operation::KeyReleased(sc) }
        }
    }
}

struct Forward(mpsc::Sender<Out>);

impl H264Decoder for Forward {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        // try_send: if the browser falls behind, drop instead of blocking the RDP thread.
        let _ = self.0.try_send(Out::H264(data.to_vec()));
        Err(DecoderError::msg("forwarded to browser"))
    }
}

struct Handler(mpsc::Sender<Out>);

impl GraphicsPipelineHandler for Handler {
    fn on_reset_graphics(&mut self, width: u32, height: u32) {
        let _ = self.0.try_send(Out::Size(width as u16, height as u16));
    }
}

#[derive(serde::Deserialize)]
struct Login {
    user: String,
    pass: String,
    w: u16,
    h: u16,
}

struct NoNetwork;
impl sspi::network_client::NetworkClient for NoNetwork {
    fn send(&self, _r: &sspi::NetworkRequest) -> sspi::Result<Vec<u8>> {
        Err(sspi::Error::new(sspi::ErrorKind::NoAuthenticatingAuthority, "no network client in spike"))
    }
}

fn rdp_thread(login: Login, tx: mpsc::Sender<Out>, input: std::sync::mpsc::Receiver<Input>) -> anyhow::Result<()> {
    let config = ironrdp_connector::Config {
        desktop_size: DesktopSize { width: login.w, height: login.h },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: false,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword { username: login.user, password: login.pass },
        domain: None,
        client_build: 0,
        client_name: "rdp-spike".into(),
        keyboard_type: ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: ironrdp_pdu::gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        platform: ironrdp_pdu::rdp::capability_sets::MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: true,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
    };

    let tcp = TcpStream::connect(TARGET).context("tcp connect")?;
    tcp.set_nodelay(true)?;
    let tcp_handle = tcp.try_clone()?;
    let client_addr = tcp.local_addr()?;
    let mut framed = ironrdp_blocking::Framed::new(tcp);

    let egfx = GraphicsPipelineClient::new(Box::new(Handler(tx.clone())), Some(Box::new(Forward(tx.clone()))));
    let drdynvc = ironrdp_dvc::DrdynvcClient::new().with_dynamic_channel(egfx);
    let mut connector = ClientConnector::new(config, client_addr).with_static_channel(drdynvc);

    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector).context("connect begin")?;
    let tcp = framed.into_inner_no_leftover();
    let (tls, server_public_key) = tls_upgrade(tcp)?;
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = ironrdp_blocking::Framed::new(tls);
    let outcome = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        "127.0.0.1".into(),
        server_public_key,
        None,
    )
    .context("connect finalize")?;
    let ConnectionOutcome::Connected(result) = outcome else {
        anyhow::bail!("server redirection not supported");
    };
    eprintln!("connected, desktop {}x{}", result.desktop_size.width, result.desktop_size.height);

    let mut image = DecodedImage::new(
        ironrdp_graphics::image_processing::PixelFormat::RgbA32,
        result.desktop_size.width,
        result.desktop_size.height,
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

    // Short read timeout so pending input is sent within a few ms even while the screen is idle.
    tcp_handle.set_read_timeout(Some(std::time::Duration::from_millis(5)))?;
    let mut db = ironrdp_input::Database::new();
    loop {
        let ops: Vec<_> = input.try_iter().map(to_operation).collect();
        if !ops.is_empty() {
            let events = db.apply(ops);
            for out in stage.process_fastpath_input(&mut image, &events)? {
                if let ActiveStageOutput::ResponseFrame(f) = out {
                    framed.write_all(&f).context("write input")?;
                }
            }
        }
        let (action, payload) = match framed.read_pdu() {
            Ok(p) => p,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e).context("read pdu"),
        };
        let outputs = match stage.process(&mut image, action, &payload, None) {
            Ok(o) => o,
            Err(e) => {
                // Spike: KRDP talks on DVCs we did not register; skip those PDUs.
                eprintln!("ignored pdu error: {e}");
                continue;
            }
        };
        for out in outputs {
            match out {
                ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f).context("write")?,
                ActiveStageOutput::Terminate(r) => anyhow::bail!("terminated: {r:?}"),
                _ => {}
            }
        }
        if tx.is_closed() {
            return Ok(());
        }
    }
}

fn tls_upgrade(
    tcp: TcpStream,
) -> anyhow::Result<(rustls::StreamOwned<rustls::ClientConnection, TcpStream>, Vec<u8>)> {
    // Spike only: no certificate verification (the real gateway pins KRDP's fingerprint).
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(danger::NoVerify))
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    let conn = rustls::ClientConnection::new(Arc::new(config), "localhost".try_into()?)?;
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.flush()?;
    let cert = tls.conn.peer_certificates().and_then(|c| c.first()).context("no peer cert")?;
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(cert)?;
    let key = cert.tbs_certificate().subject_public_key_info().subject_public_key.as_bytes().context("no public key")?.to_vec();
    Ok((tls, key))
}

mod danger {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    #[derive(Debug)]
    pub struct NoVerify;
    impl ServerCertVerifier for NoVerify {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
        }
    }
}

async fn ws(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(session)
}

async fn session(mut socket: WebSocket) {
    let Some(Ok(Message::Text(t))) = socket.recv().await else { return };
    let Ok(login) = serde_json::from_str::<Login>(&t) else { return };
    let (tx, mut rx) = mpsc::channel::<Out>(8);
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Input>();
    let err_tx = tx.clone();
    std::thread::spawn(move || {
        if let Err(e) = rdp_thread(login, tx, in_rx) {
            eprintln!("rdp error: {e:#}");
            let _ = err_tx.blocking_send(Out::Error(format!("{e:#}")));
        }
    });
    use futures_util::{SinkExt, StreamExt};
    let (mut sink, mut stream) = socket.split();
    tokio::spawn(async move {
        while let Some(Ok(Message::Binary(b))) = stream.next().await {
            if let Some(i) = parse_input(&b) {
                if in_tx.send(i).is_err() {
                    break;
                }
            }
        }
    });
    let socket = &mut sink;
    while let Some(m) = rx.recv().await {
        let frame = match m {
            Out::Size(w, h) => {
                let mut b = vec![2u8];
                b.extend_from_slice(&w.to_le_bytes());
                b.extend_from_slice(&h.to_le_bytes());
                b
            }
            Out::H264(d) => {
                let mut b = Vec::with_capacity(d.len() + 1);
                b.push(1u8);
                b.extend_from_slice(&d);
                b
            }
            Out::Error(e) => {
                let _ = socket.send(Message::Text(e.into())).await;
                break;
            }
        };
        if socket.send(Message::Binary(frame.into())).await.is_err() {
            break;
        }
    }
}

#[tokio::main]
async fn main() {
    let app = Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route("/ws", get(ws));
    let l = tokio::net::TcpListener::bind("127.0.0.1:18090").await.unwrap();
    eprintln!("spike on http://127.0.0.1:18090");
    axum::serve(l, app).await.unwrap();
}

#[allow(dead_code)]
fn _unused(_: &mut dyn Read) {}
