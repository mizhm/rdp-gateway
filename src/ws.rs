//! One browser WebSocket: login, then pump RDP events out and input in.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};

use crate::limiter::SessionPermit;
use crate::rdp::SessionFactory;
use crate::rdp::protocol::{ClientMsg, Frame, ServerMsg, parse_login};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn serve(
    mut socket: WebSocket,
    factory: Arc<dyn SessionFactory>,
    email: String,
    permit: SessionPermit,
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
    tracing::info!(%email, user = %login.user, "session opened");
    let handle = factory.start(login, permit);
    let (mut events, input) = (handle.events, handle.input);
    let (mut sink, mut stream) = socket.split();

    // Browser → session. Ends when the browser goes away; dropping `input` then stops the session.
    let mut reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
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

    let mut video_bytes: u64 = 0;
    loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { break };
                if let ServerMsg::Video { data, .. } = &event {
                    video_bytes += data.len() as u64;
                }
                let sent = match event.encode() {
                    Frame::Binary(b) => sink.send(Message::Binary(b.into())).await,
                    Frame::Text(t) => sink.send(Message::Text(t.into())).await,
                };
                if sent.is_err() {
                    break;
                }
            }
            _ = &mut reader => break,
        }
    }
    reader.abort();
    let _ = sink.close().await;
    tracing::info!(%email, secs = started.elapsed().as_secs(), video_bytes, "session closed");
}
