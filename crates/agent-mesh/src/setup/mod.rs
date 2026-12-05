pub mod net;
pub mod node;
pub mod prompt;
pub mod server;

use std::path::Path;

use anyhow::{Context, Result};

pub use node::{run_setup_node, run_setup_node_cli};
pub use server::{run_setup_server, run_setup_server_cli};

pub(crate) fn validate_non_empty(value: &str) -> std::result::Result<(), String> {
    if value.trim().is_empty() {
        Err("value cannot be empty".to_string())
    } else {
        Ok(())
    }
}

pub(crate) fn validate_id(value: &str) -> std::result::Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("identifier cannot be empty".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("identifier must contain only [a-zA-Z0-9_-]".to_string());
    }
    Ok(())
}

pub(crate) fn validate_https_url(value: &str) -> std::result::Result<(), String> {
    let trimmed = value.trim();
    if !trimmed.starts_with("https://") {
        return Err("URL must start with https://".to_string());
    }
    let rest = &trimmed["https://".len()..];
    if rest.is_empty() || rest.starts_with('/') {
        return Err("URL must include a host (e.g. https://100.64.0.1:7420)".to_string());
    }
    Ok(())
}

pub(crate) fn validate_socket_addr(value: &str) -> std::result::Result<(), String> {
    let trimmed = value.trim();
    if trimmed.parse::<std::net::SocketAddr>().is_ok() {
        return Ok(());
    }
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        if !host.is_empty() && port.parse::<u16>().is_ok() {
            return Ok(());
        }
    }
    Err("expected <ip-or-host>:<port> (e.g. 0.0.0.0:7420)".to_string())
}

pub(crate) fn validate_positive_u32(value: &str) -> std::result::Result<(), String> {
    match value.trim().parse::<u32>() {
        Ok(n) if n > 0 => Ok(()),
        _ => Err("must be a positive integer (>= 1)".to_string()),
    }
}

/// Ensures `path` has `0600` permissions on Unix. Returns `true` if permissions were modified.
pub(crate) fn enforce_0600(path: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path)
            .with_context(|| format!("failed to stat {}", path.display()))?;
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to chmod 0600 {}", path.display()))?;
            return Ok(true);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(false)
}

/// Copies a bundle from `src` to `dst` (if different) and enforces `0600` permissions.
/// Returns `true` if permissions on `src` or `dst` had to be tightened.
pub(crate) fn copy_and_harden_bundle(src: &Path, dst: &Path) -> Result<bool> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }

    let same_file = match (std::fs::canonicalize(src), std::fs::canonicalize(dst)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };

    let mut hardened = false;
    if !same_file {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let src_mode = std::fs::metadata(src)
                .with_context(|| format!("failed to stat {}", src.display()))?
                .permissions()
                .mode()
                & 0o777;
            if src_mode & 0o077 != 0 {
                hardened = true;
            }
        }
        std::fs::copy(src, dst).with_context(|| {
            format!(
                "failed to copy bundle from {} to {}",
                src.display(),
                dst.display()
            )
        })?;
    }

    if enforce_0600(dst)? {
        hardened = true;
    }
    Ok(hardened)
}
