use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use dashmap::DashMap;
use futures_util::StreamExt;
use mesh_core::{ArtefactDirection, ArtefactMeta, PeerIdentity};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWriteExt};
use uuid::Uuid;

/// Shared state for per-task artefact storage and ownership enforcement.
#[derive(Debug, Clone)]
pub struct ArtefactStore {
    state_dir: PathBuf,
    max_artefact_bytes: u64,
    /// Maps `task_id -> caller_peer_id` (first uploader or TASK_SUBMIT owner).
    owners: Arc<DashMap<Uuid, String>>,
    /// Maps `(task_id, direction, name) -> ArtefactMeta` for verified uploads/outputs.
    metadata: Arc<DashMap<(Uuid, ArtefactDirection, String), ArtefactMeta>>,
    /// Maps `task_id -> completion_time` for GC retention.
    completed_at: Arc<DashMap<Uuid, SystemTime>>,
}

impl ArtefactStore {
    pub fn new(state_dir: PathBuf, max_artefact_bytes: u64) -> Self {
        Self {
            state_dir,
            max_artefact_bytes,
            owners: Arc::new(DashMap::new()),
            metadata: Arc::new(DashMap::new()),
            completed_at: Arc::new(DashMap::new()),
        }
    }

    /// Returns the `<state_dir>/tasks/<task_id>` directory.
    pub fn task_dir(&self, task_id: Uuid) -> PathBuf {
        self.state_dir.join("tasks").join(task_id.to_string())
    }

    /// Returns `<state_dir>/tasks/<task_id>/in`.
    pub fn in_dir(&self, task_id: Uuid) -> PathBuf {
        self.task_dir(task_id).join("in")
    }

    /// Returns `<state_dir>/tasks/<task_id>/out`.
    pub fn out_dir(&self, task_id: Uuid) -> PathBuf {
        self.task_dir(task_id).join("out")
    }

    /// Ensures `<state_dir>/tasks/<task_id>/{in,out}` directories exist.
    pub async fn ensure_task_dirs(&self, task_id: Uuid) -> std::io::Result<()> {
        tokio::fs::create_dir_all(self.in_dir(task_id)).await?;
        tokio::fs::create_dir_all(self.out_dir(task_id)).await?;
        Ok(())
    }

    /// Checks or records `caller_peer_id` as the owner of `task_id`.
    /// Returns `false` if `task_id` is already owned by a different `peer_id`.
    pub fn check_or_claim_owner(&self, task_id: Uuid, caller_peer_id: &str) -> bool {
        use dashmap::mapref::entry::Entry;
        match self.owners.entry(task_id) {
            Entry::Occupied(entry) => entry.get() == caller_peer_id,
            Entry::Vacant(entry) => {
                entry.insert(caller_peer_id.to_string());
                true
            }
        }
    }

    /// Checks whether `caller_peer_id` owns `task_id`.
    pub fn is_owner(&self, task_id: Uuid, caller_peer_id: &str) -> Option<bool> {
        self.owners
            .get(&task_id)
            .map(|owner| owner.value() == caller_peer_id)
    }

    /// Marks a task as finished at `SystemTime::now()` for retention GC.
    pub fn mark_completed(&self, task_id: Uuid) {
        self.completed_at.insert(task_id, SystemTime::now());
    }

    /// Looks up recorded input artefact metadata.
    pub fn get_in_meta(&self, task_id: Uuid, name: &str) -> Option<ArtefactMeta> {
        self.metadata
            .get(&(task_id, ArtefactDirection::In, name.to_string()))
            .map(|r| r.value().clone())
    }

    /// Scans `<state_dir>/tasks/<task_id>/out` for non-hidden regular files,
    /// computes their SHA-256 digests, and records them.
    pub async fn finalise_outputs(&self, task_id: Uuid) -> std::io::Result<Vec<ArtefactMeta>> {
        let out_dir = self.out_dir(task_id);
        if !out_dir.exists() {
            return Ok(Vec::new());
        }

        let canonical_out = tokio::fs::canonicalize(&out_dir).await?;
        let mut entries = tokio::fs::read_dir(&canonical_out).await?;
        let mut results = Vec::new();

        while let Some(entry) = entries.next_entry().await? {
            let file_type = entry.file_type().await?;
            // Skip directories and symlinks (symlinks cannot escape task dir).
            if file_type.is_symlink() || !file_type.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if validate_artefact_name(&name).is_err() || name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let canonical_file = tokio::fs::canonicalize(&path).await?;
            if !canonical_file.starts_with(&canonical_out) {
                continue;
            }

            let (size_bytes, sha256_hex) = hash_file(&canonical_file).await?;
            let meta = ArtefactMeta {
                name: name.clone(),
                direction: ArtefactDirection::Out,
                size_bytes,
                sha256_hex,
            };
            self.metadata
                .insert((task_id, ArtefactDirection::Out, name), meta.clone());
            results.push(meta);
        }

        results.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(results)
    }

    /// Spawns a background garbage-collection loop that deletes staging directories
    /// older than `retention`.
    pub fn spawn_gc_task(&self, retention: Duration) -> tokio::task::JoinHandle<()> {
        let store = self.clone();
        let interval_dur = retention
            .min(Duration::from_secs(3600))
            .max(Duration::from_secs(5));
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval_dur);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if let Err(e) = store.run_gc_once(retention).await {
                    tracing::warn!("artefact GC error: {e}");
                }
            }
        })
    }

    pub async fn run_gc_once(&self, retention: Duration) -> std::io::Result<()> {
        let tasks_root = self.state_dir.join("tasks");
        if !tasks_root.exists() {
            return Ok(());
        }
        let now = SystemTime::now();
        let mut entries = tokio::fs::read_dir(&tasks_root).await?;
        while let Some(entry) = entries.next_entry().await? {
            let ft = entry.file_type().await?;
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Ok(task_id) = Uuid::parse_str(&name.to_string_lossy()) else {
                continue;
            };
            let finished_at = self
                .completed_at
                .get(&task_id)
                .map(|r| *r.value())
                .or_else(|| {
                    std::fs::metadata(entry.path())
                        .ok()
                        .and_then(|m| m.modified().ok())
                });
            if let Some(ts) = finished_at {
                if let Ok(age) = now.duration_since(ts) {
                    if age >= retention {
                        let _ = tokio::fs::remove_dir_all(entry.path()).await;
                        self.completed_at.remove(&task_id);
                        self.owners.remove(&task_id);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Validates that `{name}` is a single flat filename without traversal or separators.
pub fn validate_artefact_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Err("artefact name must not be empty, '.', or '..'");
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("artefact name must not contain path separators or NUL bytes");
    }
    Ok(())
}

/// Resolves and canonicalizes a target path strictly inside `base_dir`, rejecting symlinks
/// and any path escaping `base_dir`.
async fn resolve_confined_path(base_dir: &Path, name: &str) -> Result<PathBuf, StatusCode> {
    validate_artefact_name(name).map_err(|_| StatusCode::BAD_REQUEST)?;
    let canonical_base = tokio::fs::canonicalize(base_dir)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let target = canonical_base.join(name);

    // Reject symlinks explicitly before following them.
    if let Ok(meta) = tokio::fs::symlink_metadata(&target).await {
        if meta.file_type().is_symlink() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let canonical_target = tokio::fs::canonicalize(&target)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if !canonical_target.starts_with(&canonical_base) {
            return Err(StatusCode::BAD_REQUEST);
        }
    } else if target.parent() != Some(canonical_base.as_path()) {
        return Err(StatusCode::BAD_REQUEST);
    }

    Ok(target)
}

async fn hash_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = tokio::io::AsyncReadExt::read(&mut file, &mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// `PUT /v1/tasks/{task_id}/artifacts/{name}`
pub async fn put_artefact(
    State(store): State<ArtefactStore>,
    Extension(identity): Extension<PeerIdentity>,
    AxumPath((task_id_str, name)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(task_id) = Uuid::parse_str(&task_id_str) else {
        return (StatusCode::BAD_REQUEST, "invalid task_id UUID").into_response();
    };
    let Some(caller_peer_id) = identity.peer_id.as_deref() else {
        return (StatusCode::FORBIDDEN, "caller certificate missing peer_id").into_response();
    };
    if validate_artefact_name(&name).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid artefact name").into_response();
    }
    if !store.check_or_claim_owner(task_id, caller_peer_id) {
        return (StatusCode::FORBIDDEN, "task_id owned by another peer").into_response();
    }

    if let Some(cl) = headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
    {
        if cl > store.max_artefact_bytes {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                "artefact exceeds max_artefact_bytes",
            )
                .into_response();
        }
    }

    let expected_sha256 = headers
        .get("x-content-sha256")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase());

    if let Err(e) = store.ensure_task_dirs(task_id).await {
        tracing::error!("failed to create task dirs for {task_id}: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response();
    }

    let in_dir = store.in_dir(task_id);
    let target = match resolve_confined_path(&in_dir, &name).await {
        Ok(p) => p,
        Err(status) => return (status, "invalid artefact path").into_response(),
    };

    let tmp_name = format!(".tmp-{}", Uuid::new_v4());
    let tmp_path = in_dir.join(tmp_name);
    let mut tmp_file = match tokio::fs::File::create(&tmp_path).await {
        Ok(f) => f,
        Err(e) => {
            tracing::error!("failed to create temp artefact file: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response();
        }
    };

    let mut hasher = Sha256::new();
    let mut size_bytes: u64 = 0;
    let mut stream = body.into_data_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(_) => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return (StatusCode::BAD_REQUEST, "failed reading request body").into_response();
            }
        };
        size_bytes = size_bytes.saturating_add(chunk.len() as u64);
        if size_bytes > store.max_artefact_bytes {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                "artefact exceeds max_artefact_bytes",
            )
                .into_response();
        }
        hasher.update(&chunk);
        if tmp_file.write_all(&chunk).await.is_err() {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return (StatusCode::INTERNAL_SERVER_ERROR, "storage write error").into_response();
        }
    }

    if tmp_file.flush().await.is_err() {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return (StatusCode::INTERNAL_SERVER_ERROR, "storage flush error").into_response();
    }
    drop(tmp_file);

    let sha256_hex = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha256 {
        if expected != sha256_hex {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return (StatusCode::BAD_REQUEST, "X-Content-SHA256 mismatch").into_response();
        }
    }

    if let Err(e) = tokio::fs::rename(&tmp_path, &target).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        tracing::error!("failed to rename temp artefact: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, "storage rename error").into_response();
    }

    let meta = ArtefactMeta {
        name: name.clone(),
        direction: ArtefactDirection::In,
        size_bytes,
        sha256_hex,
    };
    store
        .metadata
        .insert((task_id, ArtefactDirection::In, name), meta.clone());

    (StatusCode::CREATED, axum::Json(meta)).into_response()
}

/// `GET /v1/tasks/{task_id}/artifacts/{name}`
pub async fn get_artefact(
    State(store): State<ArtefactStore>,
    Extension(identity): Extension<PeerIdentity>,
    AxumPath((task_id_str, name)): AxumPath<(String, String)>,
) -> Response {
    let Ok(task_id) = Uuid::parse_str(&task_id_str) else {
        return (StatusCode::BAD_REQUEST, "invalid task_id UUID").into_response();
    };
    let Some(caller_peer_id) = identity.peer_id.as_deref() else {
        return (StatusCode::FORBIDDEN, "caller certificate missing peer_id").into_response();
    };
    if validate_artefact_name(&name).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid artefact name").into_response();
    }
    match store.is_owner(task_id, caller_peer_id) {
        Some(true) => {}
        Some(false) => {
            return (StatusCode::FORBIDDEN, "task_id owned by another peer").into_response()
        }
        None => return (StatusCode::FORBIDDEN, "unknown task_id ownership").into_response(),
    }

    let out_dir = store.out_dir(task_id);
    if !out_dir.exists() {
        return (StatusCode::NOT_FOUND, "artefact not found").into_response();
    }
    let target = match resolve_confined_path(&out_dir, &name).await {
        Ok(p) => p,
        Err(status) => return (status, "invalid artefact path").into_response(),
    };

    if !target.exists() {
        return (StatusCode::NOT_FOUND, "artefact not found").into_response();
    }

    let (size_bytes, sha256_hex) = match hash_file(&target).await {
        Ok(v) => v,
        Err(_) => return (StatusCode::NOT_FOUND, "artefact not readable").into_response(),
    };

    let file = match tokio::fs::File::open(&target).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "artefact not found").into_response(),
    };

    let stream = tokio_util_reader_stream(file);
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(val) = HeaderValue::from_str(&sha256_hex) {
        resp.headers_mut().insert("x-content-sha256", val);
    }
    if let Ok(val) = HeaderValue::from_str(&size_bytes.to_string()) {
        resp.headers_mut().insert(http::header::CONTENT_LENGTH, val);
    }
    resp
}

fn tokio_util_reader_stream(
    mut file: tokio::fs::File,
) -> impl futures_util::Stream<Item = std::io::Result<bytes::Bytes>> + Send {
    futures_util::stream::poll_fn(move |cx| {
        use std::pin::Pin;
        use std::task::Poll;
        let mut buf = vec![0u8; 64 * 1024];
        let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
        match Pin::new(&mut file).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                let filled = read_buf.filled();
                if filled.is_empty() {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Ok(bytes::Bytes::copy_from_slice(filled))))
                }
            }
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Pending => Poll::Pending,
        }
    })
}
