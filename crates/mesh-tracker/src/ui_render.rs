use std::collections::BTreeMap;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use mesh_core::{PeerCard, PeerStatus, SkillMode, TaskState, TaskTelemetryEvent};

use crate::handlers::sort_peers;
use crate::state::{TrackerState, UiEvent};

/// Escapes HTML special characters to prevent XSS in server-rendered fragments.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders the `/login` page HTML.
pub fn render_login_page(error: Option<&str>) -> String {
    let err_html = match error {
        Some(msg) => format!(
            r#"<div class="badge badge-err" style="align-self:flex-start;">{}</div>"#,
            escape_html(msg)
        ),
        None => String::new(),
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Agent Mesh Hub — Sign In</title>
  <link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' rx='8' fill='%230b0f17'/%3E%3Ccircle cx='16' cy='16' r='8' fill='none' stroke='%2306b6d4' stroke-width='3'/%3E%3Ccircle cx='16' cy='16' r='3' fill='%236366f1'/%3E%3C/svg%3E">
  <link rel="stylesheet" href="/assets/styles.css">
  <script src="/assets/app.js" defer></script>
</head>
<body>
  <main class="login-shell">
    <form class="login-card" method="post" action="/login">
      <div>
        <h1>Agent Mesh Hub</h1>
        <p style="color:var(--text-muted);margin:6px 0 0;">Enter the operator UI token printed by <code>tracker serve</code>.</p>
      </div>
      {err_html}
      <label style="display:flex;flex-direction:column;gap:6px;">
        <span class="inspector-label">UI Access Token</span>
        <input type="password" name="token" required autofocus placeholder="64-char hex or configured ui_token"
          style="padding:9px 11px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface-inset);color:var(--text);font-family:var(--font-mono);">
      </label>
      <button type="submit" class="btn btn-primary">Sign In</button>
    </form>
  </main>
</body>
</html>"#
    )
}

/// Renders the full dashboard HTML page for `GET /`.
pub fn render_dashboard(state: &TrackerState) -> String {
    let hub_id = escape_html(&state.hub_id);
    let kpis = render_kpis(state);
    let topology = render_topology(state);
    let feed = render_feed(state);
    let playground = render_playground(state);

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Agent Mesh Hub — {hub_id}</title>
  <link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' rx='8' fill='%230b0f17'/%3E%3Ccircle cx='16' cy='16' r='8' fill='none' stroke='%2306b6d4' stroke-width='3'/%3E%3Ccircle cx='16' cy='16' r='3' fill='%236366f1'/%3E%3C/svg%3E">
  <link rel="stylesheet" href="/assets/styles.css">
  <script src="/assets/htmx.min.js"></script>
  <script src="/assets/sse.js"></script>
  <script src="/assets/app.js" defer></script>
</head>
<body>
  <div id="sse-root" class="app-shell" hx-ext="sse" sse-connect="/ui/sse">
    <header class="topbar">
      <div class="brand">
        <h1 class="brand-title">Agent Mesh Hub</h1>
        <span class="brand-sub">{hub_id}</span>
        <span class="badge badge-blind" title="Tracker never receives prompts, outputs, or artefacts">prompt-blind</span>
      </div>
      <div class="topbar-actions">
        <div id="kpi-strip" sse-swap="kpis">{kpis}</div>
        <span class="topbar-divider" aria-hidden="true"></span>
        <button type="button" class="btn btn-ghost" data-theme-toggle>Light Mode</button>
        <form method="post" action="/logout" style="margin:0;">
          <button type="submit" class="btn btn-ghost">Logout</button>
        </form>
      </div>
    </header>

    <main class="main-content">
      <nav class="tabs" role="tablist" aria-label="Hub views">
        <button type="button" class="tab-btn active" role="tab" aria-selected="true" aria-controls="panel-topology" data-tab-target="topology">Topology</button>
        <button type="button" class="tab-btn" role="tab" aria-selected="false" aria-controls="panel-feed" data-tab-target="feed">Traces &amp; Events</button>
        <button type="button" class="tab-btn" role="tab" aria-selected="false" aria-controls="panel-playground" data-tab-target="playground">Playground</button>
      </nav>

      <section id="panel-topology" class="tab-panel active" role="tabpanel" data-tab-panel="topology">
        <div id="topology-panel" sse-swap="topology">{topology}</div>
      </section>

      <section id="panel-feed" class="tab-panel" role="tabpanel" data-tab-panel="feed">
        <div style="margin-bottom:12px;display:flex;gap:10px;align-items:center;">
          <input id="feed-filter" name="filter" type="search" data-filter-input aria-label="Filter traces and events"
            placeholder="Filter traces and events by peer, skill, trace_id, or state..."
            style="width:100%;max-width:460px;padding:8px 11px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface);color:var(--text);">
        </div>
        <div id="feed-panel" sse-swap="feed">{feed}</div>
      </section>

      <section id="panel-playground" class="tab-panel" role="tabpanel" data-tab-panel="playground">
        {playground}
      </section>
    </main>
  </div>
</body>
</html>"#
    )
}

/// Renders the `.kpi-strip` HTML fragment for SSE `kpis` swaps.
pub fn render_kpis(state: &TrackerState) -> String {
    let peers: Vec<PeerCard> = state.peers.iter().map(|e| e.value().card.clone()).collect();
    let peer_count = peers.len();
    let skill_count: usize = peers.iter().map(|p| p.skills.len()).sum();
    let active_tasks: u32 = peers.iter().map(|p| p.active_tasks).sum();
    let crl_seq = state.crl_store.current_sequence();
    let uptime = state.started_at.elapsed().as_secs();

    format!(
        r#"<div class="kpi-strip">
  <span class="kpi-pill"><span class="live-dot"></span>Live</span>
  <span class="kpi-pill">Peers: <strong>{peer_count}</strong></span>
  <span class="kpi-pill">Skills: <strong>{skill_count}</strong></span>
  <span class="kpi-pill">Active: <strong>{active_tasks}</strong></span>
  <span class="kpi-pill">CRL #{crl_seq}</span>
  <span class="kpi-pill">Up {uptime}s</span>
</div>"#
    )
}

/// Renders the `.topo-grid` (SVG topology + inspector drawer + node templates) for SSE `topology` swaps.
pub fn render_topology(state: &TrackerState) -> String {
    let mut peers: Vec<PeerCard> = state.peers.iter().map(|e| e.value().card.clone()).collect();
    sort_peers(&mut peers);

    let hub_x = 0.0_f64;
    let hub_y = 0.0_f64;
    let mut min_x = -56.0_f64;
    let mut max_x = 56.0_f64;
    let mut min_y = -56.0_f64;
    let mut max_y = 56.0_f64;

    let mut svg_edges = String::new();
    let mut svg_nodes = String::new();
    let mut templates = String::new();

    // Hub node
    let hub_label = escape_html(&state.hub_id);
    let _ = writeln!(
        svg_nodes,
        r##"<g class="svg-node svg-node-hub" role="button" tabindex="0" aria-label="Inspect hub {hub_label}" data-node-inspect="hub" transform="translate(0,0)">
  <circle r="36" fill="var(--surface)" stroke="var(--accent-indigo)" stroke-width="2.5"></circle>
  <text text-anchor="middle" dy="-2" fill="var(--text)" font-size="12" font-weight="600">HUB</text>
  <text text-anchor="middle" dy="14" fill="var(--text-muted)" font-size="10">{hub_label}</text>
</g>"##
    );
    let _ = writeln!(
        templates,
        r#"<template data-node-template="hub">{}</template>"#,
        render_inspect_inner(state, "hub")
    );

    let count = peers.len();
    if count > 0 {
        let radius_x = if count == 1 { 195.0_f64 } else { 245.0_f64 };
        let radius_y = if count == 1 { 0.0_f64 } else { 165.0_f64 };

        for (idx, peer) in peers.iter().enumerate() {
            let angle = if count == 1 {
                0.0
            } else {
                (idx as f64 / count as f64) * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2
            };
            let px = (hub_x + radius_x * angle.cos()).round();
            let py = (hub_y + radius_y * angle.sin()).round();

            let edge_cls = if peer.active_tasks > 0 {
                "svg-edge svg-edge-active"
            } else {
                "svg-edge"
            };
            let _ = writeln!(
                svg_edges,
                r#"<line class="{edge_cls}" x1="0" y1="0" x2="{px}" y2="{py}" stroke="var(--border-strong)" stroke-width="1.6" />"#
            );

            let has_live = peer.skills.iter().any(|s| s.mode == SkillMode::Live);
            let mode_cls = if has_live {
                "svg-node-live"
            } else {
                "svg-node-ondemand"
            };
            let stroke = match peer.status {
                PeerStatus::Idle => "var(--emerald)",
                PeerStatus::Busy => "var(--amber)",
                PeerStatus::Draining => "var(--rose)",
            };
            let pid_esc = escape_html(&peer.peer_id);
            let load_txt = format!("{}/{}", peer.active_tasks, peer.max_concurrency);
            let node_id = format!("peer:{}", peer.peer_id);
            let node_id_esc = escape_html(&node_id);
            let peer_w = ((peer.peer_id.chars().count() as f64) * 7.2 + 28.0).max(92.0);
            let peer_half_w = peer_w / 2.0;

            min_x = min_x.min(px - peer_half_w);
            max_x = max_x.max(px + peer_half_w);
            min_y = min_y.min(py - 22.0);
            max_y = max_y.max(py + 22.0);

            let _ = writeln!(
                svg_nodes,
                r#"<g class="svg-node svg-node-peer {mode_cls}" role="button" tabindex="0" aria-label="Inspect peer {pid_esc}" data-node-inspect="{node_id_esc}" transform="translate({px},{py})">
  <rect x="-{peer_half_w:.1}" y="-22" width="{peer_w:.1}" height="44" rx="22" fill="var(--surface)" stroke="{stroke}" stroke-width="2.2"></rect>
  <text text-anchor="middle" dy="-2" fill="var(--text)" font-size="11" font-weight="600">{pid_esc}</text>
  <text text-anchor="middle" dy="13" fill="var(--text-muted)" font-size="10">{load_txt}</text>
</g>"#
            );
            let _ = writeln!(
                templates,
                r#"<template data-node-template="{node_id_esc}">{}</template>"#,
                render_inspect_inner(state, &node_id)
            );

            // Render skill leaf nodes around the peer with non-overlapping spacing
            let skill_count = peer.skills.len();
            let max_pill_w = peer
                .skills
                .iter()
                .map(|s| ((s.skill_id.chars().count() as f64) * 6.8 + 24.0).max(76.0))
                .fold(76.0_f64, f64::max);
            let spread_step = if skill_count <= 3 { 0.62 } else { 0.48 };
            let skill_r = ((max_pill_w + 16.0) / spread_step).max(108.0);

            for (s_idx, skill) in peer.skills.iter().enumerate() {
                let spread = if skill_count <= 1 {
                    0.0
                } else {
                    ((s_idx as f64) - (skill_count as f64 - 1.0) / 2.0) * spread_step
                };
                let s_angle = angle + spread;
                let sx = (px + skill_r * s_angle.cos()).round();
                let sy = (py + skill_r * s_angle.sin()).round();
                let pill_w = ((skill.skill_id.chars().count() as f64) * 6.8 + 24.0).max(76.0);
                let pill_half_w = pill_w / 2.0;

                min_x = min_x.min(sx - pill_half_w);
                max_x = max_x.max(sx + pill_half_w);
                min_y = min_y.min(sy - 13.0);
                max_y = max_y.max(sy + 13.0);

                let s_cls = match skill.mode {
                    SkillMode::Live => "svg-node-live",
                    SkillMode::OnDemand => "svg-node-ondemand",
                };
                let s_node_id = format!("skill:{}:{}", peer.peer_id, skill.skill_id);
                let s_node_esc = escape_html(&s_node_id);
                let s_label = escape_html(&skill.skill_id);

                let _ = writeln!(
                    svg_edges,
                    r#"<line class="svg-edge" x1="{px}" y1="{py}" x2="{sx}" y2="{sy}" stroke="var(--border)" stroke-dasharray="3 3" stroke-width="1.2" />"#
                );
                let _ = writeln!(
                    svg_nodes,
                    r#"<g class="svg-node {s_cls}" role="button" tabindex="0" aria-label="Inspect skill {s_label} on {pid_esc}" data-node-inspect="{s_node_esc}" transform="translate({sx},{sy})">
  <rect x="-{pill_half_w:.1}" y="-13" width="{pill_w:.1}" height="26" rx="13" fill="var(--surface-inset)" stroke="var(--border-strong)" stroke-width="1.2"></rect>
  <text text-anchor="middle" dy="4" fill="var(--text-muted)" font-size="10">{s_label}</text>
</g>"#
                );
                let _ = writeln!(
                    templates,
                    r#"<template data-node-template="{s_node_esc}">{}</template>"#,
                    render_inspect_inner(state, &s_node_id)
                );
            }
        }
    }

    let pad_x = 34.0_f64;
    let pad_y = 32.0_f64;
    let content_w = (max_x - min_x) + pad_x * 2.0;
    let content_h = (max_y - min_y) + pad_y * 2.0;
    let vb_w = content_w.ceil().max(480.0);
    let vb_h = content_h.ceil().max(280.0);
    let vb_x = (min_x - pad_x - (vb_w - content_w) / 2.0).floor() as i32;
    let vb_y = (min_y - pad_y - (vb_h - content_h) / 2.0).floor() as i32;
    let vb_w_i = vb_w as i32;
    let vb_h_i = vb_h as i32;

    let default_inspector = render_inspect_inner(state, "hub");
    let empty_note = if count == 0 {
        r#"<div class="empty-state">No peers currently connected to this hub.</div>"#
    } else {
        ""
    };

    format!(
        r#"<div class="topo-grid">
  <div class="topo-canvas">
    <svg viewBox="{vb_x} {vb_y} {vb_w_i} {vb_h_i}" width="100%" height="420" role="img" aria-label="Mesh Topology">
      {svg_edges}
      {svg_nodes}
    </svg>
    {empty_note}
  </div>
  <aside class="inspector-drawer">
    {default_inspector}
  </aside>
  {templates}
</div>"#
    )
}

/// Renders the `.inspector-drawer` HTML for `GET /ui/partials/inspect?id=<node_id>`.
pub fn render_inspect_drawer(state: &TrackerState, node_id: &str) -> String {
    format!(
        r#"<div class="inspector-drawer">{}</div>"#,
        render_inspect_inner(state, node_id)
    )
}

fn render_inspect_inner(state: &TrackerState, node_id: &str) -> String {
    let trimmed = node_id.trim();
    if trimmed.is_empty() || trimmed == "hub" {
        let hub_id = escape_html(&state.hub_id);
        let peer_count = state.peers.len();
        let crl_seq = state.crl_store.current_sequence();
        let uptime = state.started_at.elapsed().as_secs();
        let cmd = format!("agent-mesh tracker status --hub {hub_id}");
        return format!(
            r#"<div class="inspector-section">
  <div class="inspector-label">Hub Control Plane</div>
  <h3 style="margin:4px 0;">{hub_id}</h3>
  <div class="chip-list">
    <span class="badge badge-ok">mTLS Active</span>
    <span class="badge badge-blind">Prompt-Blind</span>
  </div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Cluster Summary</div>
  <div>Connected peers: <strong>{peer_count}</strong></div>
  <div>CRL sequence: <strong>#{crl_seq}</strong></div>
  <div>Uptime: <strong>{uptime}s</strong></div>
</div>
<div class="inspector-section">
  <div class="inspector-label">CLI</div>
  <div class="cli-snippet"><code>{cmd}</code><button type="button" class="copy-btn" data-copy="{cmd}">Copy</button></div>
</div>"#
        );
    }

    if let Some(rest) = trimmed.strip_prefix("skill:") {
        if let Some((peer_id, skill_id)) = rest.split_once(':') {
            if let Some(peer) = state.peers.get(peer_id) {
                if let Some(skill) = peer.card.skills.iter().find(|s| s.skill_id == skill_id) {
                    return render_skill_inspector(&peer.card, skill);
                }
            }
        }
    }

    let peer_key = trimmed.strip_prefix("peer:").unwrap_or(trimmed);
    if let Some(peer) = state.peers.get(peer_key) {
        return render_peer_inspector(&peer.card);
    }

    format!(
        r#"<div class="empty-state">Node <code>{}</code> is not currently connected.</div>"#,
        escape_html(trimmed)
    )
}

fn render_peer_inspector(card: &PeerCard) -> String {
    let pid = escape_html(&card.peer_id);
    let endpoint = escape_html(&card.endpoint);
    let status_badge = match card.status {
        PeerStatus::Idle => r#"<span class="badge badge-idle">idle</span>"#,
        PeerStatus::Busy => r#"<span class="badge badge-busy">busy</span>"#,
        PeerStatus::Draining => r#"<span class="badge badge-err">draining</span>"#,
    };
    let pct = if card.max_concurrency == 0 {
        0
    } else {
        ((card.active_tasks as f64 / card.max_concurrency as f64) * 100.0)
            .round()
            .min(100.0) as u32
    };

    let tags_html = if card.tags.is_empty() {
        r#"<span style="color:var(--text-dim);">none</span>"#.to_string()
    } else {
        card.tags
            .iter()
            .map(|t| format!(r#"<span class="chip">{}</span>"#, escape_html(t)))
            .collect::<Vec<_>>()
            .join("")
    };

    let skills_html = if card.skills.is_empty() {
        r#"<span style="color:var(--text-dim);">no skills advertised</span>"#.to_string()
    } else {
        card.skills
            .iter()
            .map(|s| {
                let s_id = escape_html(&s.skill_id);
                let node_ref = escape_html(&format!("skill:{}:{}", card.peer_id, s.skill_id));
                let mode_badge = match s.mode {
                    SkillMode::Live => r#"<span class="badge badge-live">live</span>"#,
                    SkillMode::OnDemand => r#"<span class="badge badge-ondemand">on-demand</span>"#,
                };
                format!(
                    r#"<button type="button" class="chip chip-link" data-node-inspect="{node_ref}">{s_id} {mode_badge}</button>"#
                )
            })
            .collect::<Vec<_>>()
            .join("")
    };

    let first_skill = card
        .skills
        .first()
        .map(|s| s.skill_id.as_str())
        .unwrap_or("<skill>");
    let snippet = escape_html(&format!(
        "agent-mesh delegate --peer {} --skill {} --prompt \"...\"",
        card.peer_id, first_skill
    ));

    format!(
        r#"<div class="inspector-section">
  <div class="inspector-label">Peer</div>
  <h3 style="margin:4px 0;">{pid}</h3>
  <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;">
    {status_badge}
    <span class="mono" style="font-size:0.78rem;color:var(--text-muted);">{endpoint}</span>
  </div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Load ({active}/{max})</div>
  <div class="load-bar"><div class="load-bar-fill" style="width:{pct}%;"></div></div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Tags</div>
  <div class="chip-list">{tags_html}</div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Skills</div>
  <div class="chip-list">{skills_html}</div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Delegate Snippet</div>
  <div class="cli-snippet"><code>{snippet}</code><button type="button" class="copy-btn" data-copy="{snippet}">Copy</button></div>
</div>"#,
        active = card.active_tasks,
        max = card.max_concurrency,
    )
}

fn render_skill_inspector(card: &PeerCard, skill: &mesh_core::SkillDeclaration) -> String {
    let pid = escape_html(&card.peer_id);
    let sid = escape_html(&skill.skill_id);
    let desc = escape_html(&skill.description);
    let driver = escape_html(&skill.driver_type);
    let mode_badge = match skill.mode {
        SkillMode::Live => r#"<span class="badge badge-live">live</span>"#,
        SkillMode::OnDemand => r#"<span class="badge badge-ondemand">on-demand</span>"#,
    };
    let agent_row = match &skill.agent_id {
        Some(aid) if aid != &skill.skill_id => format!(
            r#"<div>Agent ID: <code class="mono">{}</code></div>"#,
            escape_html(aid)
        ),
        _ => String::new(),
    };
    let tags_html = if card.tags.is_empty() {
        r#"<span style="color:var(--text-dim);">none</span>"#.to_string()
    } else {
        card.tags
            .iter()
            .map(|t| format!(r#"<span class="chip">{}</span>"#, escape_html(t)))
            .collect::<Vec<_>>()
            .join("")
    };
    let snippet = escape_html(&format!(
        "agent-mesh delegate --skill {} --peer {} --prompt \"...\"",
        skill.skill_id, card.peer_id
    ));
    let peer_node = escape_html(&format!("peer:{}", card.peer_id));

    format!(
        r#"<div class="inspector-section">
  <div class="inspector-label">Skill / Agent</div>
  <h3 style="margin:4px 0;">{sid}</h3>
  <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;">
    {mode_badge}
    <span class="chip">driver: {driver}</span>
    <button type="button" class="chip chip-link" data-node-inspect="{peer_node}">peer: {pid} &rarr;</button>
  </div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Description</div>
  <div style="color:var(--text-muted);">{desc}</div>
  {agent_row}
  <div>Timeout: <strong>{}s</strong></div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Peer Tags</div>
  <div class="chip-list">{tags_html}</div>
</div>
<div class="inspector-section">
  <div class="inspector-label">Delegate Snippet</div>
  <div class="cli-snippet"><code>{snippet}</code><button type="button" class="copy-btn" data-copy="{snippet}">Copy</button></div>
</div>"#,
        skill.timeout_secs
    )
}

/// Renders the `.split-feed` (Traces + Control Events) HTML fragment for SSE `feed` swaps.
pub fn render_feed(state: &TrackerState) -> String {
    let events = state.recent_ui_events();

    // Group TaskTelemetryEvent by trace_id (latest event per trace_id, keeping insertion order)
    let mut traces: BTreeMap<String, Vec<TaskTelemetryEvent>> = BTreeMap::new();
    for ev in &events {
        if let UiEvent::TaskEvent(te) = ev {
            traces
                .entry(te.trace_id.clone())
                .or_default()
                .push(te.clone());
        }
    }

    let mut trace_cards = String::new();
    let mut trace_entries: Vec<(String, Vec<TaskTelemetryEvent>)> = traces.into_iter().collect();
    trace_entries.sort_by(|a, b| {
        let ta = a.1.last().map(|e| e.timestamp);
        let tb = b.1.last().map(|e| e.timestamp);
        tb.cmp(&ta)
    });

    for (trace_id, hops) in trace_entries {
        if let Some(latest) = hops.last() {
            let tid_esc = escape_html(&trace_id);
            let skill_esc = escape_html(&latest.skill_id);
            let caller_esc = escape_html(&latest.caller_peer_id);
            let target_esc = escape_html(&latest.target_peer_id);
            let target_node = escape_html(&format!("peer:{}", latest.target_peer_id));
            let state_badge = task_state_badge(latest.state);
            let mode_badge = match latest.mode {
                SkillMode::Live => r#"<span class="badge badge-live">live</span>"#,
                SkillMode::OnDemand => r#"<span class="badge badge-ondemand">on-demand</span>"#,
            };
            let dur = latest
                .duration_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "—".to_string());
            let ts = format_ts(latest.timestamp);

            let mut hop_pills = String::new();
            if latest.call_chain.is_empty() {
                let _ = write!(
                    hop_pills,
                    r#"<span class="hop-pill">{caller_esc}</span><span class="hop-pill" data-node-inspect="{target_node}" style="cursor:pointer;">{target_esc}</span>"#
                );
            } else {
                for hop in &latest.call_chain {
                    let hop_esc = escape_html(hop);
                    let peer_part = hop.split('/').nth(1).unwrap_or(hop.as_str());
                    let hop_node = escape_html(&format!("peer:{peer_part}"));
                    let _ = write!(
                        hop_pills,
                        r#"<span class="hop-pill" data-node-inspect="{hop_node}" style="cursor:pointer;">{hop_esc}</span>"#
                    );
                }
            }

            let filter_text = escape_html(&format!(
                "{trace_id} {} {} {} {:?}",
                latest.skill_id, latest.caller_peer_id, latest.target_peer_id, latest.state
            ));

            let _ = writeln!(
                trace_cards,
                r#"<article class="trace-card" data-filter-text="{filter_text}">
  <div class="trace-header">
    <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;">
      <strong class="mono">{skill_esc}</strong>
      {state_badge}
      {mode_badge}
      <span class="badge badge-blind">prompt-blind</span>
    </div>
    <span class="mono" style="color:var(--text-dim);font-size:0.76rem;">{ts} · {dur}</span>
  </div>
  <div class="hop-chain">{hop_pills}</div>
  <div class="mono" style="font-size:0.74rem;color:var(--text-dim);">trace: {tid_esc}</div>
</article>"#
            );
        }
    }

    if trace_cards.is_empty() {
        trace_cards
            .push_str(r#"<div class="empty-state">No task telemetry traces recorded yet.</div>"#);
    }

    let mut event_rows = String::new();
    for ev in events.iter().rev() {
        event_rows.push_str(&render_event_row(ev));
    }
    if event_rows.is_empty() {
        event_rows
            .push_str(r#"<div class="empty-state">No control-plane events recorded yet.</div>"#);
    }

    format!(
        r#"<div class="split-feed">
  <section class="panel">
    <div class="panel-header"><span>Task Traces</span></div>
    <div class="panel-body trace-list" data-filter-container>
      {trace_cards}
      <div class="empty-state" data-filter-empty style="display:none;">No matching task traces.</div>
    </div>
  </section>
  <section class="panel">
    <div class="panel-header"><span>Control &amp; Telemetry Events</span></div>
    <div class="panel-body event-list" data-filter-container>
      {event_rows}
      <div class="empty-state" data-filter-empty style="display:none;">No matching control or telemetry events.</div>
    </div>
  </section>
</div>"#
    )
}

fn render_event_row(ev: &UiEvent) -> String {
    match ev {
        UiEvent::PeerRegistered {
            timestamp,
            peer_id,
            endpoint,
            skill_count,
        } => {
            let pid = escape_html(peer_id);
            let ep = escape_html(endpoint);
            let node = escape_html(&format!("peer:{peer_id}"));
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("registered {peer_id} {endpoint}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    <span class="badge badge-ok">REGISTER</span>
    <strong data-node-inspect="{node}" style="cursor:pointer;">{pid}</strong>
    <span class="mono" style="color:var(--text-muted);">{ep} ({skill_count} skills)</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::PeerSkillsUpdated {
            timestamp,
            peer_id,
            skill_count,
        } => {
            let pid = escape_html(peer_id);
            let node = escape_html(&format!("peer:{peer_id}"));
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("skills updated {peer_id}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    <span class="badge badge-ondemand">SKILLS</span>
    <strong data-node-inspect="{node}" style="cursor:pointer;">{pid}</strong>
    <span style="color:var(--text-muted);">{skill_count} skills advertised</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::PeerDisconnected {
            timestamp,
            peer_id,
            evicted,
        } => {
            let pid = escape_html(peer_id);
            let badge = if *evicted {
                r#"<span class="badge badge-err">EVICTED</span>"#
            } else {
                r#"<span class="badge badge-warn">DISCONNECT</span>"#
            };
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("disconnect {peer_id}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    {badge}
    <strong>{pid}</strong>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::PeerLoadUpdated {
            timestamp,
            peer_id,
            active_tasks,
            max_concurrency,
            status,
        } => {
            let pid = escape_html(peer_id);
            let node = escape_html(&format!("peer:{peer_id}"));
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("load {peer_id} {status:?}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    <span class="badge badge-idle">LOAD</span>
    <strong data-node-inspect="{node}" style="cursor:pointer;">{pid}</strong>
    <span class="mono" style="color:var(--text-muted);">{active_tasks}/{max_concurrency} ({status:?})</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::DiscoverQuery {
            timestamp,
            caller_id,
            skill,
            matched,
        } => {
            let cid = escape_html(caller_id);
            let sk = skill
                .as_deref()
                .map(escape_html)
                .unwrap_or_else(|| "*".to_string());
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("discover {caller_id} {sk}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    <span class="badge badge-ondemand">DISCOVER</span>
    <strong>{cid}</strong>
    <span class="mono" style="color:var(--text-muted);">skill={sk} ({matched} matched)</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::CrlUpdated {
            timestamp,
            caller_id,
            sequence,
        } => {
            let cid = escape_html(caller_id);
            let ts = format_ts(*timestamp);
            let filter = escape_html(&format!("crl {caller_id} {sequence}"));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    <span class="badge badge-warn">CRL</span>
    <strong>#{sequence}</strong>
    <span style="color:var(--text-muted);">by {cid}</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
        UiEvent::TaskEvent(te) => {
            let caller = escape_html(&te.caller_peer_id);
            let target = escape_html(&te.target_peer_id);
            let skill = escape_html(&te.skill_id);
            let node = escape_html(&format!("peer:{}", te.target_peer_id));
            let badge = task_state_badge(te.state);
            let ts = format_ts(te.timestamp);
            let filter = escape_html(&format!(
                "task {} {} {} {} {:?}",
                te.task_id, te.skill_id, te.caller_peer_id, te.target_peer_id, te.state
            ));
            format!(
                r#"<div class="event-row" data-filter-text="{filter}">
  <div class="event-row-main">
    {badge}
    <span class="badge badge-blind">blind</span>
    <span class="mono">{caller} &rarr; <strong data-node-inspect="{node}" style="cursor:pointer;">{target}</strong></span>
    <span class="mono" style="color:var(--text-muted);">{skill}</span>
  </div>
  <div class="event-row-meta">{ts}</div>
</div>"#
            )
        }
    }
}

/// Renders the Playground tab HTML.
pub fn render_playground(state: &TrackerState) -> String {
    if state.ui_caller_identity.is_none() {
        let cmd = "agent-mesh tracker serve --ui-caller-identity <caller.toml>";
        return format!(
            r#"<div class="panel" style="max-width:680px;">
  <div class="panel-header">
    <span>Playground (Read-Only)</span>
    <span class="badge badge-warn">read-only</span>
  </div>
  <div class="panel-body" style="display:flex;flex-direction:column;gap:12px;">
    <p style="color:var(--text-muted);margin:0;">
      Live task delegation from the Hub UI requires an explicit caller mTLS identity bundle.
      Restart the tracker with the flag below to enable interactive task delegation:
    </p>
    <div class="cli-snippet"><code>{cmd}</code><button type="button" class="copy-btn" data-copy="{cmd}">Copy</button></div>
  </div>
</div>"#
        );
    }

    let mut skills: Vec<String> = state
        .peers
        .iter()
        .flat_map(|e| {
            e.value()
                .card
                .skills
                .iter()
                .map(|s| s.skill_id.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    skills.sort();
    skills.dedup();

    let datalist_opts = skills
        .iter()
        .map(|s| format!(r#"<option value="{}">"#, escape_html(s)))
        .collect::<Vec<_>>()
        .join("");

    format!(
        r##"<div class="playground-grid">
  <form class="playground-form" hx-post="/ui/playground/delegate" hx-target="#playground-result" hx-swap="innerHTML">
    <h3 style="margin:0;">Delegate Task</h3>
    <label style="display:flex;flex-direction:column;gap:4px;">
      <span class="inspector-label">Skill ID</span>
      <input type="text" name="skill" list="playground-skills" required placeholder="e.g. code-review"
        style="padding:8px 10px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface-inset);color:var(--text);font-family:var(--font-mono);">
      <datalist id="playground-skills">{datalist_opts}</datalist>
    </label>
    <label style="display:flex;flex-direction:column;gap:4px;">
      <span class="inspector-label">Target Peer (optional)</span>
      <input type="text" name="peer_id" placeholder="auto-select idle peer"
        style="padding:8px 10px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface-inset);color:var(--text);font-family:var(--font-mono);">
    </label>
    <label style="display:flex;flex-direction:column;gap:4px;">
      <span class="inspector-label">Prompt</span>
      <textarea name="prompt" rows="5" required placeholder="Enter task prompt (sent directly to peer over mTLS; never stored in TrackerState)..."
        style="padding:8px 10px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface-inset);color:var(--text);resize:vertical;"></textarea>
    </label>
    <button type="submit" class="btn btn-primary">Run Delegation</button>
  </form>
  <div id="playground-result" class="playground-result">
    <div class="empty-state">Submit a task to dial a peer directly over mTLS <code>ws-v1</code>.</div>
  </div>
</div>"##
    )
}

/// Renders a `.playground-result` inner HTML fragment for `COMPLETED` / `FAILED` / `CANCELLED` / errors.
pub fn render_playground_terminal(
    peer_id: &str,
    task_id: &str,
    state_label: &str,
    badge_class: &str,
    body_text: &str,
) -> String {
    let pid = escape_html(peer_id);
    let tid = escape_html(task_id);
    let lbl = escape_html(state_label);
    let body = escape_html(body_text);

    format!(
        r#"<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
  <div style="display:flex;align-items:center;gap:8px;">
    <span class="badge {badge_class}">{lbl}</span>
    <strong class="mono">{pid}</strong>
  </div>
  <span class="mono" style="font-size:0.76rem;color:var(--text-dim);">task: {tid}</span>
</div>
<pre style="margin:0;padding:12px;border-radius:var(--radius-sm);background:var(--surface-inset);border:1px solid var(--border);overflow-x:auto;white-space:pre-wrap;">{body}</pre>"#
    )
}

/// Renders an inline `INPUT_REQUIRED` reply form inside `#playground-result`.
pub fn render_playground_input_required(peer_id: &str, task_id: &str, question: &str) -> String {
    let pid = escape_html(peer_id);
    let tid = escape_html(task_id);
    let q = escape_html(question);

    format!(
        r##"<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
  <div style="display:flex;align-items:center;gap:8px;">
    <span class="badge badge-warn">INPUT_REQUIRED</span>
    <strong class="mono">{pid}</strong>
  </div>
  <span class="mono" style="font-size:0.76rem;color:var(--text-dim);">task: {tid}</span>
</div>
<div style="padding:10px 12px;border-radius:var(--radius-sm);background:var(--surface-inset);border:1px solid var(--border);">
  <div class="inspector-label">Question from Peer</div>
  <div style="margin-top:4px;white-space:pre-wrap;">{q}</div>
</div>
<form hx-post="/ui/playground/reply" hx-target="#playground-result" hx-swap="innerHTML" style="display:flex;flex-direction:column;gap:8px;">
  <input type="hidden" name="peer_id" value="{pid}">
  <input type="hidden" name="task_id" value="{tid}">
  <textarea name="answer" rows="3" required placeholder="Type your reply..."
    style="padding:8px 10px;border-radius:var(--radius-sm);border:1px solid var(--border-strong);background:var(--surface-inset);color:var(--text);"></textarea>
  <div style="display:flex;gap:8px;">
    <button type="submit" class="btn btn-primary">Send Reply</button>
  </div>
</form>
<form hx-post="/ui/playground/cancel" hx-target="#playground-result" hx-swap="innerHTML">
  <input type="hidden" name="peer_id" value="{pid}">
  <input type="hidden" name="task_id" value="{tid}">
  <button type="submit" class="btn btn-danger">Cancel Task</button>
</form>"##
    )
}

fn task_state_badge(state: TaskState) -> &'static str {
    match state {
        TaskState::Submitted | TaskState::Working => {
            r#"<span class="badge badge-ondemand">WORKING</span>"#
        }
        TaskState::InputRequired => r#"<span class="badge badge-warn">INPUT_REQUIRED</span>"#,
        TaskState::Completed => r#"<span class="badge badge-ok">COMPLETED</span>"#,
        TaskState::Failed => r#"<span class="badge badge-err">FAILED</span>"#,
        TaskState::Cancelled => r#"<span class="badge badge-warn">CANCELLED</span>"#,
        TaskState::RejectedBusy => r#"<span class="badge badge-err">REJECTED_BUSY</span>"#,
    }
}

fn format_ts(ts: DateTime<Utc>) -> String {
    ts.format("%H:%M:%S UTC").to_string()
}
