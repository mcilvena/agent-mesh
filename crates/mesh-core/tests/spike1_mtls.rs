use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use chrono::{Duration, Utc};
use rcgen::{
    CertificateParams, ExtendedKeyUsagePurpose, Ia5String, IsCa, KeyPair, KeyUsagePurpose, SanType,
    PKCS_ED25519,
};
use rustls::pki_types::ServerName;
use rustls::ProtocolVersion;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use uuid::Uuid;

use mesh_core::{
    build_client_config, build_outbound_trace, build_outbound_trace_for_agent, build_server_config,
    ca_init, cert_issue, child_trace_env, peer_identity_from_certs, validate_trace_envelope,
    validate_trace_envelope_for_agent, CertRole, ClusterCa, ControlMessage, CrlStore, ErrorCode,
    ExpectedServerIdentity, IdentityBundle, MeshError, PeerCard, PeerStatus, PeerWsMessage,
    SignedCrl, SkillDeclaration, SkillMode, SkillVisibility, TaskState, TaskTelemetryEvent,
    TraceEnvelope, TrackerConfig, DEFAULT_CERT_TTL_DAYS,
};

/// Spawns a single-accept TLS 1.3 mTLS server on `127.0.0.1:0` and returns its bound address
/// and a join handle resolving to the server-side handshake result (with verified `PeerIdentity`).
async fn spawn_mtls_server(
    server_config: Arc<rustls::ServerConfig>,
) -> (
    SocketAddr,
    tokio::task::JoinHandle<std::result::Result<mesh_core::PeerIdentity, String>>,
) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let acceptor = TlsAcceptor::from(server_config);

    let handle = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut tls = acceptor.accept(tcp).await.map_err(|e| e.to_string())?;
        let (_, conn) = tls.get_ref();
        assert_eq!(conn.protocol_version(), Some(ProtocolVersion::TLSv1_3));
        let certs = conn
            .peer_certificates()
            .ok_or_else(|| "missing peer certs".to_string())?;
        let identity = peer_identity_from_certs(certs).map_err(|e| e.to_string())?;
        tls.write_all(b"ok").await.map_err(|e| e.to_string())?;
        let _ = tls.shutdown().await;
        Ok(identity)
    });

    (addr, handle)
}

/// Connects to `addr` over raw loopback IP `127.0.0.1` using the given `ClientConfig`.
async fn connect_mtls_client(
    addr: SocketAddr,
    client_config: Arc<rustls::ClientConfig>,
) -> std::result::Result<ProtocolVersion, String> {
    let tcp = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
    let connector = TlsConnector::from(client_config);
    // Dial by raw IP — ServerCertVerifier must pin on URI SAN, ignoring ServerName.
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 2];
    tls.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
    assert_eq!(&buf, b"ok");
    let (_, conn) = tls.get_ref();
    Ok(conn.protocol_version().expect("protocol version"))
}

fn issue_expired_peer_cert(ca: &ClusterCa, hub_id: &str, peer_id: &str) -> IdentityBundle {
    let ca_key = KeyPair::from_pem(&ca.ca_key_pem).unwrap();
    let ca_params = CertificateParams::from_ca_cert_pem(&ca.ca_pem).unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let leaf_key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::NoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let uri = format!("urn:agent-mesh:{hub_id}:peer:{peer_id}");
    params.subject_alt_names = vec![SanType::URI(Ia5String::try_from(uri).unwrap())];
    let now = Utc::now();
    params.not_before =
        time::OffsetDateTime::from_unix_timestamp((now - Duration::hours(48)).timestamp()).unwrap();
    params.not_after =
        time::OffsetDateTime::from_unix_timestamp((now - Duration::hours(24)).timestamp()).unwrap();

    let cert = params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();
    IdentityBundle {
        hub_id: hub_id.to_string(),
        role: CertRole::Peer,
        peer_id: Some(peer_id.to_string()),
        ca_pem: ca.ca_pem.clone(),
        cert_pem: cert.pem(),
        key_pem: leaf_key.serialize_pem(),
        tracker_url: None,
    }
}

#[tokio::test]
async fn valid_mtls_peer_to_hub_and_peer_to_peer_over_loopback_ip() {
    let (ca, crl) = ca_init("dev-hub").expect("ca_init");
    let hub = cert_issue(
        &ca,
        "dev-hub",
        None,
        CertRole::Hub,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let peer_a = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-a"),
        CertRole::Peer,
        Some("alice"),
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let peer_b = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-b"),
        CertRole::Peer,
        Some("bob"),
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();

    let store = CrlStore::new(&ca.ca_pem, "dev-hub", Some(crl), None).unwrap();

    // 1. Peer-to-hub
    let hub_srv_cfg = build_server_config(&hub.bundle, store.clone(), false).unwrap();
    let (hub_addr, hub_handle) = spawn_mtls_server(hub_srv_cfg).await;
    let client_to_hub =
        build_client_config(&peer_a.bundle, store.clone(), ExpectedServerIdentity::Hub).unwrap();
    let proto = connect_mtls_client(hub_addr, client_to_hub)
        .await
        .expect("peer-to-hub handshake");
    assert_eq!(proto, ProtocolVersion::TLSv1_3);
    let verified_client = hub_handle.await.unwrap().expect("server accepted");
    assert_eq!(verified_client.hub_id, "dev-hub");
    assert_eq!(verified_client.role, CertRole::Peer);
    assert_eq!(verified_client.peer_id.as_deref(), Some("peer-a"));

    // 2. Peer-to-peer
    let peer_b_srv_cfg = build_server_config(&peer_b.bundle, store.clone(), false).unwrap();
    let (peer_b_addr, peer_b_handle) = spawn_mtls_server(peer_b_srv_cfg).await;
    let client_to_b = build_client_config(
        &peer_a.bundle,
        store,
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    let proto = connect_mtls_client(peer_b_addr, client_to_b)
        .await
        .expect("peer-to-peer handshake");
    assert_eq!(proto, ProtocolVersion::TLSv1_3);
    let verified_client = peer_b_handle.await.unwrap().expect("server accepted");
    assert_eq!(verified_client.peer_id.as_deref(), Some("peer-a"));
}

#[tokio::test]
async fn wrong_ca_fails_handshake() {
    let (ca1, crl1) = ca_init("dev-hub").unwrap();
    let (ca2, crl2) = ca_init("dev-hub").unwrap();

    let server_b = cert_issue(
        &ca1,
        "dev-hub",
        Some("peer-b"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let rogue_a = cert_issue(
        &ca2,
        "dev-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();

    let store1 = CrlStore::new(&ca1.ca_pem, "dev-hub", Some(crl1), None).unwrap();
    let store2 = CrlStore::new(&ca2.ca_pem, "dev-hub", Some(crl2), None).unwrap();

    let srv_cfg = build_server_config(&server_b.bundle, store1, false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;

    // Client trusts CA2, server presents CA1 cert -> fails; server also rejects CA2 client.
    let cli_cfg = build_client_config(
        &rogue_a.bundle,
        store2,
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    let cli_res = connect_mtls_client(addr, cli_cfg).await;
    assert!(cli_res.is_err(), "wrong CA must fail client handshake");
    let srv_res = srv_handle.await.unwrap();
    assert!(srv_res.is_err(), "wrong CA must fail server handshake");
}

#[tokio::test]
async fn expired_cert_fails_handshake_on_both_sides() {
    let (ca, crl) = ca_init("dev-hub").unwrap();
    let valid_b = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-b"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let valid_a = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let expired_a = issue_expired_peer_cert(&ca, "dev-hub", "peer-a");
    let expired_b = issue_expired_peer_cert(&ca, "dev-hub", "peer-b");

    let store = CrlStore::new(&ca.ca_pem, "dev-hub", Some(crl), None).unwrap();

    // Expired client cert rejected by server
    let srv_cfg = build_server_config(&valid_b.bundle, store.clone(), false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    let cli_cfg = build_client_config(
        &expired_a,
        store.clone(),
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());

    // Expired server cert rejected by client
    let srv_cfg = build_server_config(&expired_b, store.clone(), false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    let cli_cfg = build_client_config(
        &valid_a.bundle,
        store,
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());
}

#[tokio::test]
async fn mismatched_peer_id_uri_san_fails_handshake() {
    let (ca, crl) = ca_init("dev-hub").unwrap();
    let peer_a = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let peer_c = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-c"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let store = CrlStore::new(&ca.ca_pem, "dev-hub", Some(crl), None).unwrap();

    // Server presents peer-c, but client expects peer-b
    let srv_cfg = build_server_config(&peer_c.bundle, store.clone(), false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    let cli_cfg = build_client_config(
        &peer_a.bundle,
        store.clone(),
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());

    // Server presents peer-c, but client expects Hub
    let srv_cfg = build_server_config(&peer_c.bundle, store.clone(), false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    let cli_cfg = build_client_config(&peer_a.bundle, store, ExpectedServerIdentity::Hub).unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());
}

#[tokio::test]
async fn revoked_cert_fails_handshake_on_both_sides() {
    let (ca, crl1) = ca_init("dev-hub").unwrap();
    let peer_a = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-a"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let peer_b = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-b"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();

    // Server revokes peer-a
    let server_store = CrlStore::new(&ca.ca_pem, "dev-hub", Some(crl1.clone()), None).unwrap();
    let client_store = CrlStore::new(&ca.ca_pem, "dev-hub", Some(crl1.clone()), None).unwrap();

    let crl2 = crl1
        .revoke(
            &ca,
            &peer_a.serial_hex,
            Some("peer-a".to_string()),
            Some("compromised".to_string()),
        )
        .unwrap();
    server_store.apply_update(crl2.clone()).unwrap();

    let srv_cfg = build_server_config(&peer_b.bundle, server_store.clone(), false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    let cli_cfg = build_client_config(
        &peer_a.bundle,
        client_store.clone(),
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());

    // Client revokes peer-b
    let crl3 = crl2
        .revoke(
            &ca,
            &peer_b.serial_hex,
            Some("peer-b".to_string()),
            Some("decommissioned".to_string()),
        )
        .unwrap();
    client_store.apply_update(crl3).unwrap();

    // New server with fresh peer-c? No, test peer-b server rejected by client_store
    let srv_cfg = build_server_config(&peer_b.bundle, server_store, false).unwrap();
    let (addr, srv_handle) = spawn_mtls_server(srv_cfg).await;
    // Use a non-revoked peer-c client
    let peer_c = cert_issue(
        &ca,
        "dev-hub",
        Some("peer-c"),
        CertRole::Peer,
        None,
        DEFAULT_CERT_TTL_DAYS,
        None,
    )
    .unwrap();
    let cli_cfg = build_client_config(
        &peer_c.bundle,
        client_store,
        ExpectedServerIdentity::Peer("peer-b".to_string()),
    )
    .unwrap();
    assert!(connect_mtls_client(addr, cli_cfg).await.is_err());
    assert!(srv_handle.await.unwrap().is_err());
}

#[test]
fn crl_monotonic_anti_replay_and_forgery_rejection_and_persistence() {
    let tmp = tempfile::tempdir().unwrap();
    let crl_path = tmp.path().join("crl.json");

    let (ca, crl1) = ca_init("dev-hub").unwrap();
    let (other_ca, other_crl) = ca_init("dev-hub").unwrap();

    let store = CrlStore::new(&ca.ca_pem, "dev-hub", None, Some(crl_path.clone())).unwrap();
    assert_eq!(store.current_sequence(), 0);
    assert_eq!(store.apply_update(crl1.clone()).unwrap(), 1);
    assert!(crl_path.exists());

    // Replay same sequence 1 -> rejected
    let err = store.apply_update(crl1.clone()).unwrap_err();
    assert!(matches!(
        err,
        MeshError::CrlReplay {
            incoming: 1,
            current: 1
        }
    ));

    // Advance to sequence 2
    let crl2 = crl1
        .revoke(&ca, "deadbeef", Some("revoked-peer".to_string()), None)
        .unwrap();
    assert_eq!(store.apply_update(crl2.clone()).unwrap(), 2);
    assert!(store.is_revoked("deadbeef", None));
    assert!(store.is_revoked("0000", Some("revoked-peer")));

    // Downgrade to sequence 1 -> rejected
    let err = store.apply_update(crl1).unwrap_err();
    assert!(matches!(
        err,
        MeshError::CrlReplay {
            incoming: 1,
            current: 2
        }
    ));

    // Forged signature (signed by wrong CA) -> rejected
    let forged = SignedCrl {
        sequence: 3,
        ..other_crl
    };
    assert!(matches!(
        store.apply_update(forged).unwrap_err(),
        MeshError::CrlSignature(_)
    ));

    // Tampered entry on valid CRL -> rejected
    let mut tampered = crl2.revoke(&ca, "cafebabe", None, None).unwrap();
    tampered.entries[0].serial_hex = "ffffffff".to_string();
    assert!(matches!(
        store.apply_update(tampered).unwrap_err(),
        MeshError::CrlSignature(_)
    ));

    // Persistence reload into fresh CrlStore
    let reloaded = CrlStore::new(&ca.ca_pem, "dev-hub", None, Some(crl_path)).unwrap();
    assert_eq!(reloaded.current_sequence(), 2);
    assert!(reloaded.is_revoked("deadbeef", None));
    drop(other_ca);
}

#[test]
fn guardrails_loop_depth_deadline_and_env_propagation() {
    let now = Utc::now();
    let valid = TraceEnvelope {
        trace_id: "trace-1".to_string(),
        call_chain: vec!["dev/peer-a".to_string()],
        max_depth: 3,
        deadline_at: now + Duration::seconds(60),
        sponsor: Some("alice".to_string()),
    };
    assert!(validate_trace_envelope(&valid, "dev", "peer-b", now).is_ok());

    // Loop detected
    let err = validate_trace_envelope(&valid, "dev", "peer-a", now).unwrap_err();
    assert!(matches!(
        err,
        MeshError::Guardrail {
            code: ErrorCode::LoopDetected,
            ..
        }
    ));

    // Max depth exceeded
    let deep = TraceEnvelope {
        call_chain: vec![
            "dev/p1".to_string(),
            "dev/p2".to_string(),
            "dev/p3".to_string(),
        ],
        max_depth: 3,
        ..valid.clone()
    };
    let err = validate_trace_envelope(&deep, "dev", "p4", now).unwrap_err();
    assert!(matches!(
        err,
        MeshError::Guardrail {
            code: ErrorCode::MaxDepthExceeded,
            ..
        }
    ));

    // Deadline expired
    let expired = TraceEnvelope {
        deadline_at: now - Duration::seconds(1),
        ..valid.clone()
    };
    let err = validate_trace_envelope(&expired, "dev", "peer-b", now).unwrap_err();
    assert!(matches!(
        err,
        MeshError::Guardrail {
            code: ErrorCode::DeadlineExpired,
            ..
        }
    ));

    // Child env propagation
    let env = child_trace_env(&valid, "dev", "peer-b");
    assert!(env
        .iter()
        .any(|(k, v)| k == "AGENT_MESH_CALL_CHAIN" && v == "dev/peer-a,dev/peer-b"));

    let child_trace = build_outbound_trace(Some(&valid), "dev", "peer-b", 300, None);
    assert_eq!(child_trace.trace_id, "trace-1");
    assert_eq!(child_trace.call_chain, vec!["dev/peer-a", "dev/peer-b"]);
    assert_eq!(child_trace.deadline_at, valid.deadline_at);
}

#[test]
fn identity_bundle_0600_permissions_and_wire_json_tags() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer.toml");

    let (ca, crl) = ca_init("dev").unwrap();
    let issued = cert_issue(
        &ca,
        "dev",
        Some("peer-a"),
        CertRole::Peer,
        None,
        90,
        Some("https://127.0.0.1:7420"),
    )
    .unwrap();
    issued.bundle.save_toml(&path).unwrap();
    let loaded = IdentityBundle::load_toml(&path).unwrap();
    assert_eq!(loaded, issued.bundle);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            IdentityBundle::load_toml(&path).unwrap_err(),
            MeshError::Identity(_)
        ));
    }

    let reg = ControlMessage::Register {
        card: PeerCard {
            peer_id: "peer-a".to_string(),
            endpoint: "https://127.0.0.1:7421".to_string(),
            protocol: "ws-v1".to_string(),
            skills: vec![SkillDeclaration {
                skill_id: "rust-review".to_string(),
                description: "Reviews Rust code".to_string(),
                driver_type: "command".to_string(),
                visibility: SkillVisibility::default(),
                mode: Default::default(),
                agent_id: None,
                timeout_secs: 600,
                max_artefact_bytes: 52_428_800,
            }],
            tags: vec!["os=linux".to_string()],
            max_concurrency: 2,
            active_tasks: 0,
            status: PeerStatus::Idle,
            last_seen_at: None,
        },
        crl_sequence: crl.sequence,
    };
    let json = serde_json::to_string(&reg).unwrap();
    assert!(json.contains(r#""type":"REGISTER""#));
    assert!(json.contains(r#""visibility":"internal""#));

    let status_msg = PeerWsMessage::TaskStatus {
        task_id: Uuid::new_v4(),
        state: TaskState::InputRequired,
        message: None,
        question: Some("Which branch?".to_string()),
        result: None,
        artifacts: vec![],
    };
    let status_json = serde_json::to_string(&status_msg).unwrap();
    assert!(status_json.contains(r#""type":"TASK_STATUS""#));
    assert!(status_json.contains(r#""state":"INPUT_REQUIRED""#));
}

#[test]
fn agent_scoped_loop_detection_allows_different_agents_on_same_peer() {
    let trace = build_outbound_trace_for_agent(
        None,
        "dev",
        "omarchy-local",
        Some("readme-reviewer"),
        600,
        None,
    );
    assert_eq!(trace.call_chain, vec!["dev/omarchy-local/readme-reviewer"]);

    // Same peer, different agent -> allowed
    validate_trace_envelope_for_agent(
        &trace,
        "dev",
        "omarchy-local",
        Some("echo-test"),
        Utc::now(),
    )
    .expect("different agent on same peer must be allowed");

    // Same peer, same agent -> LOOP_DETECTED
    let err = validate_trace_envelope_for_agent(
        &trace,
        "dev",
        "omarchy-local",
        Some("readme-reviewer"),
        Utc::now(),
    )
    .unwrap_err();
    match err {
        MeshError::Guardrail { code, .. } => assert_eq!(code, ErrorCode::LoopDetected),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn task_telemetry_event_and_control_message_round_trip() {
    let event = TaskTelemetryEvent {
        timestamp: Utc::now(),
        task_id: Uuid::new_v4(),
        trace_id: "trace-123".to_string(),
        call_chain: vec!["dev/caller-1/agent-a".to_string()],
        caller_peer_id: "caller-1".to_string(),
        caller_agent_id: Some("agent-a".to_string()),
        target_peer_id: "peer-1".to_string(),
        target_agent_id: "agent-b".to_string(),
        skill_id: "rust-review".to_string(),
        mode: SkillMode::Live,
        state: TaskState::Completed,
        duration_ms: Some(42),
        error_code: None,
    };
    let msg = ControlMessage::TaskEvent {
        event: event.clone(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains(r#""type":"TASK_EVENT""#));
    assert!(!json.contains("prompt"));
    assert!(!json.contains("output"));
    assert!(!json.contains("question"));
    assert!(!json.contains("artefact"));

    let decoded: ControlMessage = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, msg);
}

#[test]
fn tracker_config_ui_fields_optional_backward_compat() {
    let minimal = r#"
listen_addr = "127.0.0.1:7420"
identity_file = "/etc/mesh/hub.toml"
"#;
    let parsed: TrackerConfig = toml::from_str(minimal).unwrap();
    assert_eq!(parsed.ui_listen_addr, None);
    assert_eq!(parsed.ui_token, None);
    assert_eq!(parsed.ui_caller_identity, None);

    let with_ui = r#"
listen_addr = "127.0.0.1:7420"
identity_file = "/etc/mesh/hub.toml"
ui_listen_addr = "127.0.0.1:7430"
ui_token = "secret-ui-token"
ui_caller_identity = "/etc/mesh/ui-caller.toml"
"#;
    let parsed_ui: TrackerConfig = toml::from_str(with_ui).unwrap();
    assert_eq!(parsed_ui.ui_listen_addr.as_deref(), Some("127.0.0.1:7430"));
    assert_eq!(parsed_ui.ui_token.as_deref(), Some("secret-ui-token"));
    assert_eq!(
        parsed_ui.ui_caller_identity.as_deref(),
        Some(std::path::Path::new("/etc/mesh/ui-caller.toml"))
    );
}
