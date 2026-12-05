# Security Policy

## Reporting a Vulnerability

Please report security vulnerabilities privately via **GitHub Security Advisories** on [`odian-app/agent-mesh`](https://github.com/odian-app/agent-mesh/security/advisories/new).

Do **not** open public GitHub issues, pull requests, or discussions for suspected security vulnerabilities.

When reporting, include:

- A description of the issue and affected component (`mesh-core`, `mesh-tracker`, `mesh-peer`, `agent-mesh`, or protocol/CA handling)
- Steps to reproduce or a minimal proof-of-concept
- Any relevant configuration (with secrets, keys, and tokens redacted)

## Security Architecture & Operational Hygiene

### 1. Offline CA Key Handling

- Keep the root Certificate Authority private key (`ca.key`) **offline** on an administrative workstation, never on always-on hub/tracker or worker hosts.
- `ca.key` must retain `0600` file permissions and must never be committed to version control.
- Rotate or revoke compromised leaf certificates immediately using `agent-mesh ca revoke` and publish the updated CRL.

### 2. Identity Bundle Hygiene (`0600`)

- Identity bundles (`*.toml`) contain the node's private key, signed certificate, and CA root.
- Always store identity bundles with `0600` permissions on Unix (`chmod 0600 <bundle>.toml`). `mesh-core` refuses to load bundles with group or world access bits set.
- Transfer bundles only over encrypted channels (for example, `scp` over SSH or Tailscale) and delete temporary copies after installation.

### 3. mTLS & CRL Invariants

- All control-plane (`wss://`) and peer-to-peer data-plane (`wss://` / `https://`) connections enforce **mutual TLS (mTLS)** using pure-Rust `rustls` with the `ring` crypto provider (no OpenSSL dependency).
- Peers and trackers validate client/server certificates against the mesh CA and enforce the Certificate Revocation List (`crl.json`).
- Keep `crl.json` synchronized across the tracker and peers so revoked identities are rejected on reconnect and new requests.

### 4. Tracker UI Bearer Token & Network Binding

- Bind tracker and peer listeners to private overlay interfaces (such as your Tailscale IP) or `127.0.0.1` rather than `0.0.0.0` whenever possible.
- The tracker web UI (`/`) and read-only status APIs should be protected with `ui_token` (bearer token authentication) when exposed beyond loopback.
- Never commit `ui_token` values, `*.key`, `*.pem`, `crl.json`, `issued.json`, or `*.sock` files to Git.
