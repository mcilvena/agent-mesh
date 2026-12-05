use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::pkcs8::DecodePrivateKey;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngCore;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    Ia5String, IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber, PKCS_ED25519,
};
use serde::{Deserialize, Serialize};
use x509_parser::prelude::{FromDer, GeneralName, ParsedExtension, X509Certificate};

use crate::config::IdentityBundle;
use crate::error::{MeshError, Result};
use crate::types::{CertRole, PeerIdentity};

pub const DEFAULT_CERT_TTL_DAYS: u32 = 90;
const URI_SAN_PREFIX: &str = "urn:agent-mesh:";

/// Offline Ed25519 Cluster CA material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterCa {
    pub hub_id: String,
    pub ca_pem: String,
    pub ca_key_pem: String,
}

/// Newly issued X.509 certificate and corresponding `IdentityBundle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedCert {
    pub cert_pem: String,
    pub key_pem: String,
    pub serial_hex: String,
    pub uri_san: String,
    pub expires_at: DateTime<Utc>,
    pub bundle: IdentityBundle,
}

/// Single revocation entry in a `SignedCrl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrlEntry {
    pub serial_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub revoked_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize)]
struct CanonicalCrlPayload<'a> {
    hub_id: &'a str,
    sequence: u64,
    issued_at: DateTime<Utc>,
    entries: &'a [CrlEntry],
}

/// Offline-CA-signed monotonic Certificate Revocation List.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedCrl {
    pub hub_id: String,
    pub sequence: u64,
    pub issued_at: DateTime<Utc>,
    #[serde(default)]
    pub entries: Vec<CrlEntry>,
    pub signature_hex: String,
}

impl SignedCrl {
    /// Creates and signs a CRL with the Cluster CA's Ed25519 private key.
    pub fn sign(ca: &ClusterCa, sequence: u64, entries: Vec<CrlEntry>) -> Result<Self> {
        let issued_at = Utc::now();
        let signing_key = ca_signing_key(&ca.ca_key_pem)?;
        let payload = CanonicalCrlPayload {
            hub_id: &ca.hub_id,
            sequence,
            issued_at,
            entries: &entries,
        };
        let bytes = serde_json::to_vec(&payload)?;
        let sig = signing_key.sign(&bytes);
        Ok(Self {
            hub_id: ca.hub_id.clone(),
            sequence,
            issued_at,
            entries,
            signature_hex: hex::encode(sig.to_bytes()),
        })
    }

    /// Returns a new `SignedCrl` with `sequence + 1` and the given revocation added.
    pub fn revoke(
        &self,
        ca: &ClusterCa,
        serial_hex: impl Into<String>,
        peer_id: Option<String>,
        reason: Option<String>,
    ) -> Result<Self> {
        let serial_hex = serial_hex.into().to_lowercase();
        let mut entries = self.entries.clone();
        if !entries.iter().any(|e| e.serial_hex == serial_hex) {
            entries.push(CrlEntry {
                serial_hex,
                peer_id,
                revoked_at: Utc::now(),
                reason,
            });
        }
        Self::sign(ca, self.sequence + 1, entries)
    }

    /// Verifies the Ed25519 signature of this CRL against `ca_pem` and `expected_hub_id`.
    pub fn verify(&self, ca_pem: &str, expected_hub_id: &str) -> Result<()> {
        if self.hub_id != expected_hub_id {
            return Err(MeshError::CrlSignature(format!(
                "CRL hub_id '{}' does not match expected '{}'",
                self.hub_id, expected_hub_id
            )));
        }
        let verifying_key = ca_verifying_key(ca_pem)?;
        let sig_bytes = hex::decode(&self.signature_hex)
            .map_err(|e| MeshError::CrlSignature(format!("invalid signature hex: {e}")))?;
        let sig_array: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| MeshError::CrlSignature("CRL signature must be 64 bytes".to_string()))?;
        let signature = Signature::from_bytes(&sig_array);

        let payload = CanonicalCrlPayload {
            hub_id: &self.hub_id,
            sequence: self.sequence,
            issued_at: self.issued_at,
            entries: &self.entries,
        };
        let bytes = serde_json::to_vec(&payload)?;
        verifying_key
            .verify(&bytes, &signature)
            .map_err(|e| MeshError::CrlSignature(format!("Ed25519 verify failed: {e}")))
    }
}

#[derive(Debug)]
struct CrlStoreInner {
    current: Option<SignedCrl>,
    current_sequence: u64,
    revoked_serials: HashSet<String>,
    revoked_peers: HashSet<String>,
}

/// Thread-safe live CRL cache with monotonic anti-replay and atomic disk persistence.
#[derive(Debug, Clone)]
pub struct CrlStore {
    hub_id: String,
    ca_pem: String,
    disk_path: Option<PathBuf>,
    inner: Arc<RwLock<CrlStoreInner>>,
}

impl CrlStore {
    /// Creates a `CrlStore`, optionally loading an existing CRL from `initial_crl` or `disk_path`.
    pub fn new(
        ca_pem: impl Into<String>,
        hub_id: impl Into<String>,
        initial_crl: Option<SignedCrl>,
        disk_path: Option<PathBuf>,
    ) -> Result<Self> {
        let ca_pem = ca_pem.into();
        let hub_id = hub_id.into();

        let store = Self {
            hub_id,
            ca_pem,
            disk_path: disk_path.clone(),
            inner: Arc::new(RwLock::new(CrlStoreInner {
                current: None,
                current_sequence: 0,
                revoked_serials: HashSet::new(),
                revoked_peers: HashSet::new(),
            })),
        };

        if let Some(crl) = initial_crl {
            store.apply_update(crl)?;
        } else if let Some(path) = &disk_path {
            if path.exists() {
                let raw = std::fs::read_to_string(path)?;
                let crl: SignedCrl = serde_json::from_str(&raw)?;
                store.apply_update_no_persist(crl)?;
            }
        }

        Ok(store)
    }

    /// Verifies `crl` against the Cluster CA, enforces `sequence > current_sequence`,
    /// atomically persists to `disk_path` (if configured), and updates the in-memory set.
    pub fn apply_update(&self, crl: SignedCrl) -> Result<u64> {
        crl.verify(&self.ca_pem, &self.hub_id)?;
        let mut guard = self
            .inner
            .write()
            .map_err(|_| MeshError::Crl("CRL store lock poisoned".to_string()))?;

        if crl.sequence <= guard.current_sequence {
            return Err(MeshError::CrlReplay {
                incoming: crl.sequence,
                current: guard.current_sequence,
            });
        }

        if let Some(path) = &self.disk_path {
            atomic_write_json(path, &crl)?;
        }

        let seq = crl.sequence;
        update_inner_from_crl(&mut guard, crl);
        Ok(seq)
    }

    fn apply_update_no_persist(&self, crl: SignedCrl) -> Result<u64> {
        crl.verify(&self.ca_pem, &self.hub_id)?;
        let mut guard = self
            .inner
            .write()
            .map_err(|_| MeshError::Crl("CRL store lock poisoned".to_string()))?;

        if crl.sequence <= guard.current_sequence {
            return Err(MeshError::CrlReplay {
                incoming: crl.sequence,
                current: guard.current_sequence,
            });
        }

        let seq = crl.sequence;
        update_inner_from_crl(&mut guard, crl);
        Ok(seq)
    }

    /// Checks whether a certificate serial or peer ID is currently revoked.
    pub fn is_revoked(&self, serial_hex: &str, peer_id: Option<&str>) -> bool {
        let Ok(guard) = self.inner.read() else {
            // Fail closed if the lock is poisoned.
            return true;
        };
        if guard.revoked_serials.contains(&serial_hex.to_lowercase()) {
            return true;
        }
        if let Some(pid) = peer_id {
            if guard.revoked_peers.contains(pid) {
                return true;
            }
        }
        false
    }

    /// Returns the highest applied CRL sequence number (`0` if none applied yet).
    pub fn current_sequence(&self) -> u64 {
        self.inner.read().map(|g| g.current_sequence).unwrap_or(0)
    }

    /// Returns a clone of the current `SignedCrl`, if one has been applied.
    pub fn current_crl(&self) -> Option<SignedCrl> {
        self.inner.read().ok().and_then(|g| g.current.clone())
    }
}

fn update_inner_from_crl(inner: &mut CrlStoreInner, crl: SignedCrl) {
    let mut serials = HashSet::with_capacity(crl.entries.len());
    let mut peers = HashSet::with_capacity(crl.entries.len());
    for entry in &crl.entries {
        serials.insert(entry.serial_hex.to_lowercase());
        if let Some(pid) = &entry.peer_id {
            peers.insert(pid.clone());
        }
    }
    inner.current_sequence = crl.sequence;
    inner.revoked_serials = serials;
    inner.revoked_peers = peers;
    inner.current = Some(crl);
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("crl.json"),
        uuid::Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);
    let data = serde_json::to_vec_pretty(value)?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Validates a hub or peer identifier segment for use in URI SANs.
fn validate_id_segment(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(MeshError::Pki(format!(
            "invalid {label} '{value}': must be non-empty ASCII alphanumeric, '-', '_', or '.'"
        )));
    }
    Ok(())
}

/// Formats the canonical SPIFFE-style URI SAN for a cluster identity.
pub fn format_uri_san(hub_id: &str, role: CertRole, peer_id: Option<&str>) -> Result<String> {
    validate_id_segment("hub_id", hub_id)?;
    match role {
        CertRole::Hub => Ok(format!("{URI_SAN_PREFIX}{hub_id}:hub")),
        CertRole::Peer => {
            let pid = peer_id.ok_or_else(|| {
                MeshError::Pki("peer_id is required when issuing a peer certificate".to_string())
            })?;
            validate_id_segment("peer_id", pid)?;
            Ok(format!("{URI_SAN_PREFIX}{hub_id}:peer:{pid}"))
        }
    }
}

/// Parses a URI SAN (`urn:agent-mesh:<hub-id>:peer:<peer-id>` or `urn:agent-mesh:<hub-id>:hub`).
pub fn parse_uri_san(uri: &str) -> Result<(String, CertRole, Option<String>)> {
    let rest = uri.strip_prefix(URI_SAN_PREFIX).ok_or_else(|| {
        MeshError::Pki(format!(
            "URI SAN '{uri}' does not start with '{URI_SAN_PREFIX}'"
        ))
    })?;
    let mut parts = rest.split(':');
    let hub_id = parts
        .next()
        .ok_or_else(|| MeshError::Pki(format!("missing hub_id in URI SAN '{uri}'")))?;
    validate_id_segment("hub_id", hub_id)?;
    let kind = parts
        .next()
        .ok_or_else(|| MeshError::Pki(format!("missing role in URI SAN '{uri}'")))?;

    match kind {
        "hub" => {
            if parts.next().is_some() {
                return Err(MeshError::Pki(format!(
                    "unexpected trailing segment in '{uri}'"
                )));
            }
            Ok((hub_id.to_string(), CertRole::Hub, None))
        }
        "peer" => {
            let peer_id = parts
                .next()
                .ok_or_else(|| MeshError::Pki(format!("missing peer_id in URI SAN '{uri}'")))?;
            if parts.next().is_some() {
                return Err(MeshError::Pki(format!(
                    "unexpected trailing segment in '{uri}'"
                )));
            }
            validate_id_segment("peer_id", peer_id)?;
            Ok((
                hub_id.to_string(),
                CertRole::Peer,
                Some(peer_id.to_string()),
            ))
        }
        other => Err(MeshError::Pki(format!(
            "unknown role '{other}' in URI SAN '{uri}'"
        ))),
    }
}

/// Generates a new offline Ed25519 Cluster CA scoped to `hub_id` and an initial signed CRL (`sequence: 1`).
pub fn ca_init(hub_id: &str) -> Result<(ClusterCa, SignedCrl)> {
    validate_id_segment("hub_id", hub_id)?;

    let ca_key = KeyPair::generate_for(&PKCS_ED25519)
        .map_err(|e| MeshError::Pki(format!("failed to generate CA key: {e}")))?;

    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("agent-mesh-ca-{hub_id}"));
    params.distinguished_name = dn;

    let now = Utc::now();
    params.not_before = to_time_offset(now - Duration::hours(1))?;
    params.not_after = to_time_offset(now + Duration::days(3650))?;
    params.serial_number = Some(random_serial());

    let ca_cert = params
        .self_signed(&ca_key)
        .map_err(|e| MeshError::Pki(format!("failed to self-sign CA cert: {e}")))?;

    let ca = ClusterCa {
        hub_id: hub_id.to_string(),
        ca_pem: ca_cert.pem(),
        ca_key_pem: ca_key.serialize_pem(),
    };
    let initial_crl = SignedCrl::sign(&ca, 1, Vec::new())?;
    Ok((ca, initial_crl))
}

/// Issues an Ed25519 X.509 certificate signed by `ca` with the canonical URI SAN.
pub fn cert_issue(
    ca: &ClusterCa,
    hub_id: &str,
    peer_id: Option<&str>,
    role: CertRole,
    sponsor: Option<&str>,
    ttl_days: u32,
    tracker_url: Option<&str>,
) -> Result<IssuedCert> {
    if ca.hub_id != hub_id {
        return Err(MeshError::Pki(format!(
            "CA hub_id '{}' does not match requested hub_id '{hub_id}'",
            ca.hub_id
        )));
    }
    if ttl_days == 0 {
        return Err(MeshError::Pki(
            "ttl_days must be greater than 0".to_string(),
        ));
    }

    let uri_san = format_uri_san(hub_id, role, peer_id)?;

    let ca_key = KeyPair::from_pem(&ca.ca_key_pem)
        .map_err(|e| MeshError::Pki(format!("invalid CA private key PEM: {e}")))?;
    let ca_params = CertificateParams::from_ca_cert_pem(&ca.ca_pem)
        .map_err(|e| MeshError::Pki(format!("invalid CA cert PEM: {e}")))?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| MeshError::Pki(format!("failed to reconstruct CA cert: {e}")))?;

    let leaf_key = KeyPair::generate_for(&PKCS_ED25519)
        .map_err(|e| MeshError::Pki(format!("failed to generate leaf key: {e}")))?;

    let mut params = CertificateParams::default();
    params.is_ca = IsCa::NoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let ia5_uri = Ia5String::try_from(uri_san.clone())
        .map_err(|e| MeshError::Pki(format!("invalid IA5 URI SAN '{uri_san}': {e}")))?;
    params.subject_alt_names = vec![SanType::URI(ia5_uri)];

    let mut dn = DistinguishedName::new();
    let cn = match role {
        CertRole::Hub => format!("{hub_id}-hub"),
        CertRole::Peer => peer_id.unwrap_or("peer").to_string(),
    };
    dn.push(DnType::CommonName, cn);
    if let Some(sp) = sponsor {
        dn.push(DnType::OrganizationName, sp);
    }
    params.distinguished_name = dn;

    let now = Utc::now();
    let expires_at = now + Duration::days(i64::from(ttl_days));
    params.not_before = to_time_offset(now - Duration::minutes(5))?;
    params.not_after = to_time_offset(expires_at)?;
    params.serial_number = Some(random_serial());

    let cert = params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .map_err(|e| MeshError::Pki(format!("failed to sign leaf cert: {e}")))?;

    let cert_pem = cert.pem();
    let key_pem = leaf_key.serialize_pem();
    let identity = extract_peer_identity(cert.der().as_ref())?;

    let bundle = IdentityBundle {
        hub_id: hub_id.to_string(),
        role,
        peer_id: peer_id.map(str::to_string),
        ca_pem: ca.ca_pem.clone(),
        cert_pem: cert_pem.clone(),
        key_pem: key_pem.clone(),
        tracker_url: tracker_url.map(str::to_string),
    };

    Ok(IssuedCert {
        cert_pem,
        key_pem,
        serial_hex: identity.serial_hex,
        uri_san,
        expires_at,
        bundle,
    })
}

/// Extracts and validates `PeerIdentity` from a DER-encoded X.509 certificate.
pub fn extract_peer_identity(cert_der: &[u8]) -> Result<PeerIdentity> {
    let (_, cert) = X509Certificate::from_der(cert_der)
        .map_err(|e| MeshError::Pki(format!("failed to parse X.509 DER: {e}")))?;

    let serial_hex = hex::encode(cert.raw_serial());

    let mut found: Option<String> = None;
    for ext in cert.extensions() {
        if let ParsedExtension::SubjectAlternativeName(san) = ext.parsed_extension() {
            for name in &san.general_names {
                if let GeneralName::URI(uri) = name {
                    if uri.starts_with(URI_SAN_PREFIX) {
                        if found.is_some() {
                            return Err(MeshError::Pki(
                                "certificate contains multiple agent-mesh URI SANs".to_string(),
                            ));
                        }
                        found = Some((*uri).to_string());
                    }
                }
            }
        }
    }

    let uri_san = found.ok_or_else(|| {
        MeshError::Pki("certificate does not contain an agent-mesh URI SAN".to_string())
    })?;
    let (hub_id, role, peer_id) = parse_uri_san(&uri_san)?;

    Ok(PeerIdentity {
        hub_id,
        role,
        peer_id,
        serial_hex,
        uri_san,
    })
}

fn ca_signing_key(ca_key_pem: &str) -> Result<SigningKey> {
    let mut reader = std::io::BufReader::new(ca_key_pem.as_bytes());
    let key_der = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| MeshError::Pki(format!("failed to read CA private key PEM: {e}")))?
        .ok_or_else(|| MeshError::Pki("no private key found in CA key PEM".to_string()))?;
    SigningKey::from_pkcs8_der(key_der.secret_der())
        .map_err(|e| MeshError::Pki(format!("invalid Ed25519 PKCS#8 CA key: {e}")))
}

fn ca_verifying_key(ca_pem: &str) -> Result<VerifyingKey> {
    let mut reader = std::io::BufReader::new(ca_pem.as_bytes());
    let cert_der = rustls_pemfile::certs(&mut reader)
        .next()
        .ok_or_else(|| MeshError::Pki("no certificate found in CA PEM".to_string()))?
        .map_err(|e| MeshError::Pki(format!("failed to parse CA PEM: {e}")))?;

    let (_, cert) = X509Certificate::from_der(cert_der.as_ref())
        .map_err(|e| MeshError::Pki(format!("failed to parse CA X.509 DER: {e}")))?;

    let spki_bytes = cert.public_key().subject_public_key.data.as_ref();
    let key_array: [u8; 32] = spki_bytes
        .try_into()
        .map_err(|_| MeshError::Pki("CA public key is not a 32-byte Ed25519 key".to_string()))?;
    VerifyingKey::from_bytes(&key_array)
        .map_err(|e| MeshError::Pki(format!("invalid Ed25519 CA public key: {e}")))
}

fn random_serial() -> SerialNumber {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    // Keep ASN.1 INTEGER positive and non-zero.
    bytes[0] &= 0x7f;
    bytes[0] |= 0x01;
    SerialNumber::from_slice(&bytes)
}

fn to_time_offset(dt: DateTime<Utc>) -> Result<time::OffsetDateTime> {
    time::OffsetDateTime::from_unix_timestamp(dt.timestamp())
        .map_err(|e| MeshError::Pki(format!("invalid timestamp: {e}")))
}
