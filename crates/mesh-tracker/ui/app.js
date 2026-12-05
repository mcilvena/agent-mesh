(function () {
  "use strict";

  var THEME_KEY = "agent-mesh-theme";
  var state = {
    activeTab: "topology",
    selectedNodeId: null,
    filterText: ""
  };

  function applyTheme(theme) {
    if (theme === "light" || theme === "dark") {
      document.documentElement.dataset.theme = theme;
    }
  }

  function initTheme() {
    var saved = localStorage.getItem(THEME_KEY);
    applyTheme(saved === "light" ? "light" : "dark");
  }

  function setActiveTab(tabId) {
    if (!tabId) return;
    state.activeTab = tabId;
    document.querySelectorAll("[data-tab-target]").forEach(function (btn) {
      btn.classList.toggle("active", btn.dataset.tabTarget === tabId);
    });
    document.querySelectorAll(".tab-panel[data-tab-panel]").forEach(function (panel) {
      panel.classList.toggle("active", panel.dataset.tabPanel === tabId);
    });
  }

  function applyFilter(query) {
    var q = (query || "").trim().toLowerCase();
    document.querySelectorAll("[data-filter-text]").forEach(function (row) {
      var hay = (row.dataset.filterText || row.textContent || "").toLowerCase();
      row.style.display = !q || hay.indexOf(q) !== -1 ? "" : "none";
    });
  }

  function highlightSelectedNode() {
    document.querySelectorAll("[data-node-inspect]").forEach(function (node) {
      node.classList.toggle("is-selected", node.dataset.nodeInspect === state.selectedNodeId);
    });
  }

  function inspectNode(nodeId) {
    if (!nodeId) return;
    state.selectedNodeId = nodeId;
    highlightSelectedNode();

    var drawer = document.querySelector(".inspector-drawer");
    if (!drawer) return;

    var tpl = document.querySelector('template[data-node-template="' + CSS.escape(nodeId) + '"]');
    if (tpl && tpl.content) {
      drawer.replaceChildren(tpl.content.cloneNode(true));
      return;
    }

    if (window.htmx) {
      window.htmx.ajax("GET", "/ui/partials/inspect?id=" + encodeURIComponent(nodeId), {
        target: drawer,
        swap: "innerHTML"
      });
    }
  }

  document.addEventListener("click", function (e) {
    var themeBtn = e.target.closest("[data-theme-toggle]");
    if (themeBtn) {
      var next = document.documentElement.dataset.theme === "light" ? "dark" : "light";
      applyTheme(next);
      localStorage.setItem(THEME_KEY, next);
      return;
    }

    var tabBtn = e.target.closest("[data-tab-target]");
    if (tabBtn) {
      setActiveTab(tabBtn.dataset.tabTarget);
      return;
    }

    var nodeEl = e.target.closest("[data-node-inspect]");
    if (nodeEl) {
      inspectNode(nodeEl.dataset.nodeInspect);
      return;
    }

    var copyBtn = e.target.closest(".copy-btn[data-copy]");
    if (copyBtn && navigator.clipboard) {
      var original = copyBtn.textContent;
      navigator.clipboard.writeText(copyBtn.dataset.copy).then(function () {
        copyBtn.textContent = "Copied!";
        copyBtn.classList.add("copied");
        setTimeout(function () {
          copyBtn.textContent = original;
          copyBtn.classList.remove("copied");
        }, 1400);
      });
    }
  });

  document.addEventListener("input", function (e) {
    var input = e.target.closest("[data-filter-input]");
    if (input) {
      state.filterText = input.value;
      applyFilter(state.filterText);
    }
  });

  document.addEventListener("htmx:afterSwap", function () {
    setActiveTab(state.activeTab);
    highlightSelectedNode();
    var filterInput = document.querySelector("[data-filter-input]");
    if (filterInput && filterInput.value !== state.filterText) {
      filterInput.value = state.filterText;
    }
    applyFilter(state.filterText);
  });

  initTheme();
  var initialBtn = document.querySelector(".tab-btn.active[data-tab-target]");
  if (initialBtn) state.activeTab = initialBtn.dataset.tabTarget;
})();
