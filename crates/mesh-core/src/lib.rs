//! Core domain types, wire protocol, PKI/CRL, TLS 1.3 mTLS verifiers, and guardrails
//! for Agent Mesh.

pub mod config;
pub mod error;
pub mod guardrails;
pub mod pki;
pub mod protocol;
pub mod tls;
pub mod types;

pub use config::{DriverConfig, IdentityBundle, PeerConfig, SkillConfig, TrackerConfig};
pub use error::{MeshError, Result};
pub use guardrails::{
    build_outbound_trace, build_outbound_trace_for_agent, child_trace_env,
    child_trace_env_for_agent, format_hop_id, trace_from_env, validate_trace_envelope,
    validate_trace_envelope_for_agent, ENV_AGENT_ID, ENV_CALL_CHAIN, ENV_DEADLINE_AT,
    ENV_MAX_DEPTH, ENV_TRACE_ID,
};
pub use pki::{
    ca_init, cert_issue, extract_peer_identity, format_uri_san, parse_uri_san, ClusterCa, CrlEntry,
    CrlStore, IssuedCert, SignedCrl, DEFAULT_CERT_TTL_DAYS,
};
pub use protocol::{
    ClusterStatus, ControlMessage, ErrorCode, LocalIpcRequest, LocalIpcResponse, LogStream,
    PeerWsMessage, PeersQuery,
};
pub use tls::{
    build_client_config, build_server_config, peer_identity_from_certs, ExpectedServerIdentity,
    MeshClientCertVerifier, MeshServerCertVerifier,
};
pub use types::{
    ArtefactDirection, ArtefactMeta, ArtefactRef, AuditEvent, CertRole, PeerCard, PeerIdentity,
    PeerStatus, SkillDeclaration, SkillMode, SkillVisibility, TaskState, TaskTelemetryEvent,
    TraceEnvelope, DEFAULT_MAX_ARTEFACT_BYTES, DEFAULT_MAX_DEPTH, DEFAULT_TIMEOUT_SECS,
    PROTOCOL_WS_V1,
};
