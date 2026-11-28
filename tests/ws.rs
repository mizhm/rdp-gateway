use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rdp_gateway::config::{AuthMode, Config};
use rdp_gateway::limiter::{SessionLimiter, SessionPermit};
use rdp_gateway::rdp::protocol::{ClientMsg, ErrorCode, Login, ServerMsg};
use rdp_gateway::rdp::{SessionFactory, SessionHandle};
use rdp_gateway::routes::{AppState, router};
use rdp_gateway::ws::Keepalive;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// The test's ends of one fake session.
struct FakeSession {
    login: Login,
    events: tokio::sync::mpsc::Sender<ServerMsg>,
    input: std::sync::mpsc::Receiver<ClientMsg>,
    _permit: SessionPermit,
}

#[derive(Default)]
struct FakeFactory {
    sessions: Mutex<Vec<FakeSession>>,
}

impl SessionFactory for FakeFactory {
    fn start(&self, login: Login, permit: SessionPermit) -> SessionHandle {
        let (events_tx, events) = tokio::sync::mpsc::channel(16);
        let (input, input_rx) = std::sync::mpsc::channel();
        self.sessions.lock().unwrap().push(FakeSession {
            login,
            events: events_tx,
            input: input_rx,
            _permit: permit,
        });
        SessionHandle { events, input }
    }
}

impl FakeFactory {
    async fn take(&self) -> FakeSession {
        for _ in 0..100 {
            if let Some(s) = self.sessions.lock().unwrap().pop() {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no session started");
    }

    fn started(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
}

struct Gateway {
    addr: String,
    factory: Arc<FakeFactory>,
    limiter: Arc<SessionLimiter>,
    _static: tempfile::TempDir,
}

async fn gateway() -> Gateway {
    let static_dir = tempfile::tempdir().unwrap();
    let config = Config {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        rdp_target: "unused:1".into(),
        auth_mode: AuthMode::None,
        team_domain: None,
        aud: None,
        allowed_emails: vec![],
        static_dir: static_dir.path().to_path_buf(),
        cert_fingerprint: Some("ab".into()),
        max_sessions: 2,
        selftest_only: false,
    };
    let factory = Arc::new(FakeFactory::default());
    let limiter = Arc::new(SessionLimiter::new(2));
    let state = AppState {
        config: Arc::new(config),
        verifier: None,
        limiter: limiter.clone(),
        sessions: factory.clone(),
        keepalive: Keepalive {
            ping_interval: Duration::from_millis(100),
            idle_limit: Duration::from_millis(400),
            send_timeout: Duration::from_millis(400),
        },
    };
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(l, router(state)).await.unwrap() });
    Gateway {
        addr,
        factory,
        limiter,
        _static: static_dir,
    }
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(
    g: &Gateway,
) -> (
    Client,
    tokio_tungstenite::tungstenite::http::Response<Option<Vec<u8>>>,
) {
    let mut req = format!("ws://{}/ws", g.addr).into_client_request().unwrap();
    req.headers_mut()
        .insert("origin", format!("http://{}", g.addr).parse().unwrap());
    req.headers_mut()
        .insert("sec-websocket-protocol", "rdpgw.v1".parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap()
}

async fn login(ws: &mut Client) {
    ws.send(Message::Text(r#"{"user":"minh","pass":"pw"}"#.into()))
        .await
        .unwrap();
}

async fn next(ws: &mut Client) -> Option<Message> {
    // Browsers answer pings below the page; skip them here too.
    loop {
        let msg = timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("message within 3s")
            .and_then(Result::ok);
        if !matches!(msg, Some(Message::Ping(_) | Message::Pong(_))) {
            return msg;
        }
    }
}

fn recv_input(s: &FakeSession) -> ClientMsg {
    s.input
        .recv_timeout(Duration::from_secs(2))
        .expect("input forwarded")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_then_video_and_input() {
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    assert_eq!(
        s.login,
        Login {
            user: "minh".into(),
            pass: "pw".into(),
            build: String::new(),
        }
    );

    s.events
        .send(ServerMsg::Video {
            frame_id: 1,
            data: vec![1, 2],
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut ws).await,
        Some(Message::Binary(vec![1, 1, 0, 0, 0, 1, 2].into()))
    );

    ws.send(Message::Binary(vec![6, 1, 0, 0, 0].into()))
        .await
        .unwrap();
    assert_eq!(recv_input(&s), ClientMsg::FrameDecoded { frame_id: 1 });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_login_closes_without_session() {
    let g = gateway().await;
    let bad: [Message; 3] = [
        Message::Binary(vec![1, 0, 0, 0, 0].into()),
        Message::Text("nope".into()),
        Message::Text(r#"{"user":"minh"}"#.into()),
    ];
    for m in bad {
        let (mut ws, _) = connect(&g).await;
        ws.send(m).await.unwrap();
        match next(&mut ws).await {
            None | Some(Message::Close(_)) => {}
            Some(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(g.factory.started(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_binary_ignored() {
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    ws.send(Message::Binary(vec![9, 9].into())).await.unwrap();
    ws.send(Message::Binary(vec![1, 1, 0, 2, 0].into()))
        .await
        .unwrap();
    assert_eq!(recv_input(&s), ClientMsg::Move { x: 1, y: 2 });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_close_ends_session() {
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    assert_eq!(g.limiter.active(), 1);
    ws.close(None).await.unwrap();
    drop(ws);
    let FakeSession {
        input,
        _permit: permit,
        ..
    } = s;
    let r = tokio::task::spawn_blocking(move || input.recv_timeout(Duration::from_secs(2)))
        .await
        .unwrap();
    assert!(
        matches!(r, Err(std::sync::mpsc::RecvTimeoutError::Disconnected)),
        "{r:?}"
    );
    // The slot belongs to the RDP connection, not the socket: held until the session itself ends.
    assert_eq!(g.limiter.active(), 1);
    drop(permit);
    for _ in 0..100 {
        if g.limiter.active() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("session slot not released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factory_error_is_reported() {
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    s.events
        .send(ServerMsg::Error {
            code: ErrorCode::TargetUnreachable,
            detail: "refused".into(),
        })
        .await
        .unwrap();
    drop(s);
    match next(&mut ws).await {
        Some(Message::Text(t)) => assert!(t.contains(r#""error":"target_unreachable""#), "{t}"),
        other => panic!("expected error text, got {other:?}"),
    }
    assert!(matches!(
        next(&mut ws).await,
        None | Some(Message::Close(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subprotocol_negotiated() {
    let g = gateway().await;
    let (_ws, resp) = connect(&g).await;
    assert_eq!(resp.headers()["sec-websocket-protocol"], "rdpgw.v1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_client_is_dropped() {
    // A client that never reads (so never answers pings) and never sends, like a laptop gone to sleep.
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    let r = tokio::task::spawn_blocking(move || s.input.recv_timeout(Duration::from_secs(3)))
        .await
        .unwrap();
    assert!(
        matches!(r, Err(std::sync::mpsc::RecvTimeoutError::Disconnected)),
        "{r:?}"
    );
    drop(ws);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responsive_client_survives_idle_limit() {
    let g = gateway().await;
    let (mut ws, _) = connect(&g).await;
    login(&mut ws).await;
    let s = g.factory.take().await;
    // Reading lets tungstenite answer the server's pings automatically.
    let reader = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while tokio::time::timeout_at(deadline, ws.next()).await.is_ok() {}
        ws
    });
    let mut ws = reader.await.unwrap();
    ws.send(Message::Binary(vec![1, 3, 0, 4, 0].into()))
        .await
        .unwrap();
    assert_eq!(recv_input(&s), ClientMsg::Move { x: 3, y: 4 });
}
