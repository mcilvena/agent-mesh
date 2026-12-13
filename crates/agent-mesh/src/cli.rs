use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use mesh_core::CertRole;

#[derive(Debug, Parser)]
#[command(
    name = "agent-mesh",
    version,
    about = "Agent Mesh: zero-DB tracker, mTLS peer daemon, offline CA, and delegation CLI"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Offline Cluster CA operations.
    Ca {
        #[command(subcommand)]
        command: CaCommand,
    },
    /// Issue and revoke Cluster CA certificates.
    Cert {
        #[command(subcommand)]
        command: CertCommand,
    },
    /// Control-plane tracker server and CRL push.
    Tracker {
        #[command(subcommand)]
        command: TrackerCommand,
    },
    /// Inspect live cluster status.
    Cluster {
        #[command(subcommand)]
        command: ClusterCommand,
    },
    /// Executing peer daemon.
    Peer {
        #[command(subcommand)]
        command: PeerCommand,
    },
    /// Discover live peers advertising a skill.
    Discover(DiscoverArgs),
    /// Delegate a task to a live peer over mTLS ws-v1.
    Delegate(DelegateArgs),
    /// Reply to a parked INPUT_REQUIRED task.
    Reply(ReplyArgs),
    /// Cancel an in-flight remote task.
    Cancel(CancelArgs),
    /// Manage live agents hosted by the local peer daemon.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Interactive first-time setup wizards for server or node.
    Setup {
        #[command(subcommand)]
        command: SetupCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum SetupCommand {
    /// Interactive wizard to initialize an offline Cluster CA, tracker, and node bundles.
    Server(SetupServerArgs),
    /// Interactive wizard to configure an executing peer or caller-only node.
    Node(SetupNodeArgs),
}

#[derive(Debug, Args, Default, Clone)]
pub struct SetupServerArgs {
    /// Configuration directory [default: ~/.config/agent-mesh].
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Cluster hub identifier [default: dev].
    #[arg(long)]
    pub hub: Option<String>,
    /// Tracker listen socket address [default: 0.0.0.0:7420].
    #[arg(long)]
    pub listen: Option<String>,
    /// Reachable tracker HTTPS URL [default: https://<detected-ip>:7420].
    #[arg(long)]
    pub tracker_url: Option<String>,
    /// Optional Hub HTMX web dashboard listen address (e.g. 0.0.0.0:7425).
    #[arg(long)]
    pub ui_listen: Option<String>,
    /// Accept defaults without prompting (never auto-starts daemon).
    #[arg(long, short = 'y', alias = "non-interactive")]
    pub yes: bool,
}

#[derive(Debug, Args, Default, Clone)]
pub struct SetupNodeArgs {
    /// Configuration directory [default: ~/.config/agent-mesh].
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// State directory for task staging and CRL cache [default: ~/.local/state/agent-mesh].
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Path to an existing peer identity bundle TOML.
    #[arg(long)]
    pub bundle: Option<PathBuf>,
    /// Peer identifier (used when issuing a new bundle or naming state dir).
    #[arg(long)]
    pub peer_id: Option<String>,
    /// Reachable tracker HTTPS URL (e.g. https://100.x.y.z:7420).
    #[arg(long)]
    pub tracker_url: Option<String>,
    /// Peer daemon listen socket address [default: 0.0.0.0:7421].
    #[arg(long)]
    pub listen: Option<String>,
    /// Advertised reachable peer HTTPS endpoint [default: https://<detected-ip>:7421].
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Configure this machine as caller-only (no executing peer daemon).
    #[arg(long)]
    pub caller_only: bool,
    /// Accept defaults without prompting (never auto-starts daemon).
    #[arg(long, short = 'y', alias = "non-interactive")]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum CaCommand {
    /// Initialize an offline Ed25519 Cluster CA and initial CRL (sequence 1).
    Init {
        /// Cluster hub identifier (used in URI SANs).
        #[arg(long)]
        hub: String,
        /// Directory to write ca.pem, ca.key, and crl.json.
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliCertRole {
    Hub,
    Peer,
}

impl From<CliCertRole> for CertRole {
    fn from(value: CliCertRole) -> Self {
        match value {
            CliCertRole::Hub => CertRole::Hub,
            CliCertRole::Peer => CertRole::Peer,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum CertCommand {
    /// Issue a signed X.509 certificate and 0600 TOML identity bundle.
    Issue {
        /// Peer identifier (required for --role peer; optional filename hint for --role hub).
        peer_id: Option<String>,
        /// Directory containing ca.pem, ca.key, and crl.json.
        #[arg(long)]
        ca_dir: PathBuf,
        /// Certificate role (hub or peer).
        #[arg(long, value_enum, default_value_t = CliCertRole::Peer)]
        role: CliCertRole,
        /// Optional human/operator sponsor name.
        #[arg(long)]
        sponsor: Option<String>,
        /// Certificate validity period (e.g. 90d).
        #[arg(long, default_value = "90d")]
        ttl: String,
        /// Default tracker URL to embed in the identity bundle.
        #[arg(long)]
        tracker_url: Option<String>,
        /// Output path for the 0600 identity bundle TOML.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Revoke a peer certificate by peer_id or serial_hex and update crl.json.
    Revoke {
        /// Peer ID or hex serial number to revoke.
        peer_id_or_serial: String,
        /// Directory containing ca.pem, ca.key, and crl.json.
        #[arg(long)]
        ca_dir: PathBuf,
        /// Optional revocation reason.
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TrackerCommand {
    /// Run the in-memory control-plane tracker server.
    Serve {
        /// Socket address to listen on (e.g. 0.0.0.0:7420).
        #[arg(long)]
        listen: String,
        /// Path to the hub identity bundle TOML.
        #[arg(long)]
        identity: PathBuf,
        /// Optional Hub HTMX web dashboard listen address (e.g. 0.0.0.0:7425).
        #[arg(long, env = "AGENT_MESH_UI_LISTEN")]
        ui_listen: Option<String>,
        /// Optional bearer/cookie token protecting the Hub web dashboard.
        #[arg(long, env = "AGENT_MESH_UI_TOKEN")]
        ui_token: Option<String>,
        /// Optional peer/caller identity bundle TOML enabling the Playground tab.
        #[arg(long, env = "AGENT_MESH_UI_CALLER_IDENTITY")]
        ui_caller_identity: Option<PathBuf>,
    },
    /// Push a signed CRL to the tracker for broadcast to peers.
    PushCrl {
        /// Path to caller/admin identity bundle TOML (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_IDENTITY")]
        identity: Option<PathBuf>,
        /// Path to signed crl.json.
        #[arg(long)]
        crl: PathBuf,
        /// Tracker HTTPS URL (overrides bundle tracker_url).
        #[arg(long)]
        tracker: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClusterCommand {
    /// Print live cluster status from GET /v1/cluster.
    Status {
        /// Path to identity bundle TOML (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_IDENTITY")]
        identity: Option<PathBuf>,
        /// Tracker HTTPS URL (overrides bundle tracker_url).
        #[arg(long)]
        tracker: Option<String>,
        /// Emit raw JSON instead of human-readable summary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    /// Run the executing peer daemon.
    Serve {
        /// Path to peer.toml configuration file.
        #[arg(long)]
        config: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct DiscoverArgs {
    /// Path to caller identity bundle TOML (auto-resolved if omitted).
    #[arg(long, env = "AGENT_MESH_IDENTITY")]
    pub identity: Option<PathBuf>,
    /// Filter peers by declared skill_id.
    #[arg(long)]
    pub skill: Option<String>,
    /// Filter and rank peers locally by natural-language / keyword query against skill IDs, descriptions, and tags (never sent to the tracker).
    #[arg(long, short = 'q')]
    pub query: Option<String>,
    /// Filter peers by tag (repeatable, e.g. --tag os=linux).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Include busy peers in results.
    #[arg(long)]
    pub include_busy: bool,
    /// Tracker HTTPS URL (overrides bundle tracker_url).
    #[arg(long)]
    pub tracker: Option<String>,
    /// Emit raw JSON array.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct DelegateArgs {
    /// Path to caller identity bundle TOML (auto-resolved if omitted).
    #[arg(long, env = "AGENT_MESH_IDENTITY")]
    pub identity: Option<PathBuf>,
    /// Skill identifier to invoke.
    #[arg(long)]
    pub skill: String,
    /// Optional calling agent identifier for agent-scoped loop detection.
    #[arg(long, env = "AGENT_MESH_AGENT_ID")]
    pub from: Option<String>,
    /// Pin a specific target peer_id instead of auto-selecting.
    #[arg(long)]
    pub peer: Option<String>,
    /// Local file(s) to upload as task input attachments.
    #[arg(long = "attach")]
    pub attach: Vec<PathBuf>,
    /// Task deadline/timeout (e.g. 10m, 600s).
    #[arg(long, default_value = "10m")]
    pub timeout: String,
    /// Directory to write downloaded output artefacts.
    #[arg(long)]
    pub out_dir: Option<PathBuf>,
    /// Tracker HTTPS URL (overrides bundle tracker_url).
    #[arg(long)]
    pub tracker: Option<String>,
    /// Task prompt text.
    pub prompt: String,
}

#[derive(Debug, Args)]
pub struct ReplyArgs {
    /// Path to caller identity bundle TOML (auto-resolved if omitted).
    #[arg(long, env = "AGENT_MESH_IDENTITY")]
    pub identity: Option<PathBuf>,
    /// Target peer_id holding the parked task.
    #[arg(long)]
    pub peer: String,
    /// Task UUID to resume.
    #[arg(long)]
    pub task: String,
    /// Direct peer HTTPS endpoint URL (skips tracker lookup).
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Local file(s) to upload as follow-up attachments.
    #[arg(long = "attach")]
    pub attach: Vec<PathBuf>,
    /// Directory to write downloaded output artefacts.
    #[arg(long)]
    pub out_dir: Option<PathBuf>,
    /// Tracker HTTPS URL (overrides bundle tracker_url).
    #[arg(long)]
    pub tracker: Option<String>,
    /// Follow-up answer text.
    pub answer: String,
}

#[derive(Debug, Args)]
pub struct CancelArgs {
    /// Path to caller identity bundle TOML (auto-resolved if omitted).
    #[arg(long, env = "AGENT_MESH_IDENTITY")]
    pub identity: Option<PathBuf>,
    /// Target peer_id running the task.
    #[arg(long)]
    pub peer: String,
    /// Task UUID to cancel.
    #[arg(long)]
    pub task: String,
    /// Direct peer HTTPS endpoint URL (skips tracker lookup).
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Tracker HTTPS URL (overrides bundle tracker_url).
    #[arg(long)]
    pub tracker: Option<String>,
    /// Optional cancellation reason.
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// Register as a live agent on the local peer and block until a task is assigned.
    Listen {
        /// Skill ID to advertise and handle.
        #[arg(long)]
        skill: String,
        /// Agent ID (defaults to --skill).
        #[arg(long)]
        name: Option<String>,
        /// Human-readable description of what this agent handles.
        #[arg(long, default_value = "")]
        description: String,
        /// Optional tags to advertise (repeatable, e.g. --tag role=reviewer).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Task execution timeout in seconds.
        #[arg(long)]
        timeout: Option<u64>,
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
    },
    /// Complete an assigned live task and return the final output.
    Respond {
        /// Task UUID received from `agent listen`.
        #[arg(long)]
        task: String,
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
        /// Final response text.
        output: String,
    },
    /// Park an assigned live task in INPUT_REQUIRED and ask the caller a question.
    Ask {
        /// Task UUID received from `agent listen`.
        #[arg(long)]
        task: String,
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
        /// Question for the caller.
        question: String,
    },
    /// Fail an assigned live task with an error message.
    Fail {
        /// Task UUID received from `agent listen`.
        #[arg(long)]
        task: String,
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
        /// Failure message.
        message: String,
    },
    /// Unregister a live agent from the local peer.
    Unregister {
        /// Skill ID to unregister.
        #[arg(long)]
        skill: String,
        /// Agent ID (defaults to --skill).
        #[arg(long)]
        name: Option<String>,
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
    },
    /// List live agents currently registered on the local peer.
    List {
        /// Path to local peer Unix socket (auto-resolved if omitted).
        #[arg(long, env = "AGENT_MESH_LOCAL_SOCK")]
        socket: Option<PathBuf>,
        /// Emit raw JSON array.
        #[arg(long)]
        json: bool,
    },
}
