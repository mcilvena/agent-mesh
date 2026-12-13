# Agent Mesh — Full Guide & Reference

This guide covers multi-machine and single-machine setup, live vs. on-demand agents, the Hub HTMX dashboard, `peer.toml` configuration, the full CLI and environment variable reference, offline CA/CRL revocation, and `systemd --user` deployment.

---

## 1. Hub & Node Setup Walkthrough

### Multi-Machine Setup (Tailscale / WireGuard / LAN)

#### Step 1: Bootstrap the Hub (`agent-mesh setup server`)

Run `setup server` on the admin machine that will hold your offline Cluster CA (`ca.key`) and run the control-plane tracker:

```bash
agent-mesh setup server
```

The wizard walks you through:
1. Choosing a cluster Hub ID (default: `dev`) and initializing `~/.config/agent-mesh/ca/` (`ca.pem`, `0600` `ca.key`, `crl.json`) — or reusing an existing CA if present.
2. Configuring the tracker listen address (default: `0.0.0.0:7420`) and reachable `https://` URL (auto-detecting Tailscale/LAN IPv4).
3. Optionally enabling the Hub HTMX Web Dashboard (`--ui-listen 0.0.0.0:7425`), generating a random 24-byte hex token at `~/.config/agent-mesh/ui.token` (`0600`).
4. Issuing the hub identity bundle (`~/.config/agent-mesh/bundles/tracker.toml`), an optional local caller bundle, and `0600` bundles for any remote worker or caller nodes (`~/.config/agent-mesh/bundles/<peer-id>.toml`).
5. Optionally installing a `systemd --user` service (`agent-mesh-tracker.service`) on Linux or starting the tracker immediately.

> **Security note:** Keep `~/.config/agent-mesh/ca/ca.key` on your admin machine only. Never copy `ca.key` onto worker or caller nodes; copy only the issued `bundles/<peer-id>.toml` file (`chmod 600`).

For non-interactive scripting with defaults:

```bash
agent-mesh setup server --yes --hub dev --listen 0.0.0.0:7420 --ui-listen 0.0.0.0:7425
```

#### Step 2: Configure Worker & Caller Nodes (`agent-mesh setup node`)

Copy the issued `0600` bundle from the admin machine to the target machine (for example via `scp` or Taildrop into `~/.config/agent-mesh/bundles/<peer-id>.toml`), then run:

```bash
agent-mesh setup node
```

The node wizard:
1. Selects **Executing peer + caller** (default) or **Caller only** (`--caller-only`, for laptops that only invoke `discover` / `delegate` without running `peer serve`).
2. Loads or imports your `0600` identity bundle (prompting for `tracker_url` if missing).
3. For executing peers, writes `~/.config/agent-mesh/peer.toml` (listen address `0.0.0.0:7421`, advertised `https://` endpoint, state dir `~/.local/state/agent-mesh`, concurrency, tags) and guides you through enabling `echo-test`, auto-detected `claude-code`, `codex`, `antigravity` (`agy`), or custom `command` skills.
4. Optionally installs `~/.agents/skills/agent-mesh/SKILL.md` so local AI harnesses can use `agent-mesh` automatically, and optionally installs `agent-mesh-peer.service` (`systemd --user`) or starts `peer serve` immediately.

Non-interactive caller-only example:

```bash
agent-mesh setup node --bundle ~/.config/agent-mesh/bundles/laptop.toml --caller-only --yes
```

#### Step 3: Verify the Cluster

From any node with a peer or caller bundle:

```bash
# Check live peers, advertised skills, active/max load, and CRL sequence
agent-mesh cluster status

# Discover peers advertising a skill
agent-mesh discover --skill echo-test

# Delegate a smoke-test task directly peer-to-peer
agent-mesh delegate --skill echo-test "hello agent-mesh"
```

### Single-Machine Local Test

To test `agent-mesh` on a single machine (tracker + peer + two live/caller sessions):

1. Run `agent-mesh setup server --yes --tracker-url https://127.0.0.1:7420 --ui-listen 127.0.0.1:7425`.
2. Issue a peer bundle and a caller bundle:
   ```bash
   agent-mesh cert issue local-peer --ca-dir ~/.config/agent-mesh/ca --tracker-url https://127.0.0.1:7420 --out ~/.config/agent-mesh/bundles/local-peer.toml
   agent-mesh cert issue local-caller --ca-dir ~/.config/agent-mesh/ca --tracker-url https://127.0.0.1:7420 --out ~/.config/agent-mesh/bundles/local-caller.toml
   ```
3. Configure the node:
   ```bash
   agent-mesh setup node --bundle ~/.config/agent-mesh/bundles/local-peer.toml --endpoint https://127.0.0.1:7421 --yes
   ```
4. Start the tracker and peer daemon in separate terminals (or via `systemd --user`):
   ```bash
   agent-mesh tracker serve --listen 127.0.0.1:7420 --identity ~/.config/agent-mesh/bundles/tracker.toml --ui-listen 127.0.0.1:7425
   agent-mesh peer serve --config ~/.config/agent-mesh/peer.toml
   ```
5. Run `agent-mesh cluster status --identity ~/.config/agent-mesh/bundles/local-caller.toml`.

---

## 2. Live Agents vs. On-Demand Agents

Each executing peer (`agent-mesh peer serve`) supports **both** live open sessions and on-demand headless spawning.

### Live Listening Sessions (`local.sock`)

`peer serve` exposes a `0600`-permissioned local Unix domain socket (`local.sock`, defaulting to `<state_dir>/local.sock` unless overridden via `local_socket` in `peer.toml` or `AGENT_MESH_LOCAL_SOCK`).

Open two `agy`, `claude`, or `codex` sessions on the same or different machines:

1. **Tab 1 (Specialist):** Register and block waiting for a task:
   ```bash
   agent-mesh agent listen --skill rust-review --name reviewer-1 --description "Reviews Rust diffs"
   ```
   - Registers `rust-review` as `(live)` on the local peer and advertises it on the tracker immediately.
   - Live listeners take **routing priority** over on-demand spawns and handle tasks in their warm session context.
   - When a task arrives, `agent listen` prints JSON to stdout (`task_id`, `skill_id`, `agent_id`, `caller_peer_id`, `caller_agent_id`, `prompt`, `is_resume`, `in_dir`, `out_dir`, `attachments`, `trace_env`) and exits `0`.

2. **Tab 1 (Respond / Ask / Fail):**
   - Read attached files from `in_dir`; write output files to `out_dir`.
   - Complete the task:
     ```bash
     agent-mesh agent respond --task <task-id> "LGTM, see out/report.md"
     ```
   - Or ask a clarifying question (`INPUT_REQUIRED`):
     ```bash
     agent-mesh agent ask --task <task-id> "Which feature flags should be enabled?"
     ```
     Then immediately re-run `agent-mesh agent listen --skill rust-review --name reviewer-1` to receive the caller's `reply` (`is_resume: true`).
   - Or fail the task:
     ```bash
     agent-mesh agent fail --task <task-id> "Missing Cargo.lock"
     ```
   - Unregister when done:
     ```bash
     agent-mesh agent unregister --skill rust-review --name reviewer-1
     ```

3. **Tab 2 (Caller):** Discover and delegate:
   ```bash
   agent-mesh delegate --skill rust-review --from caller-1 "Review src/lib.rs"
   ```

### On-Demand Headless Spawning & Auto-Discovered Markdown Agents

If no live listener is waiting for a requested skill, `peer serve` spawns the configured driver (`antigravity`, `claude-code`, `codex`, or `command`) from `peer.toml`, or from auto-discovered Markdown agent definitions (`*.md`) in:
- `~/.gemini/config/agents/`
- `~/.agents/agents/`
- `~/.claude/agents/`

(Plus any extra paths in `agent_dirs` in `peer.toml`, controlled by `auto_discover_agents = true`.)

### Per-Agent Loop Detection (`<hub>/<peer>/<agent>`)

When multiple agents share a single peer/device, pass `--from <your-agent-name>` (or set `AGENT_MESH_AGENT_ID`) on `agent-mesh delegate`. The peer daemon appends `<hub_id>/<caller_peer_id>/<caller_agent_id>` to `TraceEnvelope.call_chain` and rejects `TASK_SUBMIT` with `LOOP_DETECTED` if `<hub_id>/<self.peer_id>/<target_agent_id>` (or legacy `<hub_id>/<self.peer_id>`) is already in `call_chain`, or if `call_chain.len() >= max_depth` (default `3`), or if `now >= deadline_at`.

---

## 3. Hub Web Dashboard (HTMX)

The tracker can serve a lightweight, zero-JS-build HTMX web dashboard for inspecting live cluster peers, skills, active load, and CRL sequence:

```bash
AGENT_MESH_UI_TOKEN="$(cat ~/.config/agent-mesh/ui.token)" \
agent-mesh tracker serve \
  --listen 0.0.0.0:7420 \
  --identity ~/.config/agent-mesh/bundles/tracker.toml \
  --ui-listen 0.0.0.0:7425 \
  --ui-caller-identity ~/.config/agent-mesh/bundles/<caller-id>.toml
```

- `--ui-listen <addr>` (`AGENT_MESH_UI_LISTEN`): HTTP bind address for the dashboard (for example `0.0.0.0:7425`, or `127.0.0.1:7425` behind a local/Tailscale proxy).
- `--ui-token <token>` (`AGENT_MESH_UI_TOKEN`): Optional shared bearer/cookie token protecting dashboard routes. `agent-mesh setup server` generates a random 24-byte hex token at `~/.config/agent-mesh/ui.token` (`0600`) when the dashboard is enabled.
- `--ui-caller-identity <path>` (`AGENT_MESH_UI_CALLER_IDENTITY`): Optional peer/caller identity bundle TOML that enables the **Playground** tab to delegate test tasks directly from the browser over mTLS `ws-v1`.
- **Prompt-blind telemetry:** The tracker and dashboard observe only peer presence, advertised skills, active/max concurrency, tags, and CRL sequence — task prompts, outputs, and artefacts never touch the tracker.

---

## 4. `peer.toml` Configuration Reference

`agent-mesh peer serve --config ~/.config/agent-mesh/peer.toml` reads a TOML configuration file with the following top-level fields:

```toml
identity_file = "/home/user/.config/agent-mesh/bundles/workstation-b.toml"
listen_addr = "0.0.0.0:7421"
advertise_endpoint = "https://100.64.0.12:7421"
state_dir = "/home/user/.local/state/agent-mesh"
max_concurrency = 2
tags = ["os=linux", "gpu=true"]
input_timeout_secs = 300
artefact_retention_secs = 86400
max_artefact_bytes = 52428800
auto_discover_agents = true
agent_dirs = []
# local_socket = "/run/user/1000/agent-mesh.sock" # optional override
```

| Field | Default | Description |
| --- | --- | --- |
| `identity_file` | *(required)* | Path to the `0600` CA-signed peer identity bundle TOML. |
| `listen_addr` | *(required)* | mTLS HTTPS / `ws-v1` bind address (e.g. `0.0.0.0:7421`). |
| `advertise_endpoint` | *(required)* | Reachable `https://` URL advertised to the tracker. |
| `state_dir` | *(required)* | Directory for `tasks/<id>/{in,out}`, JSONL audit logs, `crl.json`, and default `local.sock`. |
| `max_concurrency` | `2` | Maximum simultaneous executing tasks before returning `REJECTED_BUSY`. |
| `tags` | `[]` | Repeatable `k=v` metadata tags advertised in `PeerCard`. |
| `input_timeout_secs` | `300` | Seconds a parked `INPUT_REQUIRED` task waits for `reply` before cancelling. |
| `artefact_retention_secs` | `86400` | Retention window before per-task staging directories are garbage-collected. |
| `max_artefact_bytes` | `52428800` | Maximum byte size per artefact (50 MB default). |
| `auto_discover_agents` | `true` | Auto-discover `*.md` agent definitions in standard harness directories. |
| `agent_dirs` | `[]` | Additional directories to scan for `*.md` agent definitions. |
| `local_socket` | `None` | Optional explicit path for `local.sock` (defaults to `<state_dir>/local.sock`). |

### Skill & Driver Configurations (`[[skills]]`)

Each `[[skills]]` entry binds a public `skill_id` to a local driver:

```toml
[[skills]]
skill_id = "echo-test"
description = "Echo smoke-test command"
visibility = "internal"       # "internal" (default) or "external"
timeout_secs = 600
max_artefact_bytes = 52428800
# workdir = "/path/to/repo"   # optional working directory override

[skills.driver]
type = "command"
program = "sh"
args = ["-c", "cat"]
env = { CUSTOM_VAR = "1" }
```

Supported `[skills.driver]` `type` variants:

- **`type = "command"`**: `program` (string), `args` (string array), `env` (map of string → string).
- **`type = "claude-code"`**: `binary` (optional), `model` (optional), `agent` (optional), `allowed_tools` (string array), `extra_args` (string array).
- **`type = "codex"`**: `binary` (optional), `model` (optional), `extra_args` (string array).
- **`type = "antigravity"`**: `binary` (optional), `model` (optional), `mode` (optional), `effort` (optional), `agent` (optional), `extra_args` (string array).

---

## 5. Full CLI Reference

### Setup & PKI

| Command | Description |
| --- | --- |
| `agent-mesh setup server [--config-dir <dir>] [--hub <id>] [--listen <addr>] [--tracker-url <url>] [--ui-listen <addr>] [-y\|--yes]` | Interactive (or `--yes` non-interactive) wizard to initialize the offline CA, tracker, and node bundles. |
| `agent-mesh setup node [--config-dir <dir>] [--state-dir <dir>] [--bundle <path>] [--peer-id <id>] [--tracker-url <url>] [--listen <addr>] [--endpoint <url>] [--caller-only] [-y\|--yes]` | Interactive (or `--yes`) wizard to configure an executing peer or caller-only node. |
| `agent-mesh ca init --hub <id> [--out-dir <dir>]` | Initialize an offline Ed25519 Cluster CA (`ca.pem`, `0600` `ca.key`, `crl.json` at `sequence: 1`). |
| `agent-mesh cert issue [<peer-id>] --ca-dir <dir> [--role hub\|peer] [--sponsor <name>] [--ttl 90d] [--tracker-url <url>] [--out <file>]` | Issue a CA-signed X.509 certificate and `0600` TOML identity bundle. |
| `agent-mesh cert revoke <peer-id\|serial> --ca-dir <dir> [--reason <text>]` | Revoke a certificate, increment CRL `sequence`, and re-sign `crl.json`. |

### Tracker, Cluster & Peer Daemon

| Command | Description |
| --- | --- |
| `agent-mesh tracker serve --listen <addr> --identity <tracker.toml> [--ui-listen <addr>] [--ui-token <tok>] [--ui-caller-identity <bundle.toml>]` | Run the in-memory control-plane tracker (`Control WS` + `GET /v1/peers`, `GET /v1/cluster`, `/v1/crl`, and optional HTMX UI). |
| `agent-mesh tracker push-crl [--identity <bundle.toml>] --crl <crl.json> [--tracker <url>]` | Upload an updated signed `crl.json` to the tracker for broadcast to all peers. |
| `agent-mesh cluster status [--identity <bundle.toml>] [--tracker <url>] [--json]` | Print live peers, advertised skills, active/max concurrency, and CRL sequence. |
| `agent-mesh peer serve --config <peer.toml>` | Run the executing peer daemon (mTLS `ws-v1` + artefact HTTPS + `local.sock` + driver spawning). |

### Caller CLI

| Command | Description |
| --- | --- |
| `agent-mesh discover [--identity <bundle.toml>] [--skill <id>] [--query <text>] [--tag k=v]... [--include-busy] [--tracker <url>] [--json]` | Query the tracker for ranked live peers (`idle` first, then most spare slots). Omit `--skill` to list all specialists and descriptions; `--query` (`-q`) filters and ranks locally on the client without sending query text to the tracker. |
| `agent-mesh delegate [--identity <bundle.toml>] --skill <id> [--from <agent>] [--peer <id>] [--attach <path>]... [--timeout 10m] [--out-dir <dir>] [--tracker <url>] "<prompt>"` | Delegate a task over direct mTLS `ws-v1`; exits `0` on completion, `20` on `INPUT_REQUIRED`. |
| `agent-mesh reply [--identity <bundle.toml>] --peer <id> --task <uuid> [--endpoint <url>] [--attach <path>]... [--out-dir <dir>] [--tracker <url>] "<answer>"` | Resume a parked `INPUT_REQUIRED` task with a follow-up answer and optional files. |
| `agent-mesh cancel [--identity <bundle.toml>] --peer <id> --task <uuid> [--endpoint <url>] [--tracker <url>] [--reason <text>]` | Cancel an in-flight or parked remote task and terminate its subprocess. |

### Live Agent CLI (`local.sock`)

| Command | Description |
| --- | --- |
| `agent-mesh agent listen --skill <id> [--name <agent>] [--description <text>] [--tag k=v]... [--timeout <secs>] [--socket <path>]` | Register as a live agent on the local peer and block until a task is assigned. |
| `agent-mesh agent respond --task <uuid> [--socket <path>] "<output>"` | Complete an assigned live task and return the final output. |
| `agent-mesh agent ask --task <uuid> [--socket <path>] "<question>"` | Park an assigned live task in `INPUT_REQUIRED` and ask the caller a question. |
| `agent-mesh agent fail --task <uuid> [--socket <path>] "<message>"` | Fail an assigned live task with an error message. |
| `agent-mesh agent unregister --skill <id> [--name <agent>] [--socket <path>]` | Unregister a live agent from the local peer. |
| `agent-mesh agent list [--socket <path>] [--json]` | List live agents currently registered on the local peer. |

---

## 6. Environment Variables

| Variable | Purpose |
| --- | --- |
| `AGENT_MESH_IDENTITY` | Default path to the caller/admin identity bundle TOML (used when `--identity` is omitted). |
| `AGENT_MESH_AGENT_ID` | Default calling agent identifier for `--from` on `delegate` (enables per-agent loop detection). |
| `AGENT_MESH_LOCAL_SOCK` | Override path to `local.sock` for `agent-mesh agent *` subcommands. |
| `AGENT_MESH_LOG_LEVEL` | Tracing log filter (defaults to `info`, falling back to `RUST_LOG`). |
| `AGENT_MESH_UI_LISTEN` | Bind address for the Hub HTMX Web Dashboard (`tracker serve --ui-listen`). |
| `AGENT_MESH_UI_TOKEN` | Bearer/cookie token protecting the Hub HTMX Web Dashboard (`tracker serve --ui-token`). |
| `AGENT_MESH_UI_CALLER_IDENTITY` | Caller identity bundle TOML enabling the Dashboard Playground tab (`tracker serve --ui-caller-identity`). |

In addition, delegated headless drivers and live agent dispatches receive `AGENT_MESH_TRACE_ID`, `AGENT_MESH_CALL_CHAIN`, `AGENT_MESH_MAX_DEPTH`, `AGENT_MESH_DEADLINE_AT`, `AGENT_MESH_AGENT_ID`, and `AGENT_MESH_OUT_DIR` automatically. Do not unset or modify these inside a delegated task; `agent-mesh delegate` reads them to enforce loop, depth, and deadline bounds across hops.

---

## 7. Offline CA & CRL Revocation Workflow

To revoke a compromised or retired peer without restarting the cluster:

```bash
# 1. On the offline CA admin machine:
agent-mesh cert revoke <peer-id> --ca-dir ~/.config/agent-mesh/ca --reason "rotated"

# 2. Push the updated signed CRL to the live tracker:
agent-mesh tracker push-crl \
  --identity ~/.config/agent-mesh/bundles/<admin-caller>.toml \
  --crl ~/.config/agent-mesh/ca/crl.json
```

The tracker immediately broadcasts the new signed `crl.json` over the Control WebSocket to all connected peers. Peers verify the Ed25519 signature and monotonic `sequence`, persist `crl.json` to `<state_dir>/crl.json`, and reject the revoked certificate even if the tracker later goes offline.

---

## 8. `systemd --user` Service Notes

Both `agent-mesh setup server` and `agent-mesh setup node` can install `systemd --user` unit files on Linux (`agent-mesh-tracker.service` and `agent-mesh-peer.service` in `~/.config/systemd/user/`).

Useful management commands:

```bash
# Check status and logs
systemctl --user status agent-mesh-tracker agent-mesh-peer
journalctl --user -u agent-mesh-peer -f

# Enable lingering so user services stay up after logout
loginctl enable-linger "$USER"
```
