# Agent Mesh Wire Protocol Specification (`ws-v1`)

> **Version:** `ws-v1` (Single-Team Core) · **Status:** Normative Specification · **Date:** 2026-12-04

This document specifies the normative wire protocol, identity binding, control plane, peer data plane, artefact transfer, and caller CLI contract for **Agent Mesh v1** (`ws-v1`). Inter-team hub federation (`FEDERATION.md`) is deferred past v1.

The key words **MUST**, **MUST NOT**, **REQUIRED**, **SHALL**, **SHALL NOT**, **SHOULD**, **SHOULD NOT**, **RECOMMENDED**, **MAY**, and **OPTIONAL** in this document are to be interpreted as described in RFC 2119.

---

## 1. Architecture & Plane Separation

Agent Mesh separates control-plane discovery from direct peer-to-peer execution:

1. **Control Plane (`tracker`):** Ephemeral, zero-database in-memory registry. Exposes only `/v1/control` (WebSocket), `/v1/peers` (HTTPS), `/v1/cluster` (HTTPS), and `/v1/crl` (HTTPS). The tracker **MUST NOT** accept, proxy, or persist task prompts, harness output, or artefacts.
2. **Data Plane (`peer` <-> `caller`):** Direct peer-to-peer mTLS WebSocket (`wss://<peer>/v1/ws`) for task lifecycle and streaming, plus direct mTLS HTTPS (`https://<peer>/v1/tasks/{task_id}/artifacts/{name}`) for bounded artefact transfer.

All timestamps on the wire **MUST** be RFC 3339 UTC strings (e.g. `2026-12-04T13:02:53Z`). All `task_id` values **MUST** be UUIDv4 strings. All JSON payloads **MUST** be UTF-8 encoded.

---

## 2. Transport Security: mTLS (TLS 1.3), URI SAN Binding & Monotonic CRL

### 2.1 TLS 1.3 Mutual Authentication

Every tracker and peer endpoint **MUST** enforce **TLS 1.3** with mutual authentication (`mTLS`). Both client and server **MUST** present an X.509 leaf certificate signed by the cluster's offline Ed25519 Cluster CA (`ca.pem`). Connections using TLS 1.2 or lower, or lacking a valid CA-signed client certificate, **MUST** be rejected during the TLS handshake.

### 2.2 URI SAN Identity Binding & IP-Churn Immunity

Identity is bound exclusively to an X.509 **Subject Alternative Name (SAN)** of type `URI`:

- **Peer certificate (caller or executor):**
  `urn:agent-mesh:<hub-id>:peer:<peer-id>`
- **Tracker / Hub certificate:**
  `urn:agent-mesh:<hub-id>:hub`

Normative verification rules:

1. **Exclusive Identity Source:** Servers and callers **MUST** extract `<hub-id>` and `<peer-id>` exclusively from the verified peer certificate's URI SAN. Any `peer_id` or `caller_peer_id` supplied in JSON frames or HTTP headers **MUST NOT** be trusted over the certificate identity.
2. **SAN Pinning:**
   - When a peer or caller connects to the tracker, it **MUST** verify that the tracker certificate contains `urn:agent-mesh:<hub-id>:hub` for the expected `<hub-id>`.
   - When a caller connects to an executing peer, it **MUST** verify that the peer certificate contains `urn:agent-mesh:<hub-id>:peer:<expected-peer-id>`.
3. **IP/DNS Churn Immunity:** Certificates **DO NOT** require IP or DNS SANs to match the underlying transport address. Verifiers **MUST NOT** fail TLS verification solely because a peer is dialed by a raw LAN IP, Tailscale IP, or changing hostname, provided the Cluster CA chain, validity window, CRL check, and expected URI SAN match.

### 2.3 Offline-CA Signed Monotonic CRL Anti-Replay

The Cluster CA private key (`ca.key`) **MUST** remain offline on an operator workstation and **MUST NOT** be deployed to the tracker or executing peers. Revocations are distributed as signed JSON Certificate Revocation Lists (`SignedCrl`).

#### `SignedCrl` Schema

```json
{
  "hub_id": "dev",
  "sequence": 4,
  "issued_at": "2026-12-04T12:00:00Z",
  "entries": [
    {
      "serial_hex": "0a1b2c3d4e5f",
      "peer_id": "laptop-old",
      "revoked_at": "2026-12-04T11:59:00Z",
      "reason": "device retired"
    }
  ],
  "signature_hex": "<ed25519-signature-over-canonical-payload>"
}
```

#### Anti-Replay & Enforcement Rules

1. **Signature Verification:** Before accepting any `SignedCrl` (from disk, `CRL_UPDATE`, or `POST /v1/crl`), a tracker or peer **MUST** verify `signature_hex` against the Cluster CA's Ed25519 public key (`ca.pem`) and verify `hub_id` matches the local cluster.
2. **Strict Monotonicity:** Any `SignedCrl` with `sequence <= current_sequence` **MUST** be rejected as a replay or stale update. Only a validly signed CRL with `sequence > current_sequence` **MAY** replace the active CRL.
3. **Persistence & Offline Enforcement:** Peers **MUST** persist each accepted `SignedCrl` atomically to `<state_dir>/crl.json` and enforce revocation against both incoming and outgoing peer certificates during TLS handshakes, even when the tracker is unreachable.

---

## 3. Control Plane WebSocket (`wss://<tracker>/v1/control`)

Executing peers (`agent-mesh peer serve`) maintain a persistent outbound mTLS WebSocket connection to `wss://<tracker>/v1/control`.

### 3.1 Liveness & Reconnection

- **Heartbeat:** The tracker **MUST** send WebSocket `Ping` frames every **5s**. Peers **MUST** respond with `Pong` frames.
- **Eviction:** If the tracker receives no `Pong` or control frame from a peer for **15s**, it **MUST** close the connection and evict the peer from the in-memory registry.
- **Reconnect Backoff:** On connection failure or tracker restart, the peer **MUST** reconnect using **jittered exponential backoff from 0.5s to 10s** and immediately send a fresh `REGISTER` frame.

### 3.2 Control Frame Envelope

All Control WS text frames are tagged JSON objects discriminated by `"type"`.

#### `REGISTER` (Peer -> Tracker)

Sent immediately upon WebSocket connection establishment to advertise or refresh the peer's `PeerCard`.

```json
{
  "type": "REGISTER",
  "card": {
    "peer_id": "gpu-box-1",
    "endpoint": "https://100.64.0.12:7430",
    "protocol": "ws-v1",
    "skills": [
      {
        "skill_id": "ui-design",
        "description": "Generates UI mockups and React components",
        "driver_type": "claude-code",
        "visibility": "internal",
        "timeout_secs": 600,
        "max_artefact_bytes": 52428800
      }
    ],
    "tags": ["os=linux", "gpu=true"],
    "max_concurrency": 2,
    "active_tasks": 0,
    "status": "idle"
  },
  "crl_sequence": 3
}
```

- **Identity Override:** The tracker **MUST** overwrite `card.peer_id` with the `<peer-id>` extracted from the verified client certificate's URI SAN (`urn:agent-mesh:<hub-id>:peer:<peer-id>`).
- `status` **MUST** be one of `"idle"`, `"busy"`, or `"draining"`.
- `protocol` **MUST** be `"ws-v1"` for v1 peers.

#### `LOAD_UPDATE` (Peer -> Tracker)

Sent by the peer whenever `active_tasks` or `status` changes.

```json
{
  "type": "LOAD_UPDATE",
  "active_tasks": 1,
  "status": "idle"
}
```

#### `CRL_UPDATE` (Tracker -> Peer)

Sent by the tracker:
1. Immediately after `REGISTER` if the tracker's `crl.sequence > register.crl_sequence`.
2. Immediately to all connected peers whenever a newer CRL is accepted via `POST /v1/crl`.

```json
{
  "type": "CRL_UPDATE",
  "crl": {
    "hub_id": "dev",
    "sequence": 4,
    "issued_at": "2026-12-04T12:00:00Z",
    "entries": [],
    "signature_hex": "..."
  }
}
```

Upon receipt, the peer **MUST** verify the Ed25519 signature and `crl.sequence > current_sequence`, persist to `<state_dir>/crl.json`, and apply immediately to subsequent handshakes.

---

## 4. Discovery & Cluster HTTPS (`https://<tracker>`)

All tracker HTTP endpoints require TLS 1.3 mTLS with a valid Cluster CA-signed peer certificate.

### 4.1 `GET /v1/peers`

Returns ranked live peers matching optional filters.

**Query Parameters:**

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `skill` | string | *(none)* | Filter to peers declaring `skill_id == skill`. |
| `tag` | string (repeatable) | *(none)* | Filter to peers whose `tags[]` contain all specified `tag` values (e.g. `?tag=os=linux&tag=gpu=true`). |
| `protocol` | string | `"ws-v1"` | Filter to peers advertising `protocol == value`. |
| `include_busy` | boolean | `false` | When `false`, exclude peers where `status != "idle"` or `active_tasks >= max_concurrency`. Peers with `status == "draining"` are always excluded when `include_busy=false`. |

**Response (`200 OK`, `application/json`):**

A JSON array of `PeerCard` objects sorted deterministically by:
1. `status == "idle"` **DESC** (idle peers first)
2. `spare_slots` (`max_concurrency.saturating_sub(active_tasks)`) **DESC** (most spare capacity first)
3. `peer_id` **ASC** (lexicographical tie-breaker)

```json
[
  {
    "peer_id": "workstation-b",
    "endpoint": "https://100.64.0.20:7430",
    "protocol": "ws-v1",
    "skills": [ ... ],
    "tags": ["os=darwin"],
    "max_concurrency": 2,
    "active_tasks": 0,
    "status": "idle",
    "last_seen_at": "2026-12-04T13:02:50Z"
  }
]
```

### 4.2 `GET /v1/cluster`

Returns a live cluster summary for `agent-mesh cluster status`.

**Response (`200 OK`, `application/json`):**

```json
{
  "hub_id": "dev",
  "crl_sequence": 4,
  "uptime_secs": 770,
  "peers": [
    {
      "peer_id": "workstation-b",
      "endpoint": "https://100.64.0.20:7430",
      "protocol": "ws-v1",
      "skills": [ ... ],
      "tags": ["os=darwin"],
      "max_concurrency": 2,
      "active_tasks": 0,
      "status": "idle",
      "last_seen_at": "2026-12-04T13:02:50Z"
    }
  ]
}
```

### 4.3 `GET /v1/crl`

Returns the tracker's current `SignedCrl` JSON (`200 OK`, `application/json`).

### 4.4 `POST /v1/crl`

Uploads a new offline-signed `SignedCrl` JSON body to the tracker.

- **Validation:** Tracker **MUST** verify the Ed25519 signature against `ca.pem`, verify `hub_id`, and enforce `sequence > current_sequence`.
- **Responses:**
  - `200 OK`: CRL accepted, stored in memory, and broadcast as `CRL_UPDATE` to all connected peers on `/v1/control`.
  - `400 Bad Request` / `403 Forbidden`: Invalid JSON, `hub_id` mismatch, or invalid Ed25519 signature.
  - `409 Conflict`: `sequence <= current_sequence` (stale or replayed CRL).

---

## 5. Peer Data Plane WebSocket (`wss://<peer>/v1/ws`)

Callers connect directly to the target peer's `endpoint` (replacing `https://` with `wss://` and appending `/v1/ws`) over TLS 1.3 mTLS, pinning the peer's expected URI SAN `urn:agent-mesh:<hub-id>:peer:<peer-id>`.

### 5.1 `TraceEnvelope` & Guardrails

Every `TASK_SUBMIT` **MUST** include a `TraceEnvelope` to bound multi-hop delegation:

```json
{
  "trace_id": "0193a1b2-7c8d-7000-8000-000000000001",
  "call_chain": ["dev/workstation-a"],
  "max_depth": 3,
  "deadline_at": "2026-12-04T13:12:53Z",
  "sponsor": "alice"
}
```

- `trace_id`: Globally unique trace identifier propagated across hops.
- `call_chain`: Ordered list of `<hub_id>/<peer_id>` entries representing upstream callers.
- `max_depth`: Maximum allowed hop count (default `3`).
- `deadline_at`: Absolute RFC 3339 UTC expiration timestamp.
- `sponsor`: Optional human/principal identifier.

**Pre-Spawn Admission Checks (in order before acquiring a concurrency slot or spawning):**
1. **Identity:** Extract `caller_peer_id` from client cert URI SAN. If the task already exists (e.g., pre-staged artefacts), verify `caller_peer_id == task.caller_peer_id` (else `UNAUTHORIZED`).
2. **Skill Lookup:** Verify `skill_id` exists in local `peer.toml` (else `UNKNOWN_SKILL`).
3. **Loop Detection:** If `"<hub_id>/<self.peer_id>"` is in `trace.call_chain` -> reject with `LOOP_DETECTED`.
4. **Depth Bound:** If `trace.call_chain.len() >= trace.max_depth` -> reject with `MAX_DEPTH_EXCEEDED`.
5. **Deadline Bound:** If `now_utc >= trace.deadline_at` -> reject with `DEADLINE_EXPIRED`.
6. **Concurrency:** If `active_tasks >= max_concurrency` or `status == "draining"` -> reject with `REJECTED_BUSY`.

**Subprocess Environment Propagation:**
When spawning the local headless driver (`Command::new` with `argv`, never shell interpolation), `peerd` **MUST** set:
- `AGENT_MESH_TRACE_ID` = `trace.trace_id`
- `AGENT_MESH_CALL_CHAIN` = comma-separated (or JSON) `call_chain` with `"<hub_id>/<self.peer_id>"` appended
- `AGENT_MESH_MAX_DEPTH` = `trace.max_depth`
- `AGENT_MESH_DEADLINE_AT` = `trace.deadline_at`
- `AGENT_MESH_OUT_DIR` = `<state_dir>/tasks/<task_id>/out`

### 5.2 `TaskState` Machine

```text
SUBMITTED ──(slot full)──────────────────▶ REJECTED_BUSY
SUBMITTED ──(guardrail / unknown skill)──▶ FAILED
SUBMITTED ──(slot acquired)──────────────▶ WORKING
WORKING   ──(clarification needed)───────▶ INPUT_REQUIRED
INPUT_REQUIRED ──(TASK_INPUT received)───▶ WORKING
INPUT_REQUIRED ──(timeout / TASK_CANCEL)─▶ CANCELLED
WORKING   ──(exit 0 & artefacts ready)───▶ COMPLETED
WORKING   ──(error / deadline_at)────────▶ FAILED
WORKING   ──(TASK_CANCEL)────────────────▶ CANCELLED
```

Terminal states are `COMPLETED`, `FAILED`, `CANCELLED`, and `REJECTED_BUSY`. Once a task enters a terminal state, no further state transitions **MAY** occur.

### 5.3 Caller -> Peer Frames

All frames are tagged JSON objects with `"type"` and `"task_id"`.

#### `TASK_SUBMIT`

```json
{
  "type": "TASK_SUBMIT",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "skill_id": "ui-design",
  "prompt": "Design a responsive drawer component using attached theme.css.",
  "trace": {
    "trace_id": "0193a1b2-7c8d-7000-8000-000000000001",
    "call_chain": ["dev/workstation-a"],
    "max_depth": 3,
    "deadline_at": "2026-12-04T13:12:53Z",
    "sponsor": "alice"
  },
  "attachments": [
    {
      "name": "theme.css",
      "size_bytes": 2048,
      "sha256_hex": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    }
  ]
}
```

- `attachments` is optional; each named file **MUST** already have been uploaded via `PUT /v1/tasks/{task_id}/artifacts/{name}` and match the recorded size and SHA-256.

#### `TASK_INPUT`

Resumes a task parked in `INPUT_REQUIRED`.

```json
{
  "type": "TASK_INPUT",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "input": "Use Tailwind v4 tokens and dark mode defaults.",
  "attachments": []
}
```

- If the task is not in `INPUT_REQUIRED`, or `caller_peer_id` does not match the task owner, the peer **MUST** return `TASK_ERROR` with `INVALID_STATE` or `UNAUTHORIZED`.

#### `TASK_CANCEL`

Requests cancellation of a task in `WORKING` or `INPUT_REQUIRED`.

```json
{
  "type": "TASK_CANCEL",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "reason": "Caller aborted"
}
```

- The peer **MUST** terminate the driver's Unix process group (`PGID`: `SIGTERM`, then `SIGKILL` after grace period) and transition the task to `CANCELLED`.

### 5.4 Peer -> Caller Frames

#### `TASK_STATUS`

Emitted on state transitions.

```json
{
  "type": "TASK_STATUS",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "state": "INPUT_REQUIRED",
  "message": null,
  "question": "Which Tailwind version should the drawer target?",
  "result": null,
  "artifacts": []
}
```

- When `state == "INPUT_REQUIRED"`, `question` **MUST** be populated.
- When `state == "COMPLETED"`, `result` carries the final response text and `artifacts` lists the produced `ArtefactRef` entries.
- When `state == "FAILED"` or `"CANCELLED"`, `message` MAY carry diagnostic details.

#### `TASK_LOG`

Streams incremental driver output.

```json
{
  "type": "TASK_LOG",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "stream": "stdout",
  "chunk": "Generating drawer.html...\n"
}
```

#### `TASK_ARTIFACT_READY`

Announces an output artefact staged in `tasks/<task_id>/out/` prior to `TASK_STATUS` `COMPLETED`.

```json
{
  "type": "TASK_ARTIFACT_READY",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "artifact": {
    "name": "mockup.png",
    "size_bytes": 148290,
    "sha256_hex": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "content_type": "image/png"
  }
}
```

#### `TASK_ERROR`

Reports a protocol, guardrail, or execution error.

```json
{
  "type": "TASK_ERROR",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "code": "REJECTED_BUSY",
  "message": "All 2 concurrency slots are active"
}
```

### 5.5 `ErrorCode` Catalog

| Code | Retryable | Meaning |
| --- | --- | --- |
| `REJECTED_BUSY` | `true` | Peer has `active_tasks >= max_concurrency` or is `draining`. Caller should try the next candidate from `/v1/peers`. |
| `LOOP_DETECTED` | `false` | `<hub_id>/<self.peer_id>` is already present in `trace.call_chain`. |
| `MAX_DEPTH_EXCEEDED` | `false` | `trace.call_chain.len() >= trace.max_depth`. |
| `DEADLINE_EXPIRED` | `false` | Current UTC time is at or past `trace.deadline_at`. |
| `UNKNOWN_SKILL` | `false` | Requested `skill_id` is not declared in the peer's `peer.toml`. |
| `INVALID_STATE` | `false` | Frame is invalid for the task's current `TaskState` (e.g. `TASK_INPUT` when not `INPUT_REQUIRED`). |
| `DRIVER_ERROR` | `false` | Local harness subprocess failed to spawn, crashed, or exited non-zero. |
| `UNAUTHORIZED` | `false` | Authenticated `caller_peer_id` does not own `task_id` or lacks permission. |
| `INTERNAL_ERROR` | `false` | Unexpected peer daemon error. |

---

## 6. Peer Artefact HTTPS (`https://<peer>/v1/tasks/{task_id}/artifacts/{name}`)

Artefacts are exchanged directly peer-to-peer over TLS 1.3 mTLS HTTPS.

### 6.1 Task-Scoped Staging & Ownership

1. **Caller-Chosen `task_id`:** Because the caller generates a UUIDv4 `task_id` before submitting, it **MAY** `PUT` input artefacts into `<state_dir>/tasks/<task_id>/in/` before sending `TASK_SUBMIT` over `/v1/ws` (and during `INPUT_REQUIRED` before `TASK_INPUT`).
2. **Ownership Binding:** On the first `PUT` (or `TASK_SUBMIT`) for a `task_id`, the peer records `caller_peer_id` from the verified client certificate URI SAN. Every subsequent `PUT`, `GET`, and WS frame for that `task_id` **MUST** verify `authenticated_peer_id == task.caller_peer_id`; mismatches **MUST** fail with `403 Forbidden`.
3. **Direction Isolation:**
   - `PUT /v1/tasks/{task_id}/artifacts/{name}` writes exclusively to `<state_dir>/tasks/<task_id>/in/<name>`.
   - `GET /v1/tasks/{task_id}/artifacts/{name}` reads exclusively from `<state_dir>/tasks/<task_id>/out/<name>`.

### 6.2 Path-Traversal Sanitisation

`{name}` **MUST** be a single flat filename:
- **MUST NOT** be empty, `.`, or `..`.
- **MUST NOT** contain `/`, `\`, NUL bytes, or path-separator characters.
- After joining with `in/` or `out/`, the peer **MUST** canonicalise the parent directory and verify the target path remains strictly within `<state_dir>/tasks/<task_id>/{in,out}`. Violations **MUST** return `400 Bad Request`.

### 6.3 Size Cap & SHA-256 Verification (`ArtefactMeta`)

- **Size Cap:** Peers **MUST** enforce a streaming byte limit per artefact (`max_artefact_bytes`, default **50 MB** / `52,428,800` bytes). Exceeding the cap **MUST** abort the stream, delete any partial file, and return `413 Payload Too Large`.
- **Upload Verification (`PUT`):** Callers **MUST** send `X-Content-SHA256: <64-char-lowercase-hex>`. The peer computes SHA-256 while streaming; if the digest does not match `X-Content-SHA256`, the peer **MUST** delete the partial file and return `400 Bad Request` (or `422 Unprocessable Entity`). On success, the peer returns `201 Created` (or `200 OK`) with `ArtefactMeta` JSON (`name`, `size_bytes`, `sha256_hex`).
- **Download Verification (`GET`):** The peer returns `200 OK` with `X-Content-SHA256: <sha256_hex>`. The caller **MUST** compute the SHA-256 of the downloaded bytes and verify it matches both `X-Content-SHA256` and the `ArtefactMeta.sha256_hex` received in `TASK_ARTIFACT_READY`.

### 6.4 Retention Garbage Collection

Peers **MUST** garbage-collect `<state_dir>/tasks/<task_id>/` staging directories after a configurable retention window (default **24 hours** after task completion/expiry).

---

## 7. Caller CLI Exit-Code & JSON Stdout Contract

The `agent-mesh` caller CLI (`delegate`, `reply`) provides a deterministic, synchronous contract for coding harnesses:

| Exit Code | `status` | Stdout JSON & Semantics |
| --- | --- | --- |
| **`0`** | `"completed"` | Task succeeded. Stdout JSON contains `status`, `task_id`, `peer_id`, `trace_id`, `output`, and `artifacts[]` (`name`, `local_path`, `size_bytes`, `sha256_hex` verified in `--out-dir`). |
| **`20`** | `"input_required"` | Remote peer parked the task in `INPUT_REQUIRED` (up to `input_timeout`, default 5m). Stdout JSON contains `{ "status": "input_required", "task_id": "...", "peer_id": "...", "endpoint": "...", "question": "..." }`. Caller should invoke `agent-mesh reply`. |
| **Non-zero** (other than `20`) | `"failed"` / `"cancelled"` / error | Task failed, was cancelled, hit a guardrail (`loop_detected`, `max_depth_exceeded`, `deadline_expired`), or exhausted all candidate peers (`busy_exhausted`). Structured error JSON (`status`, `error_code`, `message`) is emitted to stdout/stderr. |
