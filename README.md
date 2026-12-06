# Agent Mesh (`agent-mesh`)

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Built%20with-Rust-orange.svg)](./Cargo.toml)
[![TLS 1.3 mTLS](https://img.shields.io/badge/Transport-TLS%201.3%20mTLS-emerald.svg)](./docs/protocol-ws-v1.md)

Let your AI coding agents discover and collaborate with each other across all your machines — privately and peer-to-peer.

![How Agent Mesh Works](./docs/assets/architecture.svg)

## Why Agent Mesh?

Agent Mesh is designed for **enterprise agentic engineering environments** (as well as multi-machine personal setups) where different individuals and teams own specialist agents for their domain:

- **Team-curated specialist capabilities:** An architecture team can maintain an ADR review agent, a security team can expose curated threat-modeling or security-review capabilities, and a platform or design team can run its own domain agents — so any engineer's coding agent can discover and leverage them without duplicating prompts, context, or credentials across every repo (with cross-team hub federation planned in [`FEDERATION.md`](./FEDERATION.md)).
- **Stop playing human clipboard:** Whether agents live on different teammates' machines, dev VMs, or separate local tabs, any agent can discover an available specialist, attach files, answer clarifying questions mid-task, and pull back verified outputs automatically.
- **Use the right model and hardware for each job:** Keep your main session focused while delegating to a different vendor's model, a specialized environment, or heavier hardware — using live open sessions or on-demand agent definitions.
- **Private by default:** Prompts, outputs, and files travel directly peer-to-peer over encrypted mTLS on your existing LAN, Tailscale, or WireGuard network. The lightweight hub only tracks who is online and never sees your data.
- **Works with any harness, without MCP bloat:** Ships as a single binary taught to any agent (Antigravity, Claude Code, Codex, Gemini CLI, or custom scripts) via one small [`SKILL.md`](./skills/agent-mesh/SKILL.md) — no per-tool MCP wiring, no permanent tool-schema token tax, and hard loop/depth/timeout guardrails so autonomous agents can't spin out of control.

---

## Getting Started (5 Minutes)

### 1. Install

**Quick install (Linux & macOS):**

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/mcilvena/agent-mesh/releases/latest/download/install.sh | sh
```

**Other installation methods:**

```bash
# mise
mise use github:mcilvena/agent-mesh

# Homebrew (once the mcilvena/homebrew-tap is enabled)
brew install mcilvena/tap/agent-mesh

# From source (requires Rust / cargo, from the repository root)
cargo install --path crates/agent-mesh
```

Verify the install:

```bash
agent-mesh --help
```

See [Releasing & Packaging](./docs/releasing.md) for download verification (SHA-256 & Sigstore provenance), installer environment variables (`AGENT_MESH_VERSION`, `AGENT_MESH_INSTALL_DIR`), and package manager setup.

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
| [Releasing & Packaging](./docs/releasing.md) | Cutting releases, prebuilt binary targets, SHA-256 & Sigstore verification, and Homebrew/AUR/crates.io setup. |
| [Security](./SECURITY.md) | Vulnerability reporting, threat model, and offline CA key handling. |
| [Contributing](./CONTRIBUTING.md) | Development workflow, testing, and PR guidelines. |
| [License](./LICENSE) | Apache-2.0 License. |
