use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use mesh_core::{ca_init, cert_issue, CertRole, ClusterCa, SignedCrl, DEFAULT_CERT_TTL_DAYS};

use crate::output::CliOutcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IssuedRecord {
    serial_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_id: Option<String>,
    role: CertRole,
    uri_san: String,
    expires_at: DateTime<Utc>,
}

pub fn handle_ca_init(hub_id: &str, out_dir: &Path) -> Result<CliOutcome> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create CA directory {}", out_dir.display()))?;

    let (ca, crl) = ca_init(hub_id).context("failed to initialize Cluster CA")?;

    let ca_pem_path = out_dir.join("ca.pem");
    let ca_key_path = out_dir.join("ca.key");
    let crl_path = out_dir.join("crl.json");

    std::fs::write(&ca_pem_path, &ca.ca_pem)
        .with_context(|| format!("failed to write {}", ca_pem_path.display()))?;
    write_secret_file(&ca_key_path, ca.ca_key_pem.as_bytes())
        .with_context(|| format!("failed to write {}", ca_key_path.display()))?;
    atomic_write_json(&crl_path, &crl)
        .with_context(|| format!("failed to write {}", crl_path.display()))?;

    let json = serde_json::to_string_pretty(&serde_json::json!({
        "hub_id": ca.hub_id,
        "ca_pem": ca_pem_path,
        "ca_key": ca_key_path,
        "crl_json": crl_path,
        "crl_sequence": crl.sequence,
    }))?;
    Ok(CliOutcome::ok(json))
}

#[allow(clippy::too_many_arguments)]
pub fn handle_cert_issue(
    peer_id: Option<&str>,
    ca_dir: &Path,
    role: CertRole,
    sponsor: Option<&str>,
    ttl: &str,
    tracker_url: Option<&str>,
    out: Option<&Path>,
) -> Result<CliOutcome> {
    let ca = load_ca(ca_dir)?;
    let ttl_days = parse_ttl_days(ttl)?;

    let effective_peer_id = match role {
        CertRole::Hub => None,
        CertRole::Peer => {
            let pid = peer_id.ok_or_else(|| {
                anyhow::anyhow!("<peer-id> is required when issuing a peer certificate")
            })?;
            Some(pid)
        }
    };

    let issued = cert_issue(
        &ca,
        &ca.hub_id,
        effective_peer_id,
        role,
        sponsor,
        ttl_days,
        tracker_url,
    )
    .context("failed to issue certificate")?;

    let default_name = match (role, peer_id) {
        (CertRole::Hub, Some(name)) => format!("{name}.toml"),
        (CertRole::Hub, None) => "hub.toml".to_string(),
        (CertRole::Peer, Some(pid)) => format!("{pid}.toml"),
        (CertRole::Peer, None) => unreachable!(),
    };
    let out_path: PathBuf = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(default_name));

    issued
        .bundle
        .save_toml(&out_path)
        .with_context(|| format!("failed to save identity bundle to {}", out_path.display()))?;

    let index_path = ca_dir.join("issued.json");
    let mut records = load_issued_records(&index_path)?;
    records.push(IssuedRecord {
        serial_hex: issued.serial_hex.clone(),
        peer_id: effective_peer_id.map(str::to_string),
        role,
        uri_san: issued.uri_san.clone(),
        expires_at: issued.expires_at,
    });
    atomic_write_json(&index_path, &records)?;

    let json = serde_json::to_string_pretty(&serde_json::json!({
        "hub_id": ca.hub_id,
        "role": role,
        "peer_id": effective_peer_id,
        "uri_san": issued.uri_san,
        "serial_hex": issued.serial_hex,
        "expires_at": issued.expires_at.to_rfc3339(),
        "bundle_path": out_path,
    }))?;
    Ok(CliOutcome::ok(json))
}

pub fn handle_cert_revoke(
    peer_id_or_serial: &str,
    ca_dir: &Path,
    reason: Option<&str>,
) -> Result<CliOutcome> {
    let ca = load_ca(ca_dir)?;
    let crl_path = ca_dir.join("crl.json");
    let mut crl = load_crl(&crl_path, &ca)?;

    let index_path = ca_dir.join("issued.json");
    let records = load_issued_records(&index_path)?;

    let matching_records: Vec<&IssuedRecord> = records
        .iter()
        .filter(|r| r.peer_id.as_deref() == Some(peer_id_or_serial))
        .collect();

    let mut revoked_serials = Vec::new();
    if !matching_records.is_empty() {
        for rec in matching_records {
            if !crl.entries.iter().any(|e| e.serial_hex == rec.serial_hex) {
                crl = crl.revoke(
                    &ca,
                    rec.serial_hex.clone(),
                    rec.peer_id.clone(),
                    reason.map(str::to_string),
                )?;
                revoked_serials.push(rec.serial_hex.clone());
            }
        }
        if revoked_serials.is_empty() {
            bail!(
                "all issued certificates for peer '{}' are already revoked",
                peer_id_or_serial
            );
        }
    } else {
        let normalized = peer_id_or_serial.replace(':', "").to_lowercase();
        if normalized.is_empty() || !normalized.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "no issued certificate found for peer '{}' and input is not a valid hex serial",
                peer_id_or_serial
            );
        }
        let known_peer = records
            .iter()
            .find(|r| r.serial_hex == normalized)
            .and_then(|r| r.peer_id.clone());
        crl = crl.revoke(
            &ca,
            normalized.clone(),
            known_peer,
            reason.map(str::to_string),
        )?;
        revoked_serials.push(normalized);
    }

    atomic_write_json(&crl_path, &crl)
        .with_context(|| format!("failed to write updated CRL to {}", crl_path.display()))?;

    let json = serde_json::to_string_pretty(&serde_json::json!({
        "hub_id": crl.hub_id,
        "sequence": crl.sequence,
        "revoked_serials": revoked_serials,
        "crl_path": crl_path,
    }))?;
    Ok(CliOutcome::ok(json))
}

fn load_ca(ca_dir: &Path) -> Result<ClusterCa> {
    let ca_pem_path = ca_dir.join("ca.pem");
    let ca_key_path = ca_dir.join("ca.key");
    let crl_path = ca_dir.join("crl.json");

    let ca_pem = std::fs::read_to_string(&ca_pem_path)
        .with_context(|| format!("failed to read {}", ca_pem_path.display()))?;
    let ca_key_pem = std::fs::read_to_string(&ca_key_path)
        .with_context(|| format!("failed to read {}", ca_key_path.display()))?;

    let hub_id = if crl_path.exists() {
        let raw = std::fs::read_to_string(&crl_path)
            .with_context(|| format!("failed to read {}", crl_path.display()))?;
        let crl: SignedCrl = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse {}", crl_path.display()))?;
        crl.hub_id
    } else {
        bail!(
            "cannot determine hub_id: {} not found in {}",
            crl_path.display(),
            ca_dir.display()
        );
    };

    Ok(ClusterCa {
        hub_id,
        ca_pem,
        ca_key_pem,
    })
}

fn load_crl(crl_path: &Path, ca: &ClusterCa) -> Result<SignedCrl> {
    let raw = std::fs::read_to_string(crl_path)
        .with_context(|| format!("failed to read {}", crl_path.display()))?;
    let crl: SignedCrl = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", crl_path.display()))?;
    crl.verify(&ca.ca_pem, &ca.hub_id)
        .context("existing CRL signature verification failed")?;
    Ok(crl)
}

fn load_issued_records(path: &Path) -> Result<Vec<IssuedRecord>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let records: Vec<IssuedRecord> = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(records)
}

pub fn parse_ttl_days(raw: &str) -> Result<u32> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        return Ok(DEFAULT_CERT_TTL_DAYS);
    }
    if let Some(days) = s.strip_suffix('d') {
        let val: u32 = days
            .parse()
            .with_context(|| format!("invalid ttl '{raw}'"))?;
        if val == 0 {
            bail!("ttl must be greater than 0");
        }
        return Ok(val);
    }
    if let Some(hours) = s.strip_suffix('h') {
        let val: u32 = hours
            .parse()
            .with_context(|| format!("invalid ttl '{raw}'"))?;
        if val == 0 {
            bail!("ttl must be greater than 0");
        }
        return Ok(val.div_ceil(24));
    }
    let val: u32 = s.parse().with_context(|| format!("invalid ttl '{raw}'"))?;
    if val == 0 {
        bail!("ttl must be greater than 0");
    }
    Ok(val)
}

fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file.json"),
        uuid::Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);
    let data = serde_json::to_vec_pretty(value)?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_core::IdentityBundle;
    use tempfile::TempDir;

    #[test]
    fn test_parse_ttl_days() {
        assert_eq!(parse_ttl_days("90d").unwrap(), 90);
        assert_eq!(parse_ttl_days("24h").unwrap(), 1);
        assert_eq!(parse_ttl_days("25h").unwrap(), 2);
        assert_eq!(parse_ttl_days("30").unwrap(), 30);
        assert!(parse_ttl_days("0d").is_err());
    }

    #[test]
    fn test_ca_init_issue_and_revoke() {
        let dir = TempDir::new().unwrap();
        let ca_dir = dir.path().join("ca");

        handle_ca_init("dev-hub", &ca_dir).unwrap();
        assert!(ca_dir.join("ca.pem").exists());
        assert!(ca_dir.join("ca.key").exists());
        assert!(ca_dir.join("crl.json").exists());

        let hub_out = dir.path().join("hub.toml");
        handle_cert_issue(
            Some("tracker"),
            &ca_dir,
            CertRole::Hub,
            Some("alice"),
            "90d",
            Some("https://127.0.0.1:7420"),
            Some(&hub_out),
        )
        .unwrap();
        let hub_bundle = IdentityBundle::load_toml(&hub_out).unwrap();
        assert_eq!(hub_bundle.role, CertRole::Hub);
        assert_eq!(hub_bundle.peer_id, None);
        assert_eq!(hub_bundle.hub_id, "dev-hub");

        let peer_out = dir.path().join("peer1.toml");
        handle_cert_issue(
            Some("peer-1"),
            &ca_dir,
            CertRole::Peer,
            None,
            "30d",
            Some("https://127.0.0.1:7420"),
            Some(&peer_out),
        )
        .unwrap();
        let peer_bundle = IdentityBundle::load_toml(&peer_out).unwrap();
        assert_eq!(peer_bundle.role, CertRole::Peer);
        assert_eq!(peer_bundle.peer_id.as_deref(), Some("peer-1"));

        handle_cert_revoke("peer-1", &ca_dir, Some("compromised")).unwrap();
        let crl_raw = std::fs::read_to_string(ca_dir.join("crl.json")).unwrap();
        let crl: SignedCrl = serde_json::from_str(&crl_raw).unwrap();
        assert_eq!(crl.sequence, 2);
        assert_eq!(crl.entries.len(), 1);
        assert_eq!(crl.entries[0].peer_id.as_deref(), Some("peer-1"));
        assert_eq!(crl.entries[0].reason.as_deref(), Some("compromised"));
    }
}
