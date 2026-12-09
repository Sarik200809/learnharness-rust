//! LearnHarness HTTP adapter.
//!
//! The TS `/api` surface over [`lh_server::App`]: desktop-secret/browser-host
//! guard (`guard`), chats CRUD + settled stream + settings + artifact-ui +
//! images (`chats`), `POST /api/chat` subset (`chat_post`), and the SSE
//! notification channel (`events`). H1 scope; live turn replay lands with
//! the TurnLog batch (H4).

pub mod body;
pub mod error;
pub mod guard;
pub mod routes;

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use lh_server::App;

pub use guard::GuardConfig;

/// Shared state for every route.
#[derive(Clone)]
pub struct HttpState {
    pub app: App,
    /// SSE `: ping` heartbeat interval (`src/server/events-stream.ts`: 25s).
    pub ping_interval: Duration,
    /// Guard environment snapshot, taken at router construction.
    pub guard: GuardConfig,
}

impl HttpState {
    pub fn new(app: App) -> Self {
        Self {
            app,
            ping_interval: Duration::from_secs(25),
            guard: GuardConfig::from_env(),
        }
    }

    /// Override the SSE ping interval (tests use a short one).
    pub fn with_ping_interval(mut self, ping_interval: Duration) -> Self {
        self.ping_interval = ping_interval;
        self
    }

    /// Override the guard snapshot (tests pin desktop/browser modes
    /// without mutating the process environment).
    pub fn with_guard(mut self, guard: GuardConfig) -> Self {
        self.guard = guard;
        self
    }
}

/// The unguarded `/api` router (embedding/tests that supply their own gate).
pub fn api_router(app: App) -> Router {
    Router::new().nest("/api", routes::api_routes(HttpState::new(app)))
}

/// The full router: the TS `proxy.ts` guard over `/api`.
pub fn router(app: App) -> Router {
    router_with_state(HttpState::new(app))
}

/// [`router`] over an explicit [`HttpState`] (ping interval / guard seam).
pub fn router_with_state(state: HttpState) -> Router {
    let guard = state.guard.clone();
    Router::new().nest("/api", routes::api_routes(state)).layer(
        axum::middleware::from_fn_with_state(guard, guard::guard_middleware),
    )
}

/// Bind `addr` and serve until ctrl-c (graceful shutdown).
pub async fn serve(app: App, addr: SocketAddr) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_with_listener(app, listener).await
}

/// Serve on an already-bound listener (the binary prints the bound
/// address first, then hands over — `127.0.0.1:0` ephemeral binds).
pub async fn serve_with_listener(
    app: App,
    listener: tokio::net::TcpListener,
) -> anyhow::Result<()> {
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
