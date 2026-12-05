# Hub UI Asset Contract (`crates/mesh-tracker/ui/`)

Static assets embedded via `include_str!`:
- `vendor/htmx.min.js` (htmx 2.0.4), `vendor/sse.js` (htmx-ext-sse 2.2.2)
- `styles.css`, `app.js`

## CSS Classes
- **Auth**: `.login-shell`, `.login-card`
- **Header / KPIs**: `.app-shell`, `.topbar`, `.brand`, `.brand-sub`, `.topbar-actions`, `.kpi-strip`, `.kpi-pill`, `.live-dot`
- **Buttons**: `.btn`, `.btn-ghost`, `.btn-primary`, `.btn-danger`
- **Tabs**: `.tabs`, `.tab-btn` (`.active`), `.tab-panel` (`.active`)
- **Topology**: `.topo-grid`, `.topo-canvas`, `.inspector-drawer`, `.inspector-section`, `.inspector-label`, `.load-bar`, `.load-bar-fill`, `.chip-list`, `.chip`
- **SVG**: `.svg-node`, `.svg-node-hub`, `.svg-node-peer`, `.svg-node-live`, `.svg-node-ondemand`, `.svg-node.is-selected`, `.svg-edge`, `.svg-edge-active`
- **Traces & Events**: `.split-feed`, `.trace-list`, `.trace-card`, `.trace-header`, `.hop-chain`, `.hop-pill`, `.event-list`, `.event-row`, `.event-row-main`, `.event-row-meta`
- **Badges**: `.badge`, `.badge-live`, `.badge-ondemand`, `.badge-idle`, `.badge-busy`, `.badge-ok`, `.badge-warn`, `.badge-err`, `.badge-blind`
- **Playground & Copy**: `.playground-grid`, `.playground-form`, `.playground-result`, `.cli-snippet`, `.copy-btn` (`.copied`)

## JS `data-*` Hooks (`app.js`)
- `[data-theme-toggle]`: toggles `document.documentElement.dataset.theme` (`"dark"` / `"light"`, persisted in `localStorage["agent-mesh-theme"]`).
- `[data-tab-target="<id>"]` & `.tab-panel[data-tab-panel="<id>"]`: switches active tab; preserved across `htmx:afterSwap` without disturbing root `sse-connect`.
- `[data-node-inspect="<node_id>"]`: highlights `.is-selected` and renders matching `template[data-node-template="<node_id>"]` into `.inspector-drawer`, or falls back to `GET /ui/partials/inspect?id=<node_id>` via `htmx.ajax`.
- `.copy-btn[data-copy="<text>"]`: copies text to clipboard and flashes `"Copied!"`.
- `[data-filter-input]` & `[data-filter-text="<searchable>"]`: filters rows client-side and preserves filter value across `htmx:afterSwap`.
