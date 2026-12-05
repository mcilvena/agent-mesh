# Contributing to agent-mesh

Thank you for your interest in contributing to `agent-mesh`!

## Development Setup

### Prerequisites

- **Rust toolchain** (stable; tested with Rust 1.85+ / edition 2021) with `rustfmt` and `clippy` components:
  ```bash
  rustup component add rustfmt clippy
  ```
- **No OpenSSL required:** `agent-mesh` uses pure-Rust `rustls` (`ring`).

### Workspace Layout

- `crates/mesh-core` — shared wire types, identity bundle & config parsing, mTLS/CA/CRL primitives, trace envelopes
- `crates/mesh-tracker` — zero-DB control-plane WebSocket tracker, CRL distribution, and htmx status UI
- `crates/mesh-peer` — peer daemon, task execution, peer-to-peer artefact transfer, local Unix socket IPC, and headless CLI drivers
- `crates/agent-mesh` — unified CLI binary (`agent-mesh`), setup wizards, and CA management

### Common Commands

Run these checks locally before opening a pull request:

```bash
# Format check
cargo fmt --all -- --check

# Lint (warnings are treated as errors in CI)
cargo clippy --workspace --all-targets -- -D warnings

# Run the full workspace test suite
cargo test --workspace

# Verify no OpenSSL dependency was introduced
cargo tree -i openssl
```

## Adding a New Harness Driver

Headless CLI agent harnesses are configured via `DriverConfig` and spawned by `mesh-peer`:

1. **Define the config variant** in [`crates/mesh-core/src/config.rs`](crates/mesh-core/src/config.rs) under `pub enum DriverConfig` (tagged with `#[serde(tag = "type", rename_all = "kebab-case")]`), and update `DriverConfig::driver_type()`.
2. **Implement command construction and output parsing** in [`crates/mesh-peer/src/driver.rs`](crates/mesh-peer/src/driver.rs):
   - Add a match arm in `build_command(req: &DriverRunRequest) -> Command` to map driver options, binary override, model, and resume session flags.
   - Update stdout/stderr stream parsing if the harness emits structured JSON events or session IDs for `INPUT_REQUIRED` / `Completed` outcomes.
   - Preserve process-group isolation (`setsid`) and `SIGTERM` -> grace -> `SIGKILL` cancellation semantics.
3. **Add unit and integration tests** covering config serialization, command arguments, and outcome parsing.
4. **Update documentation** in `README.md` / `ARCHITECTURE.md` if user-facing configuration keys changed.

## Pull Request Checklist

- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings
- [ ] `cargo test --workspace` passes
- [ ] No `openssl` crate added to the dependency tree
- [ ] No secrets, private keys, personal paths, or internal hostnames/IPs in the diff
- [ ] Tests and documentation updated for any behavioral or protocol changes
