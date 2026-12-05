use std::path::{Path, PathBuf};

use mesh_core::AuditEvent;
use tokio::io::AsyncWriteExt;

/// Appends a single `AuditEvent` as a JSONL line to `<state_dir>/tasks/<task_id>.jsonl`.
///
/// Never logs environment variables or credentials.
pub async fn append_audit_event(state_dir: &Path, event: &AuditEvent) -> std::io::Result<()> {
    let tasks_dir = state_dir.join("tasks");
    tokio::fs::create_dir_all(&tasks_dir).await?;
    let log_path: PathBuf = tasks_dir.join(format!("{}.jsonl", event.task_id));

    let mut line = serde_json::to_string(event)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');

    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .await?;
    file.write_all(line.as_bytes()).await?;
    file.flush().await?;
    Ok(())
}
