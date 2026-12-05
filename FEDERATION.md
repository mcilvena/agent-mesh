# Agent Mesh — v2 Hub Federation Extension Seed

> **Status:** Agreed v2 extension seed · **Date:** 2026-12-04 · **Decision:** Proceed (Milestone 2, after v1 single-team `ARCHITECTURE.md` ships)
> **Extends:** [`ARCHITECTURE.md`](./ARCHITECTURE.md) (v1 intra-team tracker & P2P peer mesh)

## 1. Thesis & Problem Statement
- **Who:** Multiple autonomous engineering teams inside a mid-to-large organisation (5–100+ teams), where each team collectively manages its own `agent-mesh` hub and agents, and feature delivery routinely depends on downstream teams' APIs, schemas, and domain knowledge.
- **Problem:** As coding agents compress intra-repo implementation time, cross-team coordination latency dominates delivery — engineers lose days chasing API integration details in Slack/stale docs or bouncing half-baked cross-team change requests across Jira. Direct peer-to-peer agent meshes fail across team boundaries because teams will never expose internal engineers' laptops or internal tools to other teams, while central top-down enterprise agent platforms stall on Platform Engineering gatekeepers and force uniform workflows.
- **Core Bet (Why Now):** Extending the single-team `agent-mesh` tracker into a **two-tier architecture** — keeping **intra-team** delegation BitTorrent-style P2P while turning the Team Hub into a **sovereign pairwise Hub Gateway** for **inter-team** traffic — lets any two partner teams federate bottom-up in minutes. Each receiving team decides its own handling policy behind explicitly published external skills (e.g. a sandboxed read-only API Q&A agent, or an automated request-triage bouncer that validates proposals and files Jira tickets in `Triage` status).
- **Success Criteria (6–12 months post-v1):**
  1. Two partner teams (e.g. Frontend and Orders) peer their Team Hubs via a two-way public peering card exchange in under 15 minutes with zero central Org Directory or Platform Engineering dependency.
  2. An agent on Team A gets a codebase-grounded API answer from Team B's hub in seconds, and submits a validated change request to Team B's sovereign triage agent (which asks clarifying questions via `INPUT_REQUIRED` and returns a Jira/PR receipt) without ever touching a Team B engineer's laptop.
  3. A three-team cascade (`Frontend → Orders → Payments`) resolves hop-by-hop over pairwise links while enforcing cross-hub cycle/hop limits, per-partner rate quotas, and human-sponsor attribution.

## 2. Non-Goals & Killed Ideas
Explicitly excluded from v2 federation so contributors and coding agents do not re-introduce them:

- **No central Organisation Directory or Platform Root CA:** Pure pairwise peering only (BGP/Matrix-style explicit allowlists). Bottom-up adoption must never be blocked on central IT approval.
- **No durable cross-hub workflow database:** Hubs remain zero-database stream gateways. Cross-hub `ws-v1` sessions are bounded (seconds to ~30 minutes for Q&A or triage negotiation); multi-day human engineering work returns an external receipt (e.g. Jira ticket URL or GitHub PR URL) and closes the mesh task cleanly.
- **No cross-team direct peer dialling:** Partner hubs never learn internal peer IDs, internal IPs, or personal developer laptops inside a receiving team's cluster. All inter-team traffic terminates at the Hub Gateway.
- **No hub-hosted online CA signing key:** Team CA private keys remain offline (stored in the team's shared secrets manager, e.g. 1Password/Vault) — never placed on the always-on Hub host.
- **No protocol-mandated downstream workflow:** The federation protocol never forces Jira, GitHub Draft PRs, or autonomous code merges. Each receiving team defines what its published external skills do (read-only Q&A, triage bouncer, draft PR author, or none).
- **No transitive trust between non-peered hubs:** If Hub A peers with Hub B and Hub B peers with Hub C, Hub A cannot discover or dial Hub C directly; cascades happen only via Hub B's own agents exercising Hub B's peering link to Hub C.

## 3. Prior Art & Differentiation

| Existing Option | Strengths | Gaps / Why Not Enough | Source / Date |
| --- | --- | --- | --- |
| **Enterprise Agent Gateways (Solo.io `agentgateway`, Kong, Portkey) + A2A v1.0** | Zero-trust runtime enforcement, OAuth2 Token Exchange (RFC 8693), Cedar/OPA policy, A2A Agent Card federation. | Top-down enterprise infrastructure requiring centralised gateway ops and managed agent services; heavy for bottom-up developer-team adoption. | solo.io / tyk.io / datawiza.com, 2025–2026 |
| **Backstage Agent/MCP Catalogues** | Central internal developer portal for service ownership, API contracts, and dependency visualisations. | Static catalogue requiring platform-team maintenance; does not execute live agentic Q&A, triage negotiation, or cascading delegation. | GitHub / Backstage ecosystem, 2025–2026 |
| **Monorepo / Enterprise Code Search MCP (Sourcegraph, Glean, GitHub Search)** | Lets Team A's agent read Team B's code directly without running a second agent. | Fails when repos are access-bounded, tribal invariants live outside raw code, or Team B wants an active triage/validation agent enforcing its own conventions and backlog hygiene. | Industry baseline, 2026 |
| **Matrix / BGP Pairwise Federation Pattern** | Proven sovereign-domain peering with explicit allowlists, zero global directory, and local policy enforcement. | General messaging/routing protocols without AI skill catalogues, `ws-v1` task streaming, or delegation loop/depth guardrails. | Established architecture pattern |

**Differentiator:** Zero-DB, bottom-up pairwise federation built directly into the same single Rust binary as `agent-mesh` v1, preserving team sovereignty via Git-managed `hub.toml` allowlists and team-owned triage/Q&A agents.

## 4. Product Surface & Core User Flows

### Collective Team Hub Governance (`hub.toml` in Git)
A team collectively manages its hub configuration via pull requests in a shared team repository:
- **Published External Skills (`[[external_skills]]`):** Explicitly declares which skills are visible to partner hubs, which internal team-managed `peer_id`s are allowlisted to serve them (preventing personal developer laptops from accidentally handling external traffic), external artefact caps (e.g. 10 MB), and timeout limits.
- **Pairwise Peering Allowlist (`[[peered_hubs]]`):** Pins each partner hub's `hub_id`, endpoint URL, partner Hub CA public certificate (`ca.pem`), allowed inbound skills, per-partner rate limit (e.g. `30/hr`), and max concurrent cross-hub tasks (e.g. `2`).

### Additional CLI Subcommands (v2 Extension)
1. **Hub Peering Operations:**
   - `agent-mesh hub export-card` — emits a public peering descriptor (`<hub_id>.hub-card.toml`: `hub_id`, gateway endpoint, Hub CA public cert `ca.pem`) for out-of-band exchange with a partner team.
   - `agent-mesh hub reload` (or `SIGHUP`) — reloads `hub.toml` live; removing a partner hub severs active peering streams immediately without rotating any CA.
2. **Caller CLI Extensions (identical 4-command `SKILL.md` ergonomics):**
   - `agent-mesh discover --hub <hub-id> [--skill <skill-id>]` (or `--scope all | local | external`) — queries local Hub A's in-memory cache of peered hubs' published external skills.
   - `agent-mesh delegate --hub <hub-id> --skill <skill-id> [--attach <path>...] "<prompt>"` — dials Hub A's outbound gateway (never Hub B directly), streams `ws-v1` + artefacts, and preserves the exact same exit-`0` / exit-`20` (`INPUT_REQUIRED`) JSON contract.
   - `agent-mesh reply --hub <hub-id> --task <task-id> [--attach <path>...] "<answer>"` — resumes a cross-hub task parked in `INPUT_REQUIRED`.
   - `agent-mesh cancel --hub <hub-id> --task <task-id>` — cancels an in-flight cross-hub task end-to-end.

### Concrete Team-Sovereign Use Cases
- **Read-Only API Integration Q&A (`orders:api-qa`):** Backed by a sandboxed team runner with read-only access to Team Orders' repos, OpenAPI specs, and ADRs. Frontend's agent asks whether `GET /orders/{id}` supports `customer_tier` and gets a verified answer in ~20 seconds.
- **External Request Triage Bouncer (`orders:request-triage`):** When `customer_tier` is missing, Frontend's agent calls `orders:request-triage`. Orders' triage agent validates the use case, asks clarifying questions via `INPUT_REQUIRED` (exit `20` on Alice's side), checks downstream `hub-payments` over Orders' own peering link if needed, and — if valid — creates a structured Jira ticket in `Triage` status attributed to `alice (hub-frontend)`, returning `{ "status": "accepted_for_triage", "ticket_url": "https://jira.../ORD-4812" }`.

## 5. Domain Model & Invariants

### Extended Ubiquitous Language
- **Team Hub (`hub_id`):** Evolves the v1 Tracker into a dual-role node: intra-team P2P tracker + inter-team mTLS Gateway. Identified by URI SAN `urn:agent-mesh:<hub_id>:hub`.
- **Peering Link:** A bidirectional, explicitly allowlisted mTLS trust relationship between two Team Hubs pinned by each hub's CA public certificate.
- **External Catalogue:** The sanitised list of `visibility: external` skills and aggregate capacity (`available | busy`) a hub advertises over its peering links — containing zero internal peer IDs or endpoints.
- **Attribution Envelope:** Hub-verified caller metadata stamped onto every outbound cross-hub task (`origin_hub`, `origin_peer`, optional `human_sponsor` extracted from the caller's Team A certificate).
- **External Runner Allowlist:** The subset of team-managed `peer_id`s explicitly permitted in `hub.toml` to execute inbound external tasks (isolating personal laptops from cross-team traffic).

### Extended Entities

```mermaid
erDiagram
  TEAM_HUB ||--o{ PEERING_LINK : "peers pairwise"
  TEAM_HUB ||--o{ EXTERNAL_SKILL_POLICY : "publishes via hub.toml"
  EXTERNAL_SKILL_POLICY }o--|{ PEER_IDENTITY : "allowlists team runners"
  PEERING_LINK ||--|| PARTNER_QUOTA : "enforces rate and concurrency"
  PEERING_LINK ||--o{ EXTERNAL_CATALOGUE_ENTRY : "syncs in-memory"
  CROSS_HUB_TASK ||--|| ATTRIBUTION_ENVELOPE : "stamped by origin hub"

  TEAM_HUB {
    string hub_id PK
    string uri_san
    string gateway_endpoint
  }
  PEERING_LINK {
    string partner_hub_id PK
    string partner_ca_pem
    string partner_endpoint
    string allowed_skills_csv
  }
  PARTNER_QUOTA {
    int max_requests_per_hour
    int max_concurrent_tasks
    int max_artefact_bytes
  }
  EXTERNAL_SKILL_POLICY {
    string skill_id PK
    string allowlisted_peer_ids_csv
    int timeout_secs
  }
  ATTRIBUTION_ENVELOPE {
    string origin_hub
    string origin_peer
    string human_sponsor
    int hub_hops
    int max_hub_hops
  }
```

### Non-Negotiable Federation Invariants
1. **Zero Internal Topology Leakage:** Partner hubs never receive internal `peer_id`s, internal endpoints, or un-published (`visibility: internal`) skills. *Enforcement:* Hub Gateway serialises only `ExternalCatalogueEntry` structs over `/v1/peering` and strips internal runner identities from outbound `ws-v1` responses.
2. **Strict External-Runner Isolation:** Only `peer_id`s explicitly listed in `hub.toml`'s `external_skills[].allow_peers` may receive cross-hub tasks; personal developer laptops are never eligible by default. *Enforcement:* Inbound Gateway dispatcher filters candidates solely from the configured allowlist before opening the internal `ws-v1` connection.
3. **Origin-Verified Attribution:** `origin_hub` is derived exclusively from the verified Hub-to-Hub mTLS certificate (`urn:agent-mesh:<hub_id>:hub`), while `origin_peer` and `human_sponsor` are stamped by Hub A from Alice's verified intra-team client cert before proxying. Receiving Hub B rejects any self-asserted `origin_hub` mismatch. *Enforcement:* Gateway middleware on both outbound (Hub A) and inbound (Hub B) legs.
4. **Cross-Hub Cycle & Hop Bounds:** `call_chain` entries are always hub-qualified (`<hub_id>/<peer_id>`). Both gateways enforce peer cycle detection (`LOOP_DETECTED`), `max_depth`, `max_hub_hops` (default `3`), and monotonic `deadline_at` propagation (capped by Hub B's per-skill max timeout). *Enforcement:* Pre-dispatch admission check at Inbound Gateway + executing `peerd`.
5. **Gateway Quota & Backpressure Before Wake:** Hub B enforces per-partner rate limits, concurrent cross-hub task caps, and external artefact byte limits at the gateway *before* waking any internal runner or consuming LLM tokens. *Enforcement:* In-memory token-bucket + atomic concurrency counter keyed by verified `partner_hub_id`.
6. **Zero-Disk Stream Proxying on Hubs:** Hub Gateways stream `ws-v1` frames and artefact HTTP bodies in-flight between partner hub and internal runner without writing prompts or artefacts to Hub disk. *Enforcement:* Streaming axum/tungstenite proxy handlers with bounded memory buffers and strict content-length limits.

## 6. System Architecture

### Federated Topology (Two-Tier: Intra-Team P2P + Inter-Team Gateway)

```mermaid
flowchart LR
  subgraph TeamA["Team Frontend (hub-frontend, Team A CA)"]
    DevA["Alice CLI + SKILL.md"]
    PeerA["Frontend Internal Peers (P2P)"]
    HubA["Hub A (Tracker + Outbound/Inbound Gateway)"]
  end

  subgraph TeamB["Team Orders (hub-orders, Team B CA)"]
    HubB["Hub B (Gateway + Tracker)"]
    TriageB["orders-triage-vm (Allowlisted Runner)"]
    InternalB["Orders Laptops & Internal Peers (Hidden)"]
  end

  subgraph TeamC["Team Payments (hub-payments, Team C CA)"]
    HubC["Hub C (Gateway + Tracker)"]
    PayQAC["payments-qa-vm (Allowlisted Runner)"]
  end

  DevA <-- "Intra-team P2P" --> PeerA
  DevA -- "1. delegate --hub hub-orders" --> HubA
  HubA <-- "2. Pairwise mTLS Gateway + Peering Stream" --> HubB
  HubB -- "3. Internal dispatch (allowlisted runner only)" --> TriageB
  HubB -. "Isolated from external callers" .- InternalB
  TriageB -- "4. Cascading query (hub-payments)" --> HubB
  HubB <-- "5. Pairwise mTLS Gateway" --> HubC
  HubC -- "6. Internal dispatch" --> PayQAC
```

### Critical Flow — Cross-Hub Triage with Cascading Dependency & Clarification

```mermaid
sequenceDiagram
  autonumber
  participant Alice as "Alice CLI (hub-frontend)"
  participant HubA as "Hub A (hub-frontend)"
  participant HubB as "Hub B (hub-orders)"
  participant TriageB as "orders-triage-vm (Team B)"
  participant HubC as "Hub C (hub-payments)"
  participant PayC as "payments-qa-vm (Team C)"

  Alice->>HubA: "mTLS WS delegate --hub hub-orders --skill request-triage"
  Note over HubA: "Verify Alice cert; stamp origin_hub, origin_peer, sponsor=alice"
  HubA->>HubB: "Pairwise mTLS WS TASK_SUBMIT (hub_hops=1)"
  Note over HubB: "Verify Hub A cert, check ACL + quota, pick allowlisted orders-triage-vm"
  HubB->>TriageB: "Internal mTLS WS TASK_SUBMIT"
  TriageB->>HubB: "Cascade: delegate --hub hub-payments --skill api-qa (same trace_id, hub_hops=2)"
  HubB->>HubC: "Pairwise mTLS WS TASK_SUBMIT"
  HubC->>PayC: "Internal mTLS WS TASK_SUBMIT"
  PayC-->>TriageB: "COMPLETED (Payments already exposes tier on /v2/accounts)"
  TriageB-->>Alice: "INPUT_REQUIRED (Need read-only field or filterable query param?)"
  Note over Alice: "CLI exits 20; Alice harness runs reply --hub hub-orders"
  Alice->>HubA: "mTLS WS TASK_INPUT (Read-only field on GET /orders/{id})"
  HubA->>TriageB: "Proxied TASK_INPUT (resumes saved session_id)"
  Note over TriageB: "Files Jira ORD-4812 attributed to alice (hub-frontend)"
  TriageB-->>Alice: "COMPLETED {status: accepted_for_triage, ticket_url: ORD-4812}"
```

### Wire Protocol Extensions (`v2`)
1. **Peering Stream (`wss://<partner-hub>/v1/peering`, Hub ↔ Hub mTLS):**
   - Uses a dedicated pairwise mTLS verifier pinning `urn:agent-mesh:<partner_hub_id>:hub` against `partner_ca_pem` from `hub.toml`.
   - Exchanges `CATALOGUE_SNAPSHOT` and `CATALOGUE_DELTA` frames (published external skills + aggregate `available | busy` status) with 10s ping/pong liveness.
2. **Gateway Proxy Endpoints (`wss://<hub>/v1/gateway/ws` + `https://<hub>/v1/gateway/tasks/{id}/artifacts/{name}`):**
   - Reuses the exact `ws-v1` frame format from `ARCHITECTURE.md`, adding the `AttributionEnvelope` on `TASK_SUBMIT`.
   - Hub B maps external `task_id` → internal `(runner_peer_id, internal_task_id)` in memory for the duration of the session (including `INPUT_REQUIRED` timeout window) so `reply`, `cancel`, and artefact HTTP streams route cleanly without leaking `runner_peer_id` to Hub A.

### Team Trust, CA Operations & Revocation
- **Shared Offline Team CA:** Team CA private key (`ca.key`) is stored in the team's existing secrets vault (e.g. 1Password/Vault) so multiple designated team maintainers can run `cert issue` / `cert revoke` without a single-person bus factor, while keeping `ca.key` off the Hub host.
- **Instant Peering Severance:** Deleting a partner block from `hub.toml` and signalling `hub reload` terminates that partner's peering stream and active gateway proxy sessions immediately.
- **Intra-Team Revocation Isolation:** Revoking a compromised laptop on Team A via Team A's CRL blocks it at Hub A's outbound gateway before it can ever reach Team B.

## 7. Technology Stack & Recurring Cost Ledger

No new languages, databases, or infrastructure dependencies beyond `ARCHITECTURE.md` v1:

| Layer | Choice | Why (and what was rejected) | Recurring Cost (Per Team Hub) |
| --- | --- | --- | --- |
| **Hub Binary** | Same `agent-mesh` Rust binary (`mesh-tracker` extended with `mesh-gateway` module) | One static binary for solo v1 and federated v2; reuses `ws-v1`, `rustls` URI-SAN verifier, and `axum` stack. | $0 software |
| **Hub Hosting** | Small team VM or internal Kubernetes pod (always-on) | Unlike solo dev laptops, a team hub + allowlisted external runners need predictable uptime for partner teams. | ~$10–$30/mo cloud VM (or existing internal K8s cluster) |
| **Config & Policy** | Git-tracked `hub.toml` reloaded via `SIGHUP` / `hub reload` | Native PR review and audit history for peering allowlists and external skill publication. *Rejected:* SQLite/Postgres admin UI. | $0 |
| **Team CA Storage** | Existing team secrets manager (1Password / HashiCorp Vault / AWS Secrets Manager) | Removes solo bus factor while keeping CA private keys strictly offline. *Rejected:* Online intermediate CA on Hub. | $0 (existing team vault) |
| **Cross-Team LLM Spend** | Receiving team's allowlisted runner credentials, bounded by per-partner quotas | Receiving team controls cost via `max_requests_per_hour`, `max_concurrent_tasks`, and skill timeout caps in `hub.toml`. | Bounded by team-configured partner quotas |

## 8. Settled Decisions (ADR Summary)

- **F1 — Two-Tier Extension (Intra-Team P2P + Inter-Team Hub Gateway):** Preserve v1's direct P2P mesh inside a team while routing all inter-team calls through pairwise Hub Gateways, documented separately from v1 so Milestone 1 stays lean. *Rejected:* Rewriting v1 M1 for enterprise federation (scope creep) and dropping intra-team P2P entirely (loses solo/small-team simplicity). *Revisit if:* Teams deploy zero developer-machine peers and run 100% cloud-hosted runners.
- **F2 — Team-Sovereign Skill Execution Behind Explicit External Publishing:** Receiving teams decide independently what external skills they publish and how they handle requests (read-only Q&A, Jira triage bouncer, draft PR, etc.). *Rejected:* Hard-coding read-only-only limits or mandating a single cross-team change workflow in the protocol. *Revisit if:* Cross-team contract schemas standardise enough to justify optional built-in skill templates.
- **F3 — Pure Pairwise Peering (No Central Org Directory):** Teams peer hubs explicitly via public hub-card exchange in `hub.toml`; multi-team cascades traverse hop-by-hop over sovereign links. *Rejected:* Central Org Directory / Org Root CA from day one (blocks grassroots adoption on central platform approval). *Revisit if:* An organisation exceeds ~15–20 teams and manual pairwise peering maintenance becomes a real operational bottleneck (an optional read-only directory plugin can layer on top without breaking pairwise mTLS).
- **F4 — Session-Bounded Cross-Hub Handoffs (Zero-DB Hubs):** Cross-hub tasks cover real-time Q&A and triage negotiations (seconds to ~30 min); multi-day work returns external receipts (Jira/PR URLs) and ends the mesh session cleanly. *Rejected:* Durable SQLite cross-hub task state and async multi-day callbacks (duplicates Jira/GitHub and turns hubs into stateful workflow engines). *Revisit if:* Fully autonomous multi-hour cross-team builds require native push-resume without an issue tracker.
- **F5 — Git-Managed `hub.toml` + External-Runner Allowlist + Team-Shared Offline CA:** Collective team governance happens via Git PRs to `hub.toml` (strictly separating allowlisted team runners from personal laptops), with `ca.key` held in a shared team vault. *Rejected:* Hub-hosted online intermediate CA (raises hub compromise blast radius) and unrestricted peer registration onto external skills. *Revisit if:* High team churn (>50 engineers per hub) makes manual vault-based cert issuance too slow.
- **F6 — Hub-Verified Caller Attribution + Per-Partner Quotas:** Hub A stamps verified `(origin_hub, origin_peer, human_sponsor)` from the caller's intra-team cert; Hub B enforces per-partner rate/concurrency quotas and skill ACLs at the gateway. *Rejected:* Opaque hub-only callers (weak accountability for Jira triage and abuse investigation). *Revisit if:* Strict internal privacy policies require anonymised cross-team requests (configurable per peering link via `redact_sponsor: true`).

## 9. Risks, Unknowns & Pre-Build Spike Plan

| Risk / Unknown | Severity | Timeboxed Spike / Verification Before Milestone 2 |
| --- | --- | --- |
| **Zero-disk streaming proxy backpressure (`ws-v1` + artefact HTTP)** across two hubs + internal runner (avoiding OOM or deadlocked streams when a client disconnects mid-upload) | High | **Spike F1 (0.5 day):** Benchmark a 2-hub Rust `axum`/`tokio-tungstenite` stream proxy transferring a 10 MB artefact and concurrent `ws-v1` frames under abrupt client/runner disconnect, confirming bounded memory and clean upstream cancellation. |
| **Dual-verifier `rustls` wiring on one Hub listener** (intra-team peers verified against Team CA vs partner hubs verified against per-partner `partner_ca_pem` allowlist) | High | **Spike F2 (0.5 day):** Prove clean separation (either distinct listener port/SNI or composite `ClientCertVerifier` mapping verified CA + `urn:agent-mesh:<hub_id>:hub` strictly to `/v1/peering` and `/v1/gateway/*`, never intra-team routes) with negative cross-boundary tests. |
| **Cascading timeout budget shrinkage** (`Frontend (5m) → Orders → Payments` leaving zero time for Payments or hanging if Orders retries) | Medium | Test deadline propagation across a 3-hub cascade ensuring `deadline_at` shrinks strictly monotonically and `CANCEL` at Hub A propagates cleanly to Team C's subprocess group. |

## 10. Bootstrap & Milestone 2 ("Federated Walking Skeleton")

### Prerequisite
Milestone 1 (`ARCHITECTURE.md` v1 single-team mesh) complete and passing end-to-end with hub-namespaced URI SANs (`urn:agent-mesh:<hub_id>:peer:<peer_id>`) and hub-qualified `call_chain` entries.

### Smallest Real Vertical Slice
Three local/tailnet processes representing `hub-frontend`, `hub-orders` (with an allowlisted triage runner), and `hub-payments` (with an allowlisted read-only API QA runner):
- Pairwise peering configured in `hub.toml` between `hub-frontend ↔ hub-orders` and `hub-orders ↔ hub-payments` (no direct link between Frontend and Payments).
- Alice on `hub-frontend` runs `discover --hub hub-orders` → `delegate --hub hub-orders --skill request-triage`, triggering a real hop to `hub-payments`, an `INPUT_REQUIRED` round-trip back to Alice (exit `20` + `reply`), and a completed receipt with verified `human_sponsor: alice` logged on Team Orders.
- Negative verification: personal laptop on Team Orders is rejected from serving external skills; circular cascade `Frontend → Orders → Payments → Frontend` fails with `LOOP_DETECTED`; removing `hub-frontend` from `hub-orders`'s `hub.toml` + `hub reload` cuts off access immediately.

### First 5 Sequenced Build Steps (Milestone 2)
1. **Execute Spikes F1 & F2 (`mesh-gateway` dual-trust mTLS + stream proxy):** Isolate partner-hub mTLS authentication strictly to peering/gateway routes and prove bounded-memory `ws-v1` + artefact stream proxying.
2. **Implement `hub.toml` schema, `hub export-card`, and live `hub reload`:** Parse `[[external_skills]]` (with `allow_peers`) and `[[peered_hubs]]` (with `partner_ca_pem`, skill ACLs, rate/concurrency quotas) and support hot-reload severance.
3. **Implement `/v1/peering` catalogue sync:** Maintain persistent pairwise mTLS streams syncing sanitised `ExternalCatalogueEntry` snapshots/deltas into each hub's in-memory discovery table.
4. **Implement Outbound/Inbound Gateway dispatch, attribution, and quotas:** Stamp verified `(origin_hub, origin_peer, human_sponsor)`, enforce per-partner token-bucket + concurrency limits, check `max_hub_hops` and hub-qualified `call_chain`, and map external `task_id` to allowlisted internal runners.
5. **Extend caller CLI (`--hub` / `--scope`) + `SKILL.md` + 3-hub E2E suite:** Wire `discover --hub`, `delegate --hub`, `reply --hub`, and `cancel --hub` and prove the full 3-hub cascade, quota rejection, and live peering revocation tests.
