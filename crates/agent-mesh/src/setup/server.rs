use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use mesh_core::{CertRole, IdentityBundle, SignedCrl, TrackerConfig};
use mesh_tracker::TrackerServer;

use crate::cli::SetupServerArgs;
use crate::output::CliOutcome;
use crate::pki_cmd::{handle_ca_init, handle_cert_issue};
use crate::setup::net::{
    build_tracker_systemd_unit, default_config_dir, default_systemd_user_dir, detect_best_ipv4,
    detect_hostname,
};
use crate::setup::prompt::Prompter;
use crate::setup::{validate_https_url, validate_id, validate_socket_addr};

#[derive(Debug, Clone)]
pub struct SetupServerResult {
    pub config_dir: PathBuf,
    pub ca_dir: PathBuf,
    pub hub_id: String,
    pub listen_addr: String,
    pub tracker_url: String,
    pub tracker_bundle_path: PathBuf,
    pub caller_bundle_path: Option<PathBuf>,
    pub worker_bundle_paths: Vec<PathBuf>,
    pub systemd_unit_path: Option<PathBuf>,
    pub ui_listen_addr: Option<String>,
    pub ui_token: Option<String>,
}

pub async fn run_setup_server_cli(args: SetupServerArgs) -> Result<CliOutcome> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let _result = run_setup_server(args, stdin.lock(), stdout.lock()).await?;
    Ok(CliOutcome::ok(String::new()))
}

pub async fn run_setup_server<R: BufRead, W: Write>(
    args: SetupServerArgs,
    reader: R,
    writer: W,
) -> Result<SetupServerResult> {
    let mut prompter = Prompter::new(reader, writer, args.yes);
    prompter.println("=== Agent Mesh Server Setup ===")?;

    let config_dir = args.config_dir.clone().unwrap_or_else(default_config_dir);
    let ca_dir = config_dir.join("ca");
    let bundles_dir = config_dir.join("bundles");
    std::fs::create_dir_all(&bundles_dir)
        .with_context(|| format!("failed to create {}", bundles_dir.display()))?;

    // 1. Detect existing CA & choose Hub ID.
    let ca_key_path = ca_dir.join("ca.key");
    let crl_path = ca_dir.join("crl.json");
    let existing_hub_id = read_existing_hub_id(&crl_path);

    let mut reuse_existing_ca = false;
    if ca_key_path.exists() {
        let msg = match &existing_hub_id {
            Some(hub) => format!(
                "Existing Cluster CA found at {} (hub_id='{}'). Reuse it?",
                ca_dir.display(),
                hub
            ),
            None => format!(
                "Existing Cluster CA found at {}. Reuse it?",
                ca_dir.display()
            ),
        };
        if prompter.ask_yes_no(&msg, true)? {
            reuse_existing_ca = true;
        } else if !prompter.ask_yes_no(
            "Overwrite existing Cluster CA? (This invalidates all previously issued certificates)",
            false,
        )? {
            prompter.println("Keeping existing Cluster CA.")?;
            reuse_existing_ca = true;
        }
    }

    let hub_id = if reuse_existing_ca {
        if let Some(hub) = existing_hub_id {
            if let Some(ref requested) = args.hub {
                if requested != &hub {
                    prompter.println(&format!(
                        "Note: reusing existing CA with hub_id '{hub}' (ignoring --hub '{requested}')."
                    ))?;
                }
            }
            hub
        } else if let Some(ref h) = args.hub {
            validate_id(h).map_err(|e| anyhow::anyhow!(e))?;
            h.clone()
        } else {
            prompter.ask_validated("Cluster hub ID", Some("dev"), validate_id)?
        }
    } else {
        let h = if let Some(ref h) = args.hub {
            validate_id(h).map_err(|e| anyhow::anyhow!(e))?;
            h.clone()
        } else {
            prompter.ask_validated("Cluster hub ID", Some("dev"), validate_id)?
        };
        handle_ca_init(&h, &ca_dir)?;
        prompter.println(&format!(
            "Initialized offline Cluster CA at {}",
            ca_dir.display()
        ))?;
        prompter.println(&format!(
            "IMPORTANT: Keep {} offline on this admin machine. Never copy ca.key to worker nodes or the tracker.",
            ca_key_path.display()
        ))?;
        h
    };

    // 2. Tracker listen address & reachable URL.
    let listen_addr = if let Some(ref l) = args.listen {
        validate_socket_addr(l).map_err(|e| anyhow::anyhow!(e))?;
        l.clone()
    } else {
        prompter.ask_validated(
            "Tracker listen address",
            Some("0.0.0.0:7420"),
            validate_socket_addr,
        )?
    };

    let port = listen_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(7420);
    let detected_ip = detect_best_ipv4();
    let default_tracker_url = format!("https://{detected_ip}:{port}");

    let tracker_url = if let Some(ref u) = args.tracker_url {
        validate_https_url(u).map_err(|e| anyhow::anyhow!(e))?;
        u.clone()
    } else {
        prompter.ask_validated(
            "Reachable tracker HTTPS URL",
            Some(&default_tracker_url),
            validate_https_url,
        )?
    };

    // 3. Issue hub identity bundle.
    let tracker_bundle_path = bundles_dir.join("tracker.toml");
    handle_cert_issue(
        Some("tracker"),
        &ca_dir,
        CertRole::Hub,
        None,
        "90d",
        Some(&tracker_url),
        Some(&tracker_bundle_path),
    )?;
    prompter.println(&format!(
        "Issued hub identity bundle: {} (0600, TTL 90d)",
        tracker_bundle_path.display()
    ))?;

    // 4. Offer local admin/caller peer bundle.
    let default_caller_id = format!("{}-caller", detect_hostname());
    let mut caller_bundle_path = None;
    if prompter.ask_yes_no("Issue a local admin/caller peer bundle?", true)? {
        let caller_id = prompter.ask_validated(
            "Local caller peer ID",
            Some(&default_caller_id),
            validate_id,
        )?;
        let out_path = bundles_dir.join(format!("{caller_id}.toml"));
        handle_cert_issue(
            Some(&caller_id),
            &ca_dir,
            CertRole::Peer,
            None,
            "90d",
            Some(&tracker_url),
            Some(&out_path),
        )?;
        prompter.println(&format!(
            "Issued caller identity bundle: {} (0600)",
            out_path.display()
        ))?;
        caller_bundle_path = Some(out_path);
    }

    // 5. Offer worker node bundles in a loop.
    let mut worker_bundle_paths = Vec::new();
    let want_workers = if prompter.is_non_interactive() {
        prompter.ask_yes_no("Issue a bundle for a worker node now?", false)?
    } else {
        prompter.ask_yes_no("Issue a bundle for a worker node now?", true)?
    };
    if want_workers {
        loop {
            let worker_id = prompter.ask_validated("Worker node peer ID", None, validate_id)?;
            let out_path = bundles_dir.join(format!("{worker_id}.toml"));
            handle_cert_issue(
                Some(&worker_id),
                &ca_dir,
                CertRole::Peer,
                None,
                "90d",
                Some(&tracker_url),
                Some(&out_path),
            )?;
            prompter.println(&format!(
                "Issued worker bundle: {} (0600)",
                out_path.display()
            ))?;
            prompter.println(&format!(
                "  Copy to worker:\n    scp {} <user>@<worker-host>:~/.config/agent-mesh/bundles/{}.toml\n    ssh <user>@<worker-host> 'chmod 600 ~/.config/agent-mesh/bundles/{}.toml'\n  Then run on worker:\n    agent-mesh setup node --bundle ~/.config/agent-mesh/bundles/{}.toml",
                out_path.display(),
                worker_id,
                worker_id,
                worker_id,
            ))?;
            worker_bundle_paths.push(out_path);

            if !prompter.ask_yes_no("Issue another worker bundle?", false)? {
                break;
            }
        }
    }

    // 6. Optional Hub HTMX web dashboard.
    let (ui_listen_addr, ui_token) = if let Some(ref addr) = args.ui_listen {
        validate_socket_addr(addr).map_err(|e| anyhow::anyhow!(e))?;
        (Some(addr.clone()), Some(generate_ui_token()))
    } else {
        let enable_ui = if prompter.is_non_interactive() {
            false
        } else {
            prompter.ask_yes_no("Enable Hub HTMX web dashboard on port 7425?", true)?
        };
        if enable_ui {
            let addr = prompter.ask_validated(
                "Hub web dashboard listen address",
                Some("0.0.0.0:7425"),
                validate_socket_addr,
            )?;
            (Some(addr), Some(generate_ui_token()))
        } else {
            (None, None)
        }
    };

    let ui_token_path = if let Some(ref token) = ui_token {
        let path = config_dir.join("ui.token");
        write_secret_token(&path, token)?;
        prompter.println(&format!(
            "Generated Hub UI token: {} (0600, set via AGENT_MESH_UI_TOKEN)",
            path.display()
        ))?;
        Some(path)
    } else {
        None
    };

    // 7. Optional systemd --user unit on Linux.
    let mut systemd_unit_path = None;
    if cfg!(target_os = "linux")
        && !prompter.is_non_interactive()
        && prompter.ask_yes_no(
            "Install systemd --user service (agent-mesh-tracker.service)?",
            false,
        )?
    {
        let unit_dir = default_systemd_user_dir();
        std::fs::create_dir_all(&unit_dir)
            .with_context(|| format!("failed to create {}", unit_dir.display()))?;
        let unit_path = unit_dir.join("agent-mesh-tracker.service");
        let unit_contents = build_tracker_systemd_unit(
            &listen_addr,
            &tracker_bundle_path,
            ui_listen_addr.as_deref(),
            ui_token.as_deref(),
        );
        std::fs::write(&unit_path, unit_contents)
            .with_context(|| format!("failed to write {}", unit_path.display()))?;
        prompter.println(&format!(
            "Wrote systemd unit: {}\n  Enable & start with:\n    systemctl --user daemon-reload && systemctl --user enable --now agent-mesh-tracker",
            unit_path.display()
        ))?;
        systemd_unit_path = Some(unit_path);
    }

    // 8. Summary.
    prompter.print_blank()?;
    prompter.println("=== Server Setup Complete ===")?;
    prompter.println(&format!("  Hub ID:         {hub_id}"))?;
    prompter.println(&format!("  CA directory:   {}", ca_dir.display()))?;
    prompter.println(&format!(
        "  Tracker bundle: {}",
        tracker_bundle_path.display()
    ))?;
    if let Some(ref c) = caller_bundle_path {
        prompter.println(&format!("  Caller bundle:  {}", c.display()))?;
    }
    for w in &worker_bundle_paths {
        prompter.println(&format!("  Worker bundle:  {}", w.display()))?;
    }
    if let Some(ref ui_addr) = ui_listen_addr {
        prompter.println(&format!("  UI dashboard:   http://{ui_addr}"))?;
    }
    if let Some(ref tok_path) = ui_token_path {
        prompter.println(&format!("  UI token file:  {}", tok_path.display()))?;
    }
    if let Some(ref u) = systemd_unit_path {
        prompter.println(&format!("  Systemd unit:   {}", u.display()))?;
    }
    prompter.print_blank()?;
    prompter.println("Run the tracker server:")?;
    match (&ui_listen_addr, &ui_token) {
        (Some(ui_addr), Some(tok)) => {
            prompter.println(&format!(
                "  AGENT_MESH_UI_TOKEN={tok} agent-mesh tracker serve --listen {} --identity {} --ui-listen {ui_addr}",
                listen_addr,
                tracker_bundle_path.display()
            ))?;
            if let Some(ref c) = caller_bundle_path {
                prompter.println(&format!(
                    "  (Add --ui-caller-identity {} to enable the Playground tab)",
                    c.display()
                ))?;
            }
        }
        _ => {
            prompter.println(&format!(
                "  agent-mesh tracker serve --listen {} --identity {}",
                listen_addr,
                tracker_bundle_path.display()
            ))?;
        }
    }
    let status_identity = caller_bundle_path.as_ref().unwrap_or(&tracker_bundle_path);
    prompter.println("Check cluster status:")?;
    prompter.println(&format!(
        "  agent-mesh cluster status --identity {}",
        status_identity.display()
    ))?;

    // 9. Optionally start the tracker now (interactive only).
    let start_now = if prompter.is_non_interactive() {
        false
    } else {
        prompter.ask_yes_no("Start the tracker server now in this terminal?", false)?
    };

    if start_now {
        let bundle = IdentityBundle::load_toml(&tracker_bundle_path)?;
        let config = TrackerConfig {
            listen_addr: listen_addr.clone(),
            identity_file: tracker_bundle_path.clone(),
            crl_path: None,
            ping_interval_secs: 5,
            eviction_timeout_secs: 15,
            ui_listen_addr: ui_listen_addr.clone(),
            ui_token: ui_token.clone(),
            ui_caller_identity: caller_bundle_path.clone(),
        };
        let server = TrackerServer::bind(config, bundle).await?;
        prompter.println(&format!("Tracker listening on {}", server.local_addr()))?;
        server.serve().await?;
    }

    Ok(SetupServerResult {
        config_dir,
        ca_dir,
        hub_id,
        listen_addr,
        tracker_url,
        tracker_bundle_path,
        caller_bundle_path,
        worker_bundle_paths,
        systemd_unit_path,
        ui_listen_addr,
        ui_token,
    })
}

fn generate_ui_token() -> String {
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    let mut bytes = [0u8; 24];
    bytes[..16].copy_from_slice(a.as_bytes());
    bytes[16..].copy_from_slice(&b.as_bytes()[..8]);
    hex::encode(bytes)
}

fn write_secret_token(path: &Path, token: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        writeln!(file, "{token}")?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, format!("{token}\n"))?;
    }
    Ok(())
}

fn read_existing_hub_id(crl_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(crl_path).ok()?;
    let crl: SignedCrl = serde_json::from_str(&raw).ok()?;
    Some(crl.hub_id)
}
