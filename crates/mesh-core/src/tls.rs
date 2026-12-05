use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, TrustAnchor, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error as RustlsError,
    PeerIncompatible, ServerConfig, SignatureScheme,
};
use webpki::{EndEntityCert, KeyUsage};

use crate::config::IdentityBundle;
use crate::error::{MeshError, Result};
use crate::pki::{extract_peer_identity, CrlStore};
use crate::types::{CertRole, PeerIdentity};

/// Expected server identity pinned by URI SAN during TLS 1.3 mTLS handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedServerIdentity {
    /// Expect the cluster hub/tracker (`urn:agent-mesh:<hub-id>:hub`).
    Hub,
    /// Expect a specific peer (`urn:agent-mesh:<hub-id>:peer:<peer-id>`).
    Peer(String),
}

/// Custom `rustls` `ServerCertVerifier` enforcing Cluster CA chain, expiry,
/// exact URI SAN pinning (ignoring IP/DNS), and live monotonic `CrlStore`.
#[derive(Debug)]
pub struct MeshServerCertVerifier {
    hub_id: String,
    expected: ExpectedServerIdentity,
    ca_anchors: Vec<TrustAnchor<'static>>,
    crl_store: CrlStore,
    supported: WebPkiSupportedAlgorithms,
}

impl MeshServerCertVerifier {
    pub fn new(
        ca_pem: &str,
        hub_id: impl Into<String>,
        expected: ExpectedServerIdentity,
        crl_store: CrlStore,
    ) -> Result<Self> {
        let ca_anchors = parse_ca_anchors(ca_pem)?;
        let provider = ring_provider();
        Ok(Self {
            hub_id: hub_id.into(),
            expected,
            ca_anchors,
            crl_store,
            supported: provider.signature_verification_algorithms,
        })
    }
}

impl ServerCertVerifier for MeshServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, RustlsError> {
        verify_chain_and_expiry(
            end_entity,
            intermediates,
            &self.ca_anchors,
            self.supported,
            KeyUsage::server_auth(),
            now,
        )?;

        let identity = extract_peer_identity(end_entity.as_ref()).map_err(|e| {
            RustlsError::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(
                std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()),
            ))))
        })?;

        if identity.hub_id != self.hub_id {
            return Err(RustlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }

        let matches_expected = match &self.expected {
            ExpectedServerIdentity::Hub => {
                identity.role == CertRole::Hub && identity.peer_id.is_none()
            }
            ExpectedServerIdentity::Peer(expected_peer_id) => {
                identity.role == CertRole::Peer
                    && identity.peer_id.as_deref() == Some(expected_peer_id.as_str())
            }
        };

        if !matches_expected {
            return Err(RustlsError::InvalidCertificate(
                CertificateError::NotValidForName,
            ));
        }

        if self
            .crl_store
            .is_revoked(&identity.serial_hex, identity.peer_id.as_deref())
        {
            return Err(RustlsError::InvalidCertificate(CertificateError::Revoked));
        }

        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

/// Custom `rustls` `ClientCertVerifier` requiring a Cluster CA-signed client cert
/// with a valid `urn:agent-mesh:<hub-id>:...` URI SAN and non-revoked status in `CrlStore`.
#[derive(Debug)]
pub struct MeshClientCertVerifier {
    hub_id: String,
    allow_hub_clients: bool,
    ca_anchors: Vec<TrustAnchor<'static>>,
    crl_store: CrlStore,
    supported: WebPkiSupportedAlgorithms,
}

impl MeshClientCertVerifier {
    pub fn new(
        ca_pem: &str,
        hub_id: impl Into<String>,
        crl_store: CrlStore,
        allow_hub_clients: bool,
    ) -> Result<Self> {
        let ca_anchors = parse_ca_anchors(ca_pem)?;
        let provider = ring_provider();
        Ok(Self {
            hub_id: hub_id.into(),
            allow_hub_clients,
            ca_anchors,
            crl_store,
            supported: provider.signature_verification_algorithms,
        })
    }
}

impl ClientCertVerifier for MeshClientCertVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, RustlsError> {
        verify_chain_and_expiry(
            end_entity,
            intermediates,
            &self.ca_anchors,
            self.supported,
            KeyUsage::client_auth(),
            now,
        )?;

        let identity = extract_peer_identity(end_entity.as_ref()).map_err(|e| {
            RustlsError::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(
                std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()),
            ))))
        })?;

        if identity.hub_id != self.hub_id {
            return Err(RustlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }

        match identity.role {
            CertRole::Peer if identity.peer_id.is_some() => {}
            CertRole::Hub if self.allow_hub_clients => {}
            _ => {
                return Err(RustlsError::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure,
                ));
            }
        }

        if self
            .crl_store
            .is_revoked(&identity.serial_hex, identity.peer_id.as_deref())
        {
            return Err(RustlsError::InvalidCertificate(CertificateError::Revoked));
        }

        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

/// Builds a TLS 1.3-only `rustls::ServerConfig` with mandatory mTLS client verification.
pub fn build_server_config(
    bundle: &IdentityBundle,
    crl_store: CrlStore,
    allow_hub_clients: bool,
) -> Result<Arc<ServerConfig>> {
    let provider = Arc::new(ring_provider());
    let certs = parse_cert_chain(&bundle.cert_pem)?;
    let key = parse_private_key(&bundle.key_pem)?;
    let verifier = Arc::new(MeshClientCertVerifier::new(
        &bundle.ca_pem,
        &bundle.hub_id,
        crl_store,
        allow_hub_clients,
    )?);

    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| MeshError::Tls(format!("failed to set TLS 1.3 server version: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| MeshError::Tls(format!("failed to build server TLS config: {e}")))?;

    Ok(Arc::new(config))
}

/// Builds a TLS 1.3-only `rustls::ClientConfig` with mTLS client auth and URI SAN pinning.
pub fn build_client_config(
    bundle: &IdentityBundle,
    crl_store: CrlStore,
    expected_server: ExpectedServerIdentity,
) -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(ring_provider());
    let certs = parse_cert_chain(&bundle.cert_pem)?;
    let key = parse_private_key(&bundle.key_pem)?;
    let verifier = Arc::new(MeshServerCertVerifier::new(
        &bundle.ca_pem,
        &bundle.hub_id,
        expected_server,
        crl_store,
    )?);

    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| MeshError::Tls(format!("failed to set TLS 1.3 client version: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| MeshError::Tls(format!("failed to build client TLS config: {e}")))?;

    Ok(Arc::new(config))
}

/// Extracts the verified `PeerIdentity` from a `rustls` peer certificate chain.
pub fn peer_identity_from_certs(certs: &[CertificateDer<'_>]) -> Result<PeerIdentity> {
    let leaf = certs
        .first()
        .ok_or_else(|| MeshError::Tls("peer presented no TLS certificate".to_string()))?;
    extract_peer_identity(leaf.as_ref())
}

fn verify_chain_and_expiry(
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    ca_anchors: &[TrustAnchor<'static>],
    supported: WebPkiSupportedAlgorithms,
    usage: KeyUsage,
    now: UnixTime,
) -> std::result::Result<(), RustlsError> {
    let cert = EndEntityCert::try_from(end_entity)
        .map_err(|_| RustlsError::InvalidCertificate(CertificateError::BadEncoding))?;

    cert.verify_for_usage(
        supported.all,
        ca_anchors,
        intermediates,
        now,
        usage,
        None,
        None,
    )
    .map_err(map_webpki_error)?;

    Ok(())
}

fn map_webpki_error(err: webpki::Error) -> RustlsError {
    match err {
        webpki::Error::CertExpired { .. } | webpki::Error::CertNotValidYet { .. } => {
            RustlsError::InvalidCertificate(CertificateError::Expired)
        }
        webpki::Error::UnknownIssuer => {
            RustlsError::InvalidCertificate(CertificateError::UnknownIssuer)
        }
        webpki::Error::InvalidSignatureForPublicKey => {
            RustlsError::InvalidCertificate(CertificateError::BadSignature)
        }
        other => {
            RustlsError::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(
                std::io::Error::new(std::io::ErrorKind::InvalidData, other.to_string()),
            ))))
        }
    }
}

fn parse_ca_anchors(ca_pem: &str) -> Result<Vec<TrustAnchor<'static>>> {
    let certs = parse_cert_chain(ca_pem)?;
    let mut anchors = Vec::with_capacity(certs.len());
    for cert in certs {
        let anchor = webpki::anchor_from_trusted_cert(&cert)
            .map_err(|e| MeshError::Tls(format!("invalid CA trust anchor: {e}")))?
            .to_owned();
        anchors.push(anchor);
    }
    if anchors.is_empty() {
        return Err(MeshError::Tls(
            "no CA certificates found in PEM".to_string(),
        ));
    }
    Ok(anchors)
}

fn parse_cert_chain(pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    let mut reader = std::io::BufReader::new(pem.as_bytes());
    let certs: std::result::Result<Vec<_>, _> = rustls_pemfile::certs(&mut reader).collect();
    let certs = certs.map_err(|e| MeshError::Tls(format!("failed to parse cert PEM: {e}")))?;
    if certs.is_empty() {
        return Err(MeshError::Tls("no certificates found in PEM".to_string()));
    }
    Ok(certs)
}

#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn parse_private_key(pem: &str) -> Result<PrivateKeyDer<'static>> {
    let mut reader = std::io::BufReader::new(pem.as_bytes());
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| MeshError::Tls(format!("failed to parse private key PEM: {e}")))?
        .ok_or_else(|| MeshError::Tls("no private key found in PEM".to_string()))
}
