//! One browser WebSocket: login, then pump RDP events out and input in.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};

use crate::limiter::SessionPermit;
use crate::rdp::SessionFactory;
use crate::rdp::protocol::{ClientMsg, Frame, ServerMsg, parse_login};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Detects browsers that vanished without closing (sleep, network loss), which would otherwise hold
/// a session slot until TCP gives up.
#[derive(Debug, Clone, Copy)]
pub struct Keepalive {
    pub ping_interval: Duration,
    /// Close when nothing (input, frame acks, pongs) arrived for this long.
    pub idle_limit: Duration,
    pub send_timeout: Duration,
}

impl Default for Keepalive {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(15),
            idle_limit: Duration::from_secs(45),
            send_timeout: Duration::from_secs(15),
        }
    }
}

pub async fn serve(
    mut socket: WebSocket,
    factory: Arc<dyn SessionFactory>,
    email: String,
    permit: SessionPermit,
    keepalive: Keepalive,
) {
    let login = match tokio::time::timeout(LOGIN_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(text)))) => parse_login(&text),
        _ => None,
    };
    let Some(login) = login else {
        tracing::warn!(%email, "missing or malformed login");
        let _ = socket.close().await;
        return;
    };

    let started = Instant::now();
    let client = if login.build.is_empty() {
        "unknown (stale page?)"
    } else {
        login.build.as_str()
    };
    tracing::info!(%email, user = %login.user, client, "session opened");
    let handle = factory.start(login, permit);
    let (mut events, input) = (handle.events, handle.input);
    let (mut sink, mut stream) = socket.split();
    let last_seen = Arc::new(std::sync::Mutex::new(tokio::time::Instant::now()));

    // Browser → session. Ends when the browser goes away; dropping `input` then stops the session.
    let seen = last_seen.clone();
    let mut reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
            *seen.lock().expect("last_seen") = tokio::time::Instant::now();
            match msg {
                Message::Binary(b) => {
                    if let Some(m) = ClientMsg::decode(&b)
                        && input.send(m).is_err()
                    {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let mut ping = tokio::time::interval_at(
        tokio::time::Instant::now() + keepalive.ping_interval,
        keepalive.ping_interval,
    );
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut video_bytes: u64 = 0;
    let reason = loop {
        let outgoing = tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { break "session ended" };
                if let ServerMsg::Video { data, .. } = &event {
                    video_bytes += data.len() as u64;
                }
                match event.encode() {
                    Frame::Binary(b) => Message::Binary(b.into()),
                    Frame::Text(t) => Message::Text(t.into()),
                }
            }
            _ = ping.tick() => {
                if last_seen.lock().expect("last_seen").elapsed() > keepalive.idle_limit {
                    break "browser silent";
                }
                Message::Ping(Default::default())
            }
            _ = &mut reader => break "browser closed",
        };
        match tokio::time::timeout(keepalive.send_timeout, sink.send(outgoing)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => break "send failed",
            Err(_) => break "send timed out",
        }
    };
    reader.abort();
    let _ = sink.close().await;
    tracing::info!(%email, secs = started.elapsed().as_secs(), video_bytes, reason, "session closed");
}
