//! Agent Mesh control-plane tracker.

pub mod handlers;
pub mod state;
pub mod tls_server;
pub mod ui;
pub mod ui_render;
pub mod ws;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::routing::get;
use axum::Router;
use axum_server::Handle;
use mesh_core::{build_server_config, IdentityBundle, TrackerConfig};
use rustls::ServerConfig;

pub use state::{LivePeer, TrackerState};
pub use tls_server::MtlsAcceptor;

/// Builds the tracker Axum router with all control-plane endpoints.
///
/// Only `/v1/control`, `/v1/peers`, `/v1/cluster`, and `/v1/crl` are exposed;
/// zero task-payload or artefact endpoints exist on the tracker.
pub fn router(state: Arc<TrackerState>) -> Router {
    Router::new()
        .route("/v1/control", get(ws::control_ws))
        .route("/v1/peers", get(handlers::get_peers))
        .route("/v1/cluster", get(handlers::get_cluster))
        .route("/v1/crl", get(handlers::get_crl).post(handlers::post_crl))
        .with_state(state)
}

/// Bound mTLS tracker server ready to accept connections (plus optional plain-HTTP Hub UI).
pub struct TrackerServer {
    state: Arc<TrackerState>,
    listener: std::net::TcpListener,
    tls_config: Arc<ServerConfig>,
    local_addr: SocketAddr,
    ui_listener: Option<tokio::net::TcpListener>,
    ui_local_addr: Option<SocketAddr>,
    ui_token: Option<String>,
}

impl TrackerServer {
    /// Binds a TCP listener to `config.listen_addr` and initializes `TrackerState` + mTLS config.
    ///
    /// When `config.ui_listen_addr` is `Some`, also binds a plain-HTTP listener for the Hub UI.
    pub async fn bind(config: TrackerConfig, identity: IdentityBundle) -> anyhow::Result<Self> {
        let addr: SocketAddr = config.listen_addr.parse()?;
        let state = TrackerState::new(&config, identity.clone())?;
        let tls_config = build_server_config(&identity, state.crl_store.clone(), true)?;
        let listener = std::net::TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;

        let (ui_listener, ui_local_addr, ui_token) = match config.ui_listen_addr {
            Some(ref ui_addr_str) => {
                let ui_addr: SocketAddr = ui_addr_str.parse()?;
                let std_ui = std::net::TcpListener::bind(ui_addr)?;
                std_ui.set_nonblocking(true)?;
                let tokio_ui = tokio::net::TcpListener::from_std(std_ui)?;
                let ui_local = tokio_ui.local_addr()?;
                let token = config
                    .ui_token
                    .clone()
                    .unwrap_or_else(ui::generate_ui_token);
                tracing::info!(
                    url = %format!("http://{ui_local}"),
                    token = %token,
                    "Hub UI listening"
                );
                (Some(tokio_ui), Some(ui_local), Some(token))
            }
            None => (None, None, None),
        };

        Ok(Self {
            state,
            listener,
            tls_config,
            local_addr,
            ui_listener,
            ui_local_addr,
            ui_token,
        })
    }

    /// Creates a `TrackerServer` from a pre-bound `std::net::TcpListener`, `TrackerState`, and TLS config.
    pub fn from_listener(
        state: Arc<TrackerState>,
        listener: std::net::TcpListener,
        tls_config: Arc<ServerConfig>,
    ) -> anyhow::Result<Self> {
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            state,
            listener,
            tls_config,
            local_addr,
            ui_listener: None,
            ui_local_addr: None,
            ui_token: None,
        })
    }

    /// Returns the local socket address the tracker is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the local socket address the Hub UI is bound to, if enabled.
    pub fn ui_local_addr(&self) -> Option<SocketAddr> {
        self.ui_local_addr
    }

    /// Returns a reference to the shared `TrackerState`.
    pub fn state(&self) -> &Arc<TrackerState> {
        &self.state
    }

    /// Runs the mTLS tracker server (and optional Hub UI) until an error occurs.
    pub async fn serve(self) -> anyhow::Result<()> {
        if let (Some(ui_listener), Some(ui_token)) = (self.ui_listener, self.ui_token) {
            let ui_app = ui::ui_router(self.state.clone(), ui_token);
            tokio::spawn(async move {
                if let Err(e) = axum::serve(ui_listener, ui_app).await {
                    tracing::error!(error = %e, "Hub UI server exited with error");
                }
            });
        }
        serve_on_listener(self.state, self.listener, self.tls_config).await
    }

    /// Runs the mTLS tracker server (and optional Hub UI) until `shutdown` resolves.
    pub async fn serve_with_shutdown<F>(self, shutdown: F) -> anyhow::Result<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let handle = Handle::new();
        let shutdown_handle = handle.clone();
        let (ui_tx, ui_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            shutdown.await;
            shutdown_handle.graceful_shutdown(Some(Duration::from_secs(5)));
            let _ = ui_tx.send(());
        });

        let ui_task = if let (Some(ui_listener), Some(ui_token)) = (self.ui_listener, self.ui_token)
        {
            let ui_app = ui::ui_router(self.state.clone(), ui_token);
            Some(tokio::spawn(async move {
                axum::serve(ui_listener, ui_app)
                    .with_graceful_shutdown(async move {
                        let _ = ui_rx.await;
                    })
                    .await
            }))
        } else {
            None
        };

        let acceptor = MtlsAcceptor::new(self.tls_config);
        let app = router(self.state);
        axum_server::from_tcp(self.listener)
            .acceptor(acceptor)
            .handle(handle)
            .serve(app.into_make_service())
            .await?;

        if let Some(task) = ui_task {
            let _ = task.await;
        }
        Ok(())
    }
}

/// Starts the mTLS tracker server on `listener_addr`.
pub async fn serve(
    config: TrackerConfig,
    identity: IdentityBundle,
    listener_addr: SocketAddr,
) -> anyhow::Result<()> {
    let mut cfg = config;
    cfg.listen_addr = listener_addr.to_string();
    let server = TrackerServer::bind(cfg, identity).await?;
    server.serve().await
}

/// Starts the mTLS tracker server on an already-bound `std::net::TcpListener`.
pub async fn serve_on_listener(
    state: Arc<TrackerState>,
    listener: std::net::TcpListener,
    tls_config: Arc<ServerConfig>,
) -> anyhow::Result<()> {
    listener.set_nonblocking(true)?;
    let acceptor = MtlsAcceptor::new(tls_config);
    let app = router(state);
    axum_server::from_tcp(listener)
        .acceptor(acceptor)
        .serve(app.into_make_service())
        .await?;
    Ok(())
}
