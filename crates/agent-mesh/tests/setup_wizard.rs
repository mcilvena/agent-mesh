use std::io::Cursor;
use std::net::TcpListener;
use std::path::Path;

use mesh_core::{CertRole, IdentityBundle, PeerConfig, TrackerConfig};
use mesh_tracker::TrackerServer;
use tempfile::TempDir;
use tokio::sync::oneshot;

use agent_mesh::cli::{SetupNodeArgs, SetupServerArgs};
use agent_mesh::client::handle_discover;
use agent_mesh::setup::{run_setup_node, run_setup_server};

#[cfg(unix)]
fn assert_mode_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode,
        0o600,
        "expected 0600 permissions on {}, got {:04o}",
        path.display(),
        mode
    );
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn test_setup_server_interactive_and_ca_reuse() {
    let dir = TempDir::new().unwrap();
    let cfg_dir = dir.path().join("server-cfg");

    // Scripted interactive answers:
    // 1. Hub ID: "test-hub"
    // 2. Listen addr: "127.0.0.1:7420"
    // 3. Tracker URL: "https://127.0.0.1:7420"
    // 4. Issue local caller bundle? [Y/n]: "y"
    // 5. Caller peer ID: "admin-caller"
    // 6. Issue worker bundle now? [Y/n]: "y"
    // 7. Worker peer ID: "worker-1"
    // 8. Issue another worker bundle? [y/N]: "n"
    // 9. Enable Hub HTMX web dashboard on port 7425? [Y/n]: "y"
    // 10. Hub web dashboard listen address: "127.0.0.1:7425"
    // 11. (Linux only) Install systemd unit? [y/N]: "n"
    // 12. Start tracker now? [y/N]: "n"
    let mut script = String::from(
        "test-hub\n\
         127.0.0.1:7420\n\
         https://127.0.0.1:7420\n\
         y\n\
         admin-caller\n\
         y\n\
         worker-1\n\
         n\n\
         y\n\
         127.0.0.1:7425\n",
    );
    if cfg!(target_os = "linux") {
        script.push_str("n\n");
    }
    script.push_str("n\n");

    let mut out = Vec::new();
    let res = run_setup_server(
        SetupServerArgs {
            config_dir: Some(cfg_dir.clone()),
            ..Default::default()
        },
        Cursor::new(script.as_bytes()),
        &mut out,
    )
    .await
    .unwrap();

    assert_eq!(res.hub_id, "test-hub");
    assert!(res.ca_dir.join("ca.pem").exists());
    assert!(res.ca_dir.join("ca.key").exists());
    assert!(res.ca_dir.join("crl.json").exists());
    assert!(res.tracker_bundle_path.exists());
    assert!(res.caller_bundle_path.as_ref().unwrap().exists());
    assert_eq!(res.worker_bundle_paths.len(), 1);
    assert!(res.worker_bundle_paths[0].exists());

    assert_eq!(res.ui_listen_addr.as_deref(), Some("127.0.0.1:7425"));
    assert_eq!(res.ui_token.as_ref().map(|t| t.len()), Some(48));
    assert!(res.config_dir.join("ui.token").exists());

    #[cfg(unix)]
    {
        assert_mode_0600(&res.ca_dir.join("ca.key"));
        assert_mode_0600(&res.tracker_bundle_path);
        assert_mode_0600(res.caller_bundle_path.as_ref().unwrap());
        assert_mode_0600(&res.worker_bundle_paths[0]);
        assert_mode_0600(&res.config_dir.join("ui.token"));
    }

    let tracker_bundle = IdentityBundle::load_toml(&res.tracker_bundle_path).unwrap();
    assert_eq!(tracker_bundle.role, CertRole::Hub);
    assert_eq!(tracker_bundle.hub_id, "test-hub");

    let worker_bundle = IdentityBundle::load_toml(&res.worker_bundle_paths[0]).unwrap();
    assert_eq!(worker_bundle.role, CertRole::Peer);
    assert_eq!(worker_bundle.peer_id.as_deref(), Some("worker-1"));
    assert_eq!(
        worker_bundle.tracker_url.as_deref(),
        Some("https://127.0.0.1:7420")
    );

    // Re-running setup server should detect and reuse existing CA cleanly.
    let ca_key_before = std::fs::read_to_string(res.ca_dir.join("ca.key")).unwrap();
    let mut out2 = Vec::new();
    let res2 = run_setup_server(
        SetupServerArgs {
            config_dir: Some(cfg_dir),
            yes: true,
            ..Default::default()
        },
        Cursor::new(b""),
        &mut out2,
    )
    .await
    .unwrap();

    let ca_key_after = std::fs::read_to_string(res2.ca_dir.join("ca.key")).unwrap();
    assert_eq!(ca_key_before, ca_key_after, "CA key must be reused");
    assert_eq!(res2.hub_id, "test-hub");
}

#[tokio::test]
async fn test_setup_node_executing_peer_and_e2e_boot() {
    let dir = TempDir::new().unwrap();
    let server_cfg_dir = dir.path().join("server");
    let node_cfg_dir = dir.path().join("node");
    let node_state_dir = dir.path().join("node-state");
    let skill_dest = dir.path().join("skills/agent-mesh/SKILL.md");

    let tracker_port = free_port();
    let peer_port = free_port();
    let tracker_listen = format!("127.0.0.1:{tracker_port}");
    let tracker_url = format!("https://127.0.0.1:{tracker_port}");
    let peer_listen = format!("127.0.0.1:{peer_port}");
    let peer_endpoint = format!("https://127.0.0.1:{peer_port}");

    // Bootstrap server + worker bundle via non-interactive server wizard,
    // then issue a worker bundle via interactive server wizard.
    let mut server_script = format!(
        "e2e-hub\n\
         {tracker_listen}\n\
         {tracker_url}\n\
         y\n\
         caller-1\n\
         y\n\
         worker-e2e\n\
         n\n\
         n\n"
    );
    if cfg!(target_os = "linux") {
        server_script.push_str("n\n");
    }
    server_script.push_str("n\n");

    let mut server_out = Vec::new();
    let server_res = run_setup_server(
        SetupServerArgs {
            config_dir: Some(server_cfg_dir),
            ..Default::default()
        },
        Cursor::new(server_script.as_bytes()),
        &mut server_out,
    )
    .await
    .unwrap();

    let worker_bundle_src = &server_res.worker_bundle_paths[0];

    // Scripted node setup (executing peer + caller):
    // 1. Role choice: 1 (Executing peer + caller)
    // 2. Listen addr: {peer_listen}
    // 3. Endpoint: {peer_endpoint}
    // 4. State dir: default (empty)
    // 5. Max concurrency: 2
    // 6. Tags: "os=linux,role=test"
    // 7. Add echo-test? y
    // 8. Add claude-code? n
    // 9. Add codex? n
    // 10. Add antigravity? n
    // 11. Add custom command skill? n
    // 12. (Linux only) Install systemd unit? n
    // 13. Install SKILL.md? y
    // 14. SKILL.md path: {skill_dest}
    // 15. Test connectivity now? n
    // 16. Start peer daemon now? n
    let mut node_script = format!(
        "1\n\
         {peer_listen}\n\
         {peer_endpoint}\n\
         \n\
         2\n\
         os=linux,role=test\n\
         y\n\
         n\n\
         n\n\
         n\n\
         n\n"
    );
    if cfg!(target_os = "linux") {
        node_script.push_str("n\n");
    }
    node_script.push_str(&format!(
        "y\n\
         {}\n\
         n\n\
         n\n",
        skill_dest.display()
    ));

    let mut node_out = Vec::new();
    let node_res = run_setup_node(
        SetupNodeArgs {
            config_dir: Some(node_cfg_dir),
            state_dir: Some(node_state_dir),
            bundle: Some(worker_bundle_src.clone()),
            ..Default::default()
        },
        Cursor::new(node_script.as_bytes()),
        &mut node_out,
    )
    .await
    .unwrap();

    assert!(!node_res.aborted);
    let peer_cfg_path = node_res.peer_config_path.unwrap();
    assert!(peer_cfg_path.exists());
    assert!(skill_dest.exists());
    let skill_contents = std::fs::read_to_string(&skill_dest).unwrap();
    assert!(skill_contents.contains("agent-mesh discover"));

    let copied_bundle_path = node_res.bundle_path.unwrap();
    #[cfg(unix)]
    assert_mode_0600(&copied_bundle_path);

    let raw_cfg = std::fs::read_to_string(&peer_cfg_path).unwrap();
    let peer_cfg: PeerConfig = toml::from_str(&raw_cfg).unwrap();
    assert_eq!(peer_cfg.listen_addr, peer_listen);
    assert_eq!(peer_cfg.advertise_endpoint, peer_endpoint);
    assert!(peer_cfg.skills.iter().any(|s| s.skill_id == "echo-test"));

    // Boot TrackerServer + mesh_peer::serve using the wizard-generated configs!
    let tracker_bundle = IdentityBundle::load_toml(&server_res.tracker_bundle_path).unwrap();
    let tracker_cfg = TrackerConfig {
        listen_addr: server_res.listen_addr.clone(),
        identity_file: server_res.tracker_bundle_path.clone(),
        crl_path: None,
        ping_interval_secs: 5,
        eviction_timeout_secs: 15,
        ui_listen_addr: None,
        ui_token: None,
        ui_caller_identity: None,
    };
    let tracker_server = TrackerServer::bind(tracker_cfg, tracker_bundle)
        .await
        .unwrap();
    let tracker_handle = tokio::spawn(async move {
        let _ = tracker_server.serve().await;
    });

    let peer_bundle = IdentityBundle::load_toml(&peer_cfg.identity_file).unwrap();
    let (ready_tx, ready_rx) = oneshot::channel();
    let peer_handle = tokio::spawn(async move {
        let _ = mesh_peer::serve(peer_cfg, peer_bundle, Some(ready_tx)).await;
    });

    let _peer_addr = ready_rx.await.unwrap();
    // Give the peer a moment to finish Control WS REGISTER with the tracker.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let caller_bundle = server_res.caller_bundle_path.unwrap();
    let discover_outcome = handle_discover(
        &caller_bundle,
        Some("echo-test"),
        None,
        &[],
        false,
        Some(&tracker_url),
        true,
    )
    .await
    .unwrap();
    assert_eq!(discover_outcome.exit_code, 0);
    assert!(
        discover_outcome.stdout.contains("worker-e2e"),
        "expected worker-e2e in discover output: {}",
        discover_outcome.stdout
    );

    peer_handle.abort();
    tracker_handle.abort();
}

#[tokio::test]
async fn test_setup_node_caller_only_hardens_0644_bundle() {
    let dir = TempDir::new().unwrap();
    let server_cfg_dir = dir.path().join("server");
    let node_cfg_dir = dir.path().join("node");

    // Generate server + caller bundle with --yes
    let mut server_out = Vec::new();
    let server_res = run_setup_server(
        SetupServerArgs {
            config_dir: Some(server_cfg_dir),
            hub: Some("caller-hub".to_string()),
            listen: Some("127.0.0.1:7420".to_string()),
            tracker_url: Some("https://127.0.0.1:7420".to_string()),
            ui_listen: None,
            yes: true,
        },
        Cursor::new(b""),
        &mut server_out,
    )
    .await
    .unwrap();

    // Copy caller bundle to a temp location with permissive 0644 permissions.
    let permissive_bundle = dir.path().join("copied-caller.toml");
    std::fs::copy(server_res.caller_bundle_path.unwrap(), &permissive_bundle).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&permissive_bundle, std::fs::Permissions::from_mode(0o644))
            .unwrap();
    }

    // Run setup node in caller-only mode; decline SKILL.md install so we don't touch $HOME.
    let script = b"n\nn\n";
    let mut node_out = Vec::new();
    let node_res = run_setup_node(
        SetupNodeArgs {
            config_dir: Some(node_cfg_dir.clone()),
            bundle: Some(permissive_bundle),
            caller_only: true,
            ..Default::default()
        },
        Cursor::new(&script[..]),
        &mut node_out,
    )
    .await
    .unwrap();

    assert!(node_res.peer_config_path.is_none());
    assert!(!node_cfg_dir.join("peer.toml").exists());
    let installed_bundle = node_res.bundle_path.unwrap();
    assert!(installed_bundle.exists());
    #[cfg(unix)]
    assert_mode_0600(&installed_bundle);
}

#[tokio::test]
async fn test_setup_non_interactive_yes_mode() {
    let dir = TempDir::new().unwrap();
    let server_cfg_dir = dir.path().join("server");
    let node_cfg_dir = dir.path().join("node");
    let node_state_dir = dir.path().join("node-state");

    // 1. Server --yes
    let mut server_out = Vec::new();
    let server_res = run_setup_server(
        SetupServerArgs {
            config_dir: Some(server_cfg_dir),
            hub: Some("ci-hub".to_string()),
            listen: Some("127.0.0.1:7420".to_string()),
            tracker_url: Some("https://127.0.0.1:7420".to_string()),
            ui_listen: Some("127.0.0.1:7425".to_string()),
            yes: true,
        },
        Cursor::new(b""),
        &mut server_out,
    )
    .await
    .unwrap();

    assert_eq!(server_res.hub_id, "ci-hub");
    assert_eq!(server_res.ui_listen_addr.as_deref(), Some("127.0.0.1:7425"));
    assert_eq!(server_res.ui_token.as_ref().map(|t| t.len()), Some(48));
    let server_out_str = String::from_utf8_lossy(&server_out);
    assert!(server_out_str.contains("--ui-listen 127.0.0.1:7425"));
    assert!(server_out_str.contains("AGENT_MESH_UI_TOKEN="));
    let caller_bundle = server_res.caller_bundle_path.unwrap();
    assert!(caller_bundle.exists());

    // 2. Node --yes (using --bundle, --caller-only? No, test executing peer --yes,
    //    but point HOME to TempDir? Better: test --yes with --caller-only or override HOME?
    //    Wait: in --yes mode, SKILL.md installs to default_skill_install_path() (~/.agents/...).
    //    Let's test --yes in ExecutingPeer mode and verify peer.toml is written cleanly.)
    let mut node_out = Vec::new();
    let node_res = run_setup_node(
        SetupNodeArgs {
            config_dir: Some(node_cfg_dir),
            state_dir: Some(node_state_dir),
            bundle: Some(caller_bundle),
            listen: Some("127.0.0.1:7421".to_string()),
            endpoint: Some("https://127.0.0.1:7421".to_string()),
            yes: true,
            ..Default::default()
        },
        Cursor::new(b""),
        &mut node_out,
    )
    .await
    .unwrap();

    let peer_cfg_path = node_res.peer_config_path.unwrap();
    assert!(peer_cfg_path.exists());
    let parsed: PeerConfig =
        toml::from_str(&std::fs::read_to_string(&peer_cfg_path).unwrap()).unwrap();
    assert_eq!(parsed.listen_addr, "127.0.0.1:7421");
    assert_eq!(parsed.advertise_endpoint, "https://127.0.0.1:7421");
    assert!(parsed.skills.iter().any(|s| s.skill_id == "echo-test"));
}

#[tokio::test]
async fn test_setup_node_antigravity_skill() {
    let dir = TempDir::new().unwrap();
    let server_cfg_dir = dir.path().join("server");
    let node_cfg_dir = dir.path().join("node");
    let node_state_dir = dir.path().join("node-state");

    let mut server_out = Vec::new();
    let server_res = run_setup_server(
        SetupServerArgs {
            config_dir: Some(server_cfg_dir),
            hub: Some("agy-hub".to_string()),
            listen: Some("127.0.0.1:7420".to_string()),
            tracker_url: Some("https://127.0.0.1:7420".to_string()),
            ui_listen: None,
            yes: true,
        },
        Cursor::new(b""),
        &mut server_out,
    )
    .await
    .unwrap();

    // Scripted node setup enabling antigravity skill:
    // 1. Role: 1 (Executing peer + caller)
    // 2. Listen: 127.0.0.1:7421
    // 3. Endpoint: https://127.0.0.1:7421
    // 4. State dir: default
    // 5. Max concurrency: 1
    // 6. Tags: os=linux
    // 7. echo-test: n
    // 8. claude-code: n
    // 9. codex: n
    // 10. antigravity: y (skill_id, description, model, mode, workdir)
    // 11. custom skill: n
    // 12. (Linux) systemd: n
    // 13. SKILL.md: n
    // 14. connectivity check: n
    // 15. start peer now: n
    let mut node_script = String::from(
        "1\n\
         127.0.0.1:7421\n\
         https://127.0.0.1:7421\n\
         \n\
         1\n\
         os=linux\n\
         n\n\
         n\n\
         n\n\
         y\n\
         antigravity\n\
         Headless Antigravity (agy) specialist\n\
         -\n\
         auto\n\
         -\n\
         n\n",
    );
    if cfg!(target_os = "linux") {
        node_script.push_str("n\n");
    }
    node_script.push_str("n\nn\nn\n");

    let mut node_out = Vec::new();
    let node_res = run_setup_node(
        SetupNodeArgs {
            config_dir: Some(node_cfg_dir),
            state_dir: Some(node_state_dir),
            bundle: server_res.caller_bundle_path,
            ..Default::default()
        },
        Cursor::new(node_script.as_bytes()),
        &mut node_out,
    )
    .await
    .unwrap();

    let peer_cfg_path = node_res.peer_config_path.unwrap();
    let raw = std::fs::read_to_string(&peer_cfg_path).unwrap();
    assert!(raw.contains("type = \"antigravity\""));
    assert!(raw.contains("mode = \"auto\""));

    let parsed: PeerConfig = toml::from_str(&raw).unwrap();
    let agy_skill = parsed
        .skills
        .iter()
        .find(|s| s.skill_id == "antigravity")
        .expect("expected antigravity skill");
    assert_eq!(agy_skill.driver.driver_type(), "antigravity");
}
