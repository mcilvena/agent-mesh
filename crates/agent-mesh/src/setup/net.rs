use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("agent-mesh")
}

pub fn default_state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("agent-mesh")
}

pub fn default_skill_install_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agents/skills/agent-mesh/SKILL.md")
}

pub fn default_systemd_user_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("systemd/user")
}

/// Detects the best reachable IPv4 address for this machine:
/// 1) `tailscale ip -4` (bounded by a short timeout)
/// 2) Outbound UDP socket `local_addr()` toward `1.1.1.1:80`
/// 3) `127.0.0.1` fallback
pub fn detect_best_ipv4() -> String {
    if let Some(ts_ip) = detect_tailscale_ipv4() {
        return ts_ip;
    }
    if let Some(lan_ip) = detect_outbound_ipv4() {
        return lan_ip;
    }
    "127.0.0.1".to_string()
}

fn detect_tailscale_ipv4() -> Option<String> {
    let mut child = Command::new("tailscale")
        .args(["ip", "-4"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let output = child.wait_with_output().ok()?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    let candidate = line.trim();
                    if let Ok(ip) = candidate.parse::<Ipv4Addr>() {
                        return Some(ip.to_string());
                    }
                }
                return None;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

fn detect_outbound_ipv4() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip.to_string()),
        _ => None,
    }
}

/// Detects and sanitizes a default hostname for peer IDs and tags.
pub fn detect_hostname() -> String {
    let raw = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("hostname")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .unwrap_or_else(|| "node".to_string());

    let sanitized = sanitize_id(&raw);
    if sanitized.is_empty() {
        "node".to_string()
    } else {
        sanitized
    }
}

pub fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

pub fn detect_os_tag() -> &'static str {
    std::env::consts::OS
}

/// Checks if `binary` is present and executable on `PATH`.
pub fn detect_harness_binary(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn detect_installed_harnesses() -> Vec<&'static str> {
    let mut found = Vec::new();
    for name in ["agy", "claude", "codex"] {
        if detect_harness_binary(name).is_some() {
            found.push(name);
        }
    }
    found
}

pub fn build_tracker_systemd_unit(
    listen: &str,
    identity_path: &Path,
    ui_listen: Option<&str>,
    ui_token: Option<&str>,
) -> String {
    let exe = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("agent-mesh"))
        .display()
        .to_string();
    let ui_env = match ui_token {
        Some(tok) => format!("Environment=AGENT_MESH_UI_TOKEN={tok}\n"),
        None => String::new(),
    };
    let ui_flag = match ui_listen {
        Some(addr) => format!(" --ui-listen {addr}"),
        None => String::new(),
    };
    format!(
        "[Unit]\n\
         Description=Agent Mesh Control-Plane Tracker\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         Environment=AGENT_MESH_LOG_LEVEL=info\n\
         {ui_env}\
         ExecStart={exe} tracker serve --listen {listen} --identity {}{ui_flag}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        identity_path.display()
    )
}

pub fn build_peer_systemd_unit(config_path: &Path) -> String {
    let exe = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("agent-mesh"))
        .display()
        .to_string();
    format!(
        "[Unit]\n\
         Description=Agent Mesh Executing Peer Daemon\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         Environment=AGENT_MESH_LOG_LEVEL=info\n\
         ExecStart={exe} peer serve --config {}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        config_path.display()
    )
}
