use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use mesh_core::{CertRole, ControlMessage, PeerIdentity, SignedCrl, SkillMode};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{debug, info, warn};

use crate::state::{LivePeer, TrackerState, UiChangeKind, UiEvent};

/// `GET /v1/control` — mTLS WebSocket endpoint for peer registration, load updates, and CRL push.
pub async fn control_ws(
    State(state): State<Arc<TrackerState>>,
    Extension(identity): Extension<PeerIdentity>,
    ws: WebSocketUpgrade,
) -> Response {
    if identity.hub_id != state.hub_id || identity.role != CertRole::Peer {
        return (
            StatusCode::FORBIDDEN,
            "only cluster peers may connect to /v1/control",
        )
            .into_response();
    }

    let Some(peer_id) = identity.peer_id.clone() else {
        return (
            StatusCode::FORBIDDEN,
            "peer certificate missing peer_id in URI SAN",
        )
            .into_response();
    };

    ws.on_upgrade(move |socket| handle_control_socket(state, peer_id, socket))
}

async fn handle_control_socket(state: Arc<TrackerState>, peer_id: String, mut socket: WebSocket) {
    let conn_id = state.next_connection_id();
    let (crl_tx, mut crl_rx) = mpsc::channel::<SignedCrl>(32);

    let mut ping_timer =
        tokio::time::interval_at(Instant::now() + state.ping_interval, state.ping_interval);
    ping_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut last_frame_at = Instant::now();
    let mut evicted = false;

    loop {
        let evict_at = last_frame_at + state.eviction_timeout;

        tokio::select! {
            _ = tokio::time::sleep_until(evict_at) => {
                warn!(peer_id = %peer_id, "evicting peer after silence timeout");
                evicted = true;
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            _ = ping_timer.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            Some(crl) = crl_rx.recv() => {
                let msg = ControlMessage::CrlUpdate { crl };
                match serde_json::to_string(&msg) {
                    Ok(json) => {
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        warn!(peer_id = %peer_id, error = %e, "failed to serialize CRL_UPDATE");
                    }
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_frame_at = Instant::now();
                        match serde_json::from_str::<ControlMessage>(&text) {
                            Ok(ControlMessage::Register { mut card, crl_sequence }) => {
                                let now = Utc::now();
                                // Always override card.peer_id with verified cert URI SAN.
                                card.peer_id = peer_id.clone();
                                card.last_seen_at = Some(now);

                                let connected_at = state
                                    .peers
                                    .get(&peer_id)
                                    .filter(|p| p.connection_id == conn_id)
                                    .map(|p| p.connected_at)
                                    .unwrap_or(now);

                                let endpoint = card.endpoint.clone();
                                let skill_labels: Vec<String> = card
                                    .skills
                                    .iter()
                                    .map(|s| match s.mode {
                                        SkillMode::Live => format!("{}(live)", s.skill_id),
                                        SkillMode::OnDemand => s.skill_id.clone(),
                                    })
                                    .collect();
                                let was_connected = state
                                    .peers
                                    .get(&peer_id)
                                    .is_some_and(|p| p.connection_id == conn_id);
                                state.peers.insert(
                                    peer_id.clone(),
                                    LivePeer {
                                        connection_id: conn_id,
                                        card,
                                        connected_at,
                                        last_seen_at: now,
                                        crl_tx: crl_tx.clone(),
                                    },
                                );
                                if was_connected {
                                    info!(peer_id = %peer_id, conn_id, skills = ?skill_labels, "peer skills updated");
                                    state.record_ui_event(
                                        UiEvent::PeerSkillsUpdated {
                                            timestamp: now,
                                            peer_id: peer_id.clone(),
                                            skill_count: skill_labels.len(),
                                        },
                                        UiChangeKind::All,
                                    );
                                } else {
                                    info!(peer_id = %peer_id, conn_id, endpoint = %endpoint, skills = ?skill_labels, "peer registered");
                                    state.record_ui_event(
                                        UiEvent::PeerRegistered {
                                            timestamp: now,
                                            peer_id: peer_id.clone(),
                                            endpoint,
                                            skill_count: skill_labels.len(),
                                        },
                                        UiChangeKind::All,
                                    );
                                }

                                if let Some(current_crl) = state.crl_store.current_crl() {
                                    if crl_sequence < current_crl.sequence {
                                        let msg = ControlMessage::CrlUpdate { crl: current_crl };
                                        if let Ok(json) = serde_json::to_string(&msg) {
                                            if socket.send(Message::Text(json.into())).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(ControlMessage::LoadUpdate { active_tasks, status }) => {
                                let now = Utc::now();
                                let mut updated_max = None;
                                if let Some(mut entry) = state.peers.get_mut(&peer_id) {
                                    if entry.connection_id == conn_id {
                                        entry.card.active_tasks = active_tasks;
                                        entry.card.status = status;
                                        entry.card.last_seen_at = Some(now);
                                        entry.last_seen_at = now;
                                        updated_max = Some(entry.card.max_concurrency);
                                        info!(peer_id = %peer_id, active_tasks, status = ?status, "peer load updated");
                                    }
                                }
                                if let Some(max_concurrency) = updated_max {
                                    state.record_ui_event(
                                        UiEvent::PeerLoadUpdated {
                                            timestamp: now,
                                            peer_id: peer_id.clone(),
                                            active_tasks,
                                            max_concurrency,
                                            status,
                                        },
                                        UiChangeKind::All,
                                    );
                                }
                            }
                            Ok(ControlMessage::TaskEvent { event }) => {
                                info!(
                                    task_id = %event.task_id,
                                    trace_id = %event.trace_id,
                                    caller = %event.caller_peer_id,
                                    target = %event.target_peer_id,
                                    skill = %event.skill_id,
                                    state = ?event.state,
                                    duration_ms = ?event.duration_ms,
                                    "task telemetry event"
                                );
                                state.record_ui_event(UiEvent::TaskEvent(event), UiChangeKind::Feed);
                            }
                            Ok(ControlMessage::CrlUpdate { .. }) => {
                                debug!(peer_id = %peer_id, "ignoring unexpected CRL_UPDATE from peer");
                            }
                            Err(e) => {
                                warn!(peer_id = %peer_id, error = %e, "invalid control frame JSON");
                            }
                        }
                    }
                    Some(Ok(Message::Pong(_)))
                    | Some(Ok(Message::Ping(_)))
                    | Some(Ok(Message::Binary(_))) => {
                        last_frame_at = Instant::now();
                        let now = Utc::now();
                        if let Some(mut entry) = state.peers.get_mut(&peer_id) {
                            if entry.connection_id == conn_id {
                                entry.last_seen_at = now;
                                entry.card.last_seen_at = Some(now);
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        break;
                    }
                }
            }
        }
    }

    if state
        .peers
        .remove_if(&peer_id, |_, p| p.connection_id == conn_id)
        .is_some()
    {
        state.record_ui_event(
            UiEvent::PeerDisconnected {
                timestamp: Utc::now(),
                peer_id: peer_id.clone(),
                evicted,
            },
            UiChangeKind::All,
        );
    }
    info!(peer_id = %peer_id, conn_id, "peer disconnected");
}
