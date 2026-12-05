use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use mesh_core::{
    build_client_config, ca_init, cert_issue, AuditEvent, CertRole, CrlStore, DriverConfig,
    ErrorCode, ExpectedServerIdentity, IdentityBundle, PeerConfig, PeerWsMessage, SkillConfig,
    SkillVisibility, TaskState, TraceEnvelope, DEFAULT_CERT_TTL_DAYS, DEFAULT_MAX_DEPTH,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};
use uuid::Uuid;

struct TestHarness {
    _dir: TempDir,
    state_dir: PathBuf,
    peer_addr: SocketAddr,
    caller_id: IdentityBundle,
    other_caller_id: IdentityBundle,
    crl_store: CrlStore,
}

async fn setup_peer(
    skills: Vec<SkillConfig>,
    max_concurrency: u32,
    max_artefact_bytes: u64,
) -> TestHarness {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    let (ca, _crl) = ca_init("dev").expect("ca_init");

    let peer_id_bundle = cert_issue(
        &ca,
        "dev",
        Some("peer-1"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap()
    .bundle;
    let caller_id = cert_issue(
        &ca,
        "dev",
        Some("caller-1"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap()
    .bundle;
    let other_caller_id = cert_issue(
        &ca,
        "dev",
        Some("caller-2"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap()
    .bundle;

    let crl_store = CrlStore::new(&ca.ca_pem, "dev", None, None).unwrap();

    let config = PeerConfig {
        identity_file: dir.path().join("peer.toml"),
        listen_addr: "127.0.0.1:0".to_string(),
        advertise_endpoint: "https://127.0.0.1:0".to_string(),
        state_dir: state_dir.clone(),
        max_concurrency,
        tags: vec!["os=linux".to_string()],
        input_timeout_secs: 30,
        artefact_retention_secs: 3600,
        max_artefact_bytes,
        auto_discover_agents: false,
        agent_dirs: vec![],
        local_socket: None,
        skills,
    };

    let (ready_tx, ready_rx) = oneshot::channel();
    tokio::spawn(async move {
        let _ = mesh_peer::serve(config, peer_id_bundle, Some(ready_tx)).await;
    });

    let peer_addr = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("peer startup timeout")
        .expect("ready_tx dropped");

    TestHarness {
        _dir: dir,
        state_dir,
        peer_addr,
        caller_id,
        other_caller_id,
        crl_store,
    }
}

async fn connect_peer_ws(
    addr: SocketAddr,
    caller: &IdentityBundle,
    crl_store: &CrlStore,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let client_cfg = build_client_config(
        caller,
        crl_store.clone(),
        ExpectedServerIdentity::Peer("peer-1".to_string()),
    )
    .unwrap();
    let url = format!("wss://{addr}/v1/ws");
    let (ws, _) =
        connect_async_tls_with_config(url, None, false, Some(Connector::Rustls(client_cfg)))
            .await
            .expect("connect peer ws");
    ws
}

fn make_trace(call_chain: Vec<&str>, max_depth: u32, ttl_secs: i64) -> TraceEnvelope {
    TraceEnvelope {
        trace_id: Uuid::new_v4().to_string(),
        call_chain: call_chain.into_iter().map(str::to_string).collect(),
        max_depth,
        deadline_at: Utc::now() + chrono::Duration::seconds(ttl_secs),
        sponsor: Some("tester".to_string()),
    }
}

async fn recv_ws_msg(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> PeerWsMessage {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("ws recv timeout")
            .expect("ws stream ended")
            .expect("ws frame error");
        if let Message::Text(txt) = frame {
            return serde_json::from_str(&txt).expect("valid PeerWsMessage");
        }
    }
}

fn build_https_client(caller: &IdentityBundle, crl_store: &CrlStore) -> reqwest::Client {
    let tls_cfg = build_client_config(
        caller,
        crl_store.clone(),
        ExpectedServerIdentity::Peer("peer-1".to_string()),
    )
    .unwrap();
    reqwest::Client::builder()
        .use_preconfigured_tls(Arc::try_unwrap(tls_cfg).unwrap_or_else(|a| (*a).clone()))
        .build()
        .unwrap()
}

#[tokio::test]
async fn command_driver_input_required_resume_artefacts_and_audit_log() {
    let script_dir = tempfile::tempdir().unwrap();
    let script_path = script_dir.path().join("driver.sh");
    std::fs::write(
        &script_path,
        r#"#!/bin/sh
set -eu
if [ "${AGENT_MESH_RESUME:-0}" = "1" ]; then
  IN_CONTENT=$(cat "$AGENT_MESH_IN_DIR/in.txt")
  printf "sid=%s input=%s in=%s chain=%s" "$AGENT_MESH_SESSION_ID" "$AGENT_MESH_INPUT" "$IN_CONTENT" "$AGENT_MESH_CALL_CHAIN" > "$AGENT_MESH_OUT_DIR/result.txt"
  echo "done:$AGENT_MESH_TASK_ID"
  exit 0
fi
echo "AGENT_MESH_SESSION_ID: sess-99"
echo "AGENT_MESH_INPUT_REQUIRED: Which colour?"
exit 0
"#,
    )
    .unwrap();

    let skill = SkillConfig {
        skill_id: "echo-qa".to_string(),
        description: "Test Q&A skill".to_string(),
        visibility: SkillVisibility::Internal,
        timeout_secs: 30,
        max_artefact_bytes: 1024 * 1024,
        workdir: None,
        driver: DriverConfig::Command {
            program: "/bin/sh".to_string(),
            args: vec![script_path.to_string_lossy().to_string()],
            env: BTreeMap::new(),
        },
    };

    let h = setup_peer(vec![skill], 2, 1024 * 1024).await;
    let client = build_https_client(&h.caller_id, &h.crl_store);
    let task_id = Uuid::new_v4();

    // Upload input artefact with SHA-256
    let payload = b"hello-artefact";
    let sha_hex = hex::encode(Sha256::digest(payload));
    let put_url = format!(
        "https://{}/v1/tasks/{task_id}/artifacts/in.txt",
        h.peer_addr
    );
    let resp = client
        .put(&put_url)
        .header("x-content-sha256", &sha_hex)
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);

    // Submit task
    let mut ws = connect_peer_ws(h.peer_addr, &h.caller_id, &h.crl_store).await;
    let trace = make_trace(vec!["dev/caller-1"], DEFAULT_MAX_DEPTH, 60);
    let submit = PeerWsMessage::TaskSubmit {
        task_id,
        skill_id: "echo-qa".to_string(),
        prompt: "start".to_string(),
        trace: trace.clone(),
        attachments: vec![mesh_core::ArtefactRef {
            name: "in.txt".to_string(),
            size_bytes: payload.len() as u64,
            sha256_hex: sha_hex.clone(),
        }],
        caller_agent_id: None,
    };
    ws.send(Message::Text(
        serde_json::to_string(&submit).unwrap().into(),
    ))
    .await
    .unwrap();

    // Expect WORKING then INPUT_REQUIRED
    let mut saw_working = false;
    let mut saw_input_req = false;
    for _ in 0..8 {
        match recv_ws_msg(&mut ws).await {
            PeerWsMessage::TaskStatus {
                state: TaskState::Working,
                ..
            } => saw_working = true,
            PeerWsMessage::TaskStatus {
                state: TaskState::InputRequired,
                question: Some(q),
                ..
            } => {
                assert_eq!(q, "Which colour?");
                saw_input_req = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_working && saw_input_req);
    drop(ws);

    // Reconnect on a new WS connection and send TASK_INPUT (just like `agent-mesh reply`)
    let mut ws2 = connect_peer_ws(h.peer_addr, &h.caller_id, &h.crl_store).await;
    let input_msg = PeerWsMessage::TaskInput {
        task_id,
        input: "cobalt".to_string(),
        attachments: vec![],
    };
    ws2.send(Message::Text(
        serde_json::to_string(&input_msg).unwrap().into(),
    ))
    .await
    .unwrap();

    let mut completed_artefacts = Vec::new();
    let mut saw_completed = false;
    for _ in 0..10 {
        if let PeerWsMessage::TaskStatus {
            state: TaskState::Completed,
            artifacts,
            ..
        } = recv_ws_msg(&mut ws2).await
        {
            completed_artefacts = artifacts;
            saw_completed = true;
            break;
        }
    }
    assert!(saw_completed);
    assert_eq!(completed_artefacts.len(), 1);
    assert_eq!(completed_artefacts[0].name, "result.txt");

    // Download output artefact and verify SHA-256
    let get_url = format!(
        "https://{}/v1/tasks/{task_id}/artifacts/result.txt",
        h.peer_addr
    );
    let get_resp = client.get(&get_url).send().await.unwrap();
    assert_eq!(get_resp.status(), reqwest::StatusCode::OK);
    let hdr_sha = get_resp
        .headers()
        .get("x-content-sha256")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let body_bytes = get_resp.bytes().await.unwrap();
    assert_eq!(hex::encode(Sha256::digest(&body_bytes)), hdr_sha);
    assert_eq!(hdr_sha, completed_artefacts[0].sha256_hex);
    let text = String::from_utf8(body_bytes.to_vec()).unwrap();
    assert!(text.contains("sid=sess-99"));
    assert!(text.contains("input=cobalt"));
    assert!(text.contains("in=hello-artefact"));
    assert!(text.contains("dev/caller-1"));
    assert!(text.contains("dev/peer-1"));

    // Other caller cannot GET the artefact
    let other_client = build_https_client(&h.other_caller_id, &h.crl_store);
    let forbidden = other_client.get(&get_url).send().await.unwrap();
    assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

    // Verify JSONL audit log
    let audit_path = h.state_dir.join("tasks").join(format!("{task_id}.jsonl"));
    let audit_raw = std::fs::read_to_string(&audit_path).unwrap();
    let events: Vec<AuditEvent> = audit_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|e| e.state == TaskState::Working));
    assert!(events.iter().any(|e| e.state == TaskState::InputRequired));
    let completed_ev = events
        .iter()
        .find(|e| e.state == TaskState::Completed)
        .expect("completed audit event");
    assert_eq!(completed_ev.trace_id, trace.trace_id);
    assert_eq!(completed_ev.caller_peer_id, "caller-1");
    assert_eq!(completed_ev.exit_code, Some(0));
    assert!(completed_ev.duration_ms.is_some());
    assert_eq!(completed_ev.artefacts.len(), 1);
    assert_eq!(completed_ev.artefacts[0].sha256_hex, hdr_sha);
}

#[tokio::test]
async fn pgid_kill_on_cancel_terminates_descendants() {
    let script_dir = tempfile::tempdir().unwrap();
    let pid_file = script_dir.path().join("child.pid");
    let script_path = script_dir.path().join("spawn_child.sh");
    std::fs::write(
        &script_path,
        format!(
            r#"#!/bin/sh
sleep 60 &
echo $! > "{}"
wait
"#,
            pid_file.display()
        ),
    )
    .unwrap();

    let skill = SkillConfig {
        skill_id: "slow".to_string(),
        description: "Sleeps with child".to_string(),
        visibility: SkillVisibility::Internal,
        timeout_secs: 60,
        max_artefact_bytes: 1024,
        workdir: None,
        driver: DriverConfig::Command {
            program: "/bin/sh".to_string(),
            args: vec![script_path.to_string_lossy().to_string()],
            env: BTreeMap::new(),
        },
    };

    let h = setup_peer(vec![skill], 1, 1024).await;
    let mut ws = connect_peer_ws(h.peer_addr, &h.caller_id, &h.crl_store).await;
    let task_id = Uuid::new_v4();

    ws.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskSubmit {
            task_id,
            skill_id: "slow".to_string(),
            prompt: "go".to_string(),
            trace: make_trace(vec!["dev/caller-1"], 3, 60),
            attachments: vec![],
            caller_agent_id: None,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    // Wait for WORKING and child pid file to appear
    match recv_ws_msg(&mut ws).await {
        PeerWsMessage::TaskStatus {
            state: TaskState::Working,
            ..
        } => {}
        other => panic!("expected WORKING, got {other:?}"),
    }
    for _ in 0..30 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let child_pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("child.pid")
        .trim()
        .parse()
        .unwrap();

    // Cancel task
    ws.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskCancel {
            task_id,
            reason: Some("abort".to_string()),
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    loop {
        if let PeerWsMessage::TaskStatus {
            state: TaskState::Cancelled,
            ..
        } = recv_ws_msg(&mut ws).await
        {
            break;
        }
    }

    // Verify grandchild process is dead
    tokio::time::sleep(Duration::from_millis(100)).await;
    let alive = unsafe { libc::kill(child_pid, 0) };
    assert_eq!(alive, -1, "descendant process {child_pid} should be dead");
}

#[tokio::test]
async fn rejected_busy_and_guardrails_loop_and_depth() {
    let skill = SkillConfig {
        skill_id: "sleep".to_string(),
        description: "Sleeps".to_string(),
        visibility: SkillVisibility::Internal,
        timeout_secs: 30,
        max_artefact_bytes: 1024,
        workdir: None,
        driver: DriverConfig::Command {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "sleep 2".to_string()],
            env: BTreeMap::new(),
        },
    };

    let h = setup_peer(vec![skill], 1, 1024).await;
    let mut ws1 = connect_peer_ws(h.peer_addr, &h.caller_id, &h.crl_store).await;
    let t1 = Uuid::new_v4();
    ws1.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskSubmit {
            task_id: t1,
            skill_id: "sleep".to_string(),
            prompt: "1".to_string(),
            trace: make_trace(vec!["dev/caller-1"], 3, 60),
            attachments: vec![],
            caller_agent_id: None,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    match recv_ws_msg(&mut ws1).await {
        PeerWsMessage::TaskStatus {
            state: TaskState::Working,
            ..
        } => {}
        other => panic!("expected WORKING, got {other:?}"),
    }

    // Second concurrent task -> REJECTED_BUSY
    let mut ws2 = connect_peer_ws(h.peer_addr, &h.caller_id, &h.crl_store).await;
    let t2 = Uuid::new_v4();
    ws2.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskSubmit {
            task_id: t2,
            skill_id: "sleep".to_string(),
            prompt: "2".to_string(),
            trace: make_trace(vec!["dev/caller-1"], 3, 60),
            attachments: vec![],
            caller_agent_id: None,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    match recv_ws_msg(&mut ws2).await {
        PeerWsMessage::TaskError {
            code: ErrorCode::RejectedBusy,
            ..
        } => {}
        other => panic!("expected RejectedBusy, got {other:?}"),
    }
    match recv_ws_msg(&mut ws2).await {
        PeerWsMessage::TaskStatus {
            state: TaskState::RejectedBusy,
            ..
        } => {}
        other => panic!("expected TaskStatus RejectedBusy, got {other:?}"),
    }

    // Loop detected
    let t3 = Uuid::new_v4();
    ws2.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskSubmit {
            task_id: t3,
            skill_id: "sleep".to_string(),
            prompt: "3".to_string(),
            trace: make_trace(vec!["dev/caller-1", "dev/peer-1"], 5, 60),
            attachments: vec![],
            caller_agent_id: None,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    match recv_ws_msg(&mut ws2).await {
        PeerWsMessage::TaskError {
            code: ErrorCode::LoopDetected,
            ..
        } => {}
        other => panic!("expected LoopDetected, got {other:?}"),
    }
    match recv_ws_msg(&mut ws2).await {
        PeerWsMessage::TaskStatus {
            state: TaskState::Failed,
            ..
        } => {}
        other => panic!("expected TaskStatus Failed, got {other:?}"),
    }

    // Max depth exceeded
    let t4 = Uuid::new_v4();
    ws2.send(Message::Text(
        serde_json::to_string(&PeerWsMessage::TaskSubmit {
            task_id: t4,
            skill_id: "sleep".to_string(),
            prompt: "4".to_string(),
            trace: make_trace(vec!["dev/a", "dev/b", "dev/c"], 3, 60),
            attachments: vec![],
            caller_agent_id: None,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    match recv_ws_msg(&mut ws2).await {
        PeerWsMessage::TaskError {
            code: ErrorCode::MaxDepthExceeded,
            ..
        } => {}
        other => panic!("expected MaxDepthExceeded, got {other:?}"),
    }
}

#[tokio::test]
async fn artefact_path_traversal_and_size_and_sha_checks() {
    let h = setup_peer(vec![], 1, 16).await;
    let client = build_https_client(&h.caller_id, &h.crl_store);
    let task_id = Uuid::new_v4();

    // Traversal with ..\evil and NUL over HTTPS (reqwest normalizes bare . / .. before sending)
    for bad in ["..%5Cevil", "bad%00name"] {
        let r = client
            .put(format!(
                "https://{}/v1/tasks/{task_id}/artifacts/{bad}",
                h.peer_addr
            ))
            .body("x")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "expected 400 for {bad}"
        );
    }
    assert!(mesh_peer::artefacts::validate_artefact_name(".").is_err());
    assert!(mesh_peer::artefacts::validate_artefact_name("..").is_err());
    assert!(mesh_peer::artefacts::validate_artefact_name("a/b").is_err());

    // Wrong SHA-256
    let r = client
        .put(format!(
            "https://{}/v1/tasks/{task_id}/artifacts/ok.txt",
            h.peer_addr
        ))
        .header("x-content-sha256", "0".repeat(64))
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::BAD_REQUEST);

    // Exceeds max_artefact_bytes (16 bytes)
    let r = client
        .put(format!(
            "https://{}/v1/tasks/{task_id}/artifacts/big.txt",
            h.peer_addr
        ))
        .body("01234567890123456789")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    // Unused IpAddr import check avoided
    let _ = IpAddr::V4(Ipv4Addr::LOCALHOST);
}

#[tokio::test]
async fn task_manager_subscribe_task_events_emits_prompt_blind_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let skill = SkillConfig {
        skill_id: "echo-skill".to_string(),
        description: "Echoes ok".to_string(),
        driver: DriverConfig::Command {
            program: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                "echo SECRET_OUTPUT_DO_NOT_LEAK".to_string(),
            ],
            env: BTreeMap::new(),
        },
        workdir: Some(dir.path().to_path_buf()),
        visibility: SkillVisibility::Internal,
        timeout_secs: 10,
        max_artefact_bytes: 1024,
    };
    let config = PeerConfig {
        identity_file: dir.path().join("peer.toml"),
        listen_addr: "127.0.0.1:0".to_string(),
        advertise_endpoint: "https://127.0.0.1:0".to_string(),
        state_dir: state_dir.clone(),
        max_concurrency: 2,
        tags: vec![],
        input_timeout_secs: 30,
        artefact_retention_secs: 3600,
        max_artefact_bytes: 1024,
        auto_discover_agents: false,
        agent_dirs: vec![],
        local_socket: None,
        skills: vec![skill],
    };
    let artefacts = mesh_peer::artefacts::ArtefactStore::new(state_dir, 1024);
    let (mgr, _load_rx) = mesh_peer::tasks::TaskManager::new(
        "dev".to_string(),
        "peer-1".to_string(),
        config,
        artefacts,
    );
    let mut rx = mgr.subscribe_task_events();

    let caller = mesh_core::PeerIdentity {
        hub_id: "dev".to_string(),
        role: CertRole::Peer,
        peer_id: Some("caller-1".to_string()),
        serial_hex: "aa".to_string(),
        uri_san: "spiffe://dev/peer/caller-1".to_string(),
    };
    let task_id = Uuid::new_v4();
    let trace = mesh_core::build_outbound_trace_for_agent(
        None,
        "dev",
        "caller-1",
        Some("caller-agent"),
        60,
        None,
    );
    let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::unbounded_channel();

    mgr.handle_submit(
        &caller,
        task_id,
        "echo-skill".to_string(),
        "SECRET_PROMPT_DO_NOT_LEAK".to_string(),
        trace.clone(),
        vec![],
        Some("caller-agent".to_string()),
        outbound_tx.clone(),
    )
    .await;

    let ev_working = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("working telemetry timeout")
        .unwrap();
    assert_eq!(ev_working.task_id, task_id);
    assert_eq!(ev_working.trace_id, trace.trace_id);
    assert_eq!(ev_working.caller_peer_id, "caller-1");
    assert_eq!(ev_working.caller_agent_id.as_deref(), Some("caller-agent"));
    assert_eq!(ev_working.target_peer_id, "peer-1");
    assert_eq!(ev_working.target_agent_id, "echo-skill");
    assert_eq!(ev_working.skill_id, "echo-skill");
    assert_eq!(ev_working.mode, mesh_core::SkillMode::OnDemand);
    assert_eq!(ev_working.state, TaskState::Working);
    assert_eq!(ev_working.duration_ms, None);
    assert_eq!(ev_working.error_code, None);

    let ev_completed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("completed telemetry timeout")
        .unwrap();
    assert_eq!(ev_completed.task_id, task_id);
    assert_eq!(ev_completed.state, TaskState::Completed);
    assert!(ev_completed.duration_ms.is_some());
    assert_eq!(ev_completed.error_code, None);

    let json_working = serde_json::to_string(&ev_working).unwrap();
    let json_completed = serde_json::to_string(&ev_completed).unwrap();
    for json in [&json_working, &json_completed] {
        assert!(!json.contains("SECRET_PROMPT_DO_NOT_LEAK"));
        assert!(!json.contains("SECRET_OUTPUT_DO_NOT_LEAK"));
    }

    // Unknown skill rejection emits Failed + ErrorCode::UnknownSkill
    let bad_task_id = Uuid::new_v4();
    mgr.handle_submit(
        &caller,
        bad_task_id,
        "nonexistent".to_string(),
        "SECRET_PROMPT_DO_NOT_LEAK".to_string(),
        trace,
        vec![],
        None,
        outbound_tx,
    )
    .await;
    let ev_unknown = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("unknown skill telemetry timeout")
        .unwrap();
    assert_eq!(ev_unknown.task_id, bad_task_id);
    assert_eq!(ev_unknown.state, TaskState::Failed);
    assert_eq!(ev_unknown.error_code, Some(ErrorCode::UnknownSkill));
}
