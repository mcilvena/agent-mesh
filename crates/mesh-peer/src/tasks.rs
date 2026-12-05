use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use dashmap::DashMap;
use mesh_core::{
    child_trace_env_for_agent, format_hop_id, validate_trace_envelope_for_agent, ArtefactMeta,
    ArtefactRef, AuditEvent, ErrorCode, MeshError, PeerCard, PeerConfig, PeerIdentity, PeerStatus,
    PeerWsMessage, SkillConfig, SkillMode, TaskState, TaskTelemetryEvent, TraceEnvelope,
    PROTOCOL_WS_V1,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use uuid::Uuid;

use crate::agents::discover_agent_skills;
use crate::artefacts::ArtefactStore;
use crate::audit::append_audit_event;
use crate::driver::{run_driver, DriverLogEvent, DriverOutcome, DriverRunRequest};
use crate::local_ipc::{LiveAgentRegistry, LiveTaskDispatch, LiveTaskOutcome};

#[derive(Debug, Clone)]
pub struct LoadSnapshot {
    pub active_tasks: u32,
    pub status: PeerStatus,
}

struct TaskRecord {
    task_id: Uuid,
    caller_peer_id: String,
    caller_agent_id: Option<String>,
    skill_id: String,
    target_agent_id: String,
    mode: SkillMode,
    live_agent_id: Option<String>,
    trace: TraceEnvelope,
    attachments: Vec<ArtefactRef>,
    state: TaskState,
    harness_session_id: Option<String>,
    created_at: Instant,
    park_epoch: u64,
    cancel_tx: Option<oneshot::Sender<String>>,
    input_timeout_abort: Option<tokio::task::AbortHandle>,
    subscribers: Vec<mpsc::UnboundedSender<PeerWsMessage>>,
}

impl TaskRecord {
    fn broadcast(&mut self, msg: PeerWsMessage) {
        self.subscribers.retain(|tx| tx.send(msg.clone()).is_ok());
    }
}

#[derive(Clone)]
pub struct TaskManager {
    pub hub_id: String,
    pub self_peer_id: String,
    pub config: Arc<PeerConfig>,
    pub skills: Arc<HashMap<String, SkillConfig>>,
    pub on_demand_order: Arc<Vec<String>>,
    pub artefacts: ArtefactStore,
    live_agents: LiveAgentRegistry,
    card_tx: watch::Sender<u64>,
    tasks: Arc<DashMap<Uuid, Arc<Mutex<TaskRecord>>>>,
    load_state: Arc<Mutex<LoadSnapshot>>,
    load_tx: watch::Sender<LoadSnapshot>,
    task_event_tx: broadcast::Sender<TaskTelemetryEvent>,
}

impl TaskManager {
    pub fn new(
        hub_id: String,
        self_peer_id: String,
        config: PeerConfig,
        artefacts: ArtefactStore,
    ) -> (Self, watch::Receiver<LoadSnapshot>) {
        let mut skills = HashMap::new();
        let mut order = Vec::new();
        for s in discover_agent_skills(&config) {
            if !skills.contains_key(&s.skill_id) {
                order.push(s.skill_id.clone());
                skills.insert(s.skill_id.clone(), s);
            }
        }
        for s in &config.skills {
            if !skills.contains_key(&s.skill_id) {
                order.push(s.skill_id.clone());
            }
            skills.insert(s.skill_id.clone(), s.clone());
        }
        let initial = LoadSnapshot {
            active_tasks: 0,
            status: PeerStatus::Idle,
        };
        let (load_tx, load_rx) = watch::channel(initial.clone());
        let (card_tx, _card_rx) = watch::channel(0u64);
        let (task_event_tx, _) = broadcast::channel(256);
        let live_agents = LiveAgentRegistry::new(card_tx.clone());
        let mgr = Self {
            hub_id,
            self_peer_id,
            config: Arc::new(config),
            skills: Arc::new(skills),
            on_demand_order: Arc::new(order),
            artefacts,
            live_agents,
            card_tx,
            tasks: Arc::new(DashMap::new()),
            load_state: Arc::new(Mutex::new(initial)),
            load_tx,
            task_event_tx,
        };
        (mgr, load_rx)
    }

    pub fn subscribe_card_updates(&self) -> watch::Receiver<u64> {
        self.card_tx.subscribe()
    }

    pub fn subscribe_task_events(&self) -> broadcast::Receiver<TaskTelemetryEvent> {
        self.task_event_tx.subscribe()
    }

    pub fn live_agents(&self) -> LiveAgentRegistry {
        self.live_agents.clone()
    }

    pub async fn peer_card(&self) -> PeerCard {
        let snap = self.load_state.lock().await.clone();
        let live_skills = self.live_agents.live_skill_declarations().await;
        let mut skills = live_skills.clone();
        for sid in self.on_demand_order.iter() {
            if !live_skills.iter().any(|ls| &ls.skill_id == sid) {
                if let Some(cfg) = self.skills.get(sid) {
                    skills.push(cfg.to_declaration());
                }
            }
        }
        let mut tags = self.config.tags.clone();
        for t in self.live_agents.live_tags().await {
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
        PeerCard {
            peer_id: self.self_peer_id.clone(),
            endpoint: self.config.advertise_endpoint.clone(),
            protocol: PROTOCOL_WS_V1.to_string(),
            skills,
            tags,
            max_concurrency: self.config.max_concurrency,
            active_tasks: snap.active_tasks,
            status: snap.status,
            last_seen_at: None,
        }
    }

    async fn try_acquire_slot(&self) -> bool {
        let mut guard = self.load_state.lock().await;
        if guard.status == PeerStatus::Draining || guard.active_tasks >= self.config.max_concurrency
        {
            return false;
        }
        guard.active_tasks += 1;
        guard.status = if guard.active_tasks >= self.config.max_concurrency {
            PeerStatus::Busy
        } else {
            PeerStatus::Idle
        };
        let _ = self.load_tx.send(guard.clone());
        true
    }

    async fn release_slot(&self) {
        let mut guard = self.load_state.lock().await;
        guard.active_tasks = guard.active_tasks.saturating_sub(1);
        if guard.status != PeerStatus::Draining {
            guard.status = if guard.active_tasks >= self.config.max_concurrency {
                PeerStatus::Busy
            } else {
                PeerStatus::Idle
            };
        }
        let _ = self.load_tx.send(guard.clone());
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_submit(
        &self,
        caller: &PeerIdentity,
        task_id: Uuid,
        skill_id: String,
        prompt: String,
        trace: TraceEnvelope,
        attachments: Vec<ArtefactRef>,
        caller_agent_id: Option<String>,
        outbound: mpsc::UnboundedSender<PeerWsMessage>,
    ) {
        let Some(caller_peer_id) = caller.peer_id.clone() else {
            send_error(
                &outbound,
                task_id,
                ErrorCode::Unauthorized,
                "caller certificate missing peer_id",
            );
            return;
        };

        if !self
            .artefacts
            .check_or_claim_owner(task_id, &caller_peer_id)
        {
            send_error(
                &outbound,
                task_id,
                ErrorCode::Unauthorized,
                "task_id owned by another peer",
            );
            return;
        }

        if self.tasks.contains_key(&task_id) {
            send_error(
                &outbound,
                task_id,
                ErrorCode::InvalidState,
                "task_id already exists",
            );
            return;
        }

        let has_live = self.live_agents.has_live_skill(&skill_id).await;
        let on_demand_skill = self.skills.get(&skill_id).cloned();
        if !has_live && on_demand_skill.is_none() {
            let msg = format!("unknown skill '{skill_id}'");
            self.emit_telemetry(
                task_id,
                &trace,
                &caller_peer_id,
                caller_agent_id.as_deref(),
                &skill_id,
                &skill_id,
                SkillMode::OnDemand,
                TaskState::Failed,
                Some(0),
                Some(ErrorCode::UnknownSkill),
            );
            self.record_rejected_audit(
                task_id,
                &trace.trace_id,
                &caller_peer_id,
                &skill_id,
                TaskState::Failed,
                Some(msg.clone()),
            )
            .await;
            send_error(&outbound, task_id, ErrorCode::UnknownSkill, msg.clone());
            let _ = outbound.send(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::Failed,
                message: Some(msg),
                question: None,
                result: None,
                artifacts: vec![],
            });
            return;
        }

        let candidate_agent_id = self
            .live_agents
            .live_skill_declarations()
            .await
            .into_iter()
            .find(|s| s.skill_id == skill_id)
            .and_then(|s| s.agent_id)
            .unwrap_or_else(|| skill_id.clone());

        if let Err(MeshError::Guardrail { code, message }) = validate_trace_envelope_for_agent(
            &trace,
            &self.hub_id,
            &self.self_peer_id,
            Some(&candidate_agent_id),
            Utc::now(),
        ) {
            let mode = if has_live {
                SkillMode::Live
            } else {
                SkillMode::OnDemand
            };
            self.emit_telemetry(
                task_id,
                &trace,
                &caller_peer_id,
                caller_agent_id.as_deref(),
                &candidate_agent_id,
                &skill_id,
                mode,
                TaskState::Failed,
                Some(0),
                Some(code),
            );
            self.record_rejected_audit(
                task_id,
                &trace.trace_id,
                &caller_peer_id,
                &skill_id,
                TaskState::Failed,
                Some(message.clone()),
            )
            .await;
            send_error(&outbound, task_id, code, message.clone());
            let _ = outbound.send(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::Failed,
                message: Some(message),
                question: None,
                result: None,
                artifacts: vec![],
            });
            return;
        }

        for att in &attachments {
            let Some(meta) = self.artefacts.get_in_meta(task_id, &att.name) else {
                let msg = format!("missing uploaded attachment '{}'", att.name);
                send_error(&outbound, task_id, ErrorCode::InvalidState, msg);
                return;
            };
            if meta.size_bytes != att.size_bytes || meta.sha256_hex != att.sha256_hex {
                let msg = format!("attachment '{}' size or SHA-256 mismatch", att.name);
                send_error(&outbound, task_id, ErrorCode::InvalidState, msg);
                return;
            }
        }

        if !self.try_acquire_slot().await {
            let msg = format!(
                "all {} concurrency slots are active",
                self.config.max_concurrency
            );
            let mode = if has_live {
                SkillMode::Live
            } else {
                SkillMode::OnDemand
            };
            self.emit_telemetry(
                task_id,
                &trace,
                &caller_peer_id,
                caller_agent_id.as_deref(),
                &candidate_agent_id,
                &skill_id,
                mode,
                TaskState::RejectedBusy,
                Some(0),
                Some(ErrorCode::RejectedBusy),
            );
            self.record_rejected_audit(
                task_id,
                &trace.trace_id,
                &caller_peer_id,
                &skill_id,
                TaskState::RejectedBusy,
                Some(msg.clone()),
            )
            .await;
            send_error(&outbound, task_id, ErrorCode::RejectedBusy, msg.clone());
            let _ = outbound.send(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::RejectedBusy,
                message: Some(msg),
                question: None,
                result: None,
                artifacts: vec![],
            });
            return;
        }

        if let Err(e) = self.artefacts.ensure_task_dirs(task_id).await {
            self.release_slot().await;
            send_error(
                &outbound,
                task_id,
                ErrorCode::InternalError,
                format!("failed creating task dirs: {e}"),
            );
            return;
        }

        let claimed_live = self.live_agents.claim_waiter(&skill_id, task_id).await;
        if claimed_live.is_none() && on_demand_skill.is_none() {
            self.release_slot().await;
            let msg = format!("no live or on-demand handler available for skill '{skill_id}'");
            self.emit_telemetry(
                task_id,
                &trace,
                &caller_peer_id,
                caller_agent_id.as_deref(),
                &candidate_agent_id,
                &skill_id,
                SkillMode::OnDemand,
                TaskState::RejectedBusy,
                Some(0),
                Some(ErrorCode::RejectedBusy),
            );
            self.record_rejected_audit(
                task_id,
                &trace.trace_id,
                &caller_peer_id,
                &skill_id,
                TaskState::RejectedBusy,
                Some(msg.clone()),
            )
            .await;
            send_error(&outbound, task_id, ErrorCode::RejectedBusy, msg.clone());
            let _ = outbound.send(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::RejectedBusy,
                message: Some(msg),
                question: None,
                result: None,
                artifacts: vec![],
            });
            return;
        }

        let live_agent_id = claimed_live.as_ref().map(|(aid, _, _)| aid.clone());
        let target_agent_id = live_agent_id.clone().unwrap_or_else(|| skill_id.clone());
        let route_mode = if live_agent_id.is_some() {
            SkillMode::Live
        } else {
            SkillMode::OnDemand
        };

        let record = Arc::new(Mutex::new(TaskRecord {
            task_id,
            caller_peer_id: caller_peer_id.clone(),
            caller_agent_id: caller_agent_id.clone(),
            skill_id: skill_id.clone(),
            target_agent_id: target_agent_id.clone(),
            mode: route_mode,
            live_agent_id: live_agent_id.clone(),
            trace: trace.clone(),
            attachments: attachments.clone(),
            state: TaskState::Working,
            harness_session_id: None,
            created_at: Instant::now(),
            park_epoch: 0,
            cancel_tx: None,
            input_timeout_abort: None,
            subscribers: vec![outbound],
        }));
        self.tasks.insert(task_id, record.clone());

        tracing::info!(
            task_id = %task_id,
            caller = %caller_peer_id,
            caller_agent = ?caller_agent_id,
            skill = %skill_id,
            target_agent = %target_agent_id,
            mode = ?route_mode,
            "task accepted"
        );

        self.write_audit(
            task_id,
            &trace.trace_id,
            &caller_peer_id,
            &skill_id,
            TaskState::Working,
            None,
            None,
            vec![],
            None,
        )
        .await;

        {
            let mut rec = record.lock().await;
            rec.broadcast(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::Working,
                message: None,
                question: None,
                result: None,
                artifacts: vec![],
            });
            self.emit_record_telemetry(&rec, TaskState::Working, None, None);
        }

        if let Some((agent_id, dispatch_tx, timeout_secs)) = claimed_live {
            self.spawn_live_run(record, agent_id, dispatch_tx, timeout_secs, prompt, false)
                .await;
        } else if let Some(skill) = on_demand_skill {
            self.spawn_driver_run(record, skill, prompt, None).await;
        }
    }

    pub async fn handle_input(
        &self,
        caller: &PeerIdentity,
        task_id: Uuid,
        input: String,
        attachments: Vec<ArtefactRef>,
        outbound: mpsc::UnboundedSender<PeerWsMessage>,
    ) {
        let Some(caller_peer_id) = caller.peer_id.as_deref() else {
            send_error(
                &outbound,
                task_id,
                ErrorCode::Unauthorized,
                "caller certificate missing peer_id",
            );
            return;
        };

        let Some(record) = self.tasks.get(&task_id).map(|r| r.value().clone()) else {
            send_error(
                &outbound,
                task_id,
                ErrorCode::InvalidState,
                "unknown task_id",
            );
            return;
        };

        for att in &attachments {
            let Some(meta) = self.artefacts.get_in_meta(task_id, &att.name) else {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::InvalidState,
                    format!("missing uploaded attachment '{}'", att.name),
                );
                return;
            };
            if meta.size_bytes != att.size_bytes || meta.sha256_hex != att.sha256_hex {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::InvalidState,
                    format!("attachment '{}' size or SHA-256 mismatch", att.name),
                );
                return;
            }
        }

        let (skill_id, trace, session_id, live_agent_id) = {
            let mut rec = record.lock().await;
            if rec.caller_peer_id != caller_peer_id {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::Unauthorized,
                    "caller_peer_id does not own task_id",
                );
                return;
            }
            if rec.state != TaskState::InputRequired {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::InvalidState,
                    format!("task is in {:?}, expected INPUT_REQUIRED", rec.state),
                );
                return;
            }
            if let Some(abort) = rec.input_timeout_abort.take() {
                abort.abort();
            }
            if !attachments.is_empty() {
                rec.attachments.extend(attachments.iter().cloned());
            }
            rec.state = TaskState::Working;
            rec.park_epoch += 1;
            rec.subscribers.push(outbound);
            rec.broadcast(PeerWsMessage::TaskStatus {
                task_id,
                state: TaskState::Working,
                message: None,
                question: None,
                result: None,
                artifacts: vec![],
            });
            self.emit_record_telemetry(&rec, TaskState::Working, None, None);
            (
                rec.skill_id.clone(),
                rec.trace.clone(),
                rec.harness_session_id.clone(),
                rec.live_agent_id.clone(),
            )
        };

        self.write_audit(
            task_id,
            &trace.trace_id,
            caller_peer_id,
            &skill_id,
            TaskState::Working,
            None,
            None,
            vec![],
            None,
        )
        .await;

        if let Some(agent_id) = live_agent_id {
            self.resume_live_run(record, agent_id, input).await;
            return;
        }

        let Some(skill) = self.skills.get(&skill_id).cloned() else {
            return;
        };

        self.spawn_driver_run(record, skill, input, session_id)
            .await;
    }

    pub async fn handle_cancel(
        &self,
        caller: &PeerIdentity,
        task_id: Uuid,
        reason: Option<String>,
        outbound: mpsc::UnboundedSender<PeerWsMessage>,
    ) {
        let Some(caller_peer_id) = caller.peer_id.as_deref() else {
            send_error(
                &outbound,
                task_id,
                ErrorCode::Unauthorized,
                "caller certificate missing peer_id",
            );
            return;
        };

        let Some(record) = self.tasks.get(&task_id).map(|r| r.value().clone()) else {
            send_error(
                &outbound,
                task_id,
                ErrorCode::InvalidState,
                "unknown task_id",
            );
            return;
        };

        let reason_str = reason.unwrap_or_else(|| "Caller cancelled task".to_string());

        let parked_cancel = {
            let mut rec = record.lock().await;
            if rec.caller_peer_id != caller_peer_id {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::Unauthorized,
                    "caller_peer_id does not own task_id",
                );
                return;
            }
            if rec.state.is_terminal() {
                send_error(
                    &outbound,
                    task_id,
                    ErrorCode::InvalidState,
                    "task is already in terminal state",
                );
                return;
            }
            rec.subscribers.push(outbound);
            match rec.state {
                TaskState::Working => {
                    if let Some(tx) = rec.cancel_tx.take() {
                        let _ = tx.send(reason_str.clone());
                    }
                    None
                }
                TaskState::InputRequired => {
                    if let Some(abort) = rec.input_timeout_abort.take() {
                        abort.abort();
                    }
                    rec.state = TaskState::Cancelled;
                    let duration_ms = rec.created_at.elapsed().as_millis() as u64;
                    rec.broadcast(PeerWsMessage::TaskStatus {
                        task_id,
                        state: TaskState::Cancelled,
                        message: Some(reason_str.clone()),
                        question: None,
                        result: None,
                        artifacts: vec![],
                    });
                    self.emit_record_telemetry(&rec, TaskState::Cancelled, Some(duration_ms), None);
                    Some((
                        rec.trace.trace_id.clone(),
                        rec.skill_id.clone(),
                        duration_ms,
                    ))
                }
                _ => None,
            }
        };

        if let Some((trace_id, skill_id, duration_ms)) = parked_cancel {
            self.live_agents.finish_task(task_id, false).await;
            self.release_slot().await;
            self.artefacts.mark_completed(task_id);
            tracing::info!(
                task_id = %task_id,
                skill = %skill_id,
                state = ?TaskState::Cancelled,
                duration_ms,
                "task updated"
            );
            self.write_audit(
                task_id,
                &trace_id,
                caller_peer_id,
                &skill_id,
                TaskState::Cancelled,
                None,
                Some(duration_ms),
                vec![],
                Some(reason_str),
            )
            .await;
        }
    }

    async fn spawn_driver_run(
        &self,
        record: Arc<Mutex<TaskRecord>>,
        skill: SkillConfig,
        prompt_or_input: String,
        resume_session_id: Option<String>,
    ) {
        let (task_id, caller_peer_id, caller_agent_id, target_agent_id, trace) = {
            let rec = record.lock().await;
            (
                rec.task_id,
                rec.caller_peer_id.clone(),
                rec.caller_agent_id.clone(),
                rec.target_agent_id.clone(),
                rec.trace.clone(),
            )
        };

        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut rec = record.lock().await;
            rec.cancel_tx = Some(cancel_tx);
        }

        let (log_tx, mut log_rx) = mpsc::channel::<DriverLogEvent>(128);
        let log_record = record.clone();
        let log_task = tokio::spawn(async move {
            while let Some(ev) = log_rx.recv().await {
                let mut rec = log_record.lock().await;
                rec.broadcast(PeerWsMessage::TaskLog {
                    task_id,
                    stream: ev.stream,
                    chunk: ev.chunk,
                });
            }
        });

        let skill_deadline = Utc::now() + chrono::Duration::seconds(skill.timeout_secs as i64);
        let effective_deadline = trace.deadline_at.min(skill_deadline);

        let req = DriverRunRequest {
            task_id,
            hub_id: self.hub_id.clone(),
            self_peer_id: self.self_peer_id.clone(),
            self_agent_id: target_agent_id,
            caller_peer_id: caller_peer_id.clone(),
            caller_agent_id,
            trace: trace.clone(),
            driver: skill.driver.clone(),
            workdir: skill.workdir.clone(),
            in_dir: self.artefacts.in_dir(task_id),
            out_dir: self.artefacts.out_dir(task_id),
            prompt_or_input,
            resume_session_id,
            deadline_at: effective_deadline,
        };

        let mgr = self.clone();
        tokio::spawn(async move {
            let outcome = run_driver(req, log_tx, cancel_rx).await;
            let _ = log_task.await;
            mgr.finish_driver_run(record, outcome).await;
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn build_live_dispatch(
        &self,
        task_id: Uuid,
        skill_id: String,
        agent_id: String,
        caller_peer_id: String,
        caller_agent_id: Option<String>,
        trace: &TraceEnvelope,
        attachments: Vec<ArtefactRef>,
        prompt: String,
        is_resume: bool,
    ) -> LiveTaskDispatch {
        let mut trace_for_child = trace.clone();
        let caller_hop = format_hop_id(&self.hub_id, &caller_peer_id, caller_agent_id.as_deref());
        if !trace_for_child.call_chain.iter().any(|h| h == &caller_hop) {
            trace_for_child.call_chain.push(caller_hop);
        }
        let mut trace_env = BTreeMap::new();
        for (k, v) in child_trace_env_for_agent(
            &trace_for_child,
            &self.hub_id,
            &self.self_peer_id,
            Some(&agent_id),
        ) {
            trace_env.insert(k, v);
        }
        trace_env.insert("AGENT_MESH_TASK_ID".to_string(), task_id.to_string());
        trace_env.insert(
            "AGENT_MESH_IN_DIR".to_string(),
            self.artefacts.in_dir(task_id).display().to_string(),
        );
        trace_env.insert(
            "AGENT_MESH_OUT_DIR".to_string(),
            self.artefacts.out_dir(task_id).display().to_string(),
        );

        LiveTaskDispatch {
            task_id,
            skill_id,
            agent_id,
            caller_peer_id,
            caller_agent_id,
            prompt,
            is_resume,
            in_dir: self.artefacts.in_dir(task_id).display().to_string(),
            out_dir: self.artefacts.out_dir(task_id).display().to_string(),
            attachments,
            trace_env,
        }
    }

    async fn spawn_live_run(
        &self,
        record: Arc<Mutex<TaskRecord>>,
        agent_id: String,
        dispatch_tx: oneshot::Sender<LiveTaskDispatch>,
        timeout_secs: u64,
        prompt: String,
        is_resume: bool,
    ) {
        let (task_id, skill_id, caller_peer_id, caller_agent_id, trace, attachments) = {
            let rec = record.lock().await;
            (
                rec.task_id,
                rec.skill_id.clone(),
                rec.caller_peer_id.clone(),
                rec.caller_agent_id.clone(),
                rec.trace.clone(),
                rec.attachments.clone(),
            )
        };

        let dispatch = self.build_live_dispatch(
            task_id,
            skill_id,
            agent_id.clone(),
            caller_peer_id,
            caller_agent_id,
            &trace,
            attachments,
            prompt,
            is_resume,
        );

        let (outcome_tx, outcome_rx) = oneshot::channel::<LiveTaskOutcome>();
        self.live_agents
            .register_outcome_waiter(task_id, outcome_tx)
            .await;

        if dispatch_tx.send(dispatch).is_err() {
            self.live_agents.finish_task(task_id, false).await;
            self.finish_driver_run(
                record,
                DriverOutcome::Failed {
                    exit_code: None,
                    message: format!("live agent '{agent_id}' disconnected before receiving task"),
                },
            )
            .await;
            return;
        }

        self.await_live_outcome(
            record,
            agent_id,
            timeout_secs,
            trace.deadline_at,
            outcome_rx,
        )
        .await;
    }

    async fn resume_live_run(
        &self,
        record: Arc<Mutex<TaskRecord>>,
        agent_id: String,
        input: String,
    ) {
        let (task_id, skill_id, caller_peer_id, caller_agent_id, trace, attachments) = {
            let rec = record.lock().await;
            (
                rec.task_id,
                rec.skill_id.clone(),
                rec.caller_peer_id.clone(),
                rec.caller_agent_id.clone(),
                rec.trace.clone(),
                rec.attachments.clone(),
            )
        };

        let dispatch = self.build_live_dispatch(
            task_id,
            skill_id.clone(),
            agent_id.clone(),
            caller_peer_id,
            caller_agent_id,
            &trace,
            attachments,
            input,
            true,
        );

        let (outcome_tx, outcome_rx) = oneshot::channel::<LiveTaskOutcome>();
        self.live_agents
            .register_outcome_waiter(task_id, outcome_tx)
            .await;
        self.live_agents
            .dispatch_resume(&skill_id, &agent_id, dispatch)
            .await;

        self.await_live_outcome(
            record,
            agent_id,
            DEFAULT_TIMEOUT_SECS_LIVE,
            trace.deadline_at,
            outcome_rx,
        )
        .await;
    }

    async fn await_live_outcome(
        &self,
        record: Arc<Mutex<TaskRecord>>,
        agent_id: String,
        timeout_secs: u64,
        trace_deadline: chrono::DateTime<Utc>,
        outcome_rx: oneshot::Receiver<LiveTaskOutcome>,
    ) {
        let task_id = {
            let rec = record.lock().await;
            rec.task_id
        };
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        {
            let mut rec = record.lock().await;
            rec.cancel_tx = Some(cancel_tx);
        }

        let skill_deadline = Utc::now() + chrono::Duration::seconds(timeout_secs as i64);
        let effective_deadline = trace_deadline.min(skill_deadline);
        let remaining = (effective_deadline - Utc::now())
            .to_std()
            .unwrap_or(Duration::from_millis(1));

        let mgr = self.clone();
        tokio::spawn(async move {
            let deadline_sleep = tokio::time::sleep(remaining);
            tokio::pin!(deadline_sleep);

            let (outcome, parked) = tokio::select! {
                res = outcome_rx => {
                    match res {
                        Ok(LiveTaskOutcome::Completed { output }) => (
                            DriverOutcome::Completed {
                                exit_code: 0,
                                result_text: output,
                            },
                            false,
                        ),
                        Ok(LiveTaskOutcome::InputRequired { question }) => (
                            DriverOutcome::InputRequired {
                                question,
                                session_id: agent_id.clone(),
                            },
                            true,
                        ),
                        Ok(LiveTaskOutcome::Failed { message }) => (
                            DriverOutcome::Failed {
                                exit_code: Some(1),
                                message,
                            },
                            false,
                        ),
                        Err(_) => (
                            DriverOutcome::Failed {
                                exit_code: None,
                                message: "live agent outcome channel closed".to_string(),
                            },
                            false,
                        ),
                    }
                }
                cancel_res = &mut cancel_rx => {
                    let reason = cancel_res.unwrap_or_else(|_| "Task cancelled".to_string());
                    (DriverOutcome::Cancelled { reason }, false)
                }
                _ = &mut deadline_sleep => {
                    (
                        DriverOutcome::Failed {
                            exit_code: None,
                            message: "task deadline_at expired".to_string(),
                        },
                        false,
                    )
                }
            };

            mgr.live_agents.finish_task(task_id, parked).await;
            mgr.finish_driver_run(record, outcome).await;
        });
    }

    async fn finish_driver_run(&self, record: Arc<Mutex<TaskRecord>>, outcome: DriverOutcome) {
        let (task_id, caller_peer_id, skill_id, trace_id, duration_ms) = {
            let mut rec = record.lock().await;
            rec.cancel_tx = None;
            (
                rec.task_id,
                rec.caller_peer_id.clone(),
                rec.skill_id.clone(),
                rec.trace.trace_id.clone(),
                rec.created_at.elapsed().as_millis() as u64,
            )
        };

        match outcome {
            DriverOutcome::Completed {
                exit_code,
                result_text,
            } => {
                let metas = self
                    .artefacts
                    .finalise_outputs(task_id)
                    .await
                    .unwrap_or_default();
                let refs: Vec<ArtefactRef> = metas
                    .iter()
                    .map(|m| ArtefactRef {
                        name: m.name.clone(),
                        size_bytes: m.size_bytes,
                        sha256_hex: m.sha256_hex.clone(),
                    })
                    .collect();

                {
                    let mut rec = record.lock().await;
                    rec.state = TaskState::Completed;
                    for r in &refs {
                        rec.broadcast(PeerWsMessage::TaskArtifactReady {
                            task_id,
                            artifact: r.clone(),
                        });
                    }
                    rec.broadcast(PeerWsMessage::TaskStatus {
                        task_id,
                        state: TaskState::Completed,
                        message: None,
                        question: None,
                        result: Some(result_text),
                        artifacts: refs,
                    });
                    self.emit_record_telemetry(&rec, TaskState::Completed, Some(duration_ms), None);
                }

                self.release_slot().await;
                self.artefacts.mark_completed(task_id);
                tracing::info!(
                    task_id = %task_id,
                    skill = %skill_id,
                    state = ?TaskState::Completed,
                    duration_ms,
                    "task updated"
                );
                self.write_audit(
                    task_id,
                    &trace_id,
                    &caller_peer_id,
                    &skill_id,
                    TaskState::Completed,
                    Some(exit_code),
                    Some(duration_ms),
                    metas,
                    None,
                )
                .await;
            }
            DriverOutcome::InputRequired {
                question,
                session_id,
            } => {
                let epoch = {
                    let mut rec = record.lock().await;
                    rec.state = TaskState::InputRequired;
                    rec.harness_session_id = Some(session_id);
                    rec.park_epoch += 1;
                    rec.broadcast(PeerWsMessage::TaskStatus {
                        task_id,
                        state: TaskState::InputRequired,
                        message: None,
                        question: Some(question),
                        result: None,
                        artifacts: vec![],
                    });
                    self.emit_record_telemetry(&rec, TaskState::InputRequired, None, None);
                    rec.park_epoch
                };

                self.write_audit(
                    task_id,
                    &trace_id,
                    &caller_peer_id,
                    &skill_id,
                    TaskState::InputRequired,
                    None,
                    None,
                    vec![],
                    None,
                )
                .await;

                let timeout_dur = Duration::from_secs(self.config.input_timeout_secs);
                let mgr = self.clone();
                let rec_clone = record.clone();
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(timeout_dur).await;
                    mgr.expire_input_timeout(rec_clone, epoch).await;
                });
                let mut rec = record.lock().await;
                if rec.state == TaskState::InputRequired && rec.park_epoch == epoch {
                    rec.input_timeout_abort = Some(handle.abort_handle());
                } else {
                    handle.abort();
                }
                tracing::info!(
                    task_id = %task_id,
                    skill = %skill_id,
                    state = ?TaskState::InputRequired,
                    "task updated"
                );
            }
            DriverOutcome::Failed { exit_code, message } => {
                {
                    let mut rec = record.lock().await;
                    rec.state = TaskState::Failed;
                    rec.broadcast(PeerWsMessage::TaskError {
                        task_id,
                        code: ErrorCode::DriverError,
                        message: message.clone(),
                    });
                    rec.broadcast(PeerWsMessage::TaskStatus {
                        task_id,
                        state: TaskState::Failed,
                        message: Some(message.clone()),
                        question: None,
                        result: None,
                        artifacts: vec![],
                    });
                    self.emit_record_telemetry(
                        &rec,
                        TaskState::Failed,
                        Some(duration_ms),
                        Some(ErrorCode::DriverError),
                    );
                }

                self.release_slot().await;
                self.artefacts.mark_completed(task_id);
                tracing::info!(
                    task_id = %task_id,
                    skill = %skill_id,
                    state = ?TaskState::Failed,
                    duration_ms,
                    "task updated"
                );
                self.write_audit(
                    task_id,
                    &trace_id,
                    &caller_peer_id,
                    &skill_id,
                    TaskState::Failed,
                    exit_code,
                    Some(duration_ms),
                    vec![],
                    Some(message),
                )
                .await;
            }
            DriverOutcome::Cancelled { reason } => {
                {
                    let mut rec = record.lock().await;
                    rec.state = TaskState::Cancelled;
                    rec.broadcast(PeerWsMessage::TaskStatus {
                        task_id,
                        state: TaskState::Cancelled,
                        message: Some(reason.clone()),
                        question: None,
                        result: None,
                        artifacts: vec![],
                    });
                    self.emit_record_telemetry(&rec, TaskState::Cancelled, Some(duration_ms), None);
                }

                self.release_slot().await;
                self.artefacts.mark_completed(task_id);
                tracing::info!(
                    task_id = %task_id,
                    skill = %skill_id,
                    state = ?TaskState::Cancelled,
                    duration_ms,
                    "task updated"
                );
                self.write_audit(
                    task_id,
                    &trace_id,
                    &caller_peer_id,
                    &skill_id,
                    TaskState::Cancelled,
                    None,
                    Some(duration_ms),
                    vec![],
                    Some(reason),
                )
                .await;
            }
        }
    }

    async fn expire_input_timeout(&self, record: Arc<Mutex<TaskRecord>>, expected_epoch: u64) {
        let info = {
            let mut rec = record.lock().await;
            if rec.state != TaskState::InputRequired || rec.park_epoch != expected_epoch {
                return;
            }
            rec.state = TaskState::Cancelled;
            rec.input_timeout_abort = None;
            let duration_ms = rec.created_at.elapsed().as_millis() as u64;
            let tid = rec.task_id;
            rec.broadcast(PeerWsMessage::TaskStatus {
                task_id: tid,
                state: TaskState::Cancelled,
                message: Some("input_timeout expired".to_string()),
                question: None,
                result: None,
                artifacts: vec![],
            });
            self.emit_record_telemetry(&rec, TaskState::Cancelled, Some(duration_ms), None);
            (
                rec.task_id,
                rec.caller_peer_id.clone(),
                rec.skill_id.clone(),
                rec.trace.trace_id.clone(),
                duration_ms,
            )
        };

        self.live_agents.finish_task(info.0, false).await;
        self.release_slot().await;
        self.artefacts.mark_completed(info.0);
        self.write_audit(
            info.0,
            &info.3,
            &info.1,
            &info.2,
            TaskState::Cancelled,
            None,
            Some(info.4),
            vec![],
            Some("input_timeout expired".to_string()),
        )
        .await;
    }

    async fn record_rejected_audit(
        &self,
        task_id: Uuid,
        trace_id: &str,
        caller_peer_id: &str,
        skill_id: &str,
        state: TaskState,
        error: Option<String>,
    ) {
        self.write_audit(
            task_id,
            trace_id,
            caller_peer_id,
            skill_id,
            state,
            None,
            Some(0),
            vec![],
            error,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_audit(
        &self,
        task_id: Uuid,
        trace_id: &str,
        caller_peer_id: &str,
        skill_id: &str,
        state: TaskState,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        artefacts: Vec<ArtefactMeta>,
        error: Option<String>,
    ) {
        let ev = AuditEvent {
            timestamp: Utc::now(),
            task_id,
            trace_id: trace_id.to_string(),
            caller_peer_id: caller_peer_id.to_string(),
            skill_id: skill_id.to_string(),
            state,
            exit_code,
            duration_ms,
            artefacts,
            error,
        };
        if let Err(e) = append_audit_event(&self.config.state_dir, &ev).await {
            tracing::warn!("failed writing audit log for {task_id}: {e}");
        }
    }

    fn emit_record_telemetry(
        &self,
        rec: &TaskRecord,
        state: TaskState,
        duration_ms: Option<u64>,
        error_code: Option<ErrorCode>,
    ) {
        self.emit_telemetry(
            rec.task_id,
            &rec.trace,
            &rec.caller_peer_id,
            rec.caller_agent_id.as_deref(),
            &rec.target_agent_id,
            &rec.skill_id,
            rec.mode,
            state,
            duration_ms,
            error_code,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_telemetry(
        &self,
        task_id: Uuid,
        trace: &TraceEnvelope,
        caller_peer_id: &str,
        caller_agent_id: Option<&str>,
        target_agent_id: &str,
        skill_id: &str,
        mode: SkillMode,
        state: TaskState,
        duration_ms: Option<u64>,
        error_code: Option<ErrorCode>,
    ) {
        let ev = TaskTelemetryEvent {
            timestamp: Utc::now(),
            task_id,
            trace_id: trace.trace_id.clone(),
            call_chain: trace.call_chain.clone(),
            caller_peer_id: caller_peer_id.to_string(),
            caller_agent_id: caller_agent_id.map(str::to_string),
            target_peer_id: self.self_peer_id.clone(),
            target_agent_id: target_agent_id.to_string(),
            skill_id: skill_id.to_string(),
            mode,
            state,
            duration_ms,
            error_code,
        };
        let _ = self.task_event_tx.send(ev);
    }
}

const DEFAULT_TIMEOUT_SECS_LIVE: u64 = 600;

fn send_error(
    outbound: &mpsc::UnboundedSender<PeerWsMessage>,
    task_id: Uuid,
    code: ErrorCode,
    message: impl Into<String>,
) {
    let _ = outbound.send(PeerWsMessage::TaskError {
        task_id,
        code,
        message: message.into(),
    });
}
