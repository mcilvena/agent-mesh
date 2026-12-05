# Agent Mesh — Architecture Seed

> **Status:** Agreed seed · **Date:** 2026-12-04 · **Decision:** Proceed (preceded by two half-day verification spikes)

## 1. Thesis & Problem Statement
- **Who:** Engineers and small engineering teams running heterogeneous AI coding and specialist harnesses (Claude Code, Codex CLI, Antigravity, Gemini CLI, OpenCode, or custom scripts) across multiple machines (laptops, desktops, GPU boxes, dev VMs) over a private network (LAN, Tailscale, or WireGuard).
- **Problem:** Multi-machine, multi-vendor agentic setups lack a clean way for one running agent to discover a live specialist on another machine and delegate bounded work to it. Static A2A well-known URLs and enterprise registries assume long-lived hosted services rather than ephemeral developer clusters (2–30 agents); local peer bridges stop at one machine; and MCP-based coordination hubs sit in the data plane while imposing per-harness MCP wiring and context-window tool-schema overhead.
- **Core Bet (Why Now):** Combining a zero-database, BitTorrent-style tracker (control plane only) with a thin, harness-agnostic peer daemon and a 4-command CLI taught via `SKILL.md` gives any coding harness zero-MCP capability discovery and direct mTLS peer-to-peer delegation — including mid-task Q&A and bounded file/artefact exchange — over existing private networks.
- **Success Criteria (6–12 months):**
  1. A solo engineer can bootstrap a 3-machine cluster (tracker + 2 heterogeneous harnesses, e.g. Claude Code on Linux and Codex/UI-designer on macOS) from a single static binary in under 10 minutes.
  2. An agent on Machine A discovers an idle specialist on Machine B via `SKILL.md` + CLI, delegates a task with attached context files, answers a mid-task clarification, and retrieves generated artefacts directly peer-to-peer with zero tracker data-plane traffic.
  3. Open-source contributors can add a new CLI harness driver via configuration (no code change) and verify protocol conformance against a documented `ws-v1` spec and negative mTLS security test suite.

## 2. Non-Goals & Killed Ideas
Explicitly excluded from v1 so contributors and coding agents do not re-introduce them:

- **No network/NAT/VPN reimplementation:** Assume flat private reachability (LAN, Tailscale, or WireGuard). No STUN/TURN, UDP hole-punching, or custom overlay mesh in v1.
- **No central data-plane relay, mailbox, or broker:** The tracker handles registration, liveness, CRL fan-out, and capability queries only. Task prompts, streaming output, and artefacts travel directly peer-to-peer.
- **No mandatory MCP server for harnesses:** Harnesses interact through a tiny `SKILL.md` and CLI binary to stay harness-agnostic and avoid permanent MCP schema token overhead.
- **No public-internet multi-tenancy or federated directory PKI:** Single operator trust domain (private cluster). No AGNTCY/Sigstore federation or public agent marketplace.
- **No full workspace auto-sync (`rsync` / automatic git-bundle mirroring):** High risk of leaking untracked `.env`/secrets and creating merge conflicts across hosts. Large codebases pass git remote + commit/branch refs by convention.
- **No standing interactive TUI/tmux scraping in v1:** PTY prompt-detection and terminal scraping are brittle across harnesses. Standing-session adapters are a deferred post-v1 plugin surface.
- **No tracker database or embedded web dashboard in v1:** Tracker state is 100% ephemeral in-memory and self-heals on restart as peers reconnect.
- **Deferred past Milestone 1 (planned post-M1):** Pairwise inter-team Hub Federation (specified separately in [`FEDERATION.md`](./FEDERATION.md)), external `a2a-v1` (JSON-RPC + SSE) wire adapter, per-skill interactive `confirm: true` local approval prompts, and the opt-in tracker in-memory metadata ring buffer for multi-hop trace inspection.

## 3. Prior Art & Differentiation

| Existing Option | Strengths | Gaps / Why Not Enough | Source / Date |
| --- | --- | --- | --- |
| **A2A v1.0 (`/.well-known/agent-card.json`)** | Linux Foundation (AAIF) open standard defining `AgentCard`, `Task`, `Message`, and `Artifact` over JSON-RPC/SSE, gRPC, and REST. | Assumes static well-known URLs or curated directories; coding harnesses do not natively host inbound A2A servers; no ephemeral liveness/load tracker for dev machines. | a2a-protocol.org / AAIF, Mar 2026 |
| **AGNTCY ADS / `a2aregistry.org` / GCP Agent Registry** | Federated/enterprise catalogues, OCI/ORAS indexing, Sigstore provenance, Git-PR registry checks. | Built for long-lived hosted services rather than 2–30 ephemeral developer agents across laptops and dev VMs. | agntcy.org / a2aregistry.org, 2025–2026 |
| **`mcp_agent_mail` / OpenAgentEmail** | Proven cross-harness async messaging, identities, and advisory file leases across Claude Code, Codex, and others. | Centralised server sits in the data plane (not P2P); MCP-coupled (per-harness setup + schema token cost); mail-thread model rather than capability-routed live peer delegation. | GitHub OSS, 2025–2026 |
| **Local peer bridges (`PeerHarness`, `c0decave/peers`, `cross-harness-agent-mail`)** | Pragmatic P2P Claude ↔ Codex handoffs via local Unix sockets, queues, and `.workspace/` dirs. | Single-machine only and tightly coupled to 1–2 specific vendor CLIs. | GitHub OSS, 2025–2026 |
| **Tailscale / WireGuard + NATS / Consul** | Commodity encrypted mesh across NATs; battle-tested service discovery and messaging. | Generic infra with no agent capability descriptors, headless harness spawning/session-resume, P2P artefact staging, or delegation cycle/depth guardrails. | tailscale.com / nats.io, 2026 |

**Commodity (reuse/assume):** Private encrypted networking (LAN / Tailscale / WireGuard), Git for full-repository sync, OS process supervision (`systemd` / `launchd`).
**Differentiator (build):** Zero-DB ephemeral capability tracker + single-binary offline-CA mTLS + harness-agnostic peer daemon with headless spawn/session-resume, bounded P2P artefact handoff, and a 4-command `SKILL.md` CLI UX.

## 4. Product Surface & Core User Flows

### Single Binary Surface (`agent-mesh`)
One static Rust binary serves four subcommand groups:

1. **Cluster PKI (offline CA operations):**
   - `agent-mesh ca init --hub <hub-id>` — generates an offline Ed25519 Cluster CA (`ca.key`, `ca.pem`) scoped to `<hub-id>` and initial signed CRL (`sequence: 1`).
   - `agent-mesh cert issue <peer-id> [--role hub|peer] [--sponsor <user>] [--ttl 90d]` — signs a peer or tracker/hub X.509 certificate embedding URI SAN `urn:agent-mesh:<hub-id>:peer:<peer-id>` (or `urn:agent-mesh:<hub-id>:hub`).
   - `agent-mesh cert revoke <peer-id>` — increments CRL `sequence`, re-signs CRL with offline `ca.key`, and outputs updated `crl.json` for upload to the tracker (`agent-mesh tracker push-crl`).
2. **Tracker Server (control plane):**
   - `agent-mesh tracker serve --listen 0.0.0.0:7420 --identity tracker-bundle.toml` — runs the in-memory Control WS registry, CRL fan-out, and mTLS HTTPS `GET /v1/peers` + `GET /v1/cluster`.
   - `agent-mesh cluster status` — prints live peers, declared skills, load (`active_tasks / max_concurrency`), uptime, and CRL sequence.
3. **Peer Daemon (executing host):**
   - `agent-mesh peer serve --config peer.toml` — maintains the persistent outbound Control WS to the tracker, caches/enforces the signed CRL, listens on mTLS HTTPS/WS for direct peer tasks and artefacts, enforces guardrails, spawns/resumes configured headless harness drivers, and writes local JSONL audit logs.
4. **Caller CLI (used by humans or coding harnesses via `SKILL.md`):**
   - `agent-mesh discover --skill <skill-id> [--tag k=v] [--json]` — queries the tracker and returns ranked live peers.
   - `agent-mesh delegate --skill <skill-id> [--peer <peer-id>] [--attach <path>...] [--timeout 10m] [--out-dir <dir>] "<prompt>"` — selects the top candidate (auto-retrying next on `REJECTED_BUSY`), opens direct mTLS WS (`ws-v1`), streams task execution, downloads output artefacts into `--out-dir`, and prints structured JSON to stdout.
   - `agent-mesh reply --peer <peer-id> --task <task-id> [--attach <path>...] "<answer>"` — reconnects directly to a peer holding a task in `INPUT_REQUIRED` and resumes execution.
   - `agent-mesh cancel --peer <peer-id> --task <task-id>` — cancels an in-flight remote task and triggers subprocess termination.

### Turn-Based `SKILL.md` Contract (Handling Mid-Task Clarification)
Because coding harnesses execute shell commands synchronously per tool call, `delegate` and `reply` use deterministic exit codes and machine-readable JSON on stdout:
- **Exit `0` (`completed`):** Final response text + local paths and SHA-256 digests of downloaded artefacts.
- **Exit `20` (`input_required`):** Prints `{ "status": "input_required", "task_id": "...", "peer_id": "...", "endpoint": "...", "question": "..." }` and exits cleanly while the remote peer keeps the task parked (up to `input_timeout`, default 5 minutes). The caller LLM reads the question and invokes `agent-mesh reply`.
- **Non-zero other (`failed` / `cancelled` / `loop_detected` / `busy_exhausted`):** Structured error code and diagnostic message on stdout/stderr.

Caller-only laptops (machines that only invoke `discover` / `delegate` without hosting `peer serve`) require only their CA-signed identity bundle (`peer.pem`, `peer.key`, `ca.pem`) and `SKILL.md` — no background daemon is needed on caller-only hosts.

## 5. Domain Model & Invariants

### Ubiquitous Language
- **Cluster:** A single operator trust domain anchored by one offline Ed25519 Cluster CA.
- **Tracker:** The in-memory control-plane server indexing live peers and distributing signed CRL updates. Never sees task prompts, outputs, or artefacts.
- **Peer:** A host identity (`peer_id`) authenticated by a CA-signed certificate with URI SAN `urn:agent-mesh:<hub-id>:peer:<peer-id>`. May act as a caller (CLI only), executor (`peer serve`), or both.
- **PeerCard:** An A2A-aligned capability manifest advertised by an executing peer (identity, `endpoint`, `protocol`, `skills[]`, `tags[]`, `max_concurrency`, `active_tasks`, `status`).
- **Skill:** A named responsibility declared in a peer's local config (e.g. `ui-design`, `rust-review`), bound on that host to a local driver preset/command template, working-directory policy, resource limits, and an optional `visibility` (`internal` default; `external` reserved for v2 federation).
- **Task:** A bounded unit of delegated work owned solely by the executing peer, with a unique `task_id`, immutable `TraceEnvelope`, optional harness `session_id`, and isolated per-task staging directory.
- **TraceEnvelope:** Mandatory propagation header (`trace_id`, hub-qualified `call_chain[]` entries `<hub_id>/<peer_id>`, `max_depth`, `deadline_at`, and optional `sponsor`) preventing delegation cycles and unbounded runtimes across hops.
- **Artefact:** A size-capped, SHA-256-verified file exchanged directly peer-to-peer within a single task's staging directory.

### Core Entities

```mermaid
erDiagram
  CLUSTER_CA ||--o{ PEER_IDENTITY : "signs cert"
  CLUSTER_CA ||--o{ SIGNED_CRL : "signs monotonic sequence"
  PEER_IDENTITY ||--o| PEER_CARD : "registers on tracker"
  PEER_CARD ||--|{ SKILL_DECLARATION : "advertises"
  PEER_IDENTITY ||--o{ TASK : "executes locally"
  TASK ||--|| TRACE_ENVELOPE : "bounded by"
  TASK ||--o{ ARTEFACT : "stages in/out"
  TASK ||--o{ AUDIT_EVENT : "records to local JSONL"

  PEER_IDENTITY {
    string peer_id PK
    string uri_san
    string serial_hex
    timestamp expires_at
  }
  PEER_CARD {
    string peer_id PK
    string endpoint
    string protocol
    int max_concurrency
    int active_tasks
    string status
    timestamp last_seen_at
  }
  SKILL_DECLARATION {
    string skill_id
    string description
    string driver_type
    string visibility
    int timeout_secs
    int max_artefact_bytes
  }
  TASK {
    string task_id PK
    string caller_peer_id
    string skill_id
    string state
    string harness_session_id
    timestamp created_at
    timestamp deadline_at
  }
  TRACE_ENVELOPE {
    string trace_id
    string call_chain_json
    int max_depth
    string sponsor
    timestamp deadline_at
  }
  ARTEFACT {
    string name
    string direction
    int size_bytes
    string sha256_hex
  }
```

### Task State Machine

```mermaid
stateDiagram-v2
  [*] --> SUBMITTED : "TASK_SUBMIT received"
  SUBMITTED --> REJECTED_BUSY : "active_tasks >= max_concurrency"
  SUBMITTED --> FAILED : "Guardrail violation (loop, depth, deadline, unknown skill)"
  SUBMITTED --> WORKING : "Slot acquired & harness spawned"
  WORKING --> INPUT_REQUIRED : "Harness requests clarification"
  INPUT_REQUIRED --> WORKING : "TASK_INPUT received & session resumed"
  INPUT_REQUIRED --> CANCELLED : "input_timeout expired or TASK_CANCEL"
  WORKING --> COMPLETED : "Harness exits 0 & artefacts finalised"
  WORKING --> FAILED : "Non-zero exit, driver error, or deadline_at reached"
  WORKING --> CANCELLED : "TASK_CANCEL received (SIGTERM -> SIGKILL)"
  COMPLETED --> [*]
  FAILED --> [*]
  CANCELLED --> [*]
  REJECTED_BUSY --> [*]
```

### Non-Negotiable Invariants
1. **Tracker Data-Plane Isolation:** Task prompts, harness stdout, and artefacts never traverse or persist on the tracker. *Enforcement:* Tracker router exposes only `/v1/control` (WS), `/v1/peers` (GET), `/v1/cluster` (GET), and `/v1/crl` (POST/GET); zero task-payload endpoints exist.
2. **Cryptographic Peer Identity Binding:** Every peer and tracker endpoint requires TLS 1.3 mTLS; `peer_id` is extracted exclusively from the verified X.509 URI SAN (`urn:agent-mesh:<hub-id>:peer:<peer-id>`), never trusted from JSON request bodies. *Enforcement:* Custom `rustls` `ClientCertVerifier` and `ServerCertVerifier` checked before any route handler executes.
3. **Monotonic CRL Anti-Replay:** A peer or tracker rejects any CRL whose Ed25519 signature fails against the Cluster CA public key or whose `sequence <= current_sequence`. *Enforcement:* Signed CRL verification gate in core PKI module before overwriting local `crl.json`.
4. **Loop, Depth & Deadline Bounds:** An executing peer rejects `TASK_SUBMIT` if `<hub_id>/<self.peer_id>/<target_agent_id> ∈ call_chain` (or legacy `<hub_id>/<self.peer_id> ∈ call_chain`, returning `LOOP_DETECTED`), `call_chain.len() >= max_depth` (default `3`), or `now >= deadline_at`. Spawned subprocesses and live agent dispatches inherit `AGENT_MESH_TRACE_ID`, `AGENT_MESH_CALL_CHAIN` (with verified `<hub_id>/<caller_peer_id>[/<caller_agent_id>]` appended), `AGENT_MESH_MAX_DEPTH`, `AGENT_MESH_DEADLINE_AT`, and `AGENT_MESH_AGENT_ID`, and are killed on deadline expiry. *Enforcement:* Pre-spawn gate in `peerd` task admission + child process watchdog.
5. **Command-Template Isolation:** Callers specify only `skill_id`, prompt text, and scoped artefact attachments — never executable binaries, shell flags, or arbitrary host paths. *Enforcement:* `peerd` resolves `skill_id` strictly against its local static `peer.toml` driver configuration and runs subprocesses with `Command::new` (`argv`, no shell interpolation).
6. **Per-Task Artefact Confinement:** Uploaded and downloaded artefacts are restricted to `<state_dir>/tasks/<task_id>/{in,out}` with canonical path-traversal checks, byte caps (default 50 MB), and SHA-256 verification; staging dirs are garbage-collected after a configurable retention window (default 24h). *Enforcement:* Path sanitiser + streaming size limiter in peer HTTP artefact handlers.

## 6. System Architecture

### System Topology

```mermaid
flowchart LR
  subgraph HostA["Machine A (Caller Harness e.g. Claude Code)"]
    SkillA["SKILL.md + agent-mesh CLI"]
    CertA["Peer Cert (urn:agent-mesh:dev:peer:workstation-a)"]
  end

  subgraph TrackerHost["Tracker Host (Control Plane Only, Zero DB)"]
    Tracker["agent-mesh tracker (mTLS HTTPS + Control WS)"]
    MemReg["In-Memory Peer Table + Signed CRL"]
  end

  subgraph HostB["Machine B (Specialist Host e.g. UI Designer)"]
    PeerB["agent-mesh peer serve (mTLS HTTPS + ws-v1)"]
    LocalCRL["Cached Signed CRL + JSONL Audit Log"]
    DriverB["Headless Driver (claude -p / codex exec / command)"]
    StageB["Task Staging Dir (tasks/<id>/in, out)"]
  end

  PeerB -- "1. Persistent mTLS Control WS (PeerCard + live load + CRL push)" --> Tracker
  Tracker --- MemReg
  SkillA -- "2. mTLS HTTPS GET /v1/peers?skill=ui-design" --> Tracker
  SkillA <-- "3. Direct mTLS WS (ws-v1): submit, stream, Q&A" --> PeerB
  SkillA <-- "4. Direct mTLS HTTPS: PUT/GET /v1/tasks/{id}/artifacts/{name}" --> PeerB
  PeerB --- LocalCRL
  PeerB -- "5. Spawn / resume with trace env" --> DriverB
  DriverB <--> StageB
  SkillA --- CertA
```

### Critical Flow — Discovery, Retry-on-Busy, Clarification & Artefact Retrieval

```mermaid
sequenceDiagram
  autonumber
  participant A as "Caller CLI (Machine A)"
  participant T as "Tracker (In-Memory)"
  participant B1 as "Peer B1 (peerd)"
  participant B2 as "Peer B2 (peerd)"

  A->>T: "mTLS GET /v1/peers?skill=ui-design"
  T-->>A: "200 OK [B1(idle, 0/1), B2(idle, 0/2)]"
  A->>B1: "mTLS WS (pin SAN B1) TASK_SUBMIT"
  B1-->>A: "REJECTED_BUSY (slot taken 20ms ago)"
  A->>B2: "mTLS WS (pin SAN B2) TASK_SUBMIT (trace_id, call_chain, deadline)"
  Note over B2: "Verify client cert SAN, check CRL, loop/depth/deadline, spawn driver"
  B2-->>A: "TASK_STATUS WORKING"
  B2-->>A: "TASK_STATUS INPUT_REQUIRED (Need Tailwind theme tokens?)"
  Note over A: "CLI prints JSON and exits 20; caller LLM reads question"
  A->>B2: "mTLS PUT /v1/tasks/{id}/artifacts/theme.css (SHA-256)"
  A->>B2: "mTLS WS TASK_INPUT (Use attached theme.css)"
  Note over B2: "Resume driver via saved session_id"
  B2-->>A: "TASK_ARTIFACT_READY (mockup.png, drawer.html) + COMPLETED"
  A->>B2: "mTLS GET /v1/tasks/{id}/artifacts/mockup.png"
  Note over A: "Verify SHA-256, save to --out-dir, print JSON, exit 0"
```

### Wire Protocol Contracts (`v1`)
1. **Control WS (`wss://<tracker>/v1/control`, Peer → Tracker):**
   - Peer sends `REGISTER` with `PeerCard` (A2A-aligned `skills[]`, `endpoint`, `protocol: "ws-v1"`, `max_concurrency`, `active_tasks`, `tags[]`, `crl_sequence`). Tracker overrides `peer_id` from the verified client cert URI SAN.
   - Peer pushes `LOAD_UPDATE` whenever `active_tasks` or `status` (`idle | busy | draining`) changes.
   - WebSocket ping/pong every 5s; peer evicted after 15s silence. On tracker restart, peers reconnect with jittered exponential backoff (0.5s–10s) and re-register automatically.
   - Tracker pushes `CRL_UPDATE` (signed CRL JSON) immediately on connect (if peer lags) and whenever an operator pushes a newer CRL.
2. **Discovery HTTPS (`https://<tracker>/v1/peers`, Caller → Tracker):**
   - Query params: `skill`, `tag` (repeatable), `protocol` (default `ws-v1`), `include_busy` (default `false`).
   - Returns JSON array sorted by `(status == idle DESC, spare_slots DESC, peer_id ASC)`.
3. **Peer Data Plane (`wss://<peer>/v1/ws` + `https://<peer>/v1/tasks/{id}/artifacts/{name}`):**
   - `ws-v1` JSON frames carry `type`, `task_id`, and typed payloads: `TASK_SUBMIT`, `TASK_INPUT`, `TASK_CANCEL` (caller → peer); `TASK_STATUS`, `TASK_LOG`, `TASK_ARTIFACT_READY`, `TASK_ERROR` (peer → caller).
   - Artefact HTTP endpoints authenticate via the same mTLS peer cert and authorise that `caller_peer_id == task.caller_peer_id` before allowing `PUT` (`in/`) or `GET` (`out/`).

### Trust, Auth & Privacy Boundaries
- **Offline CA Key:** `ca.key` is never placed on the tracker or any always-on peer host; it lives only on the operator's admin workstation (or hardware/encrypted storage) for `cert issue` and `cert revoke`.
- **IP/DNS Churn Immunity:** Because clients verify the Cluster CA chain + exact URI SAN `urn:agent-mesh:<hub_id>:peer:<expected_peer_id>` (and `urn:agent-mesh:<hub_id>:hub` for the tracker/hub), certificates do not break when laptops switch between LAN and Tailscale IPs.
- **Revocation Resilience:** Peers persist received signed CRLs to disk (`<state_dir>/crl.json`) and verify every incoming and outgoing peer cert against it — revocation remains enforced even if the tracker is offline.
- **Audit & Secret Hygiene:** Local JSONL audit logs (`<state_dir>/tasks/<task_id>.jsonl`) record timestamps, `trace_id`, `caller_peer_id`, `skill_id`, state transitions, exit code, duration, and artefact SHA-256 digests; environment variables and harness credentials are never logged.

## 7. Technology Stack & Recurring Cost Ledger

| Layer | Choice | Why (and what was rejected) | Recurring Cost (Idle / Target Scale: 30 Peers) |
| --- | --- | --- | --- |
| **Language & Distribution** | Rust single static binary (`clap`, `tokio`, `serde`) | Strongest compile-time guarantees for protocol frames and task state machine; zero runtime dependencies. *Rejected:* Go (faster stdlib mTLS ergonomics, but owner prefers Rust's type safety) and TypeScript/Bun (heavy 60–100 MB bundles, weak native X.509 tooling). | $0 / $0 |
| **HTTP & WebSockets** | `axum` 0.8 + `axum-server` + `tokio-tungstenite` | Mature async Rust HTTP/WS stack sharing one TLS listener for HTTPS and `ws-v1`. | $0 / $0 |
| **mTLS & Built-In PKI** | `rustls` 0.23 (`ring`) + `rustls-webpki` + `rcgen` 0.13 + `x509-parser` | Pure-Rust TLS 1.3 and Ed25519 X.509 issuance with zero `openssl` dependency; supports custom URI-SAN + signed CRL verifiers. | $0 / $0 |
| **Tracker State** | In-memory `DashMap` / `RwLock<HashMap>` | Zero database ops; self-heals in ~2s after restart as peers reconnect on Control WS. *Rejected:* SQLite/Postgres (unnecessary persistence for ephemeral presence). | $0 / $0 |
| **Network Transport** | Existing LAN / Tailscale / WireGuard | Commodity encrypted reachability across machines without rebuilding NAT traversal. | $0 (Tailscale Personal free tier or LAN) / $0–$6/mo if tracker hosted on a tiny VPS |
| **Peer Audit Storage** | Local append-only JSONL files + per-task temp dirs | Zero external observability infra (no Prometheus/OTel stack required in v1). | $0 / $0 |
| **CI & Cross-OS Releases** | GitHub Actions matrix (`linux-x86_64`, `linux-aarch64`, `darwin-aarch64`) | Free for public OSS repositories; produces pre-built release binaries for mixed Linux/macOS clusters. | $0 (public OSS repo) / $0 |
| **Delegated Harness Inference** | Each peer host's own LLM CLI/API subscription | Explicitly borne by peer host operators, never proxied or billed by the tracker. Bounded by `max_depth`, `deadline_at`, and concurrency limits. | Variable (existing operator subscriptions / API usage) |

## 8. Settled Decisions (ADR Summary)

- **D1 — Tracker + Thin Peer CLI/Daemon (Skill-Driven UX):** Ship a lightweight control-plane tracker paired with a host-side peer daemon and CLI taught via `SKILL.md`. *Rejected:* Pure tracker-only server (coding harnesses cannot listen for inbound connections while idle, yielding an empty directory) and killing in favour of raw NATS/`mcp_agent_mail` (neither provides direct P2P cross-machine harness wake with zero-MCP skill ergonomics). *Revisit if:* Major coding harnesses ship always-on native inbound A2A servers by default.
- **D2 — Skill + CLI on Harness Edge; `ws-v1` JSON-over-WebSocket with A2A-Aligned Capability Cards:** Use `SKILL.md` + CLI for harness integration and simple bidirectional JSON-over-WebSocket (`ws-v1`) on the peer wire, while modelling capability cards on A2A concepts and tagging `protocol` (`ws-v1`, future `a2a-v1`). *Rejected:* Strict A2A v1.0 JSON-RPC+SSE on day one (heavier ceremony and one-way SSE complicates mid-task Q&A) and an incompatible custom card schema (blocks future A2A interop). *Revisit if:* External A2A v1.0 agent interop becomes a day-one blocker for adopters.
- **D3 — Ephemeral Headless Spawn + Peer-Hosted Live Listeners (`local.sock`):** `peerd` routes incoming `TASK_SUBMIT` first to any live agent session registered over its `0600` local Unix socket (`agent-mesh agent listen`), and otherwise spawns a configured headless CLI driver (`agy -p`, `claude -p`, `codex exec`, or generic `command` driver) or auto-discovered local Markdown agent definition (`~/.gemini/config/agents/*.md`, `~/.agents/agents/*.md`, `~/.claude/agents/*.md`) in an isolated task directory, persisting `session_id` to resume multi-turn `INPUT_REQUIRED` follow-ups. *Rejected:* Standing interactive tmux/PTY scraping (brittle prompt detection and human input collisions) and exposing separate mTLS servers per harness tab. *Revisit if:* Coding harnesses expose a stable, uniform daemon/IPC API for injecting tasks into warm sessions.
- **D4 — Hybrid Context & Artefact Transfer:** Small JSON/text travels inline in `ws-v1` frames; files/screenshots/patches transfer directly peer-to-peer over task-scoped HTTPS endpoints (50 MB default cap, SHA-256 verified); full codebases use git remote + commit/branch refs. *Rejected:* Text-only wire requiring external S3/Git pushes for throwaway screenshots, and automatic working-tree `rsync` (secret-leak and merge-conflict risk). *Revisit if:* Large binary artefacts (>500 MB ML weights/videos) become a primary use case.
- **D5 — BitTorrent-Tracker Client Selection with Retry-on-Busy:** Tracker returns ranked live peers; caller dials directly and transparently retries the next candidate on `REJECTED_BUSY`. *Rejected:* Tracker-managed atomic slot leases (turns a stateless tracker into a distributed scheduler with lease-expiry complexity). *Revisit if:* Cluster size exceeds ~100 peers with heavy contention races on scarce single-slot specialists.
- **D6 — Strict mTLS (TLS 1.3) with Built-In Offline Ed25519 Cluster CA + SPIFFE URI-SAN Pinning:** Every tracker and peer connection uses mTLS with hub-namespaced `urn:agent-mesh:<hub_id>:peer:<peer_id>` URI SAN verification so laptop IP churn never breaks TLS and v2 hub federation needs no breaking PKI migration. *Rejected:* Cluster PSK (single leaked secret compromises every peer identity) and network-layer-only trust (unacceptable RCE blast radius on shared LANs). *Revisit if:* Onboarding friction proves fatal despite built-in `ca init` / `cert issue` commands.
- **D7 — Autonomous Execution within Hard Guardrails (Opt-In Confirm per Skill):** Declared skills execute unattended by default, hard-bounded by verified `call_chain` cycle detection, `max_depth=3`, UTC `deadline_at` propagation, concurrency caps, and command-template isolation; sensitive skills may opt into `confirm: true` post-M1. *Rejected:* Mandatory human approval on every inbound task (breaks unattended multi-machine runs) and unrestricted execution (infinite-loop burn risk). *Revisit if:* Real-world prompt-injection incidents show opt-in confirmation is insufficient for write-capable skills.
- **D8 — Persistent Outbound Control WS (Peer → Tracker) + Stateless HTTPS Discovery:** `peerd` keeps one reconnectable mTLS WS to the tracker for ~10–15s dead-peer eviction and live load deltas; callers discover peers via stateless HTTPS `GET /v1/peers`. *Rejected:* Periodic HTTP POST announce heartbeats (45–90s stale-peer window and delayed busyness signals). *Revisit if:* Deployment environments frequently interpose HTTP-only proxies that drop long-lived WebSockets.
- **D9 — Rust Single Static Binary:** Build tracker, peer daemon, CLI, and mini-CA as one Rust binary (`tokio`, `axum`, `rustls`, `rcgen`, `tokio-tungstenite`). *Rejected:* Go (simpler stdlib custom mTLS, traded for Rust's type-safe state machine and owner preference) and TypeScript/Bun (bundle size and X.509 ergonomics). *Revisit if:* Custom `rustls` verifier maintenance or cross-OS compilation becomes a disproportionate drag in Spike #1.
- **D10 — Offline-CA Signed CRL Fanned Out Over Control WS + 90-Day Cert TTL:** Operator signs revocations offline and pushes the monotonic CRL to the tracker, which broadcasts it to all connected peers for local disk caching and offline-resilient enforcement. *Rejected:* Short-lived auto-renewed certs (forces an online CA signing key onto the tracker) and manual CRL file copying (poor ops beyond ~5 machines). *Revisit if:* Cluster grows to enterprise scale requiring OCSP stapling or SPIRE integration.
- **D11 — Peer-Local JSONL Audit Logs + Tracker `cluster status` CLI (+ Optional Post-M1 Metadata Ring Buffer):** Each `peerd` logs structured local JSONL task traces; tracker exposes live presence/load status and an optional prompt-blind metadata ring buffer post-M1. *Rejected:* Tracker SQLite + embedded web dashboard (v1 scope creep) and zero cross-peer telemetry forever (hard to debug multi-hop stalls). *Revisit if:* Operators consistently demand historical visual trace graphs across weeks of runs.

## 9. Risks, Unknowns & Pre-Build Spike Plan

| Risk / Unknown | Severity | Timeboxed Spike / Verification Before Build |
| --- | --- | --- |
| **Custom `rustls` Ed25519 URI-SAN verifier & CRL enforcement** (`rustls::danger` APIs are subtle to implement safely) | High | **Spike 1 (0.5 day):** Build a minimal Rust integration test harness with `rcgen` + `rustls-webpki` proving: (a) valid mTLS succeeds when dialing by raw IP with URI SAN pinning, and (b) wrong CA, expired cert, mismatched `peer_id` URI SAN, revoked cert, and downgraded CRL sequence all fail handshake with explicit errors. |
| **Cross-harness headless spawn & session-resume flags** (`claude -p`, `codex exec`, etc. differ in flags, exit codes, and JSON output formats) | Medium | **Spike 2 (0.5 day):** Invoke two real local harnesses (e.g. Claude Code and Codex CLI) via Rust `tokio::process::Command` in a temp dir, capture `session_id`, feed a follow-up `INPUT_REQUIRED` reply, collect output files from `$AGENT_MESH_OUT_DIR`, and verify clean `SIGTERM`→`SIGKILL` cancellation. |
| **Driver stderr/stdout buffering & hung subprocesses** (child CLIs buffering stdout or leaving orphan grandchildren on timeout) | Medium | Verify process-group (`setsid` / Unix PGID) termination on Unix during Spike 2 so cancelling or timing out a task kills descendant tool processes cleanly. |
| **Adoption friction of offline CA cert distribution** (copying peer bundles across 3+ machines) | Low–Medium | Design `cert issue` to emit a single self-contained, `0600`-permissioned TOML/PEM bundle file (one `scp`/Taildrop file per host) and test end-to-end onboarding time against the <10 min success criterion. |

## 10. Bootstrap & Milestone 1 ("Walking Skeleton")

### Smallest Real Vertical Slice
Two physical or virtual machines on a LAN/Tailscale network running the single `agent-mesh` binary with **no mock drivers or dummy data**:
- Machine A (caller-only or peer) holds a CA-signed identity bundle and `SKILL.md`.
- Tracker runs in-memory on Machine A or B with mTLS Control WS and `GET /v1/peers`.
- Machine B runs `agent-mesh peer serve` declaring at least one real skill (via the generic `command` driver and one built-in preset such as `claude-code` or `codex`), enforces mTLS + CRL + loop/depth/deadline checks, accepts an attached input file over HTTPS, runs the harness, returns an artefact, and writes a local JSONL audit record.
- Caller harness on Machine A runs `discover` → `delegate` (plus `reply` on an `INPUT_REQUIRED` test case) end-to-end and verifies SHA-256 of the downloaded artefact.

### Suggested Initial Repository Layout
```text
agent-mesh/
├── ARCHITECTURE.md             # v1 single-team core seed
├── FEDERATION.md               # v2 pairwise inter-team hub federation extension seed
├── Cargo.toml                  # Workspace root
├── docs/
│   └── protocol-ws-v1.md       # Normative Control WS, Discovery, ws-v1 & Artefact spec
├── skills/
│   └── agent-mesh/
│       └── SKILL.md            # Harness-agnostic skill teaching discover/delegate/reply/cancel
└── crates/
    ├── mesh-core/              # Types (PeerCard, Task, TraceEnvelope), PKI/CA/CRL, custom rustls verifiers, ws-v1 framing
    ├── mesh-tracker/           # In-memory registry, Control WS server, CRL fan-out, /v1/peers & /v1/cluster
    ├── mesh-peer/              # peerd server, guardrails, artefact HTTPS store, process-group driver runner, JSONL audit
    └── agent-mesh/             # Single binary CLI (ca, cert, tracker, peer, cluster, discover, delegate, reply, cancel)
```

### First 5 Sequenced Build Steps
1. **Execute Spike 1 (`mesh-core` PKI + mTLS verifier):** Implement `ca init --hub <hub-id>`, `cert issue` (Ed25519 + `urn:agent-mesh:<hub-id>:peer:<id>` URI SAN), signed monotonic CRL generation, and custom `rustls` `ServerCertVerifier`/`ClientCertVerifier` with full negative security tests before writing any network handler.
2. **Execute Spike 2 & build `mesh-peer` driver contract:** Validate subprocess group isolation (`PGID` kill on cancel/deadline), `$AGENT_MESH_*` trace env propagation, generic `command` driver, and `claude-code`/`codex` session-resume presets.
3. **Implement `mesh-tracker` control plane:** Build the in-memory peer table, mTLS Control WS (`/v1/control` with 5s ping / 15s eviction and CRL broadcast), and stateless mTLS `GET /v1/peers` + `GET /v1/cluster`.
4. **Implement `mesh-peer` data plane (`ws-v1` + artefacts + guardrails):** Wire task state machine (`SUBMITTED` → `WORKING` ↔ `INPUT_REQUIRED` → terminal), loop/depth/deadline checks, concurrency rejection (`REJECTED_BUSY`), per-task SHA-256 artefact HTTPS endpoints, and local JSONL audit logging.
5. **Implement `agent-mesh` caller CLI + `SKILL.md` + 2-machine E2E test:** Build `discover`, `delegate` (with retry-on-busy and exit-code-`20` `INPUT_REQUIRED` JSON contract), `reply`, and `cancel`; author `skills/agent-mesh/SKILL.md`; verify full two-machine delegation and CRL revocation end-to-end.
