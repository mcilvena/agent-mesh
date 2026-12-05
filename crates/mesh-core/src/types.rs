use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::ErrorCode;

pub const DEFAULT_MAX_DEPTH: u32 = 3;
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_MAX_ARTEFACT_BYTES: u64 = 50 * 1024 * 1024;
pub const PROTOCOL_WS_V1: &str = "ws-v1";

/// Role of an X.509 identity within a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CertRole {
    Peer,
    Hub,
}

/// Verified cryptographic identity extracted from an mTLS peer certificate.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PeerIdentity {
    pub hub_id: String,
    pub role: CertRole,
    pub peer_id: Option<String>,
    pub serial_hex: String,
    pub uri_san: String,
}

impl PeerIdentity {
    /// Returns the hub-qualified peer identifier `<hub_id>/<peer_id>` when `role == Peer`.
    pub fn qualified_id(&self) -> Option<String> {
        self.peer_id
            .as_ref()
            .map(|pid| format!("{}/{}", self.hub_id, pid))
    }
}

/// Live availability status advertised by an executing peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PeerStatus {
    #[default]
    Idle,
    Busy,
    Draining,
}

/// Execution mode of a declared skill (`on-demand` default; `live` for running sessions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SkillMode {
    #[default]
    OnDemand,
    Live,
}

/// Visibility scope of a declared skill (`internal` default; `external` reserved for v2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SkillVisibility {
    #[default]
    Internal,
    External,
}

fn default_protocol() -> String {
    PROTOCOL_WS_V1.to_string()
}

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn default_max_artefact_bytes() -> u64 {
    DEFAULT_MAX_ARTEFACT_BYTES
}

fn default_max_depth() -> u32 {
    DEFAULT_MAX_DEPTH
}

/// A2A-aligned capability manifest advertised by an executing peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCard {
    pub peer_id: String,
    pub endpoint: String,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub skills: Vec<SkillDeclaration>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub max_concurrency: u32,
    #[serde(default)]
    pub active_tasks: u32,
    #[serde(default)]
    pub status: PeerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<DateTime<Utc>>,
}

impl PeerCard {
    /// Number of free execution slots available on this peer.
    pub fn spare_slots(&self) -> u32 {
        self.max_concurrency.saturating_sub(self.active_tasks)
    }
}

/// Named skill advertised by a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDeclaration {
    pub skill_id: String,
    pub description: String,
    pub driver_type: String,
    #[serde(default)]
    pub visibility: SkillVisibility,
    #[serde(default)]
    pub mode: SkillMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_max_artefact_bytes")]
    pub max_artefact_bytes: u64,
}

/// Lifecycle state of a delegated task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    Submitted,
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
    RejectedBusy,
}

impl TaskState {
    /// Returns `true` if this state is terminal and no further transitions are valid.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::RejectedBusy
        )
    }
}

/// Mandatory propagation envelope bounding delegation loops, depth, and runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEnvelope {
    pub trace_id: String,
    #[serde(default)]
    pub call_chain: Vec<String>,
    #[serde(default = "default_max_depth")]
    pub max_depth: u32,
    pub deadline_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sponsor: Option<String>,
}

/// Direction of a task-scoped artefact transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtefactDirection {
    In,
    Out,
}

/// Full metadata record for a staged or generated artefact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtefactMeta {
    pub name: String,
    pub direction: ArtefactDirection,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

/// Compact artefact reference exchanged in `ws-v1` messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtefactRef {
    pub name: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

/// Structured local JSONL audit record written by `peerd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub task_id: Uuid,
    pub trace_id: String,
    pub caller_peer_id: String,
    pub skill_id: String,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub artefacts: Vec<ArtefactMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Prompt-blind task lifecycle telemetry event forwarded from peers to the tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTelemetryEvent {
    pub timestamp: DateTime<Utc>,
    pub task_id: Uuid,
    pub trace_id: String,
    #[serde(default)]
    pub call_chain: Vec<String>,
    pub caller_peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_agent_id: Option<String>,
    pub target_peer_id: String,
    pub target_agent_id: String,
    pub skill_id: String,
    #[serde(default)]
    pub mode: SkillMode,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ErrorCode>,
}
