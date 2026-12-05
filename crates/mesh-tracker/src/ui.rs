use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use chrono::Utc;
use futures_util::stream::Stream;
use futures_util::{SinkExt, StreamExt};
use mesh_core::{
    build_client_config, CrlStore, ExpectedServerIdentity, IdentityBundle, PeerCard, PeerStatus,
    PeerWsMessage, TaskState, TraceEnvelope, DEFAULT_MAX_DEPTH,
};
use rand::RngCore;
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};
use uuid::Uuid;

use crate::handlers::sort_peers;
use crate::state::{TrackerState, UiChangeKind};
use crate::ui_render::{
    render_dashboard, render_feed, render_inspect_drawer, render_kpis, render_login_page,
    render_playground_input_required, render_playground_terminal, render_topology,
};

const COOKIE_NAME: &str = "agent_mesh_ui";

const HTMX_JS: &str = include_str!("../ui/vendor/htmx.min.js");
const SSE_JS: &str = include_str!("../ui/vendor/sse.js");
const STYLES_CSS: &str = include_str!("../ui/styles.css");
const APP_JS: &str = include_str!("../ui/app.js");

/// Shared state for the Hub Web UI HTTP server.
#[derive(Clone)]
pub struct UiState {
    pub tracker: Arc<TrackerState>,
    pub token: String,
}

/// Generates a random 32-byte (64 hex chars) UI access token.
pub fn generate_ui_token() -> String {
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

/// Builds the Axum router for the Hub Web UI (plain HTTP, token-authenticated).
pub fn ui_router(tracker: Arc<TrackerState>, token: String) -> Router {
    let ui_state = UiState { tracker, token };

    let protected = Router::new()
        .route("/", get(get_dashboard))
        .route("/ui/partials/inspect", get(get_inspect))
        .route("/ui/sse", get(get_sse))
        .route("/ui/playground/delegate", post(post_playground_delegate))
        .route("/ui/playground/reply", post(post_playground_reply))
        .route("/ui/playground/cancel", post(post_playground_cancel))
        .route_layer(middleware::from_fn_with_state(
            ui_state.clone(),
            require_ui_auth,
        ));

    Router::new()
        .route("/assets/htmx.min.js", get(asset_htmx))
        .route("/assets/sse.js", get(asset_sse))
        .route("/assets/styles.css", get(asset_styles))
        .route("/assets/app.js", get(asset_app))
        .route("/login", get(get_login).post(post_login))
        .route("/logout", post(post_logout))
        .merge(protected)
        .with_state(ui_state)
}

async fn require_ui_auth(State(ui_state): State<UiState>, req: Request, next: Next) -> Response {
    if is_authenticated(req.headers(), &ui_state.token) {
        return next.run(req).await;
    }

    let is_htmx_or_api =
        req.headers().contains_key("hx-request") || req.uri().path().starts_with("/ui/");
    if is_htmx_or_api {
        (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
    } else {
        Redirect::to("/login").into_response()
    }
}

fn is_authenticated(headers: &HeaderMap, expected_token: &str) -> bool {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(bearer) = auth.strip_prefix("Bearer ") {
            if constant_time_eq(bearer.trim().as_bytes(), expected_token.as_bytes()) {
                return true;
            }
        }
    }

    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                if k.trim() == COOKIE_NAME
                    && constant_time_eq(v.trim().as_bytes(), expected_token.as_bytes())
                {
                    return true;
                }
            }
        }
    }

    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn asset_htmx() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        HTMX_JS,
    )
}

async fn asset_sse() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        SSE_JS,
    )
}

async fn asset_styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLES_CSS,
    )
}

async fn asset_app() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

#[derive(Deserialize)]
struct LoginForm {
    token: String,
}

async fn get_login() -> Html<String> {
    Html(render_login_page(None))
}

async fn post_login(State(ui_state): State<UiState>, Form(form): Form<LoginForm>) -> Response {
    if constant_time_eq(form.token.trim().as_bytes(), ui_state.token.as_bytes()) {
        let mut resp = Redirect::to("/").into_response();
        let cookie_val = format!(
            "{COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/",
            ui_state.token
        );
        if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
            resp.headers_mut().insert(header::SET_COOKIE, hdr);
        }
        resp
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Html(render_login_page(Some("Invalid UI access token."))),
        )
            .into_response()
    }
}

async fn post_logout() -> Response {
    let mut resp = Redirect::to("/login").into_response();
    let clear = format!("{COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    if let Ok(hdr) = HeaderValue::from_str(&clear) {
        resp.headers_mut().insert(header::SET_COOKIE, hdr);
    }
    resp
}

async fn get_dashboard(State(ui_state): State<UiState>) -> Html<String> {
    Html(render_dashboard(&ui_state.tracker))
}

#[derive(Deserialize)]
struct InspectQuery {
    id: String,
}

async fn get_inspect(
    State(ui_state): State<UiState>,
    Query(query): Query<InspectQuery>,
) -> Html<String> {
    Html(render_inspect_drawer(&ui_state.tracker, &query.id))
}

async fn get_sse(
    State(ui_state): State<UiState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let tracker = ui_state.tracker.clone();
    let rx = tracker.subscribe_ui();

    struct SseCursor {
        tracker: Arc<TrackerState>,
        rx: broadcast::Receiver<UiChangeKind>,
        pending: VecDeque<Event>,
    }

    let initial = SseCursor {
        tracker,
        rx,
        pending: VecDeque::new(),
    };

    let stream = futures_util::stream::unfold(initial, |mut cursor| async move {
        loop {
            if let Some(ev) = cursor.pending.pop_front() {
                return Some((Ok(ev), cursor));
            }

            match cursor.rx.recv().await {
                Ok(UiChangeKind::Topology) => {
                    cursor.pending.push_back(
                        Event::default()
                            .event("topology")
                            .data(render_topology(&cursor.tracker)),
                    );
                    cursor.pending.push_back(
                        Event::default()
                            .event("kpis")
                            .data(render_kpis(&cursor.tracker)),
                    );
                }
                Ok(UiChangeKind::Feed) => {
                    cursor.pending.push_back(
                        Event::default()
                            .event("feed")
                            .data(render_feed(&cursor.tracker)),
                    );
                    cursor.pending.push_back(
                        Event::default()
                            .event("kpis")
                            .data(render_kpis(&cursor.tracker)),
                    );
                }
                Ok(UiChangeKind::All) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    cursor.pending.push_back(
                        Event::default()
                            .event("topology")
                            .data(render_topology(&cursor.tracker)),
                    );
                    cursor.pending.push_back(
                        Event::default()
                            .event("feed")
                            .data(render_feed(&cursor.tracker)),
                    );
                    cursor.pending.push_back(
                        Event::default()
                            .event("kpis")
                            .data(render_kpis(&cursor.tracker)),
                    );
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

#[derive(Deserialize)]
struct DelegateForm {
    skill: String,
    #[serde(default)]
    peer_id: Option<String>,
    prompt: String,
}

#[derive(Deserialize)]
struct ReplyForm {
    task_id: String,
    peer_id: String,
    answer: String,
}

#[derive(Deserialize)]
struct CancelForm {
    task_id: String,
    peer_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn post_playground_delegate(
    State(ui_state): State<UiState>,
    Form(form): Form<DelegateForm>,
) -> Html<String> {
    let Some(bundle_path) = ui_state.tracker.ui_caller_identity.as_ref() else {
        return Html(render_playground_terminal(
            "hub",
            "-",
            "READ_ONLY",
            "badge-warn",
            "Playground is read-only. Restart tracker with --ui-caller-identity <caller.toml>.",
        ));
    };

    let bundle = match IdentityBundle::load_toml(bundle_path) {
        Ok(b) => b,
        Err(e) => {
            return Html(render_playground_terminal(
                "hub",
                "-",
                "ERROR",
                "badge-err",
                &format!("Failed to load caller identity: {e}"),
            ));
        }
    };

    let target =
        match select_playground_peer(&ui_state.tracker, &form.skill, form.peer_id.as_deref()) {
            Ok(card) => card,
            Err(msg) => {
                return Html(render_playground_terminal(
                    form.peer_id.as_deref().unwrap_or("-"),
                    "-",
                    "NO_PEER",
                    "badge-err",
                    &msg,
                ));
            }
        };

    let task_id = Uuid::new_v4();
    let caller_id = bundle.qualified_id_or_hub();
    let trace = TraceEnvelope {
        trace_id: Uuid::new_v4().to_string(),
        call_chain: vec![caller_id],
        max_depth: DEFAULT_MAX_DEPTH,
        deadline_at: Utc::now() + chrono::Duration::seconds(120),
        sponsor: None,
    };

    let msg = PeerWsMessage::TaskSubmit {
        task_id,
        skill_id: form.skill.trim().to_string(),
        prompt: form.prompt,
        trace,
        attachments: Vec::new(),
        caller_agent_id: Some("hub-ui".to_string()),
    };

    Html(execute_playground_ws(&ui_state.tracker, &bundle, &target, task_id, msg).await)
}

async fn post_playground_reply(
    State(ui_state): State<UiState>,
    Form(form): Form<ReplyForm>,
) -> Html<String> {
    let Some(bundle_path) = ui_state.tracker.ui_caller_identity.as_ref() else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "READ_ONLY",
            "badge-warn",
            "Playground is read-only. Restart tracker with --ui-caller-identity <caller.toml>.",
        ));
    };

    let Ok(task_id) = Uuid::parse_str(form.task_id.trim()) else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "INVALID_TASK",
            "badge-err",
            "Invalid task UUID.",
        ));
    };

    let bundle = match IdentityBundle::load_toml(bundle_path) {
        Ok(b) => b,
        Err(e) => {
            return Html(render_playground_terminal(
                &form.peer_id,
                &form.task_id,
                "ERROR",
                "badge-err",
                &format!("Failed to load caller identity: {e}"),
            ));
        }
    };

    let Some(target) = ui_state
        .tracker
        .peers
        .get(form.peer_id.trim())
        .map(|p| p.card.clone())
    else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "DISCONNECTED",
            "badge-err",
            "Target peer is no longer connected.",
        ));
    };

    let msg = PeerWsMessage::TaskInput {
        task_id,
        input: form.answer,
        attachments: Vec::new(),
    };

    Html(execute_playground_ws(&ui_state.tracker, &bundle, &target, task_id, msg).await)
}

async fn post_playground_cancel(
    State(ui_state): State<UiState>,
    Form(form): Form<CancelForm>,
) -> Html<String> {
    let Some(bundle_path) = ui_state.tracker.ui_caller_identity.as_ref() else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "READ_ONLY",
            "badge-warn",
            "Playground is read-only. Restart tracker with --ui-caller-identity <caller.toml>.",
        ));
    };

    let Ok(task_id) = Uuid::parse_str(form.task_id.trim()) else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "INVALID_TASK",
            "badge-err",
            "Invalid task UUID.",
        ));
    };

    let bundle = match IdentityBundle::load_toml(bundle_path) {
        Ok(b) => b,
        Err(e) => {
            return Html(render_playground_terminal(
                &form.peer_id,
                &form.task_id,
                "ERROR",
                "badge-err",
                &format!("Failed to load caller identity: {e}"),
            ));
        }
    };

    let Some(target) = ui_state
        .tracker
        .peers
        .get(form.peer_id.trim())
        .map(|p| p.card.clone())
    else {
        return Html(render_playground_terminal(
            &form.peer_id,
            &form.task_id,
            "DISCONNECTED",
            "badge-err",
            "Target peer is no longer connected.",
        ));
    };

    let msg = PeerWsMessage::TaskCancel {
        task_id,
        reason: form.reason,
    };

    Html(execute_playground_ws(&ui_state.tracker, &bundle, &target, task_id, msg).await)
}

fn select_playground_peer(
    tracker: &TrackerState,
    skill: &str,
    requested_peer: Option<&str>,
) -> Result<PeerCard, String> {
    let skill = skill.trim();
    if let Some(pid) = requested_peer.map(str::trim).filter(|s| !s.is_empty()) {
        let entry = tracker
            .peers
            .get(pid)
            .ok_or_else(|| format!("Peer '{pid}' is not currently connected."))?;
        if !entry.card.skills.iter().any(|s| s.skill_id == skill) {
            return Err(format!("Peer '{pid}' does not advertise skill '{skill}'."));
        }
        return Ok(entry.card.clone());
    }

    let mut candidates: Vec<PeerCard> = tracker
        .peers
        .iter()
        .filter_map(|e| {
            let card = &e.value().card;
            if card.skills.iter().any(|s| s.skill_id == skill) {
                Some(card.clone())
            } else {
                None
            }
        })
        .collect();
    sort_peers(&mut candidates);

    candidates
        .into_iter()
        .find(|c| c.status == PeerStatus::Idle && c.spare_slots() > 0)
        .or_else(|| {
            tracker
                .peers
                .iter()
                .find(|e| e.value().card.skills.iter().any(|s| s.skill_id == skill))
                .map(|e| e.value().card.clone())
        })
        .ok_or_else(|| format!("No connected peer advertises skill '{skill}'."))
}

async fn execute_playground_ws(
    tracker: &TrackerState,
    bundle: &IdentityBundle,
    target: &PeerCard,
    task_id: Uuid,
    outbound: PeerWsMessage,
) -> String {
    let tid_str = task_id.to_string();
    let crl_store = match CrlStore::new(
        &bundle.ca_pem,
        &bundle.hub_id,
        tracker.crl_store.current_crl(),
        None,
    ) {
        Ok(s) => s,
        Err(e) => {
            return render_playground_terminal(
                &target.peer_id,
                &tid_str,
                "ERROR",
                "badge-err",
                &format!("CRL store init failed: {e}"),
            );
        }
    };

    let tls = match build_client_config(
        bundle,
        crl_store,
        ExpectedServerIdentity::Peer(target.peer_id.clone()),
    ) {
        Ok(cfg) => cfg,
        Err(e) => {
            return render_playground_terminal(
                &target.peer_id,
                &tid_str,
                "TLS_ERROR",
                "badge-err",
                &format!("Failed to build mTLS config: {e}"),
            );
        }
    };

    let ws_url = match endpoint_to_ws_url(&target.endpoint) {
        Ok(u) => u,
        Err(e) => {
            return render_playground_terminal(&target.peer_id, &tid_str, "ERROR", "badge-err", &e);
        }
    };

    let (mut ws, _) =
        match connect_async_tls_with_config(&ws_url, None, false, Some(Connector::Rustls(tls)))
            .await
        {
            Ok(conn) => conn,
            Err(e) => {
                return render_playground_terminal(
                    &target.peer_id,
                    &tid_str,
                    "CONNECT_ERROR",
                    "badge-err",
                    &format!("Failed to dial {ws_url}: {e}"),
                );
            }
        };

    let payload = match serde_json::to_string(&outbound) {
        Ok(p) => p,
        Err(e) => {
            return render_playground_terminal(
                &target.peer_id,
                &tid_str,
                "ERROR",
                "badge-err",
                &format!("Serialize error: {e}"),
            );
        }
    };

    if let Err(e) = ws.send(WsMessage::Text(payload.into())).await {
        return render_playground_terminal(
            &target.peer_id,
            &tid_str,
            "SEND_ERROR",
            "badge-err",
            &format!("WebSocket send failed: {e}"),
        );
    }

    let deadline = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                let _ = ws.close(None).await;
                return render_playground_terminal(
                    &target.peer_id,
                    &tid_str,
                    "TIMEOUT",
                    "badge-warn",
                    "Timed out waiting for peer response after 60s.",
                );
            }
            frame = ws.next() => {
                match frame {
                    Some(Ok(WsMessage::Text(txt))) => {
                        let Ok(msg) = serde_json::from_str::<PeerWsMessage>(&txt) else {
                            continue;
                        };
                        match msg {
                            PeerWsMessage::TaskStatus {
                                task_id: msg_tid,
                                state,
                                message,
                                question,
                                result,
                                ..
                            } if msg_tid == task_id => match state {
                                TaskState::Completed => {
                                    let _ = ws.close(None).await;
                                    let body = result
                                        .or(message)
                                        .unwrap_or_else(|| "(completed with empty output)".to_string());
                                    return render_playground_terminal(
                                        &target.peer_id,
                                        &tid_str,
                                        "COMPLETED",
                                        "badge-ok",
                                        &body,
                                    );
                                }
                                TaskState::InputRequired => {
                                    let _ = ws.close(None).await;
                                    let q = question
                                        .or(message)
                                        .unwrap_or_else(|| "Peer requested additional input.".to_string());
                                    return render_playground_input_required(&target.peer_id, &tid_str, &q);
                                }
                                TaskState::Failed => {
                                    let _ = ws.close(None).await;
                                    let body = message.unwrap_or_else(|| "Task failed.".to_string());
                                    return render_playground_terminal(
                                        &target.peer_id,
                                        &tid_str,
                                        "FAILED",
                                        "badge-err",
                                        &body,
                                    );
                                }
                                TaskState::Cancelled => {
                                    let _ = ws.close(None).await;
                                    let body = message.unwrap_or_else(|| "Task cancelled.".to_string());
                                    return render_playground_terminal(
                                        &target.peer_id,
                                        &tid_str,
                                        "CANCELLED",
                                        "badge-warn",
                                        &body,
                                    );
                                }
                                TaskState::RejectedBusy => {
                                    let _ = ws.close(None).await;
                                    let body = message.unwrap_or_else(|| "Peer rejected task: busy.".to_string());
                                    return render_playground_terminal(
                                        &target.peer_id,
                                        &tid_str,
                                        "REJECTED_BUSY",
                                        "badge-err",
                                        &body,
                                    );
                                }
                                TaskState::Submitted | TaskState::Working => {}
                            },
                            PeerWsMessage::TaskError {
                                task_id: msg_tid,
                                code,
                                message,
                            } if msg_tid == task_id => {
                                let _ = ws.close(None).await;
                                return render_playground_terminal(
                                    &target.peer_id,
                                    &tid_str,
                                    &format!("{code:?}"),
                                    "badge-err",
                                    &message,
                                );
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                        return render_playground_terminal(
                            &target.peer_id,
                            &tid_str,
                            "DISCONNECTED",
                            "badge-err",
                            "Peer WebSocket closed before task reached a terminal state.",
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

fn endpoint_to_ws_url(endpoint: &str) -> Result<String, String> {
    let trimmed = endpoint.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        Ok(format!("wss://{rest}/v1/ws"))
    } else if let Some(rest) = trimmed.strip_prefix("wss://") {
        Ok(format!("wss://{rest}/v1/ws"))
    } else {
        Err(format!(
            "Unsupported peer endpoint scheme (expected https://): {endpoint}"
        ))
    }
}

trait IdentityExt {
    fn qualified_id_or_hub(&self) -> String;
}

impl IdentityExt for IdentityBundle {
    fn qualified_id_or_hub(&self) -> String {
        match &self.peer_id {
            Some(pid) => format!("{}/{}", self.hub_id, pid),
            None => format!("{}/hub-ui", self.hub_id),
        }
    }
}
