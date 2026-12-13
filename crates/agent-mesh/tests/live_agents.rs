use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use mesh_core::{
    ca_init, cert_issue, CertRole, PeerCard, PeerConfig, SkillMode, TrackerConfig,
    DEFAULT_MAX_ARTEFACT_BYTES,
};
use mesh_tracker::TrackerServer;
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::oneshot;

use agent_mesh::agent_cmd::{
    handle_agent_ask, handle_agent_list, handle_agent_listen, handle_agent_respond,
    handle_agent_unregister,
};
use agent_mesh::client::{handle_delegate, handle_discover, handle_reply};

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn live_agents_same_peer_discovery_qa_artefacts_loop_and_unregister() {
    let dir = TempDir::new().unwrap();
    let (ca, _crl) = ca_init("dev").unwrap();

    let tracker_port = free_port();
    let peer_port = free_port();
    let tracker_url = format!("https://127.0.0.1:{tracker_port}");

    let tracker_bundle = cert_issue(&ca, "dev", None, CertRole::Hub, None, 30, None)
        .unwrap()
        .bundle;
    let tracker_bundle_path = dir.path().join("tracker.toml");
    tracker_bundle.save_toml(&tracker_bundle_path).unwrap();

    let peer_bundle = cert_issue(
        &ca,
        "dev",
        Some("omarchy-local"),
        CertRole::Peer,
        None,
        30,
        Some(&tracker_url),
    )
    .unwrap()
    .bundle;
    let peer_bundle_path = dir.path().join("omarchy-local.toml");
    peer_bundle.save_toml(&peer_bundle_path).unwrap();

    // Start TrackerServer
    let tracker_cfg = TrackerConfig {
        listen_addr: format!("127.0.0.1:{tracker_port}"),
        identity_file: tracker_bundle_path,
        crl_path: None,
        ping_interval_secs: 5,
        eviction_timeout_secs: 15,
        ui_listen_addr: None,
        ui_token: None,
        ui_caller_identity: None,
    };
    let tracker = TrackerServer::bind(tracker_cfg, tracker_bundle)
        .await
        .unwrap();
    let tracker_handle = tokio::spawn(async move {
        let _ = tracker.serve().await;
    });

    // Create an auto-discovered local agent definition in a temp agent_dir
    let agent_dir = dir.path().join("agents");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("auto-reviewer.md"),
        "---\nname: auto-reviewer\ndescription: Auto-discovered reviewer agent\n---\nReview files.\n",
    )
    .unwrap();

    let state_dir = dir.path().join("peer-state");
    let sock_path = state_dir.join("local.sock");
    let peer_cfg = PeerConfig {
        identity_file: peer_bundle_path.clone(),
        listen_addr: format!("127.0.0.1:{peer_port}"),
        advertise_endpoint: format!("https://127.0.0.1:{peer_port}"),
        state_dir: state_dir.clone(),
        max_concurrency: 2,
        tags: vec!["os=linux".to_string()],
        input_timeout_secs: 30,
        artefact_retention_secs: 3600,
        max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
        auto_discover_agents: true,
        agent_dirs: vec![agent_dir],
        local_socket: Some(sock_path.clone()),
        skills: vec![],
    };

    let (ready_tx, ready_rx) = oneshot::channel();
    let peer_handle = tokio::spawn(async move {
        let _ = mesh_peer::serve(peer_cfg, peer_bundle, Some(ready_tx)).await;
    });
    let _peer_addr = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .unwrap()
        .unwrap();

    // Wait for peer to register with tracker and for local.sock to appear
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 1. Verify auto-discovered agent appears on tracker as OnDemand
    let disc_auto = handle_discover(
        &peer_bundle_path,
        Some("auto-reviewer"),
        None,
        &[],
        false,
        Some(&tracker_url),
        true,
    )
    .await
    .unwrap();
    let auto_peers: Vec<PeerCard> = serde_json::from_str(&disc_auto.stdout).unwrap();
    assert_eq!(auto_peers.len(), 1);
    assert_eq!(auto_peers[0].skills[0].mode, SkillMode::OnDemand);

    // 1b. Verify natural-language query discovery and human-readable descriptions
    let disc_query = handle_discover(
        &peer_bundle_path,
        None,
        Some("auto-discovered reviewer"),
        &[],
        false,
        Some(&tracker_url),
        true,
    )
    .await
    .unwrap();
    let query_peers: Vec<PeerCard> = serde_json::from_str(&disc_query.stdout).unwrap();
    assert_eq!(query_peers.len(), 1);
    assert!(query_peers[0]
        .skills
        .iter()
        .any(|s| s.skill_id == "auto-reviewer"));

    let disc_human = handle_discover(
        &peer_bundle_path,
        None,
        None,
        &[],
        false,
        Some(&tracker_url),
        false,
    )
    .await
    .unwrap();
    assert!(
        disc_human.stdout.contains("Auto-discovered reviewer agent"),
        "expected skill description in human output: {}",
        disc_human.stdout
    );

    // 2. Start a live listening agent (`echo-test`) on local.sock
    let sock_for_listen = sock_path.clone();
    let listen_task = tokio::spawn(async move {
        handle_agent_listen(
            "echo-test",
            Some("echo-test"),
            "Live echo agent",
            &["role=echo".to_string()],
            Some(60),
            Some(&sock_for_listen),
        )
        .await
    });

    // Wait for Control WS dynamic REGISTER to propagate to tracker
    let mut saw_live = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let disc_live = handle_discover(
            &peer_bundle_path,
            Some("echo-test"),
            None,
            &[],
            false,
            Some(&tracker_url),
            true,
        )
        .await
        .unwrap();
        let peers: Vec<PeerCard> = serde_json::from_str(&disc_live.stdout).unwrap();
        if peers
            .first()
            .and_then(|p| p.skills.iter().find(|s| s.skill_id == "echo-test"))
            .is_some_and(|s| s.mode == SkillMode::Live)
        {
            saw_live = true;
            break;
        }
    }
    assert!(saw_live, "live echo-test skill did not appear on tracker");

    let list_out = handle_agent_list(Some(&sock_path), true).await.unwrap();
    assert!(list_out.stdout.contains("echo-test"));

    // 3. Same-peer delegation: `readme-reviewer` (on `omarchy-local`) delegates to `echo-test` (also on `omarchy-local`)!
    let attach_path = dir.path().join("readme.md");
    std::fs::write(&attach_path, b"# Hello Mesh\n").unwrap();
    let out_dir = dir.path().join("caller-out");
    let peer_bundle_for_delegate = peer_bundle_path.clone();
    let tracker_for_delegate = tracker_url.clone();
    let out_dir_for_delegate = out_dir.clone();

    let delegate_handle = tokio::spawn(async move {
        handle_delegate(
            &peer_bundle_for_delegate,
            "echo-test",
            Some("readme-reviewer"),
            None,
            std::slice::from_ref(&attach_path),
            "30s",
            Some(&out_dir_for_delegate),
            Some(&tracker_for_delegate),
            "Echo attached file",
        )
        .await
    });

    // Live agent receives first TaskAssigned
    let assigned_outcome = tokio::time::timeout(Duration::from_secs(5), listen_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let assigned: Value = serde_json::from_str(&assigned_outcome.stdout).unwrap();
    assert_eq!(assigned["status"], "task_assigned");
    assert_eq!(assigned["caller_agent_id"], "readme-reviewer");
    assert_eq!(assigned["is_resume"], false);
    let task_id = assigned["task_id"].as_str().unwrap().to_string();
    let in_dir = Path::new(assigned["in_dir"].as_str().unwrap());
    let agent_out_dir = Path::new(assigned["out_dir"].as_str().unwrap());
    assert_eq!(
        std::fs::read(in_dir.join("readme.md")).unwrap(),
        b"# Hello Mesh\n"
    );

    // Live agent asks a clarifying question (INPUT_REQUIRED -> caller exits 20)
    handle_agent_ask(&task_id, "Uppercase it?", Some(&sock_path))
        .await
        .unwrap();

    let ask_outcome = tokio::time::timeout(Duration::from_secs(5), delegate_handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(ask_outcome.exit_code, 20);
    let ask_json: Value = serde_json::from_str(&ask_outcome.stdout).unwrap();
    assert_eq!(ask_json["question"], "Uppercase it?");

    // Live agent listens again for the follow-up reply while caller calls `reply`
    let sock_for_resume = sock_path.clone();
    let resume_listen = tokio::spawn(async move {
        handle_agent_listen(
            "echo-test",
            Some("echo-test"),
            "Live echo agent",
            &[],
            Some(60),
            Some(&sock_for_resume),
        )
        .await
    });

    let peer_bundle_for_reply = peer_bundle_path.clone();
    let tracker_for_reply = tracker_url.clone();
    let task_for_reply = task_id.clone();
    let out_dir_for_reply = out_dir.clone();
    let reply_handle = tokio::spawn(async move {
        handle_reply(
            &peer_bundle_for_reply,
            "omarchy-local",
            &task_for_reply,
            None,
            &[],
            Some(&out_dir_for_reply),
            Some(&tracker_for_reply),
            "Yes, uppercase!",
        )
        .await
    });

    let resumed_outcome = tokio::time::timeout(Duration::from_secs(5), resume_listen)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let resumed: Value = serde_json::from_str(&resumed_outcome.stdout).unwrap();
    assert_eq!(resumed["is_resume"], true);
    assert_eq!(resumed["prompt"], "Yes, uppercase!");

    // Live agent writes output artefact and responds
    std::fs::write(agent_out_dir.join("echo.txt"), b"# HELLO MESH\n").unwrap();
    handle_agent_respond(&task_id, "Echoed in uppercase", Some(&sock_path))
        .await
        .unwrap();

    let final_outcome = tokio::time::timeout(Duration::from_secs(5), reply_handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(final_outcome.exit_code, 0);
    let final_json: Value = serde_json::from_str(&final_outcome.stdout).unwrap();
    assert_eq!(final_json["status"], "completed");
    assert_eq!(final_json["output"], "Echoed in uppercase");
    assert_eq!(
        std::fs::read(out_dir.join("echo.txt")).unwrap(),
        b"# HELLO MESH\n"
    );

    // 4. Agent-scoped loop detection: `echo-test` on `omarchy-local` calling `echo-test` must fail with LOOP_DETECTED
    let sock_for_loop = sock_path.clone();
    let _loop_listen = tokio::spawn(async move {
        handle_agent_listen(
            "echo-test",
            Some("echo-test"),
            "Live echo agent",
            &[],
            Some(60),
            Some(&sock_for_loop),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let loop_out = handle_delegate(
        &peer_bundle_path,
        "echo-test",
        Some("echo-test"),
        Some("omarchy-local"),
        &[],
        "30s",
        Some(&out_dir),
        Some(&tracker_url),
        "self loop",
    )
    .await
    .unwrap();
    assert_ne!(loop_out.exit_code, 0);
    let loop_json: Value = serde_json::from_str(&loop_out.stdout).unwrap();
    assert_eq!(loop_json["error_code"], "LOOP_DETECTED");

    // 5. Unregister removes live skill from tracker
    handle_agent_unregister("echo-test", Some("echo-test"), Some(&sock_path))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let disc_after = handle_discover(
        &peer_bundle_path,
        Some("echo-test"),
        None,
        &[],
        false,
        Some(&tracker_url),
        true,
    )
    .await
    .unwrap();
    let after_peers: Vec<PeerCard> = serde_json::from_str(&disc_after.stdout).unwrap();
    assert!(after_peers.is_empty());

    peer_handle.abort();
    tracker_handle.abort();
}
