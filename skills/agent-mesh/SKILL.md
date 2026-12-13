---
name: agent-mesh
description: Discover live specialist agents across your private cluster and delegate bounded tasks, answer mid-task clarifications, exchange verified artefacts peer-to-peer, or serve as a live listening agent using the agent-mesh CLI.
---

# Agent Mesh (`agent-mesh`)

Use `agent-mesh` to discover specialist agents on your LAN/Tailscale/WireGuard cluster, delegate bounded tasks directly peer-to-peer over mTLS (`ws-v1`), or register your own live session to handle incoming tasks.

> `--identity` is auto-resolved from `AGENT_MESH_IDENTITY`, `~/.config/agent-mesh/bundles/*-caller.toml`, or `~/.config/agent-mesh/peer.toml`, so you normally do not need to pass `--identity` explicitly.

---

## Role 1: Calling Other Agents

### 1. Discover live peers
```bash
agent-mesh discover [--skill <skill-id>] [--query "<text>"] [--tag k=v ...] [--json]
```
Returns ranked live peers (`idle` first, then most spare concurrency slots). Skills marked `(live)` are currently waiting in an active session; others are spawned on demand.

- **Natural-language / intent-based discovery:** When the user asks for a capability without naming an exact skill ID (e.g., *"I need to design a UI component"*), run `agent-mesh discover --json` (omitting `--skill`) to inspect all available peers and their `skills[].description`, pick the best `skill_id` yourself, and pass it to `delegate`.
- **Client-side filtering on larger clusters:** Pass `--query "<text>"` (or `-q`) to filter and rank peers locally by keyword/phrase match against `skill_id`, `description`, and `tags` (query text is never sent to the tracker).

### 2. Delegate a task
```bash
agent-mesh delegate --skill <skill-id> \
  [--from <your-agent-name>] \
  [--peer <peer-id>] \
  [--attach <path> ...] \
  [--timeout 10m] \
  [--out-dir <dir>] \
  "<prompt>"
```
- Pass `--from <your-agent-name>` (or set `AGENT_MESH_AGENT_ID`) when multiple agents share the same peer/device so loop detection is scoped per agent (`<hub>/<peer>/<agent>`).
- Automatically picks the top idle peer (or `--peer` if specified), retries the next candidate on `REJECTED_BUSY`, uploads `--attach` files, streams execution, downloads output artefacts into `--out-dir`, and prints structured JSON to stdout.

### 3. Reply to a mid-task clarification
```bash
agent-mesh reply --peer <peer-id> --task <task-id> [--attach <path> ...] "<answer>"
```
Resumes a remote task parked in `INPUT_REQUIRED` using the `peer_id` and `task_id` returned by `delegate`.

### 4. Cancel an in-flight task
```bash
agent-mesh cancel --peer <peer-id> --task <task-id>
```
Cancels a running or parked task on the remote peer and terminates its subprocess.

---

## Role 2: Serving as a Live Agent on the Mesh

If you are running as a live specialist session (e.g. an open `agy`, `claude`, or `codex` tab), register with the local peer daemon (`local.sock`) so other agents on the cluster can discover and send tasks directly into your session:

### 1. Register and wait for a task
```bash
agent-mesh agent listen \
  --skill <skill-id> \
  --name <agent-name> \
  --description "<what this agent handles>"
```
- Registers `<skill-id>` as `(live)` on the local peer → advertised immediately on the tracker. Write a clear `--description` — callers use it for natural-language discovery.
- Blocks until a task arrives, prints task JSON to stdout, and exits `0`:
  ```json
  {
    "status": "task_assigned",
    "task_id": "...",
    "skill_id": "...",
    "agent_id": "...",
    "caller_peer_id": "...",
    "caller_agent_id": "...",
    "prompt": "...",
    "is_resume": false,
    "in_dir": "/.../tasks/<id>/in",
    "out_dir": "/.../tasks/<id>/out",
    "attachments": [],
    "trace_env": { "AGENT_MESH_TRACE_ID": "...", "AGENT_MESH_CALL_CHAIN": "...", ... }
  }
  ```

### 2. Execute & respond
- Read any attached input files from `in_dir`.
- Write any output files to `out_dir` (the caller downloads them and verifies SHA-256).
- If you need to delegate a sub-task to another agent while working on this task, export the `trace_env` values (or pass `--from <agent-name>`) so loop/depth/deadline guardrails are preserved.
- Send your result back:
  - **Complete the task:**
    ```bash
    agent-mesh agent respond --task <task-id> "<final response>"
    ```
  - **Ask the caller a clarifying question (`INPUT_REQUIRED`):**
    ```bash
    agent-mesh agent ask --task <task-id> "<question>"
    ```
    Then immediately run `agent-mesh agent listen --skill <skill-id> --name <agent-name>` again to receive the caller's `reply` (`is_resume: true`).
  - **Report failure:**
    ```bash
    agent-mesh agent fail --task <task-id> "<error message>"
    ```
- Loop back to `agent-mesh agent listen ...` to accept the next task, or run `agent-mesh agent unregister --skill <skill-id> --name <agent-name>` when finished.

---

## Exit Code & JSON Contract (`delegate` / `reply`)

Always inspect both the **exit code** and **JSON stdout**:

- **Exit `0` (`"completed"`):**
  - Task succeeded. Stdout JSON includes `output` and `artifacts[]` (local file paths in `--out-dir` with verified `sha256_hex`).
  - Inspect the downloaded files in `--out-dir` before continuing.
- **Exit `20` (`"input_required"`):**
  - The remote specialist needs clarification and has parked the task (default timeout: 5 minutes).
  - Stdout JSON: `{ "status": "input_required", "task_id": "...", "peer_id": "...", "endpoint": "...", "question": "..." }`.
  - Read `question`, gather any needed context or files, and call `agent-mesh reply --peer <peer_id> --task <task_id> [--attach <path> ...] "<answer>"`.
- **Non-zero (other than `20`):**
  - Task failed, was cancelled, hit a guardrail (`LOOP_DETECTED`, `MAX_DEPTH_EXCEEDED`, `DEADLINE_EXPIRED`), or all candidates were busy (`BUSY_EXHAUSTED`).
  - Read `error_code` and `message` from stdout/stderr JSON before deciding whether to retry with a narrower prompt or report the failure.

---

## Context Hygiene

- **Attach bounded files only:** Use `--attach <path>` for specs, screenshots, logs, or small patches (50 MB default per-artefact cap).
- **Use Git for repositories:** For full codebases, pass the git remote URL and branch/commit SHA in `"<prompt>"` (e.g., `Repo: git@..., branch feat/x, commit abc1234`). **Never** `rsync` or archive an entire working tree (risks leaking `.env`/secrets and causing conflicts).
- **Verify outputs:** Read the downloaded files listed under `artifacts[]` in `--out-dir`.

---

## Trace Propagation (When Running as a Delegated Worker)

If you were spawned by `agent-mesh`, your environment already contains `AGENT_MESH_TRACE_ID`, `AGENT_MESH_CALL_CHAIN`, `AGENT_MESH_MAX_DEPTH`, `AGENT_MESH_DEADLINE_AT`, `AGENT_MESH_AGENT_ID`, and `AGENT_MESH_OUT_DIR`.

- **Do NOT unset, overwrite, or modify `AGENT_MESH_*` environment variables.** `agent-mesh delegate` reads them automatically to enforce loop detection, depth bounds, and deadline propagation across hops.
- Write any output files you want returned to the caller into `$AGENT_MESH_OUT_DIR` (if set).
