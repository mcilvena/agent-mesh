use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use mesh_core::{
    CertRole, DriverConfig, IdentityBundle, PeerConfig, SkillConfig, SkillVisibility,
    DEFAULT_MAX_ARTEFACT_BYTES, DEFAULT_TIMEOUT_SECS,
};

use crate::cli::SetupNodeArgs;
use crate::client::handle_cluster_status;
use crate::output::CliOutcome;
use crate::pki_cmd::handle_cert_issue;
use crate::setup::net::{
    build_peer_systemd_unit, default_config_dir, default_skill_install_path, default_state_dir,
    default_systemd_user_dir, detect_best_ipv4, detect_harness_binary, detect_hostname,
    detect_os_tag,
};
use crate::setup::prompt::Prompter;
use crate::setup::{
    copy_and_harden_bundle, enforce_0600, validate_https_url, validate_id, validate_non_empty,
    validate_positive_u32, validate_socket_addr,
};

const EMBEDDED_SKILL_MD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../skills/agent-mesh/SKILL.md"
));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRole {
    ExecutingPeer,
    CallerOnly,
}

#[derive(Debug, Clone)]
pub struct SetupNodeResult {
    pub aborted: bool,
    pub role: NodeRole,
    pub config_dir: PathBuf,
    pub bundle_path: Option<PathBuf>,
    pub peer_config_path: Option<PathBuf>,
    pub skill_md_path: Option<PathBuf>,
    pub systemd_unit_path: Option<PathBuf>,
}

pub async fn run_setup_node_cli(args: SetupNodeArgs) -> Result<CliOutcome> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let _result = run_setup_node(args, stdin.lock(), stdout.lock()).await?;
    Ok(CliOutcome::ok(String::new()))
}

pub async fn run_setup_node<R: BufRead, W: Write>(
    args: SetupNodeArgs,
    reader: R,
    writer: W,
) -> Result<SetupNodeResult> {
    let mut prompter = Prompter::new(reader, writer, args.yes);
    prompter.println("=== Agent Mesh Node Setup ===")?;

    let config_dir = args.config_dir.clone().unwrap_or_else(default_config_dir);
    let base_state_dir = args.state_dir.clone().unwrap_or_else(default_state_dir);
    let bundles_dir = config_dir.join("bundles");
    let ca_dir = config_dir.join("ca");
    std::fs::create_dir_all(&bundles_dir)
        .with_context(|| format!("failed to create {}", bundles_dir.display()))?;

    // 1. Node role selection.
    let role = if args.caller_only {
        NodeRole::CallerOnly
    } else {
        let choice = prompter.ask_choice(
            "Select node role:",
            &["Executing peer + caller", "Caller only"],
            0,
        )?;
        if choice == 0 {
            NodeRole::ExecutingPeer
        } else {
            NodeRole::CallerOnly
        }
    };

    // 2. Identity bundle setup.
    let bundle_path = match resolve_or_acquire_bundle(&mut prompter, &args, &bundles_dir, &ca_dir)?
    {
        Some(path) => path,
        None => {
            return Ok(SetupNodeResult {
                aborted: true,
                role,
                config_dir,
                bundle_path: None,
                peer_config_path: None,
                skill_md_path: None,
                systemd_unit_path: None,
            });
        }
    };

    let mut bundle = IdentityBundle::load_toml(&bundle_path)
        .with_context(|| format!("failed to load identity bundle {}", bundle_path.display()))?;
    if bundle.role != CertRole::Peer {
        bail!(
            "identity bundle {} has role {:?}; expected Peer",
            bundle_path.display(),
            bundle.role
        );
    }

    let peer_id = bundle
        .peer_id
        .clone()
        .or_else(|| args.peer_id.clone())
        .unwrap_or_else(detect_hostname);

    let tracker_url = if let Some(ref url) = args.tracker_url {
        validate_https_url(url).map_err(|e| anyhow::anyhow!(e))?;
        if bundle.tracker_url.as_deref() != Some(url.as_str()) {
            bundle.tracker_url = Some(url.clone());
            bundle.save_toml(&bundle_path)?;
        }
        url.clone()
    } else if let Some(ref existing_url) = bundle.tracker_url {
        existing_url.clone()
    } else {
        let default_url = format!("https://{}:7420", detect_best_ipv4());
        let url = prompter.ask_validated(
            "Reachable tracker HTTPS URL",
            Some(&default_url),
            validate_https_url,
        )?;
        bundle.tracker_url = Some(url.clone());
        bundle.save_toml(&bundle_path)?;
        prompter.println(&format!("Saved tracker_url into {}", bundle_path.display()))?;
        url
    };

    // 3. Executing peer configuration.
    let mut peer_config_path = None;
    let mut loaded_peer_config: Option<PeerConfig> = None;
    let mut systemd_unit_path = None;

    if role == NodeRole::ExecutingPeer {
        let listen_addr = if let Some(ref l) = args.listen {
            validate_socket_addr(l).map_err(|e| anyhow::anyhow!(e))?;
            l.clone()
        } else {
            prompter.ask_validated(
                "Peer daemon listen address",
                Some("0.0.0.0:7421"),
                validate_socket_addr,
            )?
        };

        let port = listen_addr
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(7421);
        let default_endpoint = format!("https://{}:{port}", detect_best_ipv4());

        let advertise_endpoint = if let Some(ref e) = args.endpoint {
            validate_https_url(e).map_err(|e| anyhow::anyhow!(e))?;
            e.clone()
        } else {
            prompter.ask_validated(
                "Advertised peer HTTPS endpoint",
                Some(&default_endpoint),
                validate_https_url,
            )?
        };

        let default_peer_state = base_state_dir.join(&peer_id);
        let state_dir_str = prompter.ask_string(
            "Peer state directory",
            Some(&default_peer_state.display().to_string()),
        )?;
        let peer_state_dir = PathBuf::from(state_dir_str);

        let max_concurrency: u32 = prompter
            .ask_validated("Max concurrent tasks", Some("2"), validate_positive_u32)?
            .parse()?;

        let default_tags = format!("os={},host={}", detect_os_tag(), detect_hostname());
        let tags_raw = prompter.ask_string("Peer tags (comma-separated)", Some(&default_tags))?;
        let tags: Vec<String> = tags_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        // Guided skills setup.
        let mut skills = Vec::new();
        if prompter.ask_yes_no("Add 'echo-test' smoke-test skill (/usr/bin/cat)?", true)? {
            skills.push(SkillConfig {
                skill_id: "echo-test".to_string(),
                description: "Echo input prompt for connectivity smoke testing".to_string(),
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir: None,
                driver: DriverConfig::Command {
                    program: "/usr/bin/cat".to_string(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
            });
        }

        let has_claude = detect_harness_binary("claude").is_some();
        let claude_prompt = if has_claude {
            "Detected 'claude' on PATH. Add 'claude-code' skill?"
        } else {
            "Add 'claude-code' skill?"
        };
        if prompter.ask_yes_no(claude_prompt, has_claude)? {
            let skill_id =
                prompter.ask_validated("  Skill ID", Some("claude-code"), validate_id)?;
            let description =
                prompter.ask_string("  Description", Some("Headless Claude Code specialist"))?;
            let model_raw =
                prompter.ask_string("  Model (optional, '-' for default)", Some("-"))?;
            let model = if model_raw == "-" {
                None
            } else {
                Some(model_raw)
            };
            let workdir_raw = prompter.ask_string(
                "  Working directory (optional, '-' for task staging dir)",
                Some("-"),
            )?;
            let workdir = if workdir_raw == "-" {
                None
            } else {
                Some(PathBuf::from(workdir_raw))
            };
            skills.push(SkillConfig {
                skill_id,
                description,
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir,
                driver: DriverConfig::ClaudeCode {
                    binary: None,
                    model,
                    agent: None,
                    allowed_tools: Vec::new(),
                    extra_args: Vec::new(),
                },
            });
        }

        let has_codex = detect_harness_binary("codex").is_some();
        let codex_prompt = if has_codex {
            "Detected 'codex' on PATH. Add 'codex' skill?"
        } else {
            "Add 'codex' skill?"
        };
        if prompter.ask_yes_no(codex_prompt, has_codex)? {
            let skill_id = prompter.ask_validated("  Skill ID", Some("codex"), validate_id)?;
            let description =
                prompter.ask_string("  Description", Some("Headless Codex CLI specialist"))?;
            let model_raw =
                prompter.ask_string("  Model (optional, '-' for default)", Some("-"))?;
            let model = if model_raw == "-" {
                None
            } else {
                Some(model_raw)
            };
            let workdir_raw = prompter.ask_string(
                "  Working directory (optional, '-' for task staging dir)",
                Some("-"),
            )?;
            let workdir = if workdir_raw == "-" {
                None
            } else {
                Some(PathBuf::from(workdir_raw))
            };
            skills.push(SkillConfig {
                skill_id,
                description,
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir,
                driver: DriverConfig::Codex {
                    binary: None,
                    model,
                    extra_args: Vec::new(),
                },
            });
        }

        let has_agy = detect_harness_binary("agy").is_some();
        let agy_prompt = if has_agy {
            "Detected 'agy' on PATH. Add 'antigravity' skill?"
        } else {
            "Add 'antigravity' skill?"
        };
        if prompter.ask_yes_no(agy_prompt, has_agy)? {
            let skill_id =
                prompter.ask_validated("  Skill ID", Some("antigravity"), validate_id)?;
            let description = prompter.ask_string(
                "  Description",
                Some("Headless Antigravity (agy) specialist"),
            )?;
            let model_raw =
                prompter.ask_string("  Model (optional, '-' for default)", Some("-"))?;
            let model = if model_raw == "-" {
                None
            } else {
                Some(model_raw)
            };
            let mode_raw = prompter.ask_string(
                "  Mode (optional: accept-edits/plan/auto, '-' for default)",
                Some("-"),
            )?;
            let mode = if mode_raw == "-" {
                None
            } else {
                Some(mode_raw)
            };
            let workdir_raw = prompter.ask_string(
                "  Working directory (optional, '-' for task staging dir)",
                Some("-"),
            )?;
            let workdir = if workdir_raw == "-" {
                None
            } else {
                Some(PathBuf::from(workdir_raw))
            };
            skills.push(SkillConfig {
                skill_id,
                description,
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir,
                driver: DriverConfig::Antigravity {
                    binary: None,
                    model,
                    mode,
                    effort: None,
                    agent: None,
                    extra_args: Vec::new(),
                },
            });
        }

        while !prompter.is_non_interactive()
            && prompter.ask_yes_no("Add a custom command skill?", false)?
        {
            let skill_id = prompter.ask_validated("  Skill ID", None, validate_id)?;
            let description = prompter.ask_string("  Description", Some("Custom command skill"))?;
            let program = prompter.ask_validated("  Executable path", None, validate_non_empty)?;
            let args_raw =
                prompter.ask_string("  Arguments (space-separated, '-' for none)", Some("-"))?;
            let cmd_args = if args_raw == "-" {
                Vec::new()
            } else {
                args_raw.split_whitespace().map(str::to_string).collect()
            };
            let workdir_raw = prompter.ask_string(
                "  Working directory (optional, '-' for task staging dir)",
                Some("-"),
            )?;
            let workdir = if workdir_raw == "-" {
                None
            } else {
                Some(PathBuf::from(workdir_raw))
            };
            skills.push(SkillConfig {
                skill_id,
                description,
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir,
                driver: DriverConfig::Command {
                    program,
                    args: cmd_args,
                    env: BTreeMap::new(),
                },
            });
        }

        let peer_cfg = PeerConfig {
            identity_file: bundle_path.clone(),
            listen_addr,
            advertise_endpoint,
            state_dir: peer_state_dir,
            max_concurrency,
            tags,
            input_timeout_secs: 300,
            artefact_retention_secs: 86_400,
            max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
            auto_discover_agents: true,
            agent_dirs: Vec::new(),
            local_socket: None,
            skills,
        };

        let cfg_path = config_dir.join("peer.toml");
        let write_cfg = if cfg_path.exists() && !prompter.is_non_interactive() {
            prompter.ask_yes_no(
                &format!("{} already exists. Overwrite?", cfg_path.display()),
                true,
            )?
        } else {
            true
        };

        if write_cfg {
            let encoded = toml::to_string_pretty(&peer_cfg)?;
            let _: PeerConfig =
                toml::from_str(&encoded).context("generated peer.toml failed validation")?;
            std::fs::write(&cfg_path, encoded)
                .with_context(|| format!("failed to write {}", cfg_path.display()))?;
            prompter.println(&format!("Wrote peer config: {}", cfg_path.display()))?;
        }
        peer_config_path = Some(cfg_path);
        loaded_peer_config = Some(peer_cfg);

        if cfg!(target_os = "linux")
            && !prompter.is_non_interactive()
            && prompter.ask_yes_no(
                "Install systemd --user service (agent-mesh-peer.service)?",
                false,
            )?
        {
            let unit_dir = default_systemd_user_dir();
            std::fs::create_dir_all(&unit_dir)
                .with_context(|| format!("failed to create {}", unit_dir.display()))?;
            let unit_path = unit_dir.join("agent-mesh-peer.service");
            let unit_contents =
                build_peer_systemd_unit(peer_config_path.as_ref().expect("cfg path"));
            std::fs::write(&unit_path, unit_contents)
                .with_context(|| format!("failed to write {}", unit_path.display()))?;
            prompter.println(&format!(
                "Wrote systemd unit: {}\n  Enable & start with:\n    systemctl --user daemon-reload && systemctl --user enable --now agent-mesh-peer",
                unit_path.display()
            ))?;
            systemd_unit_path = Some(unit_path);
        }
    }

    // 4. Offer to install SKILL.md.
    let mut skill_md_path = None;
    if prompter.ask_yes_no("Install agent-mesh SKILL.md for coding harnesses?", true)? {
        let default_dest = default_skill_install_path();
        let dest_str = prompter.ask_string(
            "SKILL.md destination path",
            Some(&default_dest.display().to_string()),
        )?;
        let dest = PathBuf::from(dest_str);
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {}", parent.display()))?;
            }
        }
        std::fs::write(&dest, EMBEDDED_SKILL_MD)
            .with_context(|| format!("failed to write {}", dest.display()))?;
        prompter.println(&format!("Installed SKILL.md: {}", dest.display()))?;
        skill_md_path = Some(dest);
    }

    // 5. Optional connectivity check.
    if !prompter.is_non_interactive()
        && prompter.ask_yes_no("Test connectivity to tracker now (cluster status)?", false)?
    {
        match handle_cluster_status(&bundle_path, Some(&tracker_url), false).await {
            Ok(outcome) => {
                prompter.println("Tracker reachable! Cluster status:")?;
                prompter.println(outcome.stdout.trim_end())?;
            }
            Err(err) => {
                prompter.println(&format!(
                    "  Tracker not reachable yet ({err:#}). This is normal if the tracker isn't running yet."
                ))?;
            }
        }
    }

    // 6. Summary.
    prompter.print_blank()?;
    prompter.println("=== Node Setup Complete ===")?;
    prompter.println(&format!("  Peer ID:        {peer_id}"))?;
    prompter.println(&format!("  Bundle:         {}", bundle_path.display()))?;
    prompter.println(&format!("  Tracker URL:    {tracker_url}"))?;
    if let Some(ref p) = peer_config_path {
        prompter.println(&format!("  Peer config:    {}", p.display()))?;
    }
    if let Some(ref s) = skill_md_path {
        prompter.println(&format!("  SKILL.md:       {}", s.display()))?;
    }
    if let Some(ref u) = systemd_unit_path {
        prompter.println(&format!("  Systemd unit:   {}", u.display()))?;
    }
    prompter.print_blank()?;
    if let Some(ref p) = peer_config_path {
        prompter.println("Start the peer daemon:")?;
        prompter.println(&format!("  agent-mesh peer serve --config {}", p.display()))?;
    }
    prompter.println("Smoke-test discovery & delegation:")?;
    prompter.println(&format!(
        "  agent-mesh discover --identity {}",
        bundle_path.display()
    ))?;
    prompter.println(&format!(
        "  agent-mesh delegate --identity {} --skill echo-test \"hello mesh\"",
        bundle_path.display()
    ))?;

    // 7. Optionally start peer daemon now (interactive executing peer only).
    if role == NodeRole::ExecutingPeer
        && !prompter.is_non_interactive()
        && prompter.ask_yes_no("Start the peer daemon now in this terminal?", false)?
    {
        if let Some(cfg) = loaded_peer_config {
            prompter.println(&format!("Starting peer daemon for '{peer_id}'..."))?;
            mesh_peer::serve(cfg, bundle, None).await?;
        }
    }

    Ok(SetupNodeResult {
        aborted: false,
        role,
        config_dir,
        bundle_path: Some(bundle_path),
        peer_config_path,
        skill_md_path,
        systemd_unit_path,
    })
}

fn resolve_or_acquire_bundle<R: BufRead, W: Write>(
    prompter: &mut Prompter<R, W>,
    args: &SetupNodeArgs,
    bundles_dir: &Path,
    ca_dir: &Path,
) -> Result<Option<PathBuf>> {
    if let Some(ref src) = args.bundle {
        if !src.exists() {
            bail!("bundle file not found: {}", src.display());
        }
        let file_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("peer.toml");
        let dest = bundles_dir.join(file_name);
        let hardened = copy_and_harden_bundle(src, &dest)?;
        if hardened {
            prompter.println(&format!(
                "  Notice: hardened bundle permissions to 0600 at {}",
                dest.display()
            ))?;
        }
        return Ok(Some(dest));
    }

    let existing_bundles = scan_peer_bundles(bundles_dir)?;
    let has_local_ca = ca_dir.join("ca.key").exists()
        && ca_dir.join("ca.pem").exists()
        && ca_dir.join("crl.json").exists();

    if existing_bundles.is_empty() && !has_local_ca {
        let suggested_id = args.peer_id.clone().unwrap_or_else(detect_hostname);
        prompter.println("No peer identity bundle found and no local Cluster CA detected.")?;
        prompter.println("On your server/admin machine, run:")?;
        prompter.println(&format!(
            "  agent-mesh cert issue {suggested_id} --ca-dir ~/.config/agent-mesh/ca --tracker-url https://<server-ip>:7420 --out {suggested_id}.toml"
        ))?;
        prompter.println("Then copy it to this machine and harden permissions:")?;
        prompter.println(&format!(
            "  scp <admin-host>:{suggested_id}.toml ~/.config/agent-mesh/bundles/{suggested_id}.toml && chmod 600 ~/.config/agent-mesh/bundles/{suggested_id}.toml"
        ))?;
        if prompter.is_non_interactive() {
            bail!(
                "no peer identity bundle found in {} (pass --bundle <path>)",
                bundles_dir.display()
            );
        }
        loop {
            let input = prompter.ask_string(
                "Enter path to copied identity bundle (or 'q' to exit)",
                None,
            )?;
            if matches!(input.to_ascii_lowercase().as_str(), "q" | "quit" | "exit") {
                return Ok(None);
            }
            let src = PathBuf::from(&input);
            if !src.exists() {
                prompter.println(&format!("  ! File not found: {}", src.display()))?;
                continue;
            }
            let file_name = src
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("peer.toml");
            let dest = bundles_dir.join(file_name);
            let hardened = copy_and_harden_bundle(&src, &dest)?;
            if hardened {
                prompter.println(&format!(
                    "  Notice: hardened bundle permissions to 0600 at {}",
                    dest.display()
                ))?;
            }
            return Ok(Some(dest));
        }
    }

    enum BundleAction {
        UseExisting(PathBuf),
        IssueFromLocalCa,
        ImportPath,
    }

    let mut labels: Vec<String> = Vec::new();
    let mut actions: Vec<BundleAction> = Vec::new();
    for path in existing_bundles {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bundle.toml");
        labels.push(format!("Use existing bundle: {name} ({})", path.display()));
        actions.push(BundleAction::UseExisting(path));
    }
    if has_local_ca {
        labels.push(format!(
            "Issue a new peer bundle using local CA ({})",
            ca_dir.display()
        ));
        actions.push(BundleAction::IssueFromLocalCa);
    }
    labels.push("Import an existing bundle from a file path".to_string());
    actions.push(BundleAction::ImportPath);

    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let choice = prompter.ask_choice("Identity bundle setup:", &label_refs, 0)?;

    match &actions[choice] {
        BundleAction::UseExisting(path) => {
            if enforce_0600(path)? {
                prompter.println(&format!(
                    "  Notice: tightened bundle permissions to 0600 on {}",
                    path.display()
                ))?;
            }
            Ok(Some(path.clone()))
        }
        BundleAction::IssueFromLocalCa => {
            let default_pid = args.peer_id.clone().unwrap_or_else(detect_hostname);
            let pid = if let Some(ref p) = args.peer_id {
                validate_id(p).map_err(|e| anyhow::anyhow!(e))?;
                p.clone()
            } else {
                prompter.ask_validated("Peer ID", Some(&default_pid), validate_id)?
            };
            let t_url = if let Some(ref u) = args.tracker_url {
                validate_https_url(u).map_err(|e| anyhow::anyhow!(e))?;
                u.clone()
            } else {
                let def = format!("https://{}:7420", detect_best_ipv4());
                prompter.ask_validated(
                    "Reachable tracker HTTPS URL",
                    Some(&def),
                    validate_https_url,
                )?
            };
            let dest = bundles_dir.join(format!("{pid}.toml"));
            handle_cert_issue(
                Some(&pid),
                ca_dir,
                CertRole::Peer,
                None,
                "90d",
                Some(&t_url),
                Some(&dest),
            )?;
            prompter.println(&format!(
                "Issued peer identity bundle: {} (0600)",
                dest.display()
            ))?;
            Ok(Some(dest))
        }
        BundleAction::ImportPath => {
            let src_str =
                prompter.ask_validated("Path to identity bundle", None, validate_non_empty)?;
            let src = PathBuf::from(src_str);
            if !src.exists() {
                bail!("bundle file not found: {}", src.display());
            }
            let file_name = src
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("peer.toml");
            let dest = bundles_dir.join(file_name);
            let hardened = copy_and_harden_bundle(&src, &dest)?;
            if hardened {
                prompter.println(&format!(
                    "  Notice: hardened bundle permissions to 0600 at {}",
                    dest.display()
                ))?;
            }
            Ok(Some(dest))
        }
    }
}

fn scan_peer_bundles(bundles_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !bundles_dir.exists() {
        return Ok(found);
    }
    for entry in std::fs::read_dir(bundles_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("toml")
            && path.file_name().and_then(|n| n.to_str()) != Some("tracker.toml")
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}
