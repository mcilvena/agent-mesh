use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesh_core::{
    ArtefactRef, LocalIpcRequest, LocalIpcResponse, SkillDeclaration, SkillMode, SkillVisibility,
    DEFAULT_MAX_ARTEFACT_BYTES, DEFAULT_TIMEOUT_SECS,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, watch, Mutex};
use uuid::Uuid;

const IDLE_GRACE_PERIOD: Duration = Duration::from_secs(60);

/// Task payload dispatched to a live listening agent session over `local.sock`.
#[derive(Debug, Clone)]
pub struct LiveTaskDispatch {
    pub task_id: Uuid,
    pub skill_id: String,
    pub agent_id: String,
    pub caller_peer_id: String,
    pub caller_agent_id: Option<String>,
    pub prompt: String,
    pub is_resume: bool,
    pub in_dir: String,
    pub out_dir: String,
    pub attachments: Vec<ArtefactRef>,
    pub trace_env: BTreeMap<String, String>,
}

/// Outcome sent back by a live agent via `agent respond | ask | fail`.
#[derive(Debug, Clone)]
pub enum LiveTaskOutcome {
    Completed { output: String },
    InputRequired { question: String },
    Failed { message: String },
}

struct LiveAgentEntry {
    agent_id: String,
    skill_id: String,
    description: String,
    tags: Vec<String>,
    timeout_secs: u64,
    waiter_id: u64,
    waiter: Option<oneshot::Sender<LiveTaskDispatch>>,
    active_task: Option<Uuid>,
    parked_tasks: HashSet<Uuid>,
    last_activity: Instant,
}

#[derive(Default)]
struct RegistryInner {
    next_waiter_id: u64,
    agents: HashMap<(String, String), LiveAgentEntry>,
    task_owners: HashMap<Uuid, (String, String)>,
    pending_resumes: HashMap<Uuid, LiveTaskDispatch>,
    outcome_waiters: HashMap<Uuid, oneshot::Sender<LiveTaskOutcome>>,
}

#[derive(Clone)]
pub struct LiveAgentRegistry {
    inner: Arc<Mutex<RegistryInner>>,
    card_tx: watch::Sender<u64>,
}

impl LiveAgentRegistry {
    pub fn new(card_tx: watch::Sender<u64>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryInner::default())),
            card_tx,
        }
    }

    fn notify_card_changed(&self) {
        let next = self.card_tx.borrow().wrapping_add(1);
        let _ = self.card_tx.send(next);
    }

    /// Returns `true` if a live agent is currently waiting or registered for `skill_id`.
    pub async fn has_live_skill(&self, skill_id: &str) -> bool {
        let inner = self.inner.lock().await;
        inner
            .agents
            .values()
            .any(|e| e.skill_id == skill_id && e.waiter.is_some())
    }

    /// Claims a currently-waiting live agent for `skill_id`, returning `(agent_id, dispatch_tx, timeout_secs)`.
    pub async fn claim_waiter(
        &self,
        skill_id: &str,
        task_id: Uuid,
    ) -> Option<(String, oneshot::Sender<LiveTaskDispatch>, u64)> {
        let mut inner = self.inner.lock().await;
        let key = inner
            .agents
            .iter()
            .find(|((sk, _), e)| sk == skill_id && e.waiter.is_some())
            .map(|(k, _)| k.clone())?;

        let entry = inner.agents.get_mut(&key)?;
        let tx = entry.waiter.take()?;
        let agent_id = entry.agent_id.clone();
        let timeout_secs = entry.timeout_secs;
        entry.active_task = Some(task_id);
        entry.last_activity = Instant::now();
        inner.task_owners.insert(task_id, key);
        Some((agent_id, tx, timeout_secs))
    }

    /// Registers an outcome waiter for a dispatched live task.
    pub async fn register_outcome_waiter(
        &self,
        task_id: Uuid,
        tx: oneshot::Sender<LiveTaskOutcome>,
    ) {
        let mut inner = self.inner.lock().await;
        inner.outcome_waiters.insert(task_id, tx);
    }

    /// Dispatches a `TASK_INPUT` resume to a live agent (immediately if listening, or queued).
    pub async fn dispatch_resume(
        &self,
        skill_id: &str,
        agent_id: &str,
        dispatch: LiveTaskDispatch,
    ) {
        let mut inner = self.inner.lock().await;
        let key = (skill_id.to_string(), agent_id.to_string());
        if let Some(entry) = inner.agents.get_mut(&key) {
            entry.parked_tasks.remove(&dispatch.task_id);
            entry.active_task = Some(dispatch.task_id);
            entry.last_activity = Instant::now();
            if let Some(tx) = entry.waiter.take() {
                match tx.send(dispatch) {
                    Ok(()) => return,
                    Err(returned) => {
                        inner.pending_resumes.insert(returned.task_id, returned);
                        return;
                    }
                }
            }
        }
        inner.pending_resumes.insert(dispatch.task_id, dispatch);
    }

    /// Marks a live task as parked (`INPUT_REQUIRED`) or terminal (removing active tracking).
    pub async fn finish_task(&self, task_id: Uuid, parked: bool) {
        let mut inner = self.inner.lock().await;
        inner.outcome_waiters.remove(&task_id);
        inner.pending_resumes.remove(&task_id);
        if let Some(key) = inner.task_owners.get(&task_id).cloned() {
            let mut should_remove_owner = false;
            if let Some(entry) = inner.agents.get_mut(&key) {
                if entry.active_task == Some(task_id) {
                    entry.active_task = None;
                }
                if parked {
                    entry.parked_tasks.insert(task_id);
                } else {
                    entry.parked_tasks.remove(&task_id);
                    should_remove_owner = true;
                }
                entry.last_activity = Instant::now();
            } else if !parked {
                should_remove_owner = true;
            }
            if should_remove_owner {
                inner.task_owners.remove(&task_id);
            }
        }
    }

    /// Lists all live registered skills as `SkillDeclaration`s (`SkillMode::Live`).
    pub async fn live_skill_declarations(&self) -> Vec<SkillDeclaration> {
        let inner = self.inner.lock().await;
        inner
            .agents
            .values()
            .map(|e| SkillDeclaration {
                skill_id: e.skill_id.clone(),
                description: if e.description.is_empty() {
                    format!("Live agent '{}'", e.agent_id)
                } else {
                    e.description.clone()
                },
                driver_type: "live".to_string(),
                visibility: SkillVisibility::Internal,
                mode: SkillMode::Live,
                agent_id: Some(e.agent_id.clone()),
                timeout_secs: e.timeout_secs,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
            })
            .collect()
    }

    /// Collects all tags advertised by currently registered live agents.
    pub async fn live_tags(&self) -> Vec<String> {
        let inner = self.inner.lock().await;
        let mut tags = Vec::new();
        for e in inner.agents.values() {
            for t in &e.tags {
                if !tags.contains(t) {
                    tags.push(t.clone());
                }
            }
        }
        tags
    }

    /// Reaps idle live agents that neither have a waiter nor active/parked tasks past grace period.
    pub async fn reap_stale(&self) {
        let mut changed = false;
        {
            let mut inner = self.inner.lock().await;
            let now = Instant::now();
            let before = inner.agents.len();
            inner.agents.retain(|_, e| {
                e.waiter.is_some()
                    || e.active_task.is_some()
                    || !e.parked_tasks.is_empty()
                    || now.duration_since(e.last_activity) < IDLE_GRACE_PERIOD
            });
            if inner.agents.len() != before {
                changed = true;
            }
        }
        if changed {
            self.notify_card_changed();
        }
    }
}

/// Spawns the `0600` Unix domain socket listener for local live agents (`<state_dir>/local.sock`).
pub async fn serve_local_socket(
    socket_path: std::path::PathBuf,
    registry: LiveAgentRegistry,
) -> anyhow::Result<()> {
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if socket_path.exists() {
        let _ = tokio::fs::remove_file(&socket_path).await;
    }

    let listener = UnixListener::bind(&socket_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }

    tracing::info!(socket = %socket_path.display(), "peer local IPC listening");

    // Background reaper for idle live agents that exited without calling unregister.
    let reaper_reg = registry.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            reaper_reg.reap_stale().await;
        }
    });

    loop {
        let (stream, _) = listener.accept().await?;
        let reg = registry.clone();
        tokio::spawn(async move {
            handle_ipc_connection(stream, reg).await;
        });
    }
}

async fn handle_ipc_connection(stream: UnixStream, registry: LiveAgentRegistry) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let Ok(n) = reader.read_line(&mut line).await else {
        return;
    };
    if n == 0 {
        return;
    }

    let req: LocalIpcRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let _ = send_ipc_response(
                &mut write_half,
                &LocalIpcResponse::Error {
                    message: format!("invalid local IPC request: {e}"),
                },
            )
            .await;
            return;
        }
    };

    match req {
        LocalIpcRequest::Listen {
            agent_id,
            skill_id,
            description,
            tags,
            timeout_secs,
        } => {
            let key = (skill_id.clone(), agent_id.clone());
            let (tx, mut rx) = oneshot::channel::<LiveTaskDispatch>();
            let waiter_id: u64;
            let mut immediate_dispatch: Option<LiveTaskDispatch> = None;
            let mut newly_registered = false;

            {
                let mut inner = registry.inner.lock().await;
                inner.next_waiter_id += 1;
                waiter_id = inner.next_waiter_id;

                // Check if there is a pending resume for a parked task owned by this agent.
                let pending_task_id = inner
                    .pending_resumes
                    .iter()
                    .find(|(_, d)| d.skill_id == skill_id && d.agent_id == agent_id)
                    .map(|(tid, _)| *tid);
                if let Some(tid) = pending_task_id {
                    immediate_dispatch = inner.pending_resumes.remove(&tid);
                }

                if let Some(existing) = inner.agents.get_mut(&key) {
                    if !description.is_empty() {
                        existing.description = description;
                    }
                    if !tags.is_empty() {
                        existing.tags = tags;
                    }
                    if let Some(t) = timeout_secs {
                        existing.timeout_secs = t;
                    }
                    existing.waiter_id = waiter_id;
                    existing.waiter = if immediate_dispatch.is_none() {
                        Some(tx)
                    } else {
                        None
                    };
                    existing.last_activity = Instant::now();
                } else {
                    newly_registered = true;
                    inner.agents.insert(
                        key.clone(),
                        LiveAgentEntry {
                            agent_id: agent_id.clone(),
                            skill_id: skill_id.clone(),
                            description,
                            tags,
                            timeout_secs: timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS),
                            waiter_id,
                            waiter: if immediate_dispatch.is_none() {
                                Some(tx)
                            } else {
                                None
                            },
                            active_task: None,
                            parked_tasks: HashSet::new(),
                            last_activity: Instant::now(),
                        },
                    );
                }
            }

            if newly_registered {
                tracing::info!(agent_id = %agent_id, skill_id = %skill_id, "live agent registered");
                registry.notify_card_changed();
            }

            if let Some(dispatch) = immediate_dispatch {
                let resp = dispatch_to_ipc_response(dispatch);
                let _ = send_ipc_response(&mut write_half, &resp).await;
                return;
            }

            // Wait either for a task assignment or for the client to disconnect.
            let mut disconnect_buf = [0u8; 16];
            tokio::select! {
                res = &mut rx => {
                    if let Ok(dispatch) = res {
                        let resp = dispatch_to_ipc_response(dispatch);
                        let _ = send_ipc_response(&mut write_half, &resp).await;
                    }
                }
                _ = tokio::io::AsyncReadExt::read(reader.get_mut(), &mut disconnect_buf) => {
                    // Client disconnected while waiting. If no active/parked tasks, remove immediately.
                    let mut removed = false;
                    {
                        let mut inner = registry.inner.lock().await;
                        if let Some(entry) = inner.agents.get_mut(&key) {
                            if entry.waiter_id == waiter_id {
                                entry.waiter = None;
                                if entry.active_task.is_none() && entry.parked_tasks.is_empty() {
                                    inner.agents.remove(&key);
                                    removed = true;
                                }
                            }
                        }
                    }
                    if removed {
                        tracing::info!(agent_id = %agent_id, skill_id = %skill_id, "live agent disconnected");
                        registry.notify_card_changed();
                    }
                }
            }
        }
        LocalIpcRequest::Respond { task_id, output } => {
            let waiter = {
                let mut inner = registry.inner.lock().await;
                inner.outcome_waiters.remove(&task_id)
            };
            let resp = match waiter {
                Some(tx) => {
                    let _ = tx.send(LiveTaskOutcome::Completed { output });
                    LocalIpcResponse::Ok {
                        message: format!("task {task_id} completed"),
                    }
                }
                None => LocalIpcResponse::Error {
                    message: format!("no active live task '{task_id}' awaiting response"),
                },
            };
            let _ = send_ipc_response(&mut write_half, &resp).await;
        }
        LocalIpcRequest::Ask { task_id, question } => {
            let waiter = {
                let mut inner = registry.inner.lock().await;
                inner.outcome_waiters.remove(&task_id)
            };
            let resp = match waiter {
                Some(tx) => {
                    let _ = tx.send(LiveTaskOutcome::InputRequired { question });
                    LocalIpcResponse::Ok {
                        message: format!("task {task_id} parked in INPUT_REQUIRED"),
                    }
                }
                None => LocalIpcResponse::Error {
                    message: format!("no active live task '{task_id}' awaiting response"),
                },
            };
            let _ = send_ipc_response(&mut write_half, &resp).await;
        }
        LocalIpcRequest::Fail { task_id, message } => {
            let waiter = {
                let mut inner = registry.inner.lock().await;
                inner.outcome_waiters.remove(&task_id)
            };
            let resp = match waiter {
                Some(tx) => {
                    let _ = tx.send(LiveTaskOutcome::Failed { message });
                    LocalIpcResponse::Ok {
                        message: format!("task {task_id} marked failed"),
                    }
                }
                None => LocalIpcResponse::Error {
                    message: format!("no active live task '{task_id}' awaiting response"),
                },
            };
            let _ = send_ipc_response(&mut write_half, &resp).await;
        }
        LocalIpcRequest::Unregister { agent_id, skill_id } => {
            let key = (skill_id.clone(), agent_id.clone());
            let removed = {
                let mut inner = registry.inner.lock().await;
                inner.agents.remove(&key).is_some()
            };
            if removed {
                tracing::info!(agent_id = %agent_id, skill_id = %skill_id, "live agent unregistered");
                registry.notify_card_changed();
            }
            let _ = send_ipc_response(
                &mut write_half,
                &LocalIpcResponse::Ok {
                    message: if removed {
                        format!("unregistered {agent_id} ({skill_id})")
                    } else {
                        format!("agent {agent_id} ({skill_id}) was not registered")
                    },
                },
            )
            .await;
        }
        LocalIpcRequest::ListAgents => {
            let agents = registry.live_skill_declarations().await;
            let _ = send_ipc_response(&mut write_half, &LocalIpcResponse::Agents { agents }).await;
        }
    }
}

fn dispatch_to_ipc_response(d: LiveTaskDispatch) -> LocalIpcResponse {
    LocalIpcResponse::TaskAssigned {
        task_id: d.task_id,
        skill_id: d.skill_id,
        agent_id: d.agent_id,
        caller_peer_id: d.caller_peer_id,
        caller_agent_id: d.caller_agent_id,
        prompt: d.prompt,
        is_resume: d.is_resume,
        in_dir: d.in_dir,
        out_dir: d.out_dir,
        attachments: d.attachments,
        trace_env: d.trace_env,
    }
}

async fn send_ipc_response(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    resp: &LocalIpcResponse,
) -> std::io::Result<()> {
    let mut json = serde_json::to_string(resp)
        .unwrap_or_else(|_| r#"{"type":"ERROR","message":"serialization error"}"#.to_string());
    json.push('\n');
    writer.write_all(json.as_bytes()).await?;
    writer.flush().await
}

/// Removes a stale socket file if it exists and is no longer used.
pub fn cleanup_socket(path: &Path) {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
}
