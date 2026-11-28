pub mod egfx;
pub mod input;
pub mod protocol;
pub mod session;
pub mod tls;

use std::time::Duration;

use crate::limiter::SessionPermit;
use protocol::{ClientMsg, Login, ServerMsg};

/// Room for a few video frames plus cursor/size updates; the RDP thread blocks when full.
const EVENT_BUFFER: usize = 16;

pub struct SessionHandle {
    /// Closed when the session ends.
    pub events: tokio::sync::mpsc::Receiver<ServerMsg>,
    /// Dropping this asks the session to shut down.
    pub input: std::sync::mpsc::Sender<ClientMsg>,
}

pub trait SessionFactory: Send + Sync + 'static {
    /// `permit` must live as long as the RDP connection, so the session limit counts real connections.
    fn start(&self, login: Login, permit: SessionPermit) -> SessionHandle;
}

pub struct RdpSessionFactory {
    pub target: String,
    pub fingerprint: String,
    /// Bounds each read/write before the session is up, so a silent target cannot hang the thread.
    pub handshake_timeout: Duration,
}

impl SessionFactory for RdpSessionFactory {
    fn start(&self, login: Login, permit: SessionPermit) -> SessionHandle {
        let (events_tx, events) = tokio::sync::mpsc::channel(EVENT_BUFFER);
        let (input, input_rx) = std::sync::mpsc::channel();
        let (target, fingerprint, timeout) = (
            self.target.clone(),
            self.fingerprint.clone(),
            self.handshake_timeout,
        );
        std::thread::Builder::new()
            .name("rdp-session".into())
            .spawn(move || {
                session::run(&target, &fingerprint, timeout, login, events_tx, input_rx);
                drop(permit);
            })
            .expect("spawn rdp session thread");
        SessionHandle { events, input }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::ErrorCode;

    use crate::limiter::SessionLimiter;

    fn factory(target: String, handshake_timeout: Duration) -> RdpSessionFactory {
        RdpSessionFactory {
            target,
            fingerprint: "00".repeat(32),
            handshake_timeout,
        }
    }

    fn login() -> Login {
        Login {
            user: "u".into(),
            pass: "p".into(),
            build: String::new(),
        }
    }

    #[tokio::test]
    async fn silent_target_times_out_and_releases_slot() {
        // Accepts TCP but never speaks RDP, like a stuck or wrong service on the port.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (_conn, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_secs(10));
        });
        let limiter = SessionLimiter::new(1);
        let mut handle =
            factory(target, Duration::from_secs(1)).start(login(), limiter.try_acquire().unwrap());
        assert_eq!(limiter.active(), 1, "slot held while the RDP thread runs");
        let msg = tokio::time::timeout(Duration::from_secs(4), handle.events.recv())
            .await
            .expect("handshake timeout fires");
        assert!(
            matches!(
                msg,
                Some(ServerMsg::Error {
                    code: ErrorCode::TargetUnreachable,
                    ..
                })
            ),
            "{msg:?}"
        );
        assert!(handle.events.recv().await.is_none());
        assert_eq!(
            limiter.active(),
            0,
            "slot released when the RDP thread ends"
        );
    }

    #[tokio::test]
    async fn target_unreachable_reported() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = dead.local_addr().unwrap().to_string();
        drop(dead);
        let limiter = SessionLimiter::new(1);
        let mut handle =
            factory(target, Duration::from_secs(1)).start(login(), limiter.try_acquire().unwrap());
        let msg = tokio::time::timeout(std::time::Duration::from_secs(6), handle.events.recv())
            .await
            .expect("reported within the connect timeout");
        assert!(
            matches!(
                msg,
                Some(ServerMsg::Error {
                    code: ErrorCode::TargetUnreachable,
                    ..
                })
            ),
            "{msg:?}"
        );
        assert!(
            handle.events.recv().await.is_none(),
            "session thread ends after the error"
        );
    }
}
