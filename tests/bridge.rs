use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use rdp_gateway::bridge::{SessionLimiter, bridge};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone)]
struct TestState {
    limiter: Arc<SessionLimiter>,
    target: String,
}

async fn ws_handler(State(s): State<TestState>, ws: WebSocketUpgrade) -> Response {
    let Some(permit) = s.limiter.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.on_upgrade(move |sock| async move {
        let _permit = permit;
        bridge(sock, &s.target, Duration::from_secs(5)).await;
    })
}

/// TCP echo server; reports each connection's EOF on the returned channel.
async fn echo_server() -> (String, mpsc::UnboundedReceiver<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = tx.send(());
            });
        }
    });
    (addr, rx)
}

async fn gateway(target: String, max: usize) -> (String, Arc<SessionLimiter>) {
    let limiter = Arc::new(SessionLimiter::new(max));
    let app = Router::new()
        .route("/ws", get(ws_handler))
        .with_state(TestState {
            limiter: limiter.clone(),
            target,
        });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, limiter)
}

async fn next_binary<S>(ws: &mut S) -> Vec<u8>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Binary(b) => return b.to_vec(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected {other:?}"),
        }
    }
}

async fn wait_until(mut f: impl FnMut() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition not reached");
}

#[tokio::test]
async fn echo_roundtrip_binary() {
    let (target, _) = echo_server().await;
    let (url, _) = gateway(target, 2).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Binary(vec![0, 1, 2, 255].into()))
        .await
        .unwrap();
    assert_eq!(next_binary(&mut ws).await, vec![0, 1, 2, 255]);
}

#[tokio::test]
async fn large_transfer_integrity() {
    let (target, _) = echo_server().await;
    let (url, _) = gateway(target, 2).await;
    let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let (mut tx, mut rx) = ws.split();

    let total = 10 * 1024 * 1024;
    let mut x: u64 = 0x9E3779B97F4A7C15;
    let data: Vec<u8> = (0..total)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let sent_hash = Sha256::digest(&data);

    let sender = tokio::spawn(async move {
        for chunk in data.chunks(16 * 1024) {
            tx.send(Message::Binary(chunk.to_vec().into()))
                .await
                .unwrap();
        }
        tx
    });
    let received = timeout(Duration::from_secs(10), async {
        let mut got = Vec::with_capacity(total);
        while got.len() < total {
            got.extend(next_binary(&mut rx).await);
        }
        got
    })
    .await
    .expect("10 MiB echoed within 10s");
    let _tx = sender.await.unwrap();
    assert_eq!(received.len(), total);
    assert_eq!(Sha256::digest(&received), sent_hash);
}

#[tokio::test]
async fn text_frames_ignored() {
    let (target, _) = echo_server().await;
    let (url, _) = gateway(target, 2).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text("hi".into())).await.unwrap();
    ws.send(Message::Binary(vec![9].into())).await.unwrap();
    assert_eq!(next_binary(&mut ws).await, vec![9]);
}

#[tokio::test]
async fn target_refused_closes_fast() {
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = dead.local_addr().unwrap().to_string();
    drop(dead);
    let (url, limiter) = gateway(target, 2).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let msg = timeout(Duration::from_secs(6), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match msg {
        Message::Close(Some(f)) => {
            assert_eq!(u16::from(f.code), 1011);
            assert_eq!(f.reason.as_str(), "rdp target unreachable");
        }
        other => panic!("expected close, got {other:?}"),
    }
    wait_until(|| limiter.active() == 0).await;
}

#[tokio::test]
async fn client_drop_closes_tcp() {
    let (target, mut eof) = echo_server().await;
    let (url, limiter) = gateway(target, 2).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Binary(vec![1].into())).await.unwrap();
    assert_eq!(next_binary(&mut ws).await, vec![1]);
    // Drop the underlying TCP stream without a close handshake, like a killed tab.
    drop(ws);
    timeout(Duration::from_secs(2), eof.recv())
        .await
        .expect("target saw EOF")
        .unwrap();
    wait_until(|| limiter.active() == 0).await;
}

#[tokio::test]
async fn target_close_closes_client() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        drop(s);
    });
    let (url, limiter) = gateway(target, 2).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let msg = timeout(Duration::from_secs(5), ws.next()).await.unwrap();
    assert!(matches!(
        msg,
        Some(Ok(Message::Close(_))) | None | Some(Err(_))
    ));
    wait_until(|| limiter.active() == 0).await;
}

#[tokio::test]
async fn limit_enforced() {
    let (target, _) = echo_server().await;
    let (url, limiter) = gateway(target, 1).await;
    let (mut first, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    first.send(Message::Binary(vec![1].into())).await.unwrap();
    assert_eq!(next_binary(&mut first).await, vec![1]);

    let err = tokio_tungstenite::connect_async(url.clone())
        .await
        .unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(r) => assert_eq!(r.status(), 503),
        other => panic!("expected HTTP 503, got {other:?}"),
    }

    first.close(None).await.unwrap();
    wait_until(|| limiter.active() == 0).await;
    let (mut again, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    again.send(Message::Binary(vec![2].into())).await.unwrap();
    assert_eq!(next_binary(&mut again).await, vec![2]);
}
