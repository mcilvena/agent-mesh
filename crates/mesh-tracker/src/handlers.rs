use std::cmp::Ordering;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Extension, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use mesh_core::{
    ClusterStatus, MeshError, PeerCard, PeerIdentity, PeerStatus, PeersQuery, SignedCrl,
    PROTOCOL_WS_V1,
};
use tracing::info;

use crate::state::{TrackerState, UiChangeKind, UiEvent};

/// `GET /v1/peers` — filter and rank live peers.
pub async fn get_peers(
    State(state): State<Arc<TrackerState>>,
    caller: Option<Extension<PeerIdentity>>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<PeerCard>>, Response> {
    let query = parse_peers_query(raw_query.as_deref()).map_err(|msg| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response()
    })?;

    let peers = filter_and_sort_peers(&state, &query);
    let caller_id = caller
        .and_then(|Extension(id)| id.peer_id)
        .unwrap_or_else(|| "unknown".to_string());
    info!(
        caller = %caller_id,
        skill = ?query.skill,
        matched = peers.len(),
        "discover query"
    );
    state.record_ui_event(
        UiEvent::DiscoverQuery {
            timestamp: Utc::now(),
            caller_id,
            skill: query.skill.clone(),
            matched: peers.len(),
        },
        UiChangeKind::Feed,
    );
    Ok(Json(peers))
}

/// `GET /v1/cluster` — return live cluster status summary.
pub async fn get_cluster(State(state): State<Arc<TrackerState>>) -> Json<ClusterStatus> {
    let mut peers: Vec<PeerCard> = state
        .peers
        .iter()
        .map(|entry| entry.value().card.clone())
        .collect();
    sort_peers(&mut peers);

    Json(ClusterStatus {
        hub_id: state.hub_id.clone(),
        crl_sequence: state.crl_store.current_sequence(),
        uptime_secs: state.started_at.elapsed().as_secs(),
        peers,
    })
}

/// `GET /v1/crl` — return current `SignedCrl` JSON.
pub async fn get_crl(State(state): State<Arc<TrackerState>>) -> Response {
    match state.crl_store.current_crl() {
        Some(crl) => (StatusCode::OK, Json(crl)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "no CRL loaded" })),
        )
            .into_response(),
    }
}

/// `POST /v1/crl` — validate & apply a new `SignedCrl` and broadcast to all connected peers.
pub async fn post_crl(
    State(state): State<Arc<TrackerState>>,
    caller: Option<Extension<PeerIdentity>>,
    body: Bytes,
) -> Response {
    let crl: SignedCrl = match serde_json::from_slice(&body) {
        Ok(crl) => crl,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("invalid CRL JSON: {e}") })),
            )
                .into_response();
        }
    };

    match state.crl_store.apply_update(crl.clone()) {
        Ok(sequence) => {
            state.broadcast_crl(&crl);
            let caller_id = caller
                .and_then(|Extension(id)| id.peer_id)
                .unwrap_or_else(|| "unknown".to_string());
            info!(caller = %caller_id, sequence, "CRL updated and broadcast");
            state.record_ui_event(
                UiEvent::CrlUpdated {
                    timestamp: Utc::now(),
                    caller_id,
                    sequence,
                },
                UiChangeKind::All,
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({ "sequence": sequence })),
            )
                .into_response()
        }
        Err(MeshError::CrlReplay { incoming, current }) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("CRL sequence {incoming} is not newer than current sequence {current}")
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Filters and sorts live peers according to `PeersQuery` and `protocol-ws-v1.md` §4.1.
pub fn filter_and_sort_peers(state: &TrackerState, query: &PeersQuery) -> Vec<PeerCard> {
    let protocol = query.protocol.as_deref().unwrap_or(PROTOCOL_WS_V1);
    let include_busy = query.include_busy.unwrap_or(false);

    let mut peers: Vec<PeerCard> = state
        .peers
        .iter()
        .filter_map(|entry| {
            let card = &entry.value().card;
            if card.protocol != protocol {
                return None;
            }
            if let Some(skill) = &query.skill {
                if !card.skills.iter().any(|s| &s.skill_id == skill) {
                    return None;
                }
            }
            if !query.tag.iter().all(|t| card.tags.iter().any(|pt| pt == t)) {
                return None;
            }
            if !include_busy
                && (card.status != PeerStatus::Idle || card.active_tasks >= card.max_concurrency)
            {
                return None;
            }
            Some(card.clone())
        })
        .collect();

    sort_peers(&mut peers);
    peers
}

/// Sorts peers deterministically by `(status == Idle DESC, spare_slots DESC, peer_id ASC)`.
pub fn sort_peers(peers: &mut [PeerCard]) {
    peers.sort_by(|a, b| {
        let a_idle = a.status == PeerStatus::Idle;
        let b_idle = b.status == PeerStatus::Idle;
        b_idle
            .cmp(&a_idle)
            .then_with(|| b.spare_slots().cmp(&a.spare_slots()))
            .then_with(|| a.peer_id.cmp(&b.peer_id))
            .then(Ordering::Equal)
    });
}

/// Parses `GET /v1/peers` query string, supporting repeatable `tag` parameters.
pub fn parse_peers_query(raw: Option<&str>) -> Result<PeersQuery, String> {
    let mut query = PeersQuery::default();
    let Some(raw) = raw else {
        return Ok(query);
    };
    if raw.is_empty() {
        return Ok(query);
    }

    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k)?, percent_decode(v)?),
            None => (percent_decode(pair)?, String::new()),
        };

        match k.as_str() {
            "skill" if !v.is_empty() => query.skill = Some(v),
            "tag" if !v.is_empty() => query.tag.push(v),
            "protocol" if !v.is_empty() => query.protocol = Some(v),
            "include_busy" => {
                let parsed = match v.as_str() {
                    "true" | "1" | "" => true,
                    "false" | "0" => false,
                    other => {
                        return Err(format!("invalid boolean for include_busy: '{other}'"));
                    }
                };
                query.include_busy = Some(parsed);
            }
            _ => {}
        }
    }

    Ok(query)
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(format!("incomplete percent-encoding in query: '{input}'"));
                }
                let hi = from_hex(bytes[i + 1])
                    .ok_or_else(|| format!("invalid percent-encoding in query: '{input}'"))?;
                let lo = from_hex(bytes[i + 2])
                    .ok_or_else(|| format!("invalid percent-encoding in query: '{input}'"))?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|e| format!("invalid UTF-8 in query: {e}"))
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
