use clap::Parser;
use tracing_subscriber::EnvFilter;

use agent_mesh::agent_cmd::{
    handle_agent_ask, handle_agent_fail, handle_agent_list, handle_agent_listen,
    handle_agent_respond, handle_agent_unregister, resolve_identity_path,
};
use agent_mesh::cli::{
    AgentCommand, CaCommand, CertCommand, Cli, ClusterCommand, Command, PeerCommand, SetupCommand,
    TrackerCommand,
};
use agent_mesh::client::{
    handle_cancel, handle_cluster_status, handle_delegate, handle_discover, handle_reply,
    handle_tracker_push_crl,
};
use agent_mesh::output::{CliOutcome, ErrorOutput};
use agent_mesh::pki_cmd::{handle_ca_init, handle_cert_issue, handle_cert_revoke};

fn build_env_filter_from(agent_mesh_log_level: Option<&str>, rust_log: Option<&str>) -> EnvFilter {
    let raw = agent_mesh_log_level
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| rust_log.map(str::trim).filter(|s| !s.is_empty()));

    match raw {
        Some(spec) => EnvFilter::try_new(spec).unwrap_or_else(|err| {
            eprintln!("warning: invalid log filter '{spec}' ({err}); falling back to 'info'");
            EnvFilter::new("info")
        }),
        None => EnvFilter::new("info"),
    }
}

fn build_env_filter() -> EnvFilter {
    let agent_mesh = std::env::var("AGENT_MESH_LOG_LEVEL").ok();
    let rust_log = std::env::var("RUST_LOG").ok();
    build_env_filter_from(agent_mesh.as_deref(), rust_log.as_deref())
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(build_env_filter())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match run(cli).await {
        Ok(outcome) => {
            if !outcome.stdout.is_empty() {
                if outcome.stdout.ends_with('\n') {
                    print!("{}", outcome.stdout);
                } else {
                    println!("{}", outcome.stdout);
                }
            }
            std::process::exit(outcome.exit_code);
        }
        Err(err) => {
            let out = ErrorOutput {
                status: "failed",
                task_id: None,
                peer_id: None,
                error_code: "CLI_ERROR".to_string(),
                message: format!("{err:#}"),
            };
            if let Ok(json) = serde_json::to_string_pretty(&out) {
                eprintln!("{json}");
            } else {
                eprintln!("error: {err:#}");
            }
            std::process::exit(1);
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<CliOutcome> {
    match cli.command {
        Command::Ca { command } => match command {
            CaCommand::Init { hub, out_dir } => handle_ca_init(&hub, &out_dir),
        },
        Command::Cert { command } => match command {
            CertCommand::Issue {
                peer_id,
                ca_dir,
                role,
                sponsor,
                ttl,
                tracker_url,
                out,
            } => handle_cert_issue(
                peer_id.as_deref(),
                &ca_dir,
                role.into(),
                sponsor.as_deref(),
                &ttl,
                tracker_url.as_deref(),
                out.as_deref(),
            ),
            CertCommand::Revoke {
                peer_id_or_serial,
                ca_dir,
                reason,
            } => handle_cert_revoke(&peer_id_or_serial, &ca_dir, reason.as_deref()),
        },
        Command::Tracker { command } => match command {
            TrackerCommand::Serve {
                listen,
                identity,
                ui_listen,
                ui_token,
                ui_caller_identity,
            } => {
                let bundle = mesh_core::IdentityBundle::load_toml(&identity)?;
                let config = mesh_core::TrackerConfig {
                    listen_addr: listen,
                    identity_file: identity,
                    crl_path: None,
                    ping_interval_secs: 5,
                    eviction_timeout_secs: 15,
                    ui_listen_addr: ui_listen,
                    ui_token,
                    ui_caller_identity,
                };
                let server = mesh_tracker::TrackerServer::bind(config, bundle).await?;
                tracing::info!(addr = %server.local_addr(), "tracker listening");
                server.serve().await?;
                Ok(CliOutcome::ok(String::new()))
            }
            TrackerCommand::PushCrl {
                identity,
                crl,
                tracker,
            } => {
                let id_path = resolve_identity_path(identity.as_deref())?;
                handle_tracker_push_crl(&id_path, &crl, tracker.as_deref()).await
            }
        },
        Command::Cluster { command } => match command {
            ClusterCommand::Status {
                identity,
                tracker,
                json,
            } => {
                let id_path = resolve_identity_path(identity.as_deref())?;
                handle_cluster_status(&id_path, tracker.as_deref(), json).await
            }
        },
        Command::Peer { command } => match command {
            PeerCommand::Serve { config } => {
                let raw = std::fs::read_to_string(&config)?;
                let peer_config: mesh_core::PeerConfig = toml::from_str(&raw)?;
                let identity = mesh_core::IdentityBundle::load_toml(&peer_config.identity_file)?;
                mesh_peer::serve(peer_config, identity, None).await?;
                Ok(CliOutcome::ok(String::new()))
            }
        },
        Command::Discover(args) => {
            let id_path = resolve_identity_path(args.identity.as_deref())?;
            handle_discover(
                &id_path,
                args.skill.as_deref(),
                args.query.as_deref(),
                &args.tags,
                args.include_busy,
                args.tracker.as_deref(),
                args.json,
            )
            .await
        }
        Command::Delegate(args) => {
            let id_path = resolve_identity_path(args.identity.as_deref())?;
            handle_delegate(
                &id_path,
                &args.skill,
                args.from.as_deref(),
                args.peer.as_deref(),
                &args.attach,
                &args.timeout,
                args.out_dir.as_deref(),
                args.tracker.as_deref(),
                &args.prompt,
            )
            .await
        }
        Command::Reply(args) => {
            let id_path = resolve_identity_path(args.identity.as_deref())?;
            handle_reply(
                &id_path,
                &args.peer,
                &args.task,
                args.endpoint.as_deref(),
                &args.attach,
                args.out_dir.as_deref(),
                args.tracker.as_deref(),
                &args.answer,
            )
            .await
        }
        Command::Cancel(args) => {
            let id_path = resolve_identity_path(args.identity.as_deref())?;
            handle_cancel(
                &id_path,
                &args.peer,
                &args.task,
                args.endpoint.as_deref(),
                args.tracker.as_deref(),
                args.reason.as_deref(),
            )
            .await
        }
        Command::Agent { command } => match command {
            AgentCommand::Listen {
                skill,
                name,
                description,
                tags,
                timeout,
                socket,
            } => {
                handle_agent_listen(
                    &skill,
                    name.as_deref(),
                    &description,
                    &tags,
                    timeout,
                    socket.as_deref(),
                )
                .await
            }
            AgentCommand::Respond {
                task,
                socket,
                output,
            } => handle_agent_respond(&task, &output, socket.as_deref()).await,
            AgentCommand::Ask {
                task,
                socket,
                question,
            } => handle_agent_ask(&task, &question, socket.as_deref()).await,
            AgentCommand::Fail {
                task,
                socket,
                message,
            } => handle_agent_fail(&task, &message, socket.as_deref()).await,
            AgentCommand::Unregister {
                skill,
                name,
                socket,
            } => handle_agent_unregister(&skill, name.as_deref(), socket.as_deref()).await,
            AgentCommand::List { socket, json } => handle_agent_list(socket.as_deref(), json).await,
        },
        Command::Setup { command } => match command {
            SetupCommand::Server(args) => agent_mesh::setup::run_setup_server_cli(args).await,
            SetupCommand::Node(args) => agent_mesh::setup::run_setup_node_cli(args).await,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::build_env_filter_from;

    #[test]
    fn env_filter_defaults_to_info() {
        let f = build_env_filter_from(None, None);
        assert_eq!(f.to_string(), "info");
    }

    #[test]
    fn env_filter_prefers_agent_mesh_log_level_over_rust_log() {
        let f = build_env_filter_from(Some("debug"), Some("warn"));
        assert_eq!(f.to_string(), "debug");
    }

    #[test]
    fn env_filter_falls_back_to_rust_log_when_empty() {
        let f = build_env_filter_from(Some("  "), Some("warn"));
        assert_eq!(f.to_string(), "warn");
    }

    #[test]
    fn env_filter_invalid_falls_back_to_info() {
        let f = build_env_filter_from(Some("mesh_peer[unclosed"), None);
        assert_eq!(f.to_string(), "info");
    }
}
