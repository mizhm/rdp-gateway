pub mod egfx;
pub mod input;
pub mod protocol;
pub mod session;
pub mod tls;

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
    fn start(&self, login: Login) -> SessionHandle;
}

pub struct RdpSessionFactory {
    pub target: String,
    pub fingerprint: String,
}

impl SessionFactory for RdpSessionFactory {
    fn start(&self, login: Login) -> SessionHandle {
        let (events_tx, events) = tokio::sync::mpsc::channel(EVENT_BUFFER);
        let (input, input_rx) = std::sync::mpsc::channel();
        let (target, fingerprint) = (self.target.clone(), self.fingerprint.clone());
        std::thread::Builder::new()
            .name("rdp-session".into())
            .spawn(move || session::run(&target, &fingerprint, login, events_tx, input_rx))
            .expect("spawn rdp session thread");
        SessionHandle { events, input }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::ErrorCode;

    #[tokio::test]
    async fn target_unreachable_reported() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = dead.local_addr().unwrap().to_string();
        drop(dead);
        let factory = RdpSessionFactory {
            target,
            fingerprint: "00".repeat(32),
        };
        let mut handle = factory.start(Login {
            user: "u".into(),
            pass: "p".into(),
        });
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
