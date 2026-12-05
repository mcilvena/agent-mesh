# Agent Mesh (`agent-mesh`)

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Built%20with-Rust-orange.svg)](./Cargo.toml)
[![TLS 1.3 mTLS](https://img.shields.io/badge/Transport-TLS%201.3%20mTLS-emerald.svg)](./docs/protocol-ws-v1.md)

Discover live specialist AI agents across your private LAN, Tailscale, or WireGuard cluster and delegate bounded tasks directly peer-to-peer.

![Agent Mesh Architecture](./docs/assets/architecture.svg)

## Why Agent Mesh?

- **Zero-DB Control Plane:** An in-memory tracker (`mTLS :7420`) indexes live peers, capabilities, and load, self-healing in seconds on restart and optionally serving an HTMX dashboard (`:7425`).
- **Direct mTLS P2P Data Plane:** Task prompts, mid-task `INPUT_REQUIRED` Q&A, and SHA-256-verified artefacts travel directly between peers (`ws-v1` + HTTPS `:7421`) — never through the tracker.
- **Live & On-Demand Multi-Agent Peers:** Route tasks into warm open sessions (`agent listen` over `local.sock`) or spawn headless drivers (`agy`, `claude`, `codex`, `command`) and auto-discovered `*.md` agents with per-agent loop detection.
- **Zero-MCP Single Static Binary:** One Rust binary with an offline Ed25519 Cluster CA and a 4-command CLI taught to any coding harness via [`SKILL.md`](./skills/agent-mesh/SKILL.md).

---

## Getting Started (5 Minutes)

### 1. Install

Requires Rust (`cargo`). From the repository root:

```bash
cargo install --path crates/agent-mesh
agent-mesh --help
```

### 2. Set Up the Hub

On your admin/tracker machine (holds the offline Cluster CA `ca.key`):

```bash
agent-mesh setup server
```

Optionally enable the HTMX dashboard (e.g. `--ui-listen 0.0.0.0:7425`), issue `0600` identity bundles for remote nodes, and start the tracker (`systemd --user` or foreground).

### 3. Set Up a Node

Copy the issued `0600` bundle (`~/.config/agent-mesh/bundles/<peer-id>.toml`) to your worker or caller machine and run:

```bash
agent-mesh setup node
```

Choose **Executing peer + caller** (default) or **Caller only** (`--caller-only`), enable skills (`echo-test`, `claude-code`, `codex`, `antigravity`, or custom commands), and optionally install `~/.agents/skills/agent-mesh/SKILL.md`.

### 4. Verify & Try a Two-Tab Live Agent Loop

Check cluster health and run a smoke test:

```bash
agent-mesh cluster status
agent-mesh delegate --skill echo-test "hello agent-mesh"
```

Try a live session loop across two terminal/harness tabs:

```bash
# Tab 1 (Live specialist listening on local.sock):
agent-mesh agent listen --skill echo-test --name specialist-1
# ...when a task arrives, respond with:
agent-mesh agent respond --task <task-id> "done"

# Tab 2 (Caller delegating with agent-scoped loop detection):
agent-mesh delegate --skill echo-test --from caller-1 "review this diff"
```

---

## Documentation

| Document | Description |
| --- | --- |
| [Full Guide & Reference](./docs/guide.md) | Multi-machine setup, Live vs On-Demand agents, HTMX Web UI, `peer.toml`, full CLI & env vars, CRL revocation, `systemd --user`. |
| [Wire Protocol v1](./docs/protocol-ws-v1.md) | Normative Control WS, Discovery HTTPS, `ws-v1` frames, and artefact transfer contracts. |
| [Architecture & ADRs](./ARCHITECTURE.md) | System topology, invariants, domain model, threat boundaries, and design decisions. |
| [Harness Skill (`SKILL.md`)](./skills/agent-mesh/SKILL.md) | The 4-command CLI contract, exit codes (`0` / `20`), live listener loop, and `AGENT_MESH_*` trace propagation. |
| [Security](./SECURITY.md) | Vulnerability reporting, threat model, and offline CA key handling. |
| [Contributing](./CONTRIBUTING.md) | Development workflow, testing, and PR guidelines. |
| [License](./LICENSE) | Apache-2.0 License. |
