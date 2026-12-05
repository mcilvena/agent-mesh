use thiserror::Error;

/// Core error type for `mesh-core` operations.
#[derive(Debug, Error)]
pub enum MeshError {
    #[error("PKI error: {0}")]
    Pki(String),

    #[error("CRL error: {0}")]
    Crl(String),

    #[error("CRL sequence {incoming} is not newer than current sequence {current}")]
    CrlReplay { incoming: u64, current: u64 },

    #[error("CRL signature verification failed: {0}")]
    CrlSignature(String),

    #[error("TLS configuration error: {0}")]
    Tls(String),

    #[error("identity bundle error: {0}")]
    Identity(String),

    #[error("guardrail violation ({code:?}): {message}")]
    Guardrail {
        code: crate::protocol::ErrorCode,
        message: String,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("TOML serialization error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("TOML deserialization error: {0}")]
    TomlDe(#[from] toml::de::Error),
}

pub type Result<T> = std::result::Result<T, MeshError>;
