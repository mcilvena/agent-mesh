use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use mesh_core::{
    CrlStore, IdentityBundle, PeerCard, PeerStatus, SignedCrl, TaskTelemetryEvent, TrackerConfig,
};
use tokio::sync::{broadcast, mpsc};

/// Maximum number of prompt-blind telemetry/control events retained in memory.
pub const UI_EVENT_BUFFER_CAP: usize = 200;

/// Kind of UI update triggered by a control-plane or telemetry state change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiChangeKind {
    Topology,
    Feed,
    All,
}

/// Prompt-blind event retained in `TrackerState`'s bounded ring buffer for the Hub UI.
#[derive(Debug, Clone)]
pub enum UiEvent {
    PeerRegistered {
        timestamp: DateTime<Utc>,
        peer_id: String,
        endpoint: String,
        skill_count: usize,
    },
    PeerSkillsUpdated {
        timestamp: DateTime<Utc>,
        peer_id: String,
        skill_count: usize,
    },
    PeerDisconnected {
        timestamp: DateTime<Utc>,
        peer_id: String,
        evicted: bool,
    },
    PeerLoadUpdated {
        timestamp: DateTime<Utc>,
        peer_id: String,
        active_tasks: u32,
        max_concurrency: u32,
        status: PeerStatus,
    },
    DiscoverQuery {
        timestamp: DateTime<Utc>,
        caller_id: String,
        skill: Option<String>,
        matched: usize,
    },
    CrlUpdated {
        timestamp: DateTime<Utc>,
        caller_id: String,
        sequence: u64,
    },
    TaskEvent(TaskTelemetryEvent),
}

/// A live executing peer registered on the tracker's Control WS.
#[derive(Debug, Clone)]
pub struct LivePeer {
    pub connection_id: u64,
    pub card: PeerCard,
    pub connected_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub crl_tx: mpsc::Sender<SignedCrl>,
}

/// Shared in-memory state for the Agent Mesh control-plane tracker.
#[derive(Debug)]
pub struct TrackerState {
    pub hub_id: String,
    pub identity: IdentityBundle,
    pub crl_store: CrlStore,
    pub started_at: Instant,
    pub peers: DashMap<String, LivePeer>,
    pub ping_interval: Duration,
    pub eviction_timeout: Duration,
    pub ui_caller_identity: Option<PathBuf>,
    pub ui_events: RwLock<VecDeque<UiEvent>>,
    pub ui_tx: broadcast::Sender<UiChangeKind>,
    next_conn_id: AtomicU64,
}

impl TrackerState {
    /// Constructs a new `TrackerState` from `TrackerConfig` and `IdentityBundle`.
    pub fn new(config: &TrackerConfig, identity: IdentityBundle) -> anyhow::Result<Arc<Self>> {
        let crl_store = CrlStore::new(
            &identity.ca_pem,
            &identity.hub_id,
            None,
            config.crl_path.clone(),
        )?;
        let (ui_tx, _) = broadcast::channel(128);

        Ok(Arc::new(Self {
            hub_id: identity.hub_id.clone(),
            identity,
            crl_store,
            started_at: Instant::now(),
            peers: DashMap::new(),
            ping_interval: Duration::from_secs(config.ping_interval_secs.max(1)),
            eviction_timeout: Duration::from_secs(config.eviction_timeout_secs.max(1)),
            ui_caller_identity: config.ui_caller_identity.clone(),
            ui_events: RwLock::new(VecDeque::with_capacity(UI_EVENT_BUFFER_CAP)),
            ui_tx,
            next_conn_id: AtomicU64::new(1),
        }))
    }

    /// Allocates a unique connection identifier for a Control WS session.
    pub fn next_connection_id(&self) -> u64 {
        self.next_conn_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Appends a prompt-blind event to the bounded ring buffer and notifies SSE subscribers.
    pub fn record_ui_event(&self, event: UiEvent, change: UiChangeKind) {
        if let Ok(mut buf) = self.ui_events.write() {
            if buf.len() >= UI_EVENT_BUFFER_CAP {
                buf.pop_front();
            }
            buf.push_back(event);
        }
        let _ = self.ui_tx.send(change);
    }

    /// Returns a snapshot of recent prompt-blind UI events (oldest to newest).
    pub fn recent_ui_events(&self) -> Vec<UiEvent> {
        self.ui_events
            .read()
            .map(|buf| buf.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Subscribes to live UI change notifications.
    pub fn subscribe_ui(&self) -> broadcast::Receiver<UiChangeKind> {
        self.ui_tx.subscribe()
    }

    /// Broadcasts a newly accepted `SignedCrl` to all currently connected peers.
    pub fn broadcast_crl(&self, crl: &SignedCrl) {
        let senders: Vec<mpsc::Sender<SignedCrl>> = self
            .peers
            .iter()
            .map(|entry| entry.value().crl_tx.clone())
            .collect();

        for tx in senders {
            let _ = tx.try_send(crl.clone());
        }
    }
}
