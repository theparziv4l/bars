//! Headless axum 0.8 HTTP + WebSocket server for `rustabars web`.

pub mod assets;
pub mod auth;
pub mod routes;
pub mod state;
pub mod ws;

use crate::db::Paths;
use crate::events::Bus;
use crate::exec::run::Engine;
use crate::mcp;
use anyhow::Result;
use axum::Router;
use axum::middleware;
use axum::routing::{get, post};
use std::sync::Arc;

pub use state::{ApiError, AppState, DbPool, LiveBuffers, McpState, PooledConn, attachment, new_token_256};

/// Builds the full axum router (auth middleware, API routes, WebSocket, embedded static assets).
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/auth/status", get(auth::status))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .merge(routes::api_router())
        .route("/ws", get(ws::handler))
        .fallback(assets::fallback)
        .layer(middleware::from_fn_with_state(state.clone(), auth::middleware))
        .with_state(state)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub fn bind_addr(localhost: bool, port: u16) -> (&'static str, u16) {
    (if localhost { "127.0.0.1" } else { "0.0.0.0" }, port)
}

/// Runs the web server on `127.0.0.1:<port>` (when `localhost`) or `0.0.0.0:<port>` until Ctrl+C or SIGTERM.
pub async fn serve(paths: Paths, port: u16, localhost: bool, bus: Bus, engine: Arc<Engine>) -> Result<()> {
    let token = new_token_256();
    let state = AppState::new(paths, bus, engine, token.clone())?;
    let collector = state.spawn_live_collector();

    let listener = tokio::net::TcpListener::bind(bind_addr(localhost, port)).await?;
    let bound = listener.local_addr()?;
    if localhost {
        println!("Rustabars web server listening on http://{bound} (localhost only)");
        println!("  URL:   http://127.0.0.1:{}/?token={token}", bound.port());
        println!("  Token: {token}");
    } else {
        let lan = mcp::lan_ip().map(|ip| ip.to_string()).unwrap_or_else(|| "127.0.0.1".into());
        println!("Rustabars web server listening on http://{bound}");
        println!("  LAN URL: http://{lan}:{}/?token={token}", bound.port());
        println!("  Token:   {token}");
        println!("  WARNING: Plain HTTP exposes the token and session on untrusted networks. Use a trusted LAN, VPN, or TLS proxy.");
    }

    let res = axum::serve(listener, router(state.clone())).with_graceful_shutdown(shutdown_signal()).await;
    collector.abort();
    if let Ok(mut mcp_state) = state.mcp.lock() {
        mcp_state.server = None;
    }
    res?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_addr_respects_localhost_flag() {
        assert_eq!(bind_addr(true, 8080), ("127.0.0.1", 8080));
        assert_eq!(bind_addr(false, 9000), ("0.0.0.0", 9000));
    }
}
