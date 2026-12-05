use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MeshError, Result};
use crate::types::{
    CertRole, SkillDeclaration, SkillMode, SkillVisibility, DEFAULT_MAX_ARTEFACT_BYTES,
    DEFAULT_TIMEOUT_SECS,
};

fn default_input_timeout_secs() -> u64 {
    300
}

fn default_artefact_retention_secs() -> u64 {
    86_400
}

fn default_max_artefact_bytes() -> u64 {
    DEFAULT_MAX_ARTEFACT_BYTES
}

fn default_max_concurrency() -> u32 {
    1
}

fn default_ping_interval_secs() -> u64 {
    5
}

fn default_eviction_timeout_secs() -> u64 {
    15
}

fn default_skill_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn default_auto_discover_agents() -> bool {
    true
}

/// Self-contained `0600` TOML identity bundle distributed to a peer or tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityBundle {
    pub hub_id: String,
    pub role: CertRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub ca_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker_url: Option<String>,
}

impl IdentityBundle {
    /// Writes this bundle as TOML to `path`, enforcing `0600` permissions on Unix.
    pub fn save_toml(&self, path: &Path) -> Result<()> {
        let encoded = toml::to_string_pretty(self)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(encoded.as_bytes())?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, encoded)?;
        }
        Ok(())
    }

    /// Loads an `IdentityBundle` from `path`, rejecting overly permissive modes on Unix.
    pub fn load_toml(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(path)?;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(MeshError::Identity(format!(
                    "identity bundle {} has unsafe permissions {:04o}; expected 0600",
                    path.display(),
                    mode
                )));
            }
        }
        let raw = std::fs::read_to_string(path)?;
        let bundle: Self = toml::from_str(&raw)?;
        Ok(bundle)
    }
}

/// Configuration for the executing peer daemon (`agent-mesh peer serve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerConfig {
    pub identity_file: PathBuf,
    pub listen_addr: String,
    pub advertise_endpoint: String,
    pub state_dir: PathBuf,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: u32,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_input_timeout_secs")]
    pub input_timeout_secs: u64,
    #[serde(default = "default_artefact_retention_secs")]
    pub artefact_retention_secs: u64,
    #[serde(default = "default_max_artefact_bytes")]
    pub max_artefact_bytes: u64,
    #[serde(default = "default_auto_discover_agents")]
    pub auto_discover_agents: bool,
    #[serde(default)]
    pub agent_dirs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_socket: Option<PathBuf>,
    #[serde(default)]
    pub skills: Vec<SkillConfig>,
}

/// Local skill binding connecting a public `SkillDeclaration` to a headless driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillConfig {
    pub skill_id: String,
    pub description: String,
    #[serde(default)]
    pub visibility: SkillVisibility,
    #[serde(default = "default_skill_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_max_artefact_bytes")]
    pub max_artefact_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<PathBuf>,
    pub driver: DriverConfig,
}

impl SkillConfig {
    /// Projects this local skill configuration into a public `SkillDeclaration`.
    pub fn to_declaration(&self) -> SkillDeclaration {
        SkillDeclaration {
            skill_id: self.skill_id.clone(),
            description: self.description.clone(),
            driver_type: self.driver.driver_type().to_string(),
            visibility: self.visibility,
            mode: SkillMode::OnDemand,
            agent_id: Some(self.skill_id.clone()),
            timeout_secs: self.timeout_secs,
            max_artefact_bytes: self.max_artefact_bytes,
        }
    }
}

/// Headless CLI driver configuration for a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum DriverConfig {
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    ClaudeCode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default)]
        allowed_tools: Vec<String>,
        #[serde(default)]
        extra_args: Vec<String>,
    },
    Codex {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        extra_args: Vec<String>,
    },
    Antigravity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default)]
        extra_args: Vec<String>,
    },
}

impl DriverConfig {
    /// Returns the canonical string identifier for this driver variant.
    pub fn driver_type(&self) -> &'static str {
        match self {
            DriverConfig::Command { .. } => "command",
            DriverConfig::ClaudeCode { .. } => "claude-code",
            DriverConfig::Codex { .. } => "codex",
            DriverConfig::Antigravity { .. } => "antigravity",
        }
    }
}

/// Configuration for the control-plane tracker (`agent-mesh tracker serve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerConfig {
    pub listen_addr: String,
    pub identity_file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crl_path: Option<PathBuf>,
    #[serde(default = "default_ping_interval_secs")]
    pub ping_interval_secs: u64,
    #[serde(default = "default_eviction_timeout_secs")]
    pub eviction_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_listen_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_caller_identity: Option<PathBuf>,
}
