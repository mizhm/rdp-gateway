mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{AUD, FakeFetcher, TEAM, token};
use futures_util::{SinkExt, StreamExt};
use rdp_gateway::auth::{AccessVerifier, JwksFetcher};
use rdp_gateway::config::{AuthMode, Config};
use rdp_gateway::limiter::SessionLimiter;
use rdp_gateway::routes::{AppState, router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tower::ServiceExt;

const FP: &str = "3fee04990c0ec440bc84a7542585dfda6c957b1fa162cb3892d72c937bfb897a";

fn config(static_dir: &Path, rdp_target: &str, selftest_only: bool) -> Config {
    Config {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        rdp_target: rdp_target.into(),
        auth_mode: AuthMode::Cloudflare,
        team_domain: Some(TEAM.into()),
        aud: Some(AUD.into()),
        allowed_emails: vec![],
        static_dir: static_dir.to_path_buf(),
        cert_fingerprint: Some(FP.into()),
        max_sessions: 2,
        selftest_only,
    }
}

fn state(cfg: Config, fetcher: Arc<dyn JwksFetcher>) -> AppState {
    let verifier = AccessVerifier::new(TEAM.into(), AUD.into(), vec![], fetcher);
    AppState {
        limiter: Arc::new(SessionLimiter::new(cfg.max_sessions)),
        config: Arc::new(cfg),
        verifier: Some(Arc::new(verifier)),
        sessions: Arc::new(rdp_gateway::rdp::RdpSessionFactory {
            target: "127.0.0.1:1".into(),
            fingerprint: FP.into(),
            handshake_timeout: std::time::Duration::from_secs(1),
        }),
        keepalive: Default::default(),
    }
}

fn static_dir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("index.html"), "<html>hi</html>").unwrap();
    d
}

async fn get(app: axum::Router, path: &str, tok: Option<&str>) -> axum::response::Response {
    let mut req = Request::get(path);
    if let Some(t) = tok {
        req = req.header("cf-access-jwt-assertion", t);
    }
    app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
}

async fn echo_target() -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

async fn serve(st: AppState) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(l, router(st)).await.unwrap() });
    addr
}

async fn ws_connect(
    addr: &str,
    path: &str,
    origin: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsError,
> {
    let mut req = format!("ws://{addr}{path}").into_client_request().unwrap();
    let h = req.headers_mut();
    h.insert("origin", origin.parse().unwrap());
    h.insert(
        "cf-access-jwt-assertion",
        token("me@x.com").parse().unwrap(),
    );
    h.insert("sec-websocket-protocol", "binary".parse().unwrap());
    tokio_tungstenite::connect_async(req).await.map(|(s, _)| s)
}

fn http_status(e: WsError) -> u16 {
    match e {
        WsError::Http(r) => r.status().as_u16(),
        other => panic!("expected HTTP error, got {other:?}"),
    }
}

async fn echo_once<S>(ws: &mut S)
where
    S: SinkExt<Message> + StreamExt<Item = Result<Message, WsError>> + Unpin,
    <S as futures_util::Sink<Message>>::Error: std::fmt::Debug,
{
    ws.send(Message::Binary(vec![7, 8].into())).await.unwrap();
    let m = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(m, Message::Binary(vec![7, 8].into()));
}

#[tokio::test]
async fn healthz_no_auth() {
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::ok()));
    assert_eq!(get(app, "/healthz", None).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn static_requires_token() {
    let d = static_dir();
    let st = state(config(d.path(), "x:1", false), FakeFetcher::ok());
    assert_eq!(
        get(router(st.clone()), "/index.html", None).await.status(),
        401
    );
    assert_eq!(
        get(router(st.clone()), "/index.html", Some("garbage"))
            .await
            .status(),
        401
    );
    assert_eq!(
        get(router(st), "/index.html", Some(&token("me@x.com")))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn token_from_cookie_accepted() {
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::ok()));
    let req = Request::get("/index.html")
        .header("cookie", format!("CF_Authorization={}", token("me@x.com")))
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), 200);
}

#[tokio::test]
async fn isolation_headers_present() {
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::ok()));
    let r = get(app, "/index.html", Some(&token("me@x.com"))).await;
    let h = r.headers();
    assert_eq!(h["cross-origin-opener-policy"], "same-origin");
    assert_eq!(h["cross-origin-embedder-policy"], "require-corp");
    assert_eq!(h["cross-origin-resource-policy"], "same-origin");
}

#[tokio::test]
async fn config_json_exposes_fingerprint() {
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::ok()));
    let r = get(app, "/config.json", Some(&token("me@x.com"))).await;
    assert_eq!(r.status(), 200);
    let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["wsPath"], "/ws");
    assert_eq!(v["certFingerprint"], FP);
}

#[tokio::test]
async fn jwks_unavailable_maps_to_503() {
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::down()));
    assert_eq!(
        get(app, "/index.html", Some(&token("me@x.com")))
            .await
            .status(),
        503
    );
}

#[tokio::test]
async fn ws_rejects_bad_origin() {
    let d = static_dir();
    let addr = serve(state(
        config(d.path(), &echo_target().await, false),
        FakeFetcher::ok(),
    ))
    .await;
    let e = ws_connect(&addr, "/ws", "https://evil.com")
        .await
        .unwrap_err();
    assert_eq!(http_status(e), 403);
}

#[tokio::test]
async fn ws_disabled_in_selftest() {
    let d = static_dir();
    let addr = serve(state(config(d.path(), "", true), FakeFetcher::ok())).await;
    let origin = format!("http://{addr}");
    assert_eq!(
        http_status(ws_connect(&addr, "/ws", &origin).await.unwrap_err()),
        404
    );
    let mut ws = ws_connect(&addr, "/selftest/echo", &origin).await.unwrap();
    echo_once(&mut ws).await;

    let app = router(state(config(d.path(), "", true), FakeFetcher::ok()));
    let r = get(app, "/", Some(&token("me@x.com"))).await;
    assert!(r.status().is_redirection());
    assert_eq!(r.headers()["location"], "/selftest.html");
}

#[tokio::test]
async fn static_files_revalidate() {
    // After a deploy the browser must not keep running a stale app.js.
    let d = static_dir();
    let app = router(state(config(d.path(), "x:1", false), FakeFetcher::ok()));
    let r = get(app, "/index.html", Some(&token("me@x.com"))).await;
    assert_eq!(r.headers()["cache-control"], "no-store");
}
