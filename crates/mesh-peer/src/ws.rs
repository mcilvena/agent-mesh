use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::Extension;
use futures_util::{SinkExt, StreamExt};
use mesh_core::{ErrorCode, PeerIdentity, PeerWsMessage};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::tasks::TaskManager;

/// `GET /v1/ws` WebSocket upgrade handler for peer data-plane (`ws-v1`).
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(manager): State<TaskManager>,
    Extension(identity): Extension<PeerIdentity>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_connection(socket, manager, identity))
}

async fn handle_ws_connection(socket: WebSocket, manager: TaskManager, caller: PeerIdentity) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<PeerWsMessage>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            match serde_json::to_string(&msg) {
                Ok(text) => {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("failed to serialize PeerWsMessage: {e}");
                }
            }
        }
    });

    while let Some(frame_res) = ws_rx.next().await {
        let Ok(frame) = frame_res else {
            break;
        };
        match frame {
            Message::Text(text) => {
                let parsed: Result<PeerWsMessage, _> = serde_json::from_str(&text);
                match parsed {
                    Ok(PeerWsMessage::TaskSubmit {
                        task_id,
                        skill_id,
                        prompt,
                        trace,
                        attachments,
                        caller_agent_id,
                    }) => {
                        manager
                            .handle_submit(
                                &caller,
                                task_id,
                                skill_id,
                                prompt,
                                trace,
                                attachments,
                                caller_agent_id,
                                out_tx.clone(),
                            )
                            .await;
                    }
                    Ok(PeerWsMessage::TaskInput {
                        task_id,
                        input,
                        attachments,
                    }) => {
                        manager
                            .handle_input(&caller, task_id, input, attachments, out_tx.clone())
                            .await;
                    }
                    Ok(PeerWsMessage::TaskCancel { task_id, reason }) => {
                        manager
                            .handle_cancel(&caller, task_id, reason, out_tx.clone())
                            .await;
                    }
                    Ok(_) => {
                        let _ = out_tx.send(PeerWsMessage::TaskError {
                            task_id: Uuid::nil(),
                            code: ErrorCode::InvalidState,
                            message: "unexpected peer-to-caller frame from caller".to_string(),
                        });
                    }
                    Err(e) => {
                        let _ = out_tx.send(PeerWsMessage::TaskError {
                            task_id: Uuid::nil(),
                            code: ErrorCode::InvalidState,
                            message: format!("invalid ws-v1 frame: {e}"),
                        });
                    }
                }
            }
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) => {}
        }
    }

    drop(out_tx);
    let _ = writer.await;
}
