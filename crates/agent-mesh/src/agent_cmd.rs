use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use mesh_core::{LocalIpcRequest, LocalIpcResponse, PeerConfig};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use uuid::Uuid;

use crate::output::CliOutcome;

/// Resolves the caller identity bundle path when `--identity` / `AGENT_MESH_IDENTITY` is omitted:
/// 1) Explicit `--identity` / `AGENT_MESH_IDENTITY`
/// 2) `~/.config/agent-mesh/bundles/*-caller.toml` (if unique)
/// 3) `~/.config/agent-mesh/peer.toml` -> `identity_file`
/// 4) Single non-`tracker.toml` bundle in `~/.config/agent-mesh/bundles/*.toml`
pub fn resolve_identity_path(flag: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = flag {
        return Ok(p.to_path_buf());
    }

    let cfg_dir = dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("agent-mesh");
    let bundles_dir = cfg_dir.join("bundles");

    if bundles_dir.is_dir() {
        let mut callers = Vec::new();
        let mut peers = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&bundles_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("toml") {
                    let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if name != "tracker.toml" {
                        if name.ends_with("-caller.toml") || name == "caller.toml" {
                            callers.push(p.clone());
                        }
                        peers.push(p);
                    }
                }
            }
        }
        if callers.len() == 1 {
            return Ok(callers.remove(0));
        }
        let peer_toml = cfg_dir.join("peer.toml");
        if peer_toml.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&peer_toml) {
                if let Ok(pc) = toml::from_str::<PeerConfig>(&raw) {
                    if pc.identity_file.exists() {
                        return Ok(pc.identity_file);
                    }
                }
            }
        }
        if peers.len() == 1 {
            return Ok(peers.remove(0));
        }
    }

    bail!(
        "could not auto-resolve identity bundle; pass --identity <path>, set AGENT_MESH_IDENTITY, or run `agent-mesh setup node`"
    )
}

/// Resolves the local peer Unix socket (`<state_dir>/local.sock`).
pub fn resolve_local_socket(flag: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = flag {
        return Ok(p.to_path_buf());
    }

    let cfg_dir = dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("agent-mesh");
    let peer_toml = cfg_dir.join("peer.toml");
    if peer_toml.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&peer_toml) {
            if let Ok(pc) = toml::from_str::<PeerConfig>(&raw) {
                let sock = pc
                    .local_socket
                    .unwrap_or_else(|| pc.state_dir.join("local.sock"));
                if sock.exists() {
                    return Ok(sock);
                }
            }
        }
    }

    let state_base = dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("agent-mesh");
    if state_base.is_dir() {
        if let Ok(rd) = std::fs::read_dir(&state_base) {
            let mut found = Vec::new();
            for entry in rd.flatten() {
                let sock = entry.path().join("local.sock");
                if sock.exists() {
                    found.push(sock);
                }
            }
            if found.len() == 1 {
                return Ok(found.remove(0));
            }
        }
    }

    bail!(
        "could not find running local peer socket (local.sock); start `agent-mesh peer serve` or pass --socket"
    )
}

async fn send_ipc(socket_path: &Path, req: &LocalIpcRequest) -> Result<LocalIpcResponse> {
    let stream = UnixStream::connect(socket_path).await.with_context(|| {
        format!(
            "failed to connect to local peer socket {}",
            socket_path.display()
        )
    })?;
    let (read_half, mut write_half) = stream.into_split();
    let mut json = serde_json::to_string(req)?;
    json.push('\n');
    write_half.write_all(json.as_bytes()).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        bail!("local peer socket closed before replying");
    }
    let resp: LocalIpcResponse = serde_json::from_str(line.trim())
        .context("failed parsing response from local peer socket")?;
    Ok(resp)
}

pub async fn handle_agent_listen(
    skill_id: &str,
    name: Option<&str>,
    description: &str,
    tags: &[String],
    timeout_secs: Option<u64>,
    socket_flag: Option<&Path>,
) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    let agent_id = name.unwrap_or(skill_id).to_string();
    let req = LocalIpcRequest::Listen {
        agent_id,
        skill_id: skill_id.to_string(),
        description: description.to_string(),
        tags: tags.to_vec(),
        timeout_secs,
    };

    match send_ipc(&sock, &req).await? {
        LocalIpcResponse::TaskAssigned {
            task_id,
            skill_id,
            agent_id,
            caller_peer_id,
            caller_agent_id,
            prompt,
            is_resume,
            in_dir,
            out_dir,
            attachments,
            trace_env,
        } => {
            let json = serde_json::to_string_pretty(&serde_json::json!({
                "status": "task_assigned",
                "task_id": task_id,
                "skill_id": skill_id,
                "agent_id": agent_id,
                "caller_peer_id": caller_peer_id,
                "caller_agent_id": caller_agent_id,
                "prompt": prompt,
                "is_resume": is_resume,
                "in_dir": in_dir,
                "out_dir": out_dir,
                "attachments": attachments,
                "trace_env": trace_env,
            }))?;
            Ok(CliOutcome::ok(json))
        }
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}

pub async fn handle_agent_respond(
    task: &str,
    output: &str,
    socket_flag: Option<&Path>,
) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    let task_id = Uuid::parse_str(task).with_context(|| format!("invalid task UUID: {task}"))?;
    match send_ipc(
        &sock,
        &LocalIpcRequest::Respond {
            task_id,
            output: output.to_string(),
        },
    )
    .await?
    {
        LocalIpcResponse::Ok { message } => Ok(CliOutcome::ok(serde_json::to_string_pretty(
            &serde_json::json!({
                "status": "ok",
                "task_id": task_id,
                "message": message,
            }),
        )?)),
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}

pub async fn handle_agent_ask(
    task: &str,
    question: &str,
    socket_flag: Option<&Path>,
) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    let task_id = Uuid::parse_str(task).with_context(|| format!("invalid task UUID: {task}"))?;
    match send_ipc(
        &sock,
        &LocalIpcRequest::Ask {
            task_id,
            question: question.to_string(),
        },
    )
    .await?
    {
        LocalIpcResponse::Ok { message } => Ok(CliOutcome::ok(serde_json::to_string_pretty(
            &serde_json::json!({
                "status": "ok",
                "task_id": task_id,
                "message": message,
            }),
        )?)),
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}

pub async fn handle_agent_fail(
    task: &str,
    message: &str,
    socket_flag: Option<&Path>,
) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    let task_id = Uuid::parse_str(task).with_context(|| format!("invalid task UUID: {task}"))?;
    match send_ipc(
        &sock,
        &LocalIpcRequest::Fail {
            task_id,
            message: message.to_string(),
        },
    )
    .await?
    {
        LocalIpcResponse::Ok { message } => Ok(CliOutcome::ok(serde_json::to_string_pretty(
            &serde_json::json!({
                "status": "ok",
                "task_id": task_id,
                "message": message,
            }),
        )?)),
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}

pub async fn handle_agent_unregister(
    skill_id: &str,
    name: Option<&str>,
    socket_flag: Option<&Path>,
) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    let agent_id = name.unwrap_or(skill_id).to_string();
    match send_ipc(
        &sock,
        &LocalIpcRequest::Unregister {
            agent_id,
            skill_id: skill_id.to_string(),
        },
    )
    .await?
    {
        LocalIpcResponse::Ok { message } => Ok(CliOutcome::ok(serde_json::to_string_pretty(
            &serde_json::json!({
                "status": "ok",
                "message": message,
            }),
        )?)),
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}

pub async fn handle_agent_list(socket_flag: Option<&Path>, json: bool) -> Result<CliOutcome> {
    let sock = resolve_local_socket(socket_flag)?;
    match send_ipc(&sock, &LocalIpcRequest::ListAgents).await? {
        LocalIpcResponse::Agents { agents } => {
            if json {
                Ok(CliOutcome::ok(serde_json::to_string_pretty(&agents)?))
            } else if agents.is_empty() {
                Ok(CliOutcome::ok("No live agents registered.\n".to_string()))
            } else {
                let mut out = String::new();
                for a in &agents {
                    let aid = a.agent_id.as_deref().unwrap_or(&a.skill_id);
                    out.push_str(&format!(
                        "- {} (skill={}, mode={:?})  {}\n",
                        aid, a.skill_id, a.mode, a.description
                    ));
                }
                Ok(CliOutcome::ok(out))
            }
        }
        LocalIpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from local peer: {other:?}"),
    }
}
