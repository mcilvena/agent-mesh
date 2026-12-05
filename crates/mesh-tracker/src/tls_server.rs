use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum_server::accept::Accept;
use http::Request;
use mesh_core::{peer_identity_from_certs, PeerIdentity};
use rustls::ServerConfig;
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tower::Service;

/// `axum-server` `Accept` implementation that performs TLS 1.3 mTLS handshakes
/// and injects the verified `PeerIdentity` into each HTTP/WS request's extensions.
#[derive(Clone)]
pub struct MtlsAcceptor {
    acceptor: TlsAcceptor,
}

impl MtlsAcceptor {
    pub fn new(tls_config: Arc<ServerConfig>) -> Self {
        Self {
            acceptor: TlsAcceptor::from(tls_config),
        }
    }
}

impl<S> Accept<TcpStream, S> for MtlsAcceptor
where
    S: Send + 'static,
{
    type Stream = TlsStream<TcpStream>;
    type Service = InjectIdentityService<S>;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let acceptor = self.acceptor.clone();
        Box::pin(async move {
            let tls_stream = acceptor.accept(stream).await?;
            let certs = tls_stream.get_ref().1.peer_certificates().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "client presented no TLS certificate",
                )
            })?;
            let identity = peer_identity_from_certs(certs).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("invalid peer certificate identity: {e}"),
                )
            })?;

            Ok((
                tls_stream,
                InjectIdentityService {
                    inner: service,
                    identity,
                },
            ))
        })
    }
}

/// Tower `Service` wrapper that attaches the verified `PeerIdentity` to request extensions.
#[derive(Clone)]
pub struct InjectIdentityService<S> {
    inner: S,
    identity: PeerIdentity,
}

impl<S, B> Service<Request<B>> for InjectIdentityService<S>
where
    S: Service<Request<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<B>) -> Self::Future {
        req.extensions_mut().insert(self.identity.clone());
        self.inner.call(req)
    }
}
