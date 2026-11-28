use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct SessionLimiter {
    max: usize,
    sem: Arc<Semaphore>,
}

/// Holding this keeps one session slot occupied; dropping it frees the slot.
pub struct SessionPermit(#[allow(dead_code)] OwnedSemaphorePermit);

impl SessionLimiter {
    pub fn new(max: usize) -> Self {
        Self {
            max,
            sem: Arc::new(Semaphore::new(max)),
        }
    }

    pub fn try_acquire(&self) -> Option<SessionPermit> {
        self.sem.clone().try_acquire_owned().ok().map(SessionPermit)
    }

    pub fn active(&self) -> usize {
        self.max - self.sem.available_permits()
    }
}

#[derive(Debug, Clone, Default)]
pub struct BridgeStats {
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub close_reason: String,
}

const READ_BUF: usize = 64 * 1024;

pub async fn bridge(ws: WebSocket, target: &str, connect_timeout: Duration) -> BridgeStats {
    let mut stats = BridgeStats::default();
    let tcp = match tokio::time::timeout(connect_timeout, TcpStream::connect(target)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return refuse(ws, stats, format!("connect failed: {e}")).await,
        Err(_) => return refuse(ws, stats, "connect timed out".into()).await,
    };
    let _ = tcp.set_nodelay(true);
    let (mut tcp_rd, mut tcp_wr) = tcp.into_split();
    let (mut ws_tx, mut ws_rx) = ws.split();

    // Each direction awaits its write before reading more, so a slow side applies
    // backpressure instead of growing a buffer.
    let up = async {
        while let Some(msg) = ws_rx.next().await {
            match msg {
                Ok(Message::Binary(b)) => {
                    if let Err(e) = tcp_wr.write_all(&b).await {
                        return format!("target write error: {e}");
                    }
                    stats.bytes_up += b.len() as u64;
                }
                Ok(Message::Close(_)) => return "client closed".to_string(),
                Ok(_) => {}
                Err(e) => return format!("client error: {e}"),
            }
        }
        "client gone".to_string()
    };
    let down = async {
        let mut buf = vec![0u8; READ_BUF];
        loop {
            match tcp_rd.read(&mut buf).await {
                Ok(0) => {
                    let _ = ws_tx.send(close(1000, "rdp target closed")).await;
                    return "target closed".to_string();
                }
                Ok(n) => {
                    let frame = Message::Binary(buf[..n].to_vec().into());
                    if let Err(e) = ws_tx.send(frame).await {
                        return format!("client write error: {e}");
                    }
                    stats.bytes_down += n as u64;
                }
                Err(e) => {
                    let _ = ws_tx.send(close(1011, "rdp target error")).await;
                    return format!("target read error: {e}");
                }
            }
        }
    };

    // Whichever side ends first ends the session; dropping both halves closes the TCP socket.
    let reason = tokio::select! {
        r = up => r,
        r = down => r,
    };
    stats.close_reason = reason;
    stats
}

async fn refuse(mut ws: WebSocket, mut stats: BridgeStats, reason: String) -> BridgeStats {
    let _ = ws.send(close(1011, "rdp target unreachable")).await;
    stats.close_reason = reason;
    stats
}

fn close(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}
