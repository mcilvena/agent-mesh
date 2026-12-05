use std::path::PathBuf;

use serde::Serialize;

use mesh_core::{ClusterStatus, ErrorCode, PeerCard, SkillMode};

/// Outcome of a CLI command that controls process exit code.
#[derive(Debug, Clone)]
pub struct CliOutcome {
    pub exit_code: i32,
    pub stdout: String,
}

impl CliOutcome {
    pub fn ok(stdout: String) -> Self {
        Self {
            exit_code: 0,
            stdout,
        }
    }

    pub fn with_code(exit_code: i32, stdout: String) -> Self {
        Self { exit_code, stdout }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadedArtefact {
    pub name: String,
    pub local_path: PathBuf,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompletedOutput {
    pub status: &'static str,
    pub task_id: String,
    pub peer_id: String,
    pub trace_id: String,
    pub output: String,
    pub artifacts: Vec<DownloadedArtefact>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InputRequiredOutput {
    pub status: &'static str,
    pub task_id: String,
    pub peer_id: String,
    pub endpoint: String,
    pub question: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CancelledOutput {
    pub status: &'static str,
    pub task_id: String,
    pub peer_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorOutput {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub error_code: String,
    pub message: String,
}

pub fn error_code_str(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::RejectedBusy => "REJECTED_BUSY",
        ErrorCode::LoopDetected => "LOOP_DETECTED",
        ErrorCode::MaxDepthExceeded => "MAX_DEPTH_EXCEEDED",
        ErrorCode::DeadlineExpired => "DEADLINE_EXPIRED",
        ErrorCode::UnknownSkill => "UNKNOWN_SKILL",
        ErrorCode::InvalidState => "INVALID_STATE",
        ErrorCode::DriverError => "DRIVER_ERROR",
        ErrorCode::Unauthorized => "UNAUTHORIZED",
        ErrorCode::InternalError => "INTERNAL_ERROR",
    }
}

pub fn format_cluster_status_human(status: &ClusterStatus) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Hub: {}  CRL sequence: {}  Uptime: {}s  Peers: {}\n",
        status.hub_id,
        status.crl_sequence,
        status.uptime_secs,
        status.peers.len()
    ));
    if status.peers.is_empty() {
        out.push_str("  (no peers connected)\n");
        return out;
    }
    for peer in &status.peers {
        let skills: Vec<String> = peer
            .skills
            .iter()
            .map(|s| match s.mode {
                SkillMode::Live => format!("{}(live)", s.skill_id),
                SkillMode::OnDemand => s.skill_id.clone(),
            })
            .collect();
        out.push_str(&format!(
            "  - {}  status={:?}  load={}/{}  endpoint={}  skills=[{}]  tags=[{}]\n",
            peer.peer_id,
            peer.status,
            peer.active_tasks,
            peer.max_concurrency,
            peer.endpoint,
            skills.join(","),
            peer.tags.join(",")
        ));
    }
    out
}

pub fn format_peers_human(peers: &[PeerCard]) -> String {
    if peers.is_empty() {
        return "No matching peers found.\n".to_string();
    }
    let mut out = String::new();
    for peer in peers {
        let skills: Vec<String> = peer
            .skills
            .iter()
            .map(|s| match s.mode {
                SkillMode::Live => format!("{}(live)", s.skill_id),
                SkillMode::OnDemand => s.skill_id.clone(),
            })
            .collect();
        out.push_str(&format!(
            "{}  status={:?}  slots={}/{}  endpoint={}  skills=[{}]  tags=[{}]\n",
            peer.peer_id,
            peer.status,
            peer.active_tasks,
            peer.max_concurrency,
            peer.endpoint,
            skills.join(","),
            peer.tags.join(",")
        ));
    }
    out
}
