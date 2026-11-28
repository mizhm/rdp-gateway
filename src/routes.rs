use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::Router;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::auth::{AccessVerifier, AuthError, Identity, check_origin, extract_token};
use crate::bridge::{SessionLimiter, bridge};
use crate::config::{AuthMode, Config};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub verifier: Option<Arc<AccessVerifier>>,
    pub limiter: Arc<SessionLimiter>,
}

pub fn router(state: AppState) -> Router {
    let mut app = Router::new()
        .route("/ws", get(ws_handler))
        .route("/selftest/echo", get(echo_handler));
    if state.config.selftest_only {
        app = app.route("/", get(|| async { Redirect::to("/selftest.html") }));
    } else {
        app = app.route("/config.json", get(config_json));
    }

    let isolation = |name: &'static str, value: &'static str| {
        SetResponseHeaderLayer::overriding(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    };

    app.fallback_service(ServeDir::new(&state.config.static_dir))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_access,
        ))
        // Registered after the auth layer so health checks need no token.
        .route("/healthz", get(|| async { "ok" }))
        // SharedArrayBuffer (FreeRDP's pthreads) only exists in cross-origin isolated pages.
        .layer(isolation("cross-origin-opener-policy", "same-origin"))
        .layer(isolation("cross-origin-embedder-policy", "require-corp"))
        .layer(isolation("cross-origin-resource-policy", "same-origin"))
        .with_state(state)
}

async fn require_access(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    if state.config.auth_mode == AuthMode::None {
        return next.run(req).await;
    }
    let Some(verifier) = state.verifier.as_ref() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let result = match extract_token(req.headers()) {
        Some(token) => verifier.verify(&token).await,
        None => Err(AuthError::MissingToken),
    };
    match result {
        Ok(identity) => {
            req.extensions_mut().insert(identity);
            next.run(req).await
        }
        Err(e) => {
            tracing::warn!(path = %req.uri().path(), error = %e, "access denied");
            let status = match e {
                AuthError::Forbidden(_) => StatusCode::FORBIDDEN,
                AuthError::JwksUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::UNAUTHORIZED,
            };
            status.into_response()
        }
    }
}

async fn config_json(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "wsPath": "/ws",
        "certFingerprint": state.config.cert_fingerprint,
    }))
}

async fn ws_handler(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if state.config.selftest_only {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(permit) = state.limiter.try_acquire() else {
        tracing::warn!("session limit reached");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let email = identity
        .map(|Extension(i)| i.email)
        .unwrap_or_else(|| "-".into());
    ws.protocols(["binary"])
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let started = Instant::now();
            tracing::info!(%email, "session opened");
            let stats = bridge(socket, &state.config.rdp_target, CONNECT_TIMEOUT).await;
            tracing::info!(
                %email,
                secs = started.elapsed().as_secs(),
                bytes_up = stats.bytes_up,
                bytes_down = stats.bytes_down,
                reason = %stats.close_reason,
                "session closed"
            );
        })
}

async fn echo_handler(headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.protocols(["binary"]).on_upgrade(echo)
}

async fn echo(mut socket: WebSocket) {
    while let Some(Ok(msg)) = socket.recv().await {
        let reply = match msg {
            Message::Binary(b) => Message::Binary(b),
            Message::Text(t) => Message::Text(t),
            Message::Close(_) => break,
            _ => continue,
        };
        if socket.send(reply).await.is_err() {
            break;
        }
    }
}
