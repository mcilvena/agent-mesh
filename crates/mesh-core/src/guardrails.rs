use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use crate::error::{MeshError, Result};
use crate::protocol::ErrorCode;
use crate::types::{TraceEnvelope, DEFAULT_MAX_DEPTH};

pub const ENV_TRACE_ID: &str = "AGENT_MESH_TRACE_ID";
pub const ENV_CALL_CHAIN: &str = "AGENT_MESH_CALL_CHAIN";
pub const ENV_MAX_DEPTH: &str = "AGENT_MESH_MAX_DEPTH";
pub const ENV_DEADLINE_AT: &str = "AGENT_MESH_DEADLINE_AT";
pub const ENV_AGENT_ID: &str = "AGENT_MESH_AGENT_ID";

/// Formats a hop identifier as `<hub_id>/<peer_id>/<agent_id>` when `agent_id` is present,
/// or `<hub_id>/<peer_id>` otherwise.
pub fn format_hop_id(hub_id: &str, peer_id: &str, agent_id: Option<&str>) -> String {
    match agent_id.map(str::trim).filter(|a| !a.is_empty()) {
        Some(agent) => format!("{hub_id}/{peer_id}/{agent}"),
        None => format!("{hub_id}/{peer_id}"),
    }
}

/// Validates `TraceEnvelope` against loop, max-depth, and deadline invariants.
pub fn validate_trace_envelope(
    trace: &TraceEnvelope,
    hub_id: &str,
    self_peer_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    validate_trace_envelope_for_agent(trace, hub_id, self_peer_id, None, now)
}

/// Validates `TraceEnvelope` against agent-scoped loop, max-depth, and deadline invariants.
pub fn validate_trace_envelope_for_agent(
    trace: &TraceEnvelope,
    hub_id: &str,
    self_peer_id: &str,
    target_agent_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    let self_qualified = format_hop_id(hub_id, self_peer_id, target_agent_id);
    let peer_qualified = format_hop_id(hub_id, self_peer_id, None);
    if trace
        .call_chain
        .iter()
        .any(|entry| entry == &self_qualified || entry == &peer_qualified)
    {
        return Err(MeshError::Guardrail {
            code: ErrorCode::LoopDetected,
            message: format!(
                "delegation loop detected: '{self_qualified}' already in call_chain {:?}",
                trace.call_chain
            ),
        });
    }

    if trace.call_chain.len() >= trace.max_depth as usize {
        return Err(MeshError::Guardrail {
            code: ErrorCode::MaxDepthExceeded,
            message: format!(
                "call_chain length {} reached max_depth {}",
                trace.call_chain.len(),
                trace.max_depth
            ),
        });
    }

    if now >= trace.deadline_at {
        return Err(MeshError::Guardrail {
            code: ErrorCode::DeadlineExpired,
            message: format!(
                "task deadline {} has already expired (now: {})",
                trace.deadline_at.to_rfc3339(),
                now.to_rfc3339()
            ),
        });
    }

    Ok(())
}

/// Returns the environment variables to inject into a spawned child harness subprocess.
///
/// Appends `<hub_id>/<append_peer_id>` to `call_chain` if not already present so
/// downstream delegations carry the verified hop.
pub fn child_trace_env(
    trace: &TraceEnvelope,
    hub_id: &str,
    append_peer_id: &str,
) -> Vec<(String, String)> {
    child_trace_env_for_agent(trace, hub_id, append_peer_id, None)
}

/// Returns the environment variables to inject into a spawned child or live agent session,
/// appending `<hub_id>/<append_peer_id>/<append_agent_id>` when `append_agent_id` is set.
pub fn child_trace_env_for_agent(
    trace: &TraceEnvelope,
    hub_id: &str,
    append_peer_id: &str,
    append_agent_id: Option<&str>,
) -> Vec<(String, String)> {
    let mut chain = trace.call_chain.clone();
    let hop = format_hop_id(hub_id, append_peer_id, append_agent_id);
    if !chain.iter().any(|entry| entry == &hop) {
        chain.push(hop);
    }

    let mut envs = vec![
        (ENV_TRACE_ID.to_string(), trace.trace_id.clone()),
        (ENV_CALL_CHAIN.to_string(), chain.join(",")),
        (ENV_MAX_DEPTH.to_string(), trace.max_depth.to_string()),
        (ENV_DEADLINE_AT.to_string(), trace.deadline_at.to_rfc3339()),
    ];
    if let Some(agent) = append_agent_id.map(str::trim).filter(|a| !a.is_empty()) {
        envs.push((ENV_AGENT_ID.to_string(), agent.to_string()));
    }
    envs
}

/// Reads an inherited `TraceEnvelope` from `AGENT_MESH_*` environment variables, if present.
pub fn trace_from_env() -> Option<TraceEnvelope> {
    let trace_id = std::env::var(ENV_TRACE_ID).ok()?;
    let call_chain = std::env::var(ENV_CALL_CHAIN)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let max_depth = std::env::var(ENV_MAX_DEPTH)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(DEFAULT_MAX_DEPTH);
    let deadline_at = std::env::var(ENV_DEADLINE_AT)
        .ok()
        .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
        .map(|dt| dt.with_timezone(&Utc))?;

    Some(TraceEnvelope {
        trace_id,
        call_chain,
        max_depth,
        deadline_at,
        sponsor: None,
    })
}

/// Constructs a `TraceEnvelope` for an outbound delegation, inheriting from `parent` if present
/// and ensuring `<hub_id>/<self_peer_id>` is in `call_chain`.
pub fn build_outbound_trace(
    parent: Option<&TraceEnvelope>,
    hub_id: &str,
    self_peer_id: &str,
    default_ttl_secs: u64,
    sponsor: Option<String>,
) -> TraceEnvelope {
    build_outbound_trace_for_agent(
        parent,
        hub_id,
        self_peer_id,
        None,
        default_ttl_secs,
        sponsor,
    )
}

/// Constructs an agent-scoped `TraceEnvelope` for an outbound delegation, inheriting from
/// `parent` if present and ensuring `<hub_id>/<self_peer_id>/<self_agent_id>` is in `call_chain`.
pub fn build_outbound_trace_for_agent(
    parent: Option<&TraceEnvelope>,
    hub_id: &str,
    self_peer_id: &str,
    self_agent_id: Option<&str>,
    default_ttl_secs: u64,
    sponsor: Option<String>,
) -> TraceEnvelope {
    let self_qualified = format_hop_id(hub_id, self_peer_id, self_agent_id);
    match parent {
        Some(p) => {
            let mut chain = p.call_chain.clone();
            if !chain.iter().any(|entry| entry == &self_qualified) {
                chain.push(self_qualified);
            }
            TraceEnvelope {
                trace_id: p.trace_id.clone(),
                call_chain: chain,
                max_depth: p.max_depth,
                deadline_at: p.deadline_at,
                sponsor: sponsor.or_else(|| p.sponsor.clone()),
            }
        }
        None => TraceEnvelope {
            trace_id: Uuid::new_v4().to_string(),
            call_chain: vec![self_qualified],
            max_depth: DEFAULT_MAX_DEPTH,
            deadline_at: Utc::now() + Duration::seconds(default_ttl_secs as i64),
            sponsor,
        },
    }
}
