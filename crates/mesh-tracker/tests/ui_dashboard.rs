use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use mesh_core::{
    build_client_config, ca_init, cert_issue, CertRole, ControlMessage, CrlStore,
    ExpectedServerIdentity, IdentityBundle, PeerCard, PeerStatus, SkillDeclaration, SkillMode,
    SkillVisibility, TaskState, TaskTelemetryEvent, TrackerConfig, DEFAULT_CERT_TTL_DAYS,
    PROTOCOL_WS_V1,
};
use mesh_tracker::TrackerServer;
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};
use uuid::Uuid;

struct UiTestCluster {
    _dir: TempDir,
    hub_bundle: IdentityBundle,
    peer_a_bundle: IdentityBundle,
    initial_crl: mesh_core::SignedCrl,
    ca_pem: String,
    hub_id: String,
}

fn setup_cluster() -> UiTestCluster {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ca, initial_crl) = ca_init("ui-test-hub").expect("ca_init");
    let hub = cert_issue(
        &ca,
        "ui-test-hub",
        None,
        CertRole::Hub,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("hub cert");
    let peer_a = cert_issue(
        &ca,
        "ui-test-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .expect("peer-a cert");

    UiTestCluster {
        _dir: dir,
        hub_bundle: hub.bundle,
        peer_a_bundle: peer_a.bundle,
        initial_crl,
        ca_pem: ca.ca_pem,
        hub_id: ca.hub_id,
    }
}

async fn start_tracker_with_ui(
    cluster: &UiTestCluster,
    ui_token: Option<String>,
) -> (
    SocketAddr,
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let crl_path = cluster._dir.path().join("tracker-crl.json");
    let store = CrlStore::new(
        &cluster.ca_pem,
        &cluster.hub_id,
        Some(cluster.initial_crl.clone()),
        Some(crl_path.clone()),
    )
    .expect("init crl store");
    drop(store);

    let cfg = TrackerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        identity_file: PathBuf::from("unused.toml"),
        crl_path: Some(crl_path),
        ping_interval_secs: 30,
        eviction_timeout_secs: 60,
        ui_listen_addr: Some("127.0.0.1:0".to_string()),
        ui_token,
        ui_caller_identity: None,
    };

    let server = TrackerServer::bind(cfg, cluster.hub_bundle.clone())
        .await
        .expect("bind tracker");
    let tracker_addr = server.local_addr();
    let ui_addr = server.ui_local_addr().expect("ui_local_addr");
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await
    });

    (tracker_addr, ui_addr, tx, handle)
}

async fn connect_control_ws(
    addr: SocketAddr,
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

#[tokio::test]
async fn ui_auth_assets_and_login_flow() {
    let cluster = setup_cluster();
    let token = "test-secret-ui-token-0123456789abcdef".to_string();
    let (_tracker_addr, ui_addr, shutdown_tx, handle) =
        start_tracker_with_ui(&cluster, Some(token.clone())).await;

    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .expect("client");

    // 1. Unauthenticated GET / redirects 303 -> /login
    let root_resp = client
        .get(format!("http://{ui_addr}/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(root_resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        root_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/login")
    );

    // 2. Unauthenticated /ui/partials/inspect returns 401
    let partial_unauth = client
        .get(format!("http://{ui_addr}/ui/partials/inspect?id=hub"))
        .send()
        .await
        .expect("GET inspect unauth");
    assert_eq!(partial_unauth.status(), StatusCode::UNAUTHORIZED);

    // 3. Vendored offline assets return 200 without auth
    for asset in [
        "/assets/htmx.min.js",
        "/assets/sse.js",
        "/assets/styles.css",
        "/assets/app.js",
    ] {
        let resp = client
            .get(format!("http://{ui_addr}{asset}"))
            .send()
            .await
            .expect("asset GET");
        assert_eq!(resp.status(), StatusCode::OK, "asset {asset}");
    }

    // 4. Invalid token POST /login returns 401
    let bad_login = client
        .post(format!("http://{ui_addr}/login"))
        .form(&[("token", "wrong-token")])
        .send()
        .await
        .expect("POST /login bad");
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);

    // 5. Valid token POST /login sets HttpOnly cookie and grants GET /
    let good_login = client
        .post(format!("http://{ui_addr}/login"))
        .form(&[("token", token.as_str())])
        .send()
        .await
        .expect("POST /login good");
    assert_eq!(good_login.status(), StatusCode::SEE_OTHER);
    let set_cookie = good_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header")
        .to_string();
    assert!(set_cookie.contains("agent_mesh_ui="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));

    let cookie_pair = set_cookie.split(';').next().expect("cookie kv").to_string();

    let authed_root = client
        .get(format!("http://{ui_addr}/"))
        .header(reqwest::header::COOKIE, cookie_pair)
        .send()
        .await
        .expect("GET / authed");
    assert_eq!(authed_root.status(), StatusCode::OK);
    let body = authed_root.text().await.expect("body");
    assert!(body.contains(r#"id="sse-root""#));
    assert!(body.contains(r#"sse-connect="/ui/sse""#));
    assert!(body.contains("--ui-caller-identity"));

    let _ = shutdown_tx.send(());
    let _ = handle.await;
}

#[tokio::test]
async fn ui_bearer_inspect_and_task_event_sse_feed() {
    let cluster = setup_cluster();
    let token = "bearer-token-9876543210".to_string();
    let (tracker_addr, ui_addr, shutdown_tx, handle) =
        start_tracker_with_ui(&cluster, Some(token.clone())).await;

    // Connect peer-a and register with a live skill + tag
    let mut ws = connect_control_ws(tracker_addr, &cluster.peer_a_bundle).await;
    let register = ControlMessage::Register {
        card: PeerCard {
            peer_id: "peer-a".to_string(),
            endpoint: "https://127.0.0.1:9443".to_string(),
            protocol: PROTOCOL_WS_V1.to_string(),
            skills: vec![SkillDeclaration {
                skill_id: "code-review".to_string(),
                description: "Review <script>alert(1)</script> diffs".to_string(),
                driver_type: "claude-code".to_string(),
                visibility: SkillVisibility::Internal,
                mode: SkillMode::Live,
                agent_id: Some("reviewer-1".to_string()),
                timeout_secs: 600,
                max_artefact_bytes: 1024 * 1024,
            }],
            tags: vec!["gpu".to_string(), "rust".to_string()],
            max_concurrency: 4,
            active_tasks: 1,
            status: PeerStatus::Idle,
            last_seen_at: None,
        },
        crl_sequence: 1,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&register).unwrap().into(),
    ))
    .await
    .expect("send register");

    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = reqwest::Client::new();

    // Bearer auth on /ui/partials/inspect
    let inspect_peer = client
        .get(format!(
            "http://{ui_addr}/ui/partials/inspect?id=peer:peer-a"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("inspect peer");
    assert_eq!(inspect_peer.status(), StatusCode::OK);
    let peer_html = inspect_peer.text().await.unwrap();
    assert!(peer_html.contains("inspector-drawer"));
    assert!(peer_html.contains("load-bar"));
    assert!(peer_html.contains("gpu"));
    assert!(peer_html.contains("agent-mesh delegate --peer peer-a --skill code-review"));

    let inspect_skill = client
        .get(format!(
            "http://{ui_addr}/ui/partials/inspect?id=skill:peer-a:code-review"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("inspect skill");
    assert_eq!(inspect_skill.status(), StatusCode::OK);
    let skill_html = inspect_skill.text().await.unwrap();
    assert!(skill_html.contains("badge-live"));
    // Verify XSS escaping of description
    assert!(!skill_html.contains("<script>alert(1)</script>"));
    assert!(skill_html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    // Open SSE stream BEFORE sending TaskEvent
    let sse_resp = client
        .get(format!("http://{ui_addr}/ui/sse"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("GET /ui/sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // Send prompt-blind TaskEvent over Control WS
    let trace_id = Uuid::new_v4().to_string();
    let task_event = ControlMessage::TaskEvent {
        event: TaskTelemetryEvent {
            timestamp: Utc::now(),
            task_id: Uuid::new_v4(),
            trace_id: trace_id.clone(),
            call_chain: vec![
                "ui-test-hub/caller-1".to_string(),
                "ui-test-hub/peer-a/reviewer-1".to_string(),
            ],
            caller_peer_id: "caller-1".to_string(),
            caller_agent_id: Some("lead".to_string()),
            target_peer_id: "peer-a".to_string(),
            target_agent_id: "reviewer-1".to_string(),
            skill_id: "code-review".to_string(),
            mode: SkillMode::Live,
            state: TaskState::Completed,
            duration_ms: Some(420),
            error_code: None,
        },
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&task_event).unwrap().into(),
    ))
    .await
    .expect("send task event");

    // Read SSE chunks until we see the feed event with trace_card & badge-blind
    let mut collected = String::new();
    let deadline = tokio::time::sleep(Duration::from_secs(3));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => panic!("timed out waiting for SSE feed event; got: {collected}"),
            chunk = sse_stream.next() => {
                let bytes = chunk.expect("sse chunk").expect("sse ok");
                collected.push_str(&String::from_utf8_lossy(&bytes));
                if collected.contains("event: feed") && collected.contains(&trace_id) {
                    break;
                }
            }
        }
    }

    assert!(collected.contains("trace-card"));
    assert!(collected.contains("badge-blind"));
    assert!(collected.contains("data-node-inspect"));
    drop(sse_stream);

    // Also verify GET / renders the trace in the feed
    let dash = client
        .get(format!("http://{ui_addr}/"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("GET /");
    let dash_html = dash.text().await.unwrap();
    assert!(dash_html.contains(&trace_id));
    assert!(dash_html.contains("trace-card"));
    assert!(dash_html.contains("badge-blind"));

    let _ = ws.close(None).await;
    let _ = shutdown_tx.send(());
    let _ = handle.await;
}
