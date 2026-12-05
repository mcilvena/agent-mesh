use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mesh_core::{
    build_client_config, ControlMessage, CrlStore, ExpectedServerIdentity, IdentityBundle,
};
use rand::Rng;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

use crate::tasks::{LoadSnapshot, TaskManager};

/// Normalizes a tracker HTTP/WS base URL into `wss://<host>/v1/control`.
pub fn control_ws_url(tracker_url: &str) -> String {
    let trimmed = tracker_url.trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    };
    format!("{ws_base}/v1/control")
}

/// Runs the persistent outbound mTLS Control WS loop to the tracker,
/// reconnecting with jittered exponential backoff (0.5s–10s).
pub async fn run_control_loop(
    tracker_url: String,
    identity: IdentityBundle,
    crl_store: CrlStore,
    task_manager: TaskManager,
    mut load_rx: watch::Receiver<LoadSnapshot>,
) {
    let ws_url = control_ws_url(&tracker_url);
    let mut backoff_ms: u64 = 500;

    loop {
        let client_config =
            match build_client_config(&identity, crl_store.clone(), ExpectedServerIdentity::Hub) {
                Ok(cfg) => cfg,
                Err(e) => {
                    tracing::error!("failed to build tracker client TLS config: {e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };

        let connector = Connector::Rustls(client_config);
        match connect_async_tls_with_config(&ws_url, None, false, Some(connector)).await {
            Ok((ws_stream, _)) => {
                tracing::info!("connected to tracker control WS at {ws_url}");
                backoff_ms = 500;

                let (mut ws_tx, mut ws_rx) = ws_stream.split();
                let card = task_manager.peer_card().await;
                let register_msg = ControlMessage::Register {
                    card,
                    crl_sequence: crl_store.current_sequence(),
                };
                match serde_json::to_string(&register_msg) {
                    Ok(txt) => {
                        if let Err(e) = ws_tx.send(Message::Text(txt.into())).await {
                            tracing::warn!("failed sending REGISTER to tracker: {e}");
                            continue;
                        }
                    }
                    Err(e) => {
                        tracing::error!("failed serializing REGISTER: {e}");
                        continue;
                    }
                }

                // Mark current load & card snapshots as seen before entering select loop.
                let _ = load_rx.borrow_and_update();
                let mut card_rx = task_manager.subscribe_card_updates();
                let _ = card_rx.borrow_and_update();
                let mut task_event_rx = task_manager.subscribe_task_events();

                loop {
                    tokio::select! {
                        changed = card_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let _ = card_rx.borrow_and_update();
                            let card = task_manager.peer_card().await;
                            let msg = ControlMessage::Register {
                                card,
                                crl_sequence: crl_store.current_sequence(),
                            };
                            if let Ok(txt) = serde_json::to_string(&msg) {
                                if let Err(e) = ws_tx.send(Message::Text(txt.into())).await {
                                    tracing::warn!("failed sending updated REGISTER: {e}");
                                    break;
                                }
                            }
                        }
                        changed = load_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let snap = load_rx.borrow_and_update().clone();
                            let msg = ControlMessage::LoadUpdate {
                                active_tasks: snap.active_tasks,
                                status: snap.status,
                            };
                            if let Ok(txt) = serde_json::to_string(&msg) {
                                if let Err(e) = ws_tx.send(Message::Text(txt.into())).await {
                                    tracing::warn!("failed sending LOAD_UPDATE: {e}");
                                    break;
                                }
                            }
                        }
                        ev = task_event_rx.recv() => {
                            match ev {
                                Ok(event) => {
                                    let msg = ControlMessage::TaskEvent { event };
                                    if let Ok(txt) = serde_json::to_string(&msg) {
                                        if let Err(e) = ws_tx.send(Message::Text(txt.into())).await {
                                            tracing::warn!("failed sending TASK_EVENT: {e}");
                                            break;
                                        }
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                    tracing::debug!("task telemetry subscriber lagged, skipped {skipped} events");
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                    return;
                                }
                            }
                        }
                        frame = ws_rx.next() => {
                            match frame {
                                Some(Ok(Message::Text(txt))) => {
                                    match serde_json::from_str::<ControlMessage>(&txt) {
                                        Ok(ControlMessage::CrlUpdate { crl }) => {
                                            let seq = crl.sequence;
                                            match crl_store.apply_update(crl) {
                                                Ok(_) => tracing::info!("applied CRL_UPDATE sequence {seq}"),
                                                Err(mesh_core::MeshError::CrlReplay { incoming, current }) => {
                                                    tracing::debug!("ignored stale CRL_UPDATE {incoming} <= {current}");
                                                }
                                                Err(e) => {
                                                    tracing::warn!("rejected invalid CRL_UPDATE: {e}");
                                                }
                                            }
                                        }
                                        Ok(other) => {
                                            tracing::debug!("ignoring unexpected control frame from tracker: {other:?}");
                                        }
                                        Err(e) => {
                                            tracing::warn!("failed parsing control frame: {e}");
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    if ws_tx.send(Message::Pong(payload)).await.is_err() {
                                        break;
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None => {
                                    tracing::warn!("tracker control WS closed");
                                    break;
                                }
                                Some(Ok(_)) => {}
                                Some(Err(e)) => {
                                    tracing::warn!("tracker control WS error: {e}");
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!("failed connecting to tracker control WS ({ws_url}): {e}");
            }
        }

        let jitter_ms = {
            let mut rng = rand::thread_rng();
            let half = (backoff_ms / 2).max(1);
            rng.gen_range(0..=half)
        };
        let sleep_ms = (backoff_ms + jitter_ms).clamp(500, 10_000);
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
    }
}
