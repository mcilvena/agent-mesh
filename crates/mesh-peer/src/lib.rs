//! Agent Mesh peer daemon (`peerd`).

pub mod agents;
pub mod artefacts;
pub mod audit;
pub mod control;
pub mod driver;
pub mod local_ipc;
pub mod tasks;
pub mod ws;

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::routing::{get, put};
use axum::Router;
use axum_server::accept::Accept;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use mesh_core::{
    build_server_config, peer_identity_from_certs, CrlStore, IdentityBundle, PeerConfig,
    PeerIdentity,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;

use crate::artefacts::{get_artefact, put_artefact, ArtefactStore};
use crate::control::run_control_loop;
use crate::tasks::TaskManager;
use crate::ws::ws_handler;

/// Custom `axum_server::accept::Accept` wrapper that extracts the verified
/// `PeerIdentity` from the mTLS client certificate and inserts it as an Axum
/// `Extension<PeerIdentity>` on every incoming HTTP/WS request.
#[derive(Clone)]
struct MeshMtlsAcceptor {
    inner: RustlsAcceptor,
}

impl MeshMtlsAcceptor {
    fn new(config: RustlsConfig) -> Self {
        Self {
            inner: RustlsAcceptor::new(config),
        }
    }
}

impl<I, S> Accept<I, S> for MeshMtlsAcceptor
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    S: Send + 'static,
{
    type Stream = <RustlsAcceptor as Accept<I, S>>::Stream;
    type Service = IdentityInjectService<S>;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: I, service: S) -> Self::Future {
        let fut = self.inner.accept(stream, service);
        Box::pin(async move {
            let (tls_stream, svc) = fut.await?;
            let (_, conn) = tls_stream.get_ref();
            let certs = conn.peer_certificates().ok_or_else(|| {
                io::Error::new(io::ErrorKind::PermissionDenied, "missing client cert")
            })?;
            let identity = peer_identity_from_certs(certs)
                .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e.to_string()))?;
            Ok((
                tls_stream,
                IdentityInjectService {
                    inner: svc,
                    identity,
                },
            ))
        })
    }
}

#[derive(Clone)]
struct IdentityInjectService<S> {
    inner: S,
    identity: PeerIdentity,
}

impl<S, ReqBody> tower::Service<http::Request<ReqBody>> for IdentityInjectService<S>
where
    S: tower::Service<http::Request<ReqBody>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: http::Request<ReqBody>) -> Self::Future {
        req.extensions_mut().insert(self.identity.clone());
        self.inner.call(req)
    }
}

/// Builds the Axum router for the peer data plane (`/v1/ws` and `/v1/tasks/{task_id}/artifacts/{name}`).
pub fn build_peer_router(task_manager: TaskManager, artefact_store: ArtefactStore) -> Router {
    let ws_router = Router::new()
        .route("/v1/ws", get(ws_handler))
        .with_state(task_manager);

    let artefact_router = Router::new()
        .route(
            "/v1/tasks/{task_id}/artifacts/{name}",
            put(put_artefact).get(get_artefact),
        )
        .with_state(artefact_store);

    ws_router.merge(artefact_router)
}

/// Runs the peer daemon (`peerd`):
/// - Loads/persists `CrlStore` at `<state_dir>/crl.json`
/// - Spawns background artefact retention GC
/// - Spawns persistent outbound mTLS Control WS to `identity.tracker_url` (if configured)
/// - Listens on `config.listen_addr` with TLS 1.3 mTLS for `/v1/ws` and `/v1/tasks/{task_id}/artifacts/{name}`
pub async fn serve(
    config: PeerConfig,
    identity: IdentityBundle,
    ready_tx: Option<oneshot::Sender<SocketAddr>>,
) -> anyhow::Result<()> {
    let self_peer_id = identity
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("peer identity bundle missing peer_id"))?;

    tokio::fs::create_dir_all(&config.state_dir).await?;
    let crl_path = config.state_dir.join("crl.json");
    let crl_store = CrlStore::new(&identity.ca_pem, &identity.hub_id, None, Some(crl_path))?;

    let server_tls = build_server_config(&identity, crl_store.clone(), false)?;
    let rustls_config = RustlsConfig::from_config(server_tls);

    let artefact_store = ArtefactStore::new(config.state_dir.clone(), config.max_artefact_bytes);
    let _gc_handle =
        artefact_store.spawn_gc_task(Duration::from_secs(config.artefact_retention_secs));

    let peer_id_for_log = self_peer_id.clone();
    let endpoint_for_log = config.advertise_endpoint.clone();

    let (task_manager, load_rx) = TaskManager::new(
        identity.hub_id.clone(),
        self_peer_id,
        config.clone(),
        artefact_store.clone(),
    );

    let local_sock_path = config
        .local_socket
        .clone()
        .unwrap_or_else(|| config.state_dir.join("local.sock"));
    let ipc_registry = task_manager.live_agents();
    tokio::spawn(async move {
        if let Err(e) = local_ipc::serve_local_socket(local_sock_path, ipc_registry).await {
            tracing::error!("local IPC socket server exited: {e}");
        }
    });

    if let Some(tracker_url) = identity.tracker_url.clone() {
        let id_clone = identity.clone();
        let crl_clone = crl_store.clone();
        let mgr_clone = task_manager.clone();
        tokio::spawn(async move {
            run_control_loop(tracker_url, id_clone, crl_clone, mgr_clone, load_rx).await;
        });
    }

    let listen_addr: SocketAddr = config.listen_addr.parse()?;
    let handle = axum_server::Handle::new();
    {
        let h = handle.clone();
        tokio::spawn(async move {
            if let Some(addr) = h.listening().await {
                tracing::info!(
                    peer_id = %peer_id_for_log,
                    addr = %addr,
                    endpoint = %endpoint_for_log,
                    "peer listening"
                );
                if let Some(tx) = ready_tx {
                    let _ = tx.send(addr);
                }
            }
        });
    }

    let app = build_peer_router(task_manager, artefact_store);
    let acceptor = MeshMtlsAcceptor::new(rustls_config);

    axum_server::bind(listen_addr)
        .handle(handle)
        .acceptor(acceptor)
        .serve(app.into_make_service())
        .await?;

    Ok(())
}
