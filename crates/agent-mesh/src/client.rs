use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::Connector;
use uuid::Uuid;

use mesh_core::{
    build_client_config, build_outbound_trace_for_agent, trace_from_env, ArtefactMeta, ArtefactRef,
    ClusterStatus, CrlStore, ErrorCode, ExpectedServerIdentity, IdentityBundle, PeerCard,
    PeerWsMessage, SignedCrl, TaskState, PROTOCOL_WS_V1,
};

use crate::output::{
    error_code_str, format_cluster_status_human, format_peers_human, CancelledOutput, CliOutcome,
    CompletedOutput, DownloadedArtefact, ErrorOutput, InputRequiredOutput,
};

const EXIT_CODE_INPUT_REQUIRED: i32 = 20;

pub fn resolve_tracker_url<'a>(
    flag: Option<&'a str>,
    bundle: &'a IdentityBundle,
) -> Result<&'a str> {
    flag.or(bundle.tracker_url.as_deref()).ok_or_else(|| {
        anyhow::anyhow!("tracker URL not specified (pass --tracker or set tracker_url in bundle)")
    })
}

pub fn build_http_client(
    bundle: &IdentityBundle,
    crl_store: CrlStore,
    expected: ExpectedServerIdentity,
) -> Result<reqwest::Client> {
    let tls = build_client_config(bundle, crl_store, expected)
        .context("failed to build mTLS client config")?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .build()
        .context("failed to build HTTPS client")?;
    Ok(client)
}

async fn connect_peer_ws(
    bundle: &IdentityBundle,
    crl_store: CrlStore,
    peer_id: &str,
    endpoint: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    let tls = build_client_config(
        bundle,
        crl_store,
        ExpectedServerIdentity::Peer(peer_id.to_string()),
    )
    .context("failed to build mTLS WebSocket client config")?;
    let ws_url = endpoint_to_ws_url(endpoint)?;
    let connector = Connector::Rustls(tls);
    let (ws, _) =
        tokio_tungstenite::connect_async_tls_with_config(&ws_url, None, false, Some(connector))
            .await
            .with_context(|| format!("failed to connect mTLS WebSocket to {ws_url}"))?;
    Ok(ws)
}

fn endpoint_to_ws_url(endpoint: &str) -> Result<String> {
    let trimmed = endpoint.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        Ok(format!("wss://{rest}/v1/ws"))
    } else if let Some(rest) = trimmed.strip_prefix("wss://") {
        Ok(format!("wss://{rest}/v1/ws"))
    } else {
        bail!("unsupported peer endpoint scheme (expected https://): {endpoint}");
    }
}

fn empty_crl_store(bundle: &IdentityBundle) -> Result<CrlStore> {
    CrlStore::new(&bundle.ca_pem, &bundle.hub_id, None, None)
        .context("failed to initialize CrlStore")
}

async fn fetch_tracker_crl_store(bundle: &IdentityBundle, tracker_url: &str) -> CrlStore {
    let base = empty_crl_store(bundle).expect("empty CrlStore");
    let Ok(client) = build_http_client(bundle, base.clone(), ExpectedServerIdentity::Hub) else {
        return base;
    };
    let url = format!("{}/v1/crl", tracker_url.trim_end_matches('/'));
    if let Ok(resp) = client.get(&url).send().await {
        if resp.status().is_success() {
            if let Ok(crl) = resp.json::<SignedCrl>().await {
                let _ = base.apply_update(crl);
            }
        }
    }
    base
}

pub async fn handle_tracker_push_crl(
    identity_path: &Path,
    crl_path: &Path,
    tracker_flag: Option<&str>,
) -> Result<CliOutcome> {
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;
    let tracker_url = resolve_tracker_url(tracker_flag, &bundle)?;

    let raw = std::fs::read_to_string(crl_path)
        .with_context(|| format!("failed to read CRL {}", crl_path.display()))?;
    let crl: SignedCrl = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse CRL {}", crl_path.display()))?;
    crl.verify(&bundle.ca_pem, &bundle.hub_id)
        .context("CRL signature verification failed locally")?;

    let client = build_http_client(
        &bundle,
        empty_crl_store(&bundle)?,
        ExpectedServerIdentity::Hub,
    )?;
    let url = format!("{}/v1/crl", tracker_url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .json(&crl)
        .send()
        .await
        .with_context(|| format!("failed to POST CRL to {url}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("tracker rejected CRL ({status}): {body}");
    }

    let out = serde_json::to_string_pretty(&serde_json::json!({
        "status": "accepted",
        "hub_id": crl.hub_id,
        "sequence": crl.sequence,
        "tracker": tracker_url,
    }))?;
    Ok(CliOutcome::ok(out))
}

pub async fn handle_cluster_status(
    identity_path: &Path,
    tracker_flag: Option<&str>,
    json_out: bool,
) -> Result<CliOutcome> {
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;
    let tracker_url = resolve_tracker_url(tracker_flag, &bundle)?;
    let client = build_http_client(
        &bundle,
        empty_crl_store(&bundle)?,
        ExpectedServerIdentity::Hub,
    )?;

    let url = format!("{}/v1/cluster", tracker_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("failed to GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("GET /v1/cluster failed ({status}): {body}");
    }
    let status: ClusterStatus = resp.json().await.context("invalid /v1/cluster JSON")?;
    let rendered = if json_out {
        serde_json::to_string_pretty(&status)?
    } else {
        format_cluster_status_human(&status)
    };
    Ok(CliOutcome::ok(rendered))
}

pub async fn handle_discover(
    identity_path: &Path,
    skill: Option<&str>,
    tags: &[String],
    include_busy: bool,
    tracker_flag: Option<&str>,
    json_out: bool,
) -> Result<CliOutcome> {
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;
    let tracker_url = resolve_tracker_url(tracker_flag, &bundle)?;
    let client = build_http_client(
        &bundle,
        empty_crl_store(&bundle)?,
        ExpectedServerIdentity::Hub,
    )?;

    let peers = query_peers(&client, tracker_url, skill, tags, include_busy).await?;
    let rendered = if json_out {
        serde_json::to_string_pretty(&peers)?
    } else {
        format_peers_human(&peers)
    };
    Ok(CliOutcome::ok(rendered))
}

async fn query_peers(
    client: &reqwest::Client,
    tracker_url: &str,
    skill: Option<&str>,
    tags: &[String],
    include_busy: bool,
) -> Result<Vec<PeerCard>> {
    let url = format!("{}/v1/peers", tracker_url.trim_end_matches('/'));
    let mut query: Vec<(&str, String)> = vec![("protocol", PROTOCOL_WS_V1.to_string())];
    if let Some(sk) = skill {
        query.push(("skill", sk.to_string()));
    }
    for tag in tags {
        query.push(("tag", tag.clone()));
    }
    if include_busy {
        query.push(("include_busy", "true".to_string()));
    }

    let resp = client
        .get(&url)
        .query(&query)
        .send()
        .await
        .with_context(|| format!("failed to GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("GET /v1/peers failed ({status}): {body}");
    }
    resp.json::<Vec<PeerCard>>()
        .await
        .context("invalid /v1/peers JSON")
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_delegate(
    identity_path: &Path,
    skill_id: &str,
    caller_agent_id: Option<&str>,
    target_peer: Option<&str>,
    attach: &[PathBuf],
    timeout_str: &str,
    out_dir: Option<&Path>,
    tracker_flag: Option<&str>,
    prompt: &str,
) -> Result<CliOutcome> {
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;
    let self_peer_id = bundle
        .peer_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("caller identity bundle has no peer_id"))?;
    let tracker_url = resolve_tracker_url(tracker_flag, &bundle)?;
    let timeout_secs = parse_duration_secs(timeout_str)?;

    let parent_trace = trace_from_env();
    let trace = build_outbound_trace_for_agent(
        parent_trace.as_ref(),
        &bundle.hub_id,
        self_peer_id,
        caller_agent_id,
        timeout_secs,
        None,
    );

    let crl_store = fetch_tracker_crl_store(&bundle, tracker_url).await;
    let tracker_client =
        build_http_client(&bundle, crl_store.clone(), ExpectedServerIdentity::Hub)?;

    let include_busy = target_peer.is_some();
    let mut candidates = query_peers(
        &tracker_client,
        tracker_url,
        Some(skill_id),
        &[],
        include_busy,
    )
    .await?;
    if let Some(pid) = target_peer {
        candidates.retain(|p| p.peer_id == pid);
    }

    if candidates.is_empty() {
        let err = ErrorOutput {
            status: "failed",
            task_id: None,
            peer_id: target_peer.map(str::to_string),
            error_code: "NO_PEERS".to_string(),
            message: format!("no live peers available for skill '{skill_id}'"),
        };
        return Ok(CliOutcome::with_code(
            1,
            serde_json::to_string_pretty(&err)?,
        ));
    }

    let out_dir_path = out_dir.unwrap_or_else(|| Path::new("."));

    for candidate in &candidates {
        let task_id = Uuid::new_v4();
        let peer_http = build_http_client(
            &bundle,
            crl_store.clone(),
            ExpectedServerIdentity::Peer(candidate.peer_id.clone()),
        )?;

        let attachments =
            upload_attachments(&peer_http, &candidate.endpoint, task_id, attach).await?;

        let mut ws = match connect_peer_ws(
            &bundle,
            crl_store.clone(),
            &candidate.peer_id,
            &candidate.endpoint,
        )
        .await
        {
            Ok(ws) => ws,
            Err(e) => {
                tracing::warn!(peer = %candidate.peer_id, error = %e, "failed to connect to peer");
                continue;
            }
        };

        let submit = PeerWsMessage::TaskSubmit {
            task_id,
            skill_id: skill_id.to_string(),
            prompt: prompt.to_string(),
            trace: trace.clone(),
            attachments,
            caller_agent_id: caller_agent_id.map(str::to_string),
        };
        let payload = serde_json::to_string(&submit)?;
        ws.send(WsMessage::Text(payload.into()))
            .await
            .context("failed to send TASK_SUBMIT")?;

        match drive_task_ws(
            &mut ws,
            &peer_http,
            task_id,
            &candidate.peer_id,
            &candidate.endpoint,
            &trace.trace_id,
            out_dir_path,
            Duration::from_secs(timeout_secs),
        )
        .await?
        {
            WsOutcome::Busy => {
                let _ = ws.close(None).await;
                continue;
            }
            WsOutcome::Done(outcome) => return Ok(outcome),
        }
    }

    let err = ErrorOutput {
        status: "failed",
        task_id: None,
        peer_id: target_peer.map(str::to_string),
        error_code: "BUSY_EXHAUSTED".to_string(),
        message: format!(
            "all {} candidate peer(s) for skill '{skill_id}' returned REJECTED_BUSY or were unreachable",
            candidates.len()
        ),
    };
    Ok(CliOutcome::with_code(
        1,
        serde_json::to_string_pretty(&err)?,
    ))
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_reply(
    identity_path: &Path,
    peer_id: &str,
    task_id_str: &str,
    endpoint_flag: Option<&str>,
    attach: &[PathBuf],
    out_dir: Option<&Path>,
    tracker_flag: Option<&str>,
    answer: &str,
) -> Result<CliOutcome> {
    let task_id = Uuid::parse_str(task_id_str)
        .with_context(|| format!("invalid task UUID '{task_id_str}'"))?;
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;

    let (endpoint, crl_store) =
        resolve_peer_endpoint(&bundle, peer_id, endpoint_flag, tracker_flag).await?;

    let peer_http = build_http_client(
        &bundle,
        crl_store.clone(),
        ExpectedServerIdentity::Peer(peer_id.to_string()),
    )?;
    let attachments = upload_attachments(&peer_http, &endpoint, task_id, attach).await?;
    let mut ws = connect_peer_ws(&bundle, crl_store, peer_id, &endpoint).await?;

    let input_msg = PeerWsMessage::TaskInput {
        task_id,
        input: answer.to_string(),
        attachments,
    };
    ws.send(WsMessage::Text(serde_json::to_string(&input_msg)?.into()))
        .await
        .context("failed to send TASK_INPUT")?;

    let out_dir_path = out_dir.unwrap_or_else(|| Path::new("."));
    match drive_task_ws(
        &mut ws,
        &peer_http,
        task_id,
        peer_id,
        &endpoint,
        "",
        out_dir_path,
        Duration::from_secs(600),
    )
    .await?
    {
        WsOutcome::Busy => {
            let err = ErrorOutput {
                status: "failed",
                task_id: Some(task_id.to_string()),
                peer_id: Some(peer_id.to_string()),
                error_code: "REJECTED_BUSY".to_string(),
                message: "peer returned REJECTED_BUSY on reply".to_string(),
            };
            Ok(CliOutcome::with_code(
                1,
                serde_json::to_string_pretty(&err)?,
            ))
        }
        WsOutcome::Done(outcome) => Ok(outcome),
    }
}

pub async fn handle_cancel(
    identity_path: &Path,
    peer_id: &str,
    task_id_str: &str,
    endpoint_flag: Option<&str>,
    tracker_flag: Option<&str>,
    reason: Option<&str>,
) -> Result<CliOutcome> {
    let task_id = Uuid::parse_str(task_id_str)
        .with_context(|| format!("invalid task UUID '{task_id_str}'"))?;
    let bundle = IdentityBundle::load_toml(identity_path)
        .with_context(|| format!("failed to load identity {}", identity_path.display()))?;

    let (endpoint, crl_store) =
        resolve_peer_endpoint(&bundle, peer_id, endpoint_flag, tracker_flag).await?;
    let mut ws = connect_peer_ws(&bundle, crl_store, peer_id, &endpoint).await?;

    let cancel_msg = PeerWsMessage::TaskCancel {
        task_id,
        reason: reason.map(str::to_string),
    };
    ws.send(WsMessage::Text(serde_json::to_string(&cancel_msg)?.into()))
        .await
        .context("failed to send TASK_CANCEL")?;

    let wait_res = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(frame) = ws.next().await {
            let msg = frame?;
            if let WsMessage::Text(txt) = msg {
                let parsed: PeerWsMessage = serde_json::from_str(&txt)?;
                match parsed {
                    PeerWsMessage::TaskStatus {
                        state: TaskState::Cancelled,
                        message,
                        ..
                    } => {
                        let out = CancelledOutput {
                            status: "cancelled",
                            task_id: task_id.to_string(),
                            peer_id: peer_id.to_string(),
                            message,
                        };
                        return Ok::<_, anyhow::Error>(CliOutcome::ok(
                            serde_json::to_string_pretty(&out)?,
                        ));
                    }
                    PeerWsMessage::TaskError { code, message, .. } => {
                        let err = ErrorOutput {
                            status: "failed",
                            task_id: Some(task_id.to_string()),
                            peer_id: Some(peer_id.to_string()),
                            error_code: error_code_str(code).to_string(),
                            message,
                        };
                        return Ok(CliOutcome::with_code(
                            1,
                            serde_json::to_string_pretty(&err)?,
                        ));
                    }
                    _ => {}
                }
            }
        }
        let out = CancelledOutput {
            status: "cancelled",
            task_id: task_id.to_string(),
            peer_id: peer_id.to_string(),
            message: None,
        };
        Ok(CliOutcome::ok(serde_json::to_string_pretty(&out)?))
    })
    .await;

    match wait_res {
        Ok(res) => res,
        Err(_) => {
            let out = CancelledOutput {
                status: "cancelled",
                task_id: task_id.to_string(),
                peer_id: peer_id.to_string(),
                message: Some("TASK_CANCEL sent (timed out awaiting confirmation)".to_string()),
            };
            Ok(CliOutcome::ok(serde_json::to_string_pretty(&out)?))
        }
    }
}

async fn resolve_peer_endpoint(
    bundle: &IdentityBundle,
    peer_id: &str,
    endpoint_flag: Option<&str>,
    tracker_flag: Option<&str>,
) -> Result<(String, CrlStore)> {
    let tracker_opt = tracker_flag.or(bundle.tracker_url.as_deref());
    let crl_store = match tracker_opt {
        Some(url) => fetch_tracker_crl_store(bundle, url).await,
        None => empty_crl_store(bundle)?,
    };

    if let Some(ep) = endpoint_flag {
        return Ok((ep.to_string(), crl_store));
    }

    let tracker_url = tracker_opt.ok_or_else(|| {
        anyhow::anyhow!("either --endpoint or --tracker / bundle tracker_url must be provided")
    })?;
    let tracker_client = build_http_client(bundle, crl_store.clone(), ExpectedServerIdentity::Hub)?;
    let peers = query_peers(&tracker_client, tracker_url, None, &[], true).await?;
    let peer = peers
        .into_iter()
        .find(|p| p.peer_id == peer_id)
        .ok_or_else(|| anyhow::anyhow!("peer '{peer_id}' not found on tracker {tracker_url}"))?;
    Ok((peer.endpoint, crl_store))
}

async fn upload_attachments(
    http: &reqwest::Client,
    endpoint: &str,
    task_id: Uuid,
    paths: &[PathBuf],
) -> Result<Vec<ArtefactRef>> {
    let mut refs = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("invalid attachment filename: {}", path.display()))?
            .to_string();
        validate_flat_filename(&name)?;

        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("failed to read attachment {}", path.display()))?;
        let size_bytes = bytes.len() as u64;
        let sha256_hex = sha256_lower_hex(&bytes);

        let url = format!(
            "{}/v1/tasks/{}/artifacts/{}",
            endpoint.trim_end_matches('/'),
            task_id,
            name
        );
        let resp = http
            .put(&url)
            .header("X-Content-SHA256", &sha256_hex)
            .body(bytes)
            .send()
            .await
            .with_context(|| format!("failed to PUT attachment {name} to {url}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("attachment upload {name} failed ({status}): {body}");
        }
        let meta: ArtefactMeta = resp
            .json()
            .await
            .context("invalid ArtefactMeta response from peer")?;
        refs.push(ArtefactRef {
            name: meta.name,
            size_bytes: meta.size_bytes.max(size_bytes),
            sha256_hex: meta.sha256_hex,
        });
    }
    Ok(refs)
}

enum WsOutcome {
    Busy,
    Done(CliOutcome),
}

#[allow(clippy::too_many_arguments)]
async fn drive_task_ws(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    http: &reqwest::Client,
    task_id: Uuid,
    peer_id: &str,
    endpoint: &str,
    trace_id: &str,
    out_dir: &Path,
    timeout: Duration,
) -> Result<WsOutcome> {
    let mut ready_artefacts: BTreeMap<String, ArtefactRef> = BTreeMap::new();

    let res = tokio::time::timeout(timeout, async {
        while let Some(frame) = ws.next().await {
            let msg = frame.context("WebSocket read error")?;
            let text = match msg {
                WsMessage::Text(t) => t,
                WsMessage::Close(_) => break,
                WsMessage::Ping(_)
                | WsMessage::Pong(_)
                | WsMessage::Binary(_)
                | WsMessage::Frame(_) => continue,
            };

            let parsed: PeerWsMessage =
                serde_json::from_str(&text).context("invalid ws-v1 frame from peer")?;
            match parsed {
                PeerWsMessage::TaskLog { chunk, .. } => {
                    eprint!("{chunk}");
                }
                PeerWsMessage::TaskArtifactReady { artifact, .. } => {
                    ready_artefacts.insert(artifact.name.clone(), artifact);
                }
                PeerWsMessage::TaskError { code, message, .. } => {
                    if code == ErrorCode::RejectedBusy {
                        return Ok(WsOutcome::Busy);
                    }
                    let err = ErrorOutput {
                        status: "failed",
                        task_id: Some(task_id.to_string()),
                        peer_id: Some(peer_id.to_string()),
                        error_code: error_code_str(code).to_string(),
                        message,
                    };
                    return Ok(WsOutcome::Done(CliOutcome::with_code(
                        1,
                        serde_json::to_string_pretty(&err)?,
                    )));
                }
                PeerWsMessage::TaskStatus {
                    state,
                    message,
                    question,
                    result,
                    artifacts,
                    ..
                } => match state {
                    TaskState::Submitted | TaskState::Working => {}
                    TaskState::RejectedBusy => return Ok(WsOutcome::Busy),
                    TaskState::InputRequired => {
                        let out = InputRequiredOutput {
                            status: "input_required",
                            task_id: task_id.to_string(),
                            peer_id: peer_id.to_string(),
                            endpoint: endpoint.to_string(),
                            question: question.unwrap_or_default(),
                        };
                        return Ok(WsOutcome::Done(CliOutcome::with_code(
                            EXIT_CODE_INPUT_REQUIRED,
                            serde_json::to_string_pretty(&out)?,
                        )));
                    }
                    TaskState::Completed => {
                        for art in artifacts {
                            ready_artefacts.insert(art.name.clone(), art);
                        }
                        let mut downloaded = Vec::new();
                        if !ready_artefacts.is_empty() {
                            tokio::fs::create_dir_all(out_dir).await.with_context(|| {
                                format!("failed to create out-dir {}", out_dir.display())
                            })?;
                        }
                        for art in ready_artefacts.values() {
                            let dl =
                                download_and_verify_artefact(http, endpoint, task_id, art, out_dir)
                                    .await?;
                            downloaded.push(dl);
                        }
                        let out = CompletedOutput {
                            status: "completed",
                            task_id: task_id.to_string(),
                            peer_id: peer_id.to_string(),
                            trace_id: trace_id.to_string(),
                            output: result.unwrap_or_default(),
                            artifacts: downloaded,
                        };
                        return Ok(WsOutcome::Done(CliOutcome::ok(
                            serde_json::to_string_pretty(&out)?,
                        )));
                    }
                    TaskState::Failed | TaskState::Cancelled => {
                        let status_str = if state == TaskState::Cancelled {
                            "cancelled"
                        } else {
                            "failed"
                        };
                        let error_code = if state == TaskState::Cancelled {
                            "CANCELLED"
                        } else {
                            "TASK_FAILED"
                        };
                        let err = ErrorOutput {
                            status: status_str,
                            task_id: Some(task_id.to_string()),
                            peer_id: Some(peer_id.to_string()),
                            error_code: error_code.to_string(),
                            message: message.unwrap_or_else(|| format!("task {status_str}")),
                        };
                        return Ok(WsOutcome::Done(CliOutcome::with_code(
                            1,
                            serde_json::to_string_pretty(&err)?,
                        )));
                    }
                },
                PeerWsMessage::TaskSubmit { .. }
                | PeerWsMessage::TaskInput { .. }
                | PeerWsMessage::TaskCancel { .. } => {}
            }
        }

        let err = ErrorOutput {
            status: "failed",
            task_id: Some(task_id.to_string()),
            peer_id: Some(peer_id.to_string()),
            error_code: "CONNECTION_CLOSED".to_string(),
            message: "peer WebSocket closed before task reached terminal state".to_string(),
        };
        Ok(WsOutcome::Done(CliOutcome::with_code(
            1,
            serde_json::to_string_pretty(&err)?,
        )))
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(_) => {
            let err = ErrorOutput {
                status: "failed",
                task_id: Some(task_id.to_string()),
                peer_id: Some(peer_id.to_string()),
                error_code: "DEADLINE_EXPIRED".to_string(),
                message: format!("task timed out after {}s", timeout.as_secs()),
            };
            Ok(WsOutcome::Done(CliOutcome::with_code(
                1,
                serde_json::to_string_pretty(&err)?,
            )))
        }
    }
}

async fn download_and_verify_artefact(
    http: &reqwest::Client,
    endpoint: &str,
    task_id: Uuid,
    art: &ArtefactRef,
    out_dir: &Path,
) -> Result<DownloadedArtefact> {
    validate_flat_filename(&art.name)?;
    let url = format!(
        "{}/v1/tasks/{}/artifacts/{}",
        endpoint.trim_end_matches('/'),
        task_id,
        art.name
    );
    let resp = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("failed to GET artefact {} from {url}", art.name))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("artefact download {} failed ({status}): {body}", art.name);
    }

    let header_sha = resp
        .headers()
        .get("X-Content-SHA256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_lowercase);

    let bytes = resp
        .bytes()
        .await
        .with_context(|| format!("failed to read artefact {} body", art.name))?;
    let actual_sha = sha256_lower_hex(&bytes);

    if actual_sha != art.sha256_hex.to_lowercase() {
        bail!(
            "artefact {} SHA-256 mismatch: expected {}, got {}",
            art.name,
            art.sha256_hex,
            actual_sha
        );
    }
    if let Some(hdr) = header_sha {
        if hdr != actual_sha {
            bail!(
                "artefact {} X-Content-SHA256 header mismatch: header {}, computed {}",
                art.name,
                hdr,
                actual_sha
            );
        }
    }

    let local_path = out_dir.join(&art.name);
    tokio::fs::write(&local_path, &bytes)
        .await
        .with_context(|| format!("failed to write artefact to {}", local_path.display()))?;

    Ok(DownloadedArtefact {
        name: art.name.clone(),
        local_path,
        size_bytes: bytes.len() as u64,
        sha256_hex: actual_sha,
    })
}

fn validate_flat_filename(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        bail!("unsafe artefact filename '{name}'");
    }
    Ok(())
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn parse_duration_secs(raw: &str) -> Result<u64> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        bail!("duration cannot be empty");
    }
    let (num_str, mult) = if let Some(n) = s.strip_suffix('s') {
        (n, 1u64)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60u64)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600u64)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86_400u64)
    } else {
        (s.as_str(), 1u64)
    };
    let val: u64 = num_str
        .parse()
        .with_context(|| format!("invalid duration '{raw}'"))?;
    if val == 0 {
        bail!("duration must be greater than 0");
    }
    Ok(val.saturating_mul(mult))
}

#[allow(dead_code)]
fn _arc_keepalive(_: Arc<()>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_duration_secs() {
        assert_eq!(parse_duration_secs("10m").unwrap(), 600);
        assert_eq!(parse_duration_secs("30s").unwrap(), 30);
        assert_eq!(parse_duration_secs("2h").unwrap(), 7200);
        assert_eq!(parse_duration_secs("1d").unwrap(), 86400);
        assert_eq!(parse_duration_secs("45").unwrap(), 45);
        assert!(parse_duration_secs("0s").is_err());
    }

    #[test]
    fn test_endpoint_to_ws_url() {
        assert_eq!(
            endpoint_to_ws_url("https://100.64.0.12:7430").unwrap(),
            "wss://100.64.0.12:7430/v1/ws"
        );
        assert_eq!(
            endpoint_to_ws_url("https://127.0.0.1:7430/").unwrap(),
            "wss://127.0.0.1:7430/v1/ws"
        );
        assert!(endpoint_to_ws_url("http://127.0.0.1:7430").is_err());
    }

    #[test]
    fn test_validate_flat_filename() {
        assert!(validate_flat_filename("mockup.png").is_ok());
        assert!(validate_flat_filename("../secret").is_err());
        assert!(validate_flat_filename("a/b").is_err());
        assert!(validate_flat_filename("").is_err());
    }
}
