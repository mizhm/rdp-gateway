pub mod auth;
pub mod cert;
pub mod config;
pub mod limiter;
pub mod rdp;
pub mod routes;
pub mod ws;

use std::process::ExitCode;
use std::sync::Arc;

use auth::{AccessVerifier, HttpJwksFetcher};
use config::{AuthMode, Config};
use limiter::SessionLimiter;
use routes::{AppState, router};

pub async fn run() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            // The pass-through decoder "fails" every frame by design; egfx warns about each drop.
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,ironrdp_egfx::client=error".into()),
        )
        .init();

    let config = match Config::from_lookup(|k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rdp-gateway: {e}");
            return ExitCode::from(2);
        }
    };

    let verifier = match config.auth_mode {
        AuthMode::Cloudflare => {
            // from_lookup guarantees both are set in cloudflare mode.
            let team = config.team_domain.clone().unwrap_or_default();
            let aud = config.aud.clone().unwrap_or_default();
            let fetcher = Arc::new(HttpJwksFetcher::new(&team));
            Some(Arc::new(AccessVerifier::new(
                team,
                aud,
                config.allowed_emails.clone(),
                fetcher,
            )))
        }
        AuthMode::None => None,
    };

    let listener = match tokio::net::TcpListener::bind(config.listen_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("rdp-gateway: cannot bind {}: {e}", config.listen_addr);
            return ExitCode::from(1);
        }
    };
    tracing::info!(
        listen = %config.listen_addr,
        auth_mode = ?config.auth_mode,
        rdp_target = %config.rdp_target,
        selftest_only = config.selftest_only,
        "rdp-gateway started"
    );

    let state = AppState {
        limiter: Arc::new(SessionLimiter::new(config.max_sessions)),
        sessions: Arc::new(rdp::RdpSessionFactory {
            target: config.rdp_target.clone(),
            fingerprint: config.cert_fingerprint.clone().unwrap_or_default(),
            handshake_timeout: std::time::Duration::from_secs(15),
        }),
        config: Arc::new(config),
        verifier,
        keepalive: Default::default(),
    };
    if let Err(e) = axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown())
        .await
    {
        tracing::error!(error = %e, "server error");
        return ExitCode::from(1);
    }
    tracing::info!("rdp-gateway stopped");
    ExitCode::SUCCESS
}

async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("shutdown requested");
}
