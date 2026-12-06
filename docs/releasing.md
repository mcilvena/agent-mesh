# Releasing & Packaging

This document describes how releases of `mcilvena/agent-mesh` are cut, what `.github/workflows/release.yml` publishes automatically, how users verify downloads, and how to configure optional distribution channels (Homebrew, AUR, and crates.io).

---

## 1. Cutting a Release

Release builds are triggered automatically when a `v*` tag is pushed to `mcilvena/agent-mesh`.

1. **Bump the workspace version** in the root [`Cargo.toml`](../Cargo.toml) under `[workspace.package]`:
   ```toml
   [workspace.package]
   version = "0.2.0"
   ```
2. **Refresh `Cargo.lock` and verify the build & tests**:
   ```bash
   cargo check --workspace
   cargo test --workspace
   ```
3. **Commit and push the version bump** to `main`:
   ```bash
   git add Cargo.toml Cargo.lock
   git commit -m "release: v0.2.0"
   git push origin main
   ```
4. **Tag and push the release**:
   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

### Tag Validation, Prereleases, and Dry Runs

- **Version sanity check:** `.github/workflows/release.yml` verifies that the pushed tag (`vX.Y.Z`) matches `[workspace.package].version` in `Cargo.toml` before publishing. A mismatch fails the workflow early.
- **Prereleases:** Tags containing `-` (for example `v0.2.0-rc.1`) are published as GitHub prereleases and automatically skip Homebrew and AUR channel updates.
- **Manual dry run (`workflow_dispatch`):** You can trigger **Release** manually from the GitHub Actions tab with an optional `tag` input. Leaving `tag` empty runs a dry-run build across all 4 targets without creating a GitHub Release or pushing to external channels.

---

## 2. What `release.yml` Publishes Automatically

On every tagged release (`vX.Y.Z`), `.github/workflows/release.yml` builds pure-Rust binaries (`rustls` + `ring`, zero OpenSSL dependency) across 4 targets and attaches them to the GitHub Release with auto-generated release notes.

### Prebuilt Targets

| Target Triple | Runner | Release Archive | Notes |
| --- | --- | --- | --- |
| `aarch64-apple-darwin` | `macos-latest` | `agent-mesh-aarch64-apple-darwin.tar.gz` | macOS Apple Silicon (native) |
| `x86_64-apple-darwin` | `macos-latest` | `agent-mesh-x86_64-apple-darwin.tar.gz` | macOS Intel (cross-compiled) |
| `x86_64-unknown-linux-musl` | `ubuntu-24.04` | `agent-mesh-x86_64-unknown-linux-musl.tar.gz` | Linux x86_64 static musl binary |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | `agent-mesh-aarch64-unknown-linux-musl.tar.gz` | Linux ARM64 static musl binary |

### Archive Layout

Each `.tar.gz` archive uses a flat root layout:

```text
agent-mesh
LICENSE
README.md
skills/agent-mesh/SKILL.md
```

### Additional Release Assets & Attestations

In addition to the 4 target tarballs, each GitHub Release includes:

- **Per-asset checksums:** `agent-mesh-<target>.tar.gz.sha256` for each tarball.
- **Combined checksum manifest:** `SHA256SUMS.txt` covering all 4 tarballs and `install.sh`.
- **POSIX shell installer:** `install.sh` (published from [`scripts/install.sh`](../scripts/install.sh)) at:
  ```text
  https://github.com/mcilvena/agent-mesh/releases/latest/download/install.sh
  ```
- **Sigstore build provenance attestations:** Generated via `actions/attest-build-provenance@v2` for all `agent-mesh-*.tar.gz` archives.

### Shell Installer Environment Variables

`install.sh` detects the host OS/architecture, downloads the matching tarball and `.sha256` checksum, verifies the digest (`sha256sum` on Linux, `shasum -a 256` on macOS), and installs `agent-mesh` (`0755`):

| Variable | Default | Description |
| --- | --- | --- |
| `AGENT_MESH_VERSION` | `latest` | Version to install: `latest`, `vX.Y.Z`, or `X.Y.Z`. |
| `AGENT_MESH_INSTALL_DIR` | `$HOME/.local/bin` | Target directory where `agent-mesh` is installed. |

Example pinned install:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/mcilvena/agent-mesh/releases/latest/download/install.sh | AGENT_MESH_VERSION=v0.1.0 AGENT_MESH_INSTALL_DIR=/usr/local/bin sh
```

---

## 3. Verifying Downloads

### Verify SHA-256 Checksum

Download the archive along with its `.sha256` file (or `SHA256SUMS.txt`) from the [GitHub Releases](https://github.com/mcilvena/agent-mesh/releases) page, then verify:

```bash
# Linux (per-asset checksum file)
sha256sum -c agent-mesh-x86_64-unknown-linux-musl.tar.gz.sha256

# macOS (per-asset checksum file)
shasum -a 256 -c agent-mesh-aarch64-apple-darwin.tar.gz.sha256
```

To verify against the combined `SHA256SUMS.txt` manifest:

```bash
# Linux
sha256sum --ignore-missing -c SHA256SUMS.txt

# macOS
grep "agent-mesh-aarch64-apple-darwin.tar.gz" SHA256SUMS.txt | shasum -a 256 -c -
```

### Verify Sigstore Build Provenance

Every release tarball is attested via GitHub Artifact Attestations (Sigstore). Verify with the [GitHub CLI](https://cli.github.com/):

```bash
gh attestation verify agent-mesh-<target>.tar.gz --repo mcilvena/agent-mesh
```

For example:

```bash
gh attestation verify agent-mesh-aarch64-apple-darwin.tar.gz --repo mcilvena/agent-mesh
```

---

## 4. Account & Secret Setup Checklist (Optional Channels)

The `publish-homebrew` and `publish-aur` jobs in `.github/workflows/release.yml` are **opt-in and guarded**: if their secrets are not configured in repository settings, the jobs emit a `::notice::` message and skip cleanly without failing the release. They are also skipped automatically on prerelease tags (tags containing `-`).

### Homebrew Tap (`mcilvena/homebrew-tap`)

- [ ] **Create the tap repository:** Create a public GitHub repository named `mcilvena/homebrew-tap` with default branch `main`.
- [ ] **Create a fine-grained PAT:** In GitHub **Settings -> Developer settings -> Personal access tokens -> Fine-grained tokens**, create a token scoped to:
  - **Repository access:** Only select repositories -> `mcilvena/homebrew-tap`
  - **Repository permissions:** `Contents: Read and write`
- [ ] **Configure the secret on `mcilvena/agent-mesh`:** In **Settings -> Secrets and variables -> Actions -> Repository secrets**, add:
  - `HOMEBREW_TAP_TOKEN` — the fine-grained PAT created above.
- [ ] **Verify on the next stable tag:** `publish-homebrew` will generate and commit `Formula/agent-mesh.rb` (with all 4 target tarballs and SHA-256 sums, installing `bin/agent-mesh` and `pkgshare/SKILL.md`) to `mcilvena/homebrew-tap` on `main`.
- [ ] **User install command:**
  ```bash
  brew install mcilvena/tap/agent-mesh
  ```

### AUR (`agent-mesh-bin` for Arch Linux / Omarchy)

- [ ] **Register an AUR account:** Create an account at [https://aur.archlinux.org](https://aur.archlinux.org).
- [ ] **Generate a dedicated Ed25519 SSH keypair** (passphrase-less, dedicated solely to CI publishing):
  ```bash
  ssh-keygen -t ed25519 -C "agent-mesh-aur-ci" -f ~/.ssh/aur_agent_mesh -N ""
  ```
- [ ] **Add the public key to AUR:** Copy the contents of `~/.ssh/aur_agent_mesh.pub` into your AUR profile under **My Account -> SSH Public Key**.
- [ ] **Verify SSH access (optional):**
  ```bash
  ssh -i ~/.ssh/aur_agent_mesh aur@aur.archlinux.org help
  ```
  Pushing to `ssh://aur@aur.archlinux.org/agent-mesh-bin.git` (branch `master`) automatically initializes the `agent-mesh-bin` package repo on AUR if it does not yet exist.
- [ ] **Configure secrets & variables on `mcilvena/agent-mesh`:** In **Settings -> Secrets and variables -> Actions**, add:
  - **Repository secret** `AUR_SSH_PRIVATE_KEY` — full private key contents of `~/.ssh/aur_agent_mesh`.
  - **Optional repository variables (or secrets)** `AUR_USER_NAME` and `AUR_USER_EMAIL` — git commit author identity for AUR commits (sensible defaults are used if omitted).
- [ ] **Verify on the next stable tag:** `publish-aur` will generate `PKGBUILD` and `.SRCINFO` for `agent-mesh-bin` (supporting `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`) and push to `ssh://aur@aur.archlinux.org/agent-mesh-bin.git` (`master`).
- [ ] **User install command:**
  ```bash
  yay -S agent-mesh-bin
  # or
  paru -S agent-mesh-bin
  ```

### crates.io & `cargo-binstall` (Future)

`crates/agent-mesh/Cargo.toml` already defines `[package.metadata.binstall]` pointing to:

```text
https://github.com/mcilvena/agent-mesh/releases/download/v{ version }/agent-mesh-{ target }.tar.gz
```

with `pkg-fmt = "tgz"` and `bin-dir = "{ bin }{ binary-ext }"`. Once the crate is published to crates.io, `cargo binstall agent-mesh` will download prebuilt binaries directly from GitHub Releases without compiling from source.

Checklist before enabling crates.io publishing:

- [ ] **Create a crates.io account:** Sign in at [https://crates.io](https://crates.io) with GitHub.
- [ ] **Configure publishing credentials:** Prefer **crates.io Trusted Publishing** (OIDC for `mcilvena/agent-mesh`), or create a scoped API token stored as `CARGO_REGISTRY_TOKEN`.
- [ ] **Audit workspace crate name availability:** Because `agent-mesh` depends on the internal workspace crates (`mesh-core`, `mesh-tracker`, `mesh-peer`), all path dependencies must also be published to crates.io with explicit version numbers. Check whether `agent-mesh`, `mesh-core`, `mesh-tracker`, and `mesh-peer` are available on `crates.io`; if generic names like `mesh-core`, `mesh-tracker`, or `mesh-peer` are taken, rename them with an `agent-mesh-*` prefix (for example `agent-mesh-core`, `agent-mesh-tracker`, `agent-mesh-peer`) and add matching `version` fields in `[workspace.dependencies]`.
- [ ] **Dry-run publish in dependency order:**
  ```bash
  cargo publish -p mesh-core --dry-run
  cargo publish -p mesh-tracker --dry-run
  cargo publish -p mesh-peer --dry-run
  cargo publish -p agent-mesh --dry-run
  ```
