use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::pki::SignedCrl;
use crate::types::{
    ArtefactRef, PeerCard, PeerStatus, SkillDeclaration, TaskState, TaskTelemetryEvent,
    TraceEnvelope,
};

/// Control-plane WebSocket messages (`wss://<tracker>/v1/control`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ControlMessage {
    Register {
        card: PeerCard,
        crl_sequence: u64,
    },
    LoadUpdate {
        active_tasks: u32,
        status: PeerStatus,
    },
    CrlUpdate {
        crl: SignedCrl,
    },
    TaskEvent {
        event: TaskTelemetryEvent,
    },
}

/// Stream identifier for `TASK_LOG` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStream {
    Stdout,
    Stderr,
}

/// Peer data-plane WebSocket messages (`wss://<peer>/v1/ws`, `ws-v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PeerWsMessage {
    // Caller -> Peer
    TaskSubmit {
        task_id: Uuid,
        skill_id: String,
        prompt: String,
        trace: TraceEnvelope,
        #[serde(default)]
        attachments: Vec<ArtefactRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_agent_id: Option<String>,
    },
    TaskInput {
        task_id: Uuid,
        input: String,
        #[serde(default)]
        attachments: Vec<ArtefactRef>,
    },
    TaskCancel {
        task_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },

    // Peer -> Caller
    TaskStatus {
        task_id: Uuid,
        state: TaskState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default)]
        artifacts: Vec<ArtefactRef>,
    },
    TaskLog {
        task_id: Uuid,
        stream: LogStream,
        chunk: String,
    },
    TaskArtifactReady {
        task_id: Uuid,
        artifact: ArtefactRef,
    },
    TaskError {
        task_id: Uuid,
        code: ErrorCode,
        message: String,
    },
}

/// Canonical error codes returned in `TASK_ERROR` and CLI diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    RejectedBusy,
    LoopDetected,
    MaxDepthExceeded,
    DeadlineExpired,
    UnknownSkill,
    InvalidState,
    DriverError,
    Unauthorized,
    InternalError,
}

/// Query parameters for `GET /v1/peers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeersQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default)]
    pub tag: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub include_busy: Option<bool>,
}

/// Response payload for `GET /v1/cluster`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterStatus {
    pub hub_id: String,
    pub crl_sequence: u64,
    pub uptime_secs: u64,
    pub peers: Vec<PeerCard>,
}

/// Line-delimited JSON requests sent by local agent sessions over `<state_dir>/local.sock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LocalIpcRequest {
    Listen {
        agent_id: String,
        skill_id: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    Respond {
        task_id: Uuid,
        output: String,
    },
    Ask {
        task_id: Uuid,
        question: String,
    },
    Fail {
        task_id: Uuid,
        message: String,
    },
    Unregister {
        agent_id: String,
        skill_id: String,
    },
    ListAgents,
}

/// Line-delimited JSON responses returned by `peer serve` over `<state_dir>/local.sock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LocalIpcResponse {
    TaskAssigned {
        task_id: Uuid,
        skill_id: String,
        agent_id: String,
        caller_peer_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_agent_id: Option<String>,
        prompt: String,
        #[serde(default)]
        is_resume: bool,
        in_dir: String,
        out_dir: String,
        #[serde(default)]
        attachments: Vec<ArtefactRef>,
        #[serde(default)]
        trace_env: BTreeMap<String, String>,
    },
    Ok {
        message: String,
    },
    Agents {
        agents: Vec<SkillDeclaration>,
    },
    Error {
        message: String,
    },
}
