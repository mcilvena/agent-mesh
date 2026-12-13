use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::Connector;
use uuid::Uuid;

use agent_mesh::client::{
    build_http_client, handle_cancel, handle_cluster_status, handle_delegate, handle_discover,
    handle_reply, handle_tracker_push_crl,
};
use agent_mesh::pki_cmd::{handle_ca_init, handle_cert_issue, handle_cert_revoke};
use mesh_core::{
    build_client_config, build_outbound_trace, trace_from_env, CertRole, CrlStore, DriverConfig,
    ExpectedServerIdentity, IdentityBundle, PeerCard, PeerConfig, PeerWsMessage, SkillConfig,
    SkillVisibility, TaskState, TrackerConfig,
};
use mesh_tracker::TrackerServer;

fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn write_driver_script(dir: &Path) -> std::path::PathBuf {
    let script_path = dir.join("driver.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail

if [ "${AGENT_MESH_RESUME:-0}" = "1" ]; then
  followup=""
  if [ -f "${AGENT_MESH_IN_DIR}/followup.txt" ]; then
    followup="$(cat "${AGENT_MESH_IN_DIR}/followup.txt")"
  fi
  printf 'input=%s;followup=%s' "${AGENT_MESH_INPUT:-}" "${followup}" > "${AGENT_MESH_OUT_DIR}/final.txt"
  echo '{"type":"result","result":"resumed-ok"}'
  exit 0
fi

prompt="${AGENT_MESH_PROMPT:-}"
if [[ "$prompt" == *"slow"* ]]; then
  sleep 30
  echo '{"type":"result","result":"slow-done"}'
  exit 0
fi

if [[ "$prompt" == *"ask"* ]]; then
  echo '{"type":"input_required","question":"What color?","session_id":"sess-42"}'
  exit 0
fi

attached=""
if [ -f "${AGENT_MESH_IN_DIR}/input.txt" ]; then
  attached="$(cat "${AGENT_MESH_IN_DIR}/input.txt")"
fi
printf 'prompt=%s;attached=%s' "$prompt" "$attached" > "${AGENT_MESH_OUT_DIR}/output.txt"
echo '{"type":"result","result":"completed-ok"}'
"#;
    std::fs::write(&script_path, script).expect("write driver script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod +x driver script");
    }
    script_path
}

fn make_peer_config(
    identity_file: std::path::PathBuf,
    port: u16,
    state_dir: std::path::PathBuf,
    driver_script: &Path,
    tag: &str,
) -> PeerConfig {
    PeerConfig {
        identity_file,
        listen_addr: format!("127.0.0.1:{port}"),
        advertise_endpoint: format!("https://127.0.0.1:{port}"),
        state_dir,
        max_concurrency: 1,
        tags: vec![tag.to_string()],
        input_timeout_secs: 60,
        artefact_retention_secs: 3600,
        max_artefact_bytes: 10 * 1024 * 1024,
        auto_discover_agents: false,
        agent_dirs: vec![],
        local_socket: None,
        skills: vec![SkillConfig {
            skill_id: "test-skill".to_string(),
            description: "E2E test skill".to_string(),
            visibility: SkillVisibility::Internal,
            timeout_secs: 60,
            max_artefact_bytes: 10 * 1024 * 1024,
            workdir: None,
            driver: DriverConfig::Command {
                program: driver_script.to_string_lossy().to_string(),
                args: vec![],
                env: Default::default(),
            },
        }],
    }
}

#[tokio::test]
async fn full_walking_skeleton_e2e() {
    let tmp = TempDir::new().unwrap();
    let ca_dir = tmp.path().join("ca");

    // 1. CA init + issue hub, caller, peer-1, peer-2 certs
    handle_ca_init("e2e-hub", &ca_dir).unwrap();

    let hub_bundle_path = tmp.path().join("hub.toml");
    handle_cert_issue(
        Some("tracker"),
        &ca_dir,
        CertRole::Hub,
        Some("e2e-admin"),
        "90d",
        None,
        Some(&hub_bundle_path),
    )
    .unwrap();
    let hub_bundle = IdentityBundle::load_toml(&hub_bundle_path).unwrap();

    // 2. Start mesh-tracker on loopback
    let tracker_config = TrackerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        identity_file: hub_bundle_path.clone(),
        crl_path: None,
        ping_interval_secs: 5,
        eviction_timeout_secs: 15,
        ui_listen_addr: None,
        ui_token: None,
        ui_caller_identity: None,
    };
    let tracker_server = TrackerServer::bind(tracker_config, hub_bundle)
        .await
        .expect("bind tracker");
    let tracker_addr: SocketAddr = tracker_server.local_addr();
    let tracker_url = format!("https://{tracker_addr}");
    let tracker_task = tokio::spawn(async move {
        let _ = tracker_server.serve().await;
    });

    // Issue caller, peer-1, peer-2 bundles with tracker_url embedded
    let caller_bundle_path = tmp.path().join("caller.toml");
    handle_cert_issue(
        Some("caller"),
        &ca_dir,
        CertRole::Peer,
        None,
        "90d",
        Some(&tracker_url),
        Some(&caller_bundle_path),
    )
    .unwrap();

    let peer1_bundle_path = tmp.path().join("peer-1.toml");
    handle_cert_issue(
        Some("peer-1"),
        &ca_dir,
        CertRole::Peer,
        None,
        "90d",
        Some(&tracker_url),
        Some(&peer1_bundle_path),
    )
    .unwrap();

    let peer2_bundle_path = tmp.path().join("peer-2.toml");
    handle_cert_issue(
        Some("peer-2"),
        &ca_dir,
        CertRole::Peer,
        None,
        "90d",
        Some(&tracker_url),
        Some(&peer2_bundle_path),
    )
    .unwrap();

    // 3. Start 2 mesh-peer instances
    let driver_script = write_driver_script(tmp.path());
    let peer1_port = reserve_free_port();
    let peer2_port = reserve_free_port();

    let peer1_cfg = make_peer_config(
        peer1_bundle_path.clone(),
        peer1_port,
        tmp.path().join("state-peer1"),
        &driver_script,
        "zone=a",
    );
    let peer2_cfg = make_peer_config(
        peer2_bundle_path.clone(),
        peer2_port,
        tmp.path().join("state-peer2"),
        &driver_script,
        "zone=b",
    );

    let peer1_id = IdentityBundle::load_toml(&peer1_bundle_path).unwrap();
    let peer2_id = IdentityBundle::load_toml(&peer2_bundle_path).unwrap();

    let (p1_tx, p1_rx) = oneshot::channel();
    let (p2_tx, p2_rx) = oneshot::channel();
    let peer1_task = tokio::spawn(async move {
        let _ = mesh_peer::serve(peer1_cfg, peer1_id, Some(p1_tx)).await;
    });
    let peer2_task = tokio::spawn(async move {
        let _ = mesh_peer::serve(peer2_cfg, peer2_id, Some(p2_tx)).await;
    });

    let peer1_addr = p1_rx.await.expect("peer-1 ready");
    let peer2_addr = p2_rx.await.expect("peer-2 ready");
    let peer1_endpoint = format!("https://{peer1_addr}");
    let _peer2_endpoint = format!("https://{peer2_addr}");

    // Wait for both peers to register on tracker
    let mut discovered_peers: Vec<PeerCard> = Vec::new();
    for _ in 0..40 {
        let out = handle_discover(
            &caller_bundle_path,
            Some("test-skill"),
            None,
            &[],
            false,
            Some(&tracker_url),
            true,
        )
        .await
        .unwrap();
        let peers: Vec<PeerCard> = serde_json::from_str(&out.stdout).unwrap();
        if peers.len() == 2 {
            discovered_peers = peers;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(discovered_peers.len(), 2, "expected 2 peers registered");

    // Verify cluster status
    let cluster_out = handle_cluster_status(&caller_bundle_path, Some(&tracker_url), true)
        .await
        .unwrap();
    let cluster_json: Value = serde_json::from_str(&cluster_out.stdout).unwrap();
    assert_eq!(cluster_json["hub_id"], "e2e-hub");
    assert_eq!(cluster_json["peers"].as_array().unwrap().len(), 2);

    // 4. Occupy peer-1 with a slow task over WS, verify REJECTED_BUSY and failover + cancel
    let caller_bundle = IdentityBundle::load_toml(&caller_bundle_path).unwrap();
    let empty_crl =
        CrlStore::new(&caller_bundle.ca_pem, &caller_bundle.hub_id, None, None).unwrap();
    let tls_p1 = build_client_config(
        &caller_bundle,
        empty_crl.clone(),
        ExpectedServerIdentity::Peer("peer-1".to_string()),
    )
    .unwrap();
    let (mut ws_slow, _) = tokio_tungstenite::connect_async_tls_with_config(
        format!("wss://{peer1_addr}/v1/ws"),
        None,
        false,
        Some(Connector::Rustls(tls_p1)),
    )
    .await
    .unwrap();

    let slow_task_id = Uuid::new_v4();
    let trace = build_outbound_trace(
        trace_from_env().as_ref(),
        &caller_bundle.hub_id,
        "caller",
        60,
        None,
    );
    ws_slow
        .send(WsMessage::Text(
            serde_json::to_string(&PeerWsMessage::TaskSubmit {
                task_id: slow_task_id,
                skill_id: "test-skill".to_string(),
                prompt: "slow work".to_string(),
                trace,
                attachments: vec![],
                caller_agent_id: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    // Wait until peer-1 reports WORKING
    loop {
        if let Some(Ok(WsMessage::Text(txt))) = ws_slow.next().await {
            let msg: PeerWsMessage = serde_json::from_str(&txt).unwrap();
            if matches!(
                msg,
                PeerWsMessage::TaskStatus {
                    state: TaskState::Working,
                    ..
                }
            ) {
                break;
            }
        }
    }

    // Direct delegation pinned to peer-1 must hit REJECTED_BUSY -> BUSY_EXHAUSTED
    let busy_out = handle_delegate(
        &caller_bundle_path,
        "test-skill",
        None,
        Some("peer-1"),
        &[],
        "30s",
        Some(tmp.path()),
        Some(&tracker_url),
        "hello",
    )
    .await
    .unwrap();
    assert_ne!(busy_out.exit_code, 0);
    let busy_json: Value = serde_json::from_str(&busy_out.stdout).unwrap();
    assert_eq!(busy_json["error_code"], "BUSY_EXHAUSTED");

    // Unpinned delegation with --attach fails over to peer-2 and completes
    let attach_in = tmp.path().join("input.txt");
    std::fs::write(&attach_in, b"from-caller").unwrap();
    let out_dir1 = tmp.path().join("out1");
    let ok_out = handle_delegate(
        &caller_bundle_path,
        "test-skill",
        None,
        None,
        std::slice::from_ref(&attach_in),
        "30s",
        Some(&out_dir1),
        Some(&tracker_url),
        "hello",
    )
    .await
    .unwrap();
    assert_eq!(ok_out.exit_code, 0);
    let ok_json: Value = serde_json::from_str(&ok_out.stdout).unwrap();
    assert_eq!(ok_json["status"], "completed");
    assert_eq!(ok_json["peer_id"], "peer-2");
    assert_eq!(ok_json["output"], "completed-ok");
    let out_bytes = std::fs::read(out_dir1.join("output.txt")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out_bytes),
        "prompt=hello;attached=from-caller"
    );

    // Cancel the in-flight slow task on peer-1
    let cancel_out = handle_cancel(
        &caller_bundle_path,
        "peer-1",
        &slow_task_id.to_string(),
        Some(&peer1_endpoint),
        Some(&tracker_url),
        Some("e2e cancel"),
    )
    .await
    .unwrap();
    assert_eq!(cancel_out.exit_code, 0);
    let cancel_json: Value = serde_json::from_str(&cancel_out.stdout).unwrap();
    assert_eq!(cancel_json["status"], "cancelled");

    // 5. INPUT_REQUIRED (exit code 20) -> reply with attachment -> download & verify SHA-256
    let ask_out = handle_delegate(
        &caller_bundle_path,
        "test-skill",
        None,
        Some("peer-1"),
        &[],
        "30s",
        Some(tmp.path()),
        Some(&tracker_url),
        "ask me",
    )
    .await
    .unwrap();
    assert_eq!(
        ask_out.exit_code, 20,
        "expected exit code 20: {}",
        ask_out.stdout
    );
    let ask_json: Value = serde_json::from_str(&ask_out.stdout).unwrap();
    assert_eq!(ask_json["status"], "input_required");
    assert_eq!(ask_json["question"], "What color?");
    let ask_task_id = ask_json["task_id"].as_str().unwrap().to_string();
    let ask_peer_id = ask_json["peer_id"].as_str().unwrap().to_string();
    let ask_endpoint = ask_json["endpoint"].as_str().unwrap().to_string();

    let followup_in = tmp.path().join("followup.txt");
    std::fs::write(&followup_in, b"extra-context").unwrap();
    let out_dir2 = tmp.path().join("out2");
    let reply_out = handle_reply(
        &caller_bundle_path,
        &ask_peer_id,
        &ask_task_id,
        Some(&ask_endpoint),
        &[followup_in],
        Some(&out_dir2),
        Some(&tracker_url),
        "cobalt",
    )
    .await
    .unwrap();
    assert_eq!(reply_out.exit_code, 0, "reply failed: {}", reply_out.stdout);
    let reply_json: Value = serde_json::from_str(&reply_out.stdout).unwrap();
    assert_eq!(reply_json["status"], "completed");
    assert_eq!(reply_json["output"], "resumed-ok");
    let final_bytes = std::fs::read(out_dir2.join("final.txt")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&final_bytes),
        "input=cobalt;followup=extra-context"
    );
    let expected_sha = sha256_hex(&final_bytes);
    assert_eq!(
        reply_json["artifacts"][0]["sha256_hex"].as_str().unwrap(),
        expected_sha
    );

    // 6. cert revoke + push-crl -> verify revoked peer-2 is rejected by both tracker and peer-1
    handle_cert_revoke("peer-2", &ca_dir, Some("decommissioned")).unwrap();
    let push_out = handle_tracker_push_crl(
        &caller_bundle_path,
        &ca_dir.join("crl.json"),
        Some(&tracker_url),
    )
    .await
    .unwrap();
    assert_eq!(push_out.exit_code, 0);

    // Give tracker -> peer Control WS a moment to receive CRL_UPDATE
    tokio::time::sleep(Duration::from_millis(150)).await;

    let revoked_bundle = IdentityBundle::load_toml(&peer2_bundle_path).unwrap();
    let revoked_crl =
        CrlStore::new(&revoked_bundle.ca_pem, &revoked_bundle.hub_id, None, None).unwrap();

    // Revoked peer-2 rejected by tracker
    let tracker_client = build_http_client(
        &revoked_bundle,
        revoked_crl.clone(),
        ExpectedServerIdentity::Hub,
    )
    .unwrap();
    let tracker_res = tracker_client
        .get(format!("{tracker_url}/v1/cluster"))
        .send()
        .await;
    assert!(
        tracker_res.is_err(),
        "revoked peer-2 should be rejected by tracker mTLS"
    );

    // Revoked peer-2 rejected by peer-1
    let peer_client = build_http_client(
        &revoked_bundle,
        revoked_crl,
        ExpectedServerIdentity::Peer("peer-1".to_string()),
    )
    .unwrap();
    let peer_res = peer_client
        .get(format!(
            "{peer1_endpoint}/v1/tasks/{}/artifacts/x",
            Uuid::new_v4()
        ))
        .send()
        .await;
    assert!(
        peer_res.is_err(),
        "revoked peer-2 should be rejected by peer-1 mTLS"
    );

    // Cleanup background servers
    tracker_task.abort();
    peer1_task.abort();
    peer2_task.abort();
}
