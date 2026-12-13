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

Choose **Executing peer + caller** (default) or **Caller only** (`--caller-only`), enable skills (`echo-test`, `claude-code`, `codex`, `antigravity`, or custom commands), and optionally install `~/.agents/skills/agent-mesh/SKILL.md` ([Using the Agent Skill](#using-the-agent-skill)).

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

## Using the Agent Skill

[`skills/agent-mesh/SKILL.md`](./skills/agent-mesh/SKILL.md) is an Agent Skills-compatible skill (`name: agent-mesh`) that teaches coding harnesses (Antigravity, Claude Code, Codex, Gemini CLI, etc.) to use the `agent-mesh` CLI directly without MCP servers.

> **Terminology:** This **harness agent skill** (`SKILL.md`) teaches your AI client *how* to run the `agent-mesh` CLI. It is distinct from **advertised mesh skills** — remote capabilities exposed on the cluster via `peer.toml`, auto-discovered `*.md` agents, or `agent-mesh agent listen --skill <id>`.

### Installing the Skill

- **Via the setup wizard (recommended):** `agent-mesh setup node` embeds `SKILL.md` in the binary and installs it to `~/.agents/skills/agent-mesh/SKILL.md`. Interactive prompts let you pick any destination, `--yes` installs to the default path, and it works for both executing peers and `--caller-only` nodes. (`install.sh` installs only the `agent-mesh` binary, not `SKILL.md`.)
- **Manual / harness-specific install:** Copy or symlink [`skills/agent-mesh/SKILL.md`](./skills/agent-mesh/SKILL.md) from this repo — or from a release tarball's `skills/agent-mesh/SKILL.md`, Homebrew `pkgshare/SKILL.md`, or AUR `/usr/share/agent-mesh/SKILL.md` — into your harness's skills directory:
  - `~/.agents/skills/agent-mesh/SKILL.md` — shared default across harnesses (such as Antigravity and Codex)
  - `~/.claude/skills/agent-mesh/SKILL.md` — Claude Code
  - `.agents/skills/agent-mesh/SKILL.md` — project-local override

  ```bash
  # Shared cross-harness default (e.g. Antigravity, Codex):
  mkdir -p ~/.agents/skills/agent-mesh
  cp skills/agent-mesh/SKILL.md ~/.agents/skills/agent-mesh/SKILL.md

  # Claude Code (symlink or copy):
  mkdir -p ~/.claude/skills/agent-mesh
  ln -sf ~/.agents/skills/agent-mesh/SKILL.md ~/.claude/skills/agent-mesh/SKILL.md
  ```

- **Prerequisites:** `agent-mesh` on `PATH` and a configured node identity bundle. `--identity` is auto-resolved in order:
  1. Explicit `--identity` or `AGENT_MESH_IDENTITY`
  2. Unique `~/.config/agent-mesh/bundles/*-caller.toml` or `caller.toml`
  3. `identity_file` in `~/.config/agent-mesh/peer.toml`
  4. Single non-`tracker.toml` bundle in `~/.config/agent-mesh/bundles/*.toml`

### Calling Other Agents (Caller Role)

Once the skill is loaded, ask your coding agent in plain English — the skill teaches it how to discover specialists by intent (listing all peers and matching on `description`, or filtering locally with `--query`), `delegate` (passing `--from` or `AGENT_MESH_AGENT_ID` when multiple agents share one machine), `reply`, and `cancel`, and how to read exit codes (`0` completed vs. `20` `INPUT_REQUIRED`).

**Example 1 — Discover by intent, attach a file, and handle a clarification (`exit 20`):**

Prompt to your agent:
> *"Use `agent-mesh` to find someone who can audit `docs/api-spec.md` for security issues, answer any clarifying questions it asks, and save the generated report into `./review-out`."*

Commands the skill guides your agent to run:
```bash
# 1. Discover specialists (omit --skill to inspect all descriptions, or filter locally with --query)
agent-mesh discover --json
# (or: agent-mesh discover --query "security audit threat model" --json)
# -> Pick the matching skill_id (e.g. security-review) from skills[].description

# 2. Delegate with attached spec and output directory
agent-mesh delegate \
  --skill security-review \
  --from my-session \
  --attach docs/api-spec.md \
  --out-dir ./review-out \
  "Threat-model the attached API spec and write report.md to out_dir."
# -> Exit 0:  stdout JSON has "status": "completed", "output", and SHA-256-verified "artifacts[]" in ./review-out
# -> Exit 20: stdout JSON has "status": "input_required", "peer_id", "task_id", and "question"

# 3. If exit 20, answer the specialist's question and resume
agent-mesh reply --peer <peer-id> --task <task-id> --out-dir ./review-out \
  "Public internet-facing API; JWTs expire after 15 minutes."

# (Optional) Stop an in-flight or parked task
agent-mesh cancel --peer <peer-id> --task <task-id>
```

**Example 2 — Delegate a repository review (Git URL hygiene):**

Prompt to your agent:
> *"Delegate a Rust review of `git@github.com:org/app.git` (branch `feat/auth`, commit `a1b2c3d`) to `rust-review` on `agent-mesh`, focusing on `crates/auth`."*

Instead of archiving and attaching a working tree, your agent passes the Git remote URL and branch/commit SHA directly in the `agent-mesh delegate` prompt.

### Serving as a Live Specialist (Live Agent Role)

On a machine running `agent-mesh peer serve`, turn an open `agy`, `claude`, or `codex` session into a live specialist.

Prompt to your specialist session:
> *"Use `agent-mesh` to register this session as a live `rust-review` specialist named `reviewer-1`. Handle incoming tasks, write reports to `out_dir`, ask the caller if requirements are ambiguous, and keep listening until I stop you."*

Commands the skill drives on `local.sock`:
```bash
# 1. Register as (live) on the local peer and block until a task JSON arrives
agent-mesh agent listen \
  --skill rust-review \
  --name reviewer-1 \
  --description "Reviews Rust diffs and writes review.md"

# 2. (Optional) Ask a clarifying question, then re-run `agent listen` for `is_resume: true`
agent-mesh agent ask --task <task-id> "Should I check unsafe blocks only or full clippy lints?"

# 3. Complete the task (after writing outputs to out_dir) — or report errors with `agent fail`
agent-mesh agent respond --task <task-id> "Review complete; see review.md in out_dir."

# 4. Loop back to `agent listen`, or unregister when finished
agent-mesh agent unregister --skill rust-review --name reviewer-1
```

### Guardrails & Context Hygiene

- **Bounded attachments:** Attach bounded files with `--attach` (50 MB default per artefact).
- **Git URLs over archives:** For repositories, pass Git remote URLs and branch/commit SHAs in the prompt rather than archiving whole working trees.
- **Trace propagation:** Delegated workers automatically preserve `AGENT_MESH_*` trace environment variables (`AGENT_MESH_TRACE_ID`, `AGENT_MESH_CALL_CHAIN`, `AGENT_MESH_MAX_DEPTH`, `AGENT_MESH_DEADLINE_AT`, `AGENT_MESH_AGENT_ID`, `AGENT_MESH_OUT_DIR`) to enforce per-agent loop detection, depth limits, and deadlines.

See [`skills/agent-mesh/SKILL.md`](./skills/agent-mesh/SKILL.md) for the exact CLI and JSON contract, and [`docs/guide.md`](./docs/guide.md) for `peer.toml` and on-demand agent setup.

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
