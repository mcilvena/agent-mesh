use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mesh_core::{
    build_client_config, ca_init, cert_issue, CertRole, ClusterStatus, ControlMessage, CrlStore,
    ExpectedServerIdentity, IdentityBundle, PeerCard, PeerStatus, SignedCrl, SkillDeclaration,
    SkillVisibility, TrackerConfig, DEFAULT_CERT_TTL_DAYS, PROTOCOL_WS_V1,
};
use mesh_tracker::TrackerServer;
use reqwest::StatusCode;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

struct TestCluster {
    _dir: TempDir,
    ca: mesh_core::ClusterCa,
    initial_crl: SignedCrl,
    hub_bundle: IdentityBundle,
    caller_bundle: IdentityBundle,
    peer_a_bundle: IdentityBundle,
    peer_b_bundle: IdentityBundle,
    peer_c_bundle: IdentityBundle,
}

fn setup_cluster() -> TestCluster {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ca, initial_crl) = ca_init("test-hub").expect("ca_init");
    let hub = cert_issue(
        &ca,
        "test-hub",
        None,
        CertRole::Hub,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("hub cert");
    let caller = cert_issue(
        &ca,
        "test-hub",
        Some("caller-1"),
        CertRole::Peer,
        Some("alice"),
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("caller cert");
    let peer_a = cert_issue(
        &ca,
        "test-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("peer-a cert");
    let peer_b = cert_issue(
        &ca,
        "test-hub",
        Some("peer-b"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("peer-b cert");
    let peer_c = cert_issue(
        &ca,
        "test-hub",
        Some("peer-c"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("peer-c cert");

    TestCluster {
        _dir: dir,
        ca,
        initial_crl,
        hub_bundle: hub.bundle,
        caller_bundle: caller.bundle,
        peer_a_bundle: peer_a.bundle,
        peer_b_bundle: peer_b.bundle,
        peer_c_bundle: peer_c.bundle,
    }
}

async fn start_tracker(
    cluster: &TestCluster,
    ping_interval_secs: u64,
    eviction_timeout_secs: u64,
) -> (
    std::net::SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let crl_path = cluster._dir.path().join("tracker-crl.json");
    let store = CrlStore::new(
        &cluster.ca.ca_pem,
        &cluster.ca.hub_id,
        Some(cluster.initial_crl.clone()),
        Some(crl_path.clone()),
    )
    .expect("init crl store");
    drop(store);

    let cfg = TrackerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        identity_file: PathBuf::from("unused.toml"),
        crl_path: Some(crl_path),
        ping_interval_secs,
        eviction_timeout_secs,
        ui_listen_addr: None,
        ui_token: None,
        ui_caller_identity: None,
    };

    let server = TrackerServer::bind(cfg, cluster.hub_bundle.clone())
        .await
        .expect("bind tracker");
    let addr = server.local_addr();
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await
    });

    (addr, tx, handle)
}

fn build_http_client(bundle: &IdentityBundle) -> reqwest::Client {
    let crl_store = CrlStore::new(&bundle.ca_pem, &bundle.hub_id, None, None).expect("crl store");
    let tls = build_client_config(bundle, crl_store, ExpectedServerIdentity::Hub)
        .expect("client tls config");
    reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .build()
        .expect("reqwest client")
}

async fn connect_control_ws(
    addr: std::net::SocketAddr,
    bundle: &IdentityBundle,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let crl_store = CrlStore::new(&bundle.ca_pem, &bundle.hub_id, None, None).expect("crl store");
    let tls = build_client_config(bundle, crl_store, ExpectedServerIdentity::Hub)
        .expect("client tls config");
    let url = format!("wss://{addr}/v1/control");
    let (ws, _) = connect_async_tls_with_config(url, None, false, Some(Connector::Rustls(tls)))
        .await
        .expect("connect control ws");
    ws
}

fn make_card(
    peer_id: &str,
    skills: Vec<&str>,
    tags: Vec<&str>,
    max_concurrency: u32,
    active_tasks: u32,
    status: PeerStatus,
) -> PeerCard {
    PeerCard {
        peer_id: peer_id.to_string(),
        endpoint: format!("https://127.0.0.1:9000/{peer_id}"),
        protocol: PROTOCOL_WS_V1.to_string(),
        skills: skills
            .into_iter()
            .map(|id| SkillDeclaration {
                skill_id: id.to_string(),
                description: format!("skill {id}"),
                driver_type: "command".to_string(),
                visibility: SkillVisibility::Internal,
                mode: Default::default(),
                agent_id: None,
                timeout_secs: 60,
                max_artefact_bytes: 1024,
            })
            .collect(),
        tags: tags.into_iter().map(String::from).collect(),
        max_concurrency,
        active_tasks,
        status,
        last_seen_at: None,
    }
}

#[tokio::test]
async fn register_overrides_spoofed_peer_id_with_cert_uri_san() {
    let cluster = setup_cluster();
    let (addr, shutdown_tx, handle) = start_tracker(&cluster, 5, 15).await;

    let mut ws = connect_control_ws(addr, &cluster.peer_a_bundle).await;
    // Peer A sends a spoofed peer_id in JSON.
    let spoofed_card = make_card(
        "evil-spoofed-id",
        vec!["rust-review"],
        vec!["os=linux"],
        2,
        0,
        PeerStatus::Idle,
    );
    let msg = ControlMessage::Register {
        card: spoofed_card,
        crl_sequence: cluster.initial_crl.sequence,
    };
    ws.send(WsMessage::Text(serde_json::to_string(&msg).unwrap().into()))
        .await
        .unwrap();

    // Give tracker a moment to process registration.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let client = build_http_client(&cluster.caller_bundle);
    let peers: Vec<PeerCard> = client
        .get(format!("https://{addr}/v1/peers"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].peer_id, "peer-a");
    assert!(peers[0].last_seen_at.is_some());

    let _ = ws.close(None).await;
    let _ = shutdown_tx.send(());
    let _ = handle.await;
}

#[tokio::test]
async fn peers_filtering_and_deterministic_sorting() {
    let cluster = setup_cluster();
    let (addr, shutdown_tx, handle) = start_tracker(&cluster, 5, 15).await;

    let mut ws_a = connect_control_ws(addr, &cluster.peer_a_bundle).await;
    let mut ws_b = connect_control_ws(addr, &cluster.peer_b_bundle).await;
    let mut ws_c = connect_control_ws(addr, &cluster.peer_c_bundle).await;

    // peer-a: Idle, max 2, active 1 -> 1 spare slot
    let card_a = make_card(
        "peer-a",
        vec!["ui-design", "rust-review"],
        vec!["os=linux", "gpu=true"],
        2,
        1,
        PeerStatus::Idle,
    );
    // peer-b: Idle, max 4, active 1 -> 3 spare slots
    let card_b = make_card(
        "peer-b",
        vec!["ui-design"],
        vec!["os=linux", "gpu=true"],
        4,
        1,
        PeerStatus::Idle,
    );
    // peer-c: Busy, max 2, active 2 -> 0 spare slots
    let card_c = make_card(
        "peer-c",
        vec!["ui-design"],
        vec!["os=linux", "gpu=true"],
        2,
        2,
        PeerStatus::Busy,
    );

    for (ws, card) in [
        (&mut ws_a, card_a),
        (&mut ws_b, card_b),
        (&mut ws_c, card_c),
    ] {
        let msg = ControlMessage::Register {
            card,
            crl_sequence: cluster.initial_crl.sequence,
        };
        ws.send(WsMessage::Text(serde_json::to_string(&msg).unwrap().into()))
            .await
            .unwrap();
    }

    tokio::time::sleep(Duration::from_millis(50)).await;
    let client = build_http_client(&cluster.caller_bundle);

    // Filter by skill + multiple tags, exclude busy (default)
    let peers: Vec<PeerCard> = client
        .get(format!(
            "https://{addr}/v1/peers?skill=ui-design&tag=os=linux&tag=gpu=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        peers.iter().map(|p| p.peer_id.as_str()).collect::<Vec<_>>(),
        vec!["peer-b", "peer-a"]
    );

    // Include busy -> peer-c appears last
    let all_peers: Vec<PeerCard> = client
        .get(format!(
            "https://{addr}/v1/peers?skill=ui-design&include_busy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        all_peers
            .iter()
            .map(|p| p.peer_id.as_str())
            .collect::<Vec<_>>(),
        vec!["peer-b", "peer-a", "peer-c"]
    );

    // LoadUpdate on peer-a -> active_tasks=0 (now 2 spare slots), peer-b still has 3 spare slots
    // Also test tie-break by peer_id ASC when spare_slots match: set peer-b active_tasks=2 (2 spare slots)
    ws_a.send(WsMessage::Text(
        serde_json::to_string(&ControlMessage::LoadUpdate {
            active_tasks: 0,
            status: PeerStatus::Idle,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    ws_b.send(WsMessage::Text(
        serde_json::to_string(&ControlMessage::LoadUpdate {
            active_tasks: 2,
            status: PeerStatus::Idle,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    let tied: Vec<PeerCard> = client
        .get(format!("https://{addr}/v1/peers?skill=ui-design"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Both have 2 spare slots -> sorted by peer_id ASC ("peer-a" < "peer-b")
    assert_eq!(
        tied.iter().map(|p| p.peer_id.as_str()).collect::<Vec<_>>(),
        vec!["peer-a", "peer-b"]
    );

    // Check /v1/cluster
    let status: ClusterStatus = client
        .get(format!("https://{addr}/v1/cluster"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.hub_id, "test-hub");
    assert_eq!(status.crl_sequence, cluster.initial_crl.sequence);
    assert_eq!(status.peers.len(), 3);

    let _ = ws_a.close(None).await;
    let _ = ws_b.close(None).await;
    let _ = ws_c.close(None).await;
    let _ = shutdown_tx.send(());
    let _ = handle.await;
}

#[tokio::test]
async fn post_crl_anti_replay_and_ws_broadcast() {
    let cluster = setup_cluster();
    let (addr, shutdown_tx, handle) = start_tracker(&cluster, 5, 15).await;

    // Peer A connects claiming crl_sequence = 0 (lags behind initial sequence 1)
    let mut ws_a = connect_control_ws(addr, &cluster.peer_a_bundle).await;
    ws_a.send(WsMessage::Text(
        serde_json::to_string(&ControlMessage::Register {
            card: make_card("peer-a", vec!["s1"], vec![], 1, 0, PeerStatus::Idle),
            crl_sequence: 0,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    // Tracker should immediately push CRL_UPDATE (sequence 1)
    let frame = tokio::time::timeout(Duration::from_secs(2), ws_a.next())
        .await
        .expect("timeout waiting for initial CRL_UPDATE")
        .expect("ws stream")
        .expect("ws frame");
    match frame {
        WsMessage::Text(txt) => {
            let msg: ControlMessage = serde_json::from_str(&txt).unwrap();
            match msg {
                ControlMessage::CrlUpdate { crl } => assert_eq!(crl.sequence, 1),
                other => panic!("expected CrlUpdate, got {other:?}"),
            }
        }
        other => panic!("expected text frame, got {other:?}"),
    }

    let client = build_http_client(&cluster.caller_bundle);

    // Replay of sequence 1 -> 409 Conflict
    let replay_resp = client
        .post(format!("https://{addr}/v1/crl"))
        .json(&cluster.initial_crl)
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::CONFLICT);

    // Invalid signature -> 400 Bad Request
    let mut bad_crl = cluster
        .initial_crl
        .revoke(&cluster.ca, "deadbeef", Some("peer-c".to_string()), None)
        .unwrap();
    bad_crl.signature_hex = "00".repeat(64);
    let bad_resp = client
        .post(format!("https://{addr}/v1/crl"))
        .json(&bad_crl)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // Valid newer CRL (sequence 2) -> 200 OK + broadcast over Control WS
    let newer_crl = cluster
        .initial_crl
        .revoke(
            &cluster.ca,
            "010203",
            Some("peer-c".to_string()),
            Some("retired".to_string()),
        )
        .unwrap();
    let ok_resp = client
        .post(format!("https://{addr}/v1/crl"))
        .json(&newer_crl)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    // Verify GET /v1/crl reflects sequence 2
    let fetched: SignedCrl = client
        .get(format!("https://{addr}/v1/crl"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched.sequence, 2);

    // Verify peer-a received CRL_UPDATE (sequence 2)
    let frame2 = tokio::time::timeout(Duration::from_secs(2), ws_a.next())
        .await
        .expect("timeout waiting for broadcast CRL_UPDATE")
        .expect("ws stream")
        .expect("ws frame");
    match frame2 {
        WsMessage::Text(txt) => {
            let msg: ControlMessage = serde_json::from_str(&txt).unwrap();
            match msg {
                ControlMessage::CrlUpdate { crl } => assert_eq!(crl.sequence, 2),
                other => panic!("expected CrlUpdate, got {other:?}"),
            }
        }
        other => panic!("expected text frame, got {other:?}"),
    }

    let _ = ws_a.close(None).await;
    let _ = shutdown_tx.send(());
    let _ = handle.await;
}

#[tokio::test]
async fn silence_evicts_unresponsive_peer() {
    let cluster = setup_cluster();
    // Configure short ping (1s) and eviction timeout (2s)
    let (addr, shutdown_tx, handle) = start_tracker(&cluster, 1, 2).await;

    let mut ws = connect_control_ws(addr, &cluster.peer_a_bundle).await;
    ws.send(WsMessage::Text(
        serde_json::to_string(&ControlMessage::Register {
            card: make_card("peer-a", vec!["s1"], vec![], 1, 0, PeerStatus::Idle),
            crl_sequence: cluster.initial_crl.sequence,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;

    let client = build_http_client(&cluster.caller_bundle);
    let before: Vec<PeerCard> = client
        .get(format!("https://{addr}/v1/peers"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before.len(), 1);

    // Do NOT poll `ws`, so no Pong frames are sent back. Wait past 2s eviction timeout.
    tokio::time::sleep(Duration::from_millis(2400)).await;

    let after: Vec<PeerCard> = client
        .get(format!("https://{addr}/v1/peers"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(after.is_empty(), "expected unresponsive peer to be evicted");

    drop(ws);
    let _ = shutdown_tx.send(());
    let _ = handle.await;
}
