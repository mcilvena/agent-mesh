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
      document.querySelectorAll("[data-theme-toggle]").forEach(function (btn) {
        btn.textContent = theme === "light" ? "Dark Mode" : "Light Mode";
      });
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
      var isActive = btn.dataset.tabTarget === tabId;
      btn.classList.toggle("active", isActive);
      if (btn.hasAttribute("aria-selected")) {
        btn.setAttribute("aria-selected", isActive ? "true" : "false");
      }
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
    document.querySelectorAll("[data-filter-container]").forEach(function (container) {
      var emptyEl = container.querySelector("[data-filter-empty]");
      if (!emptyEl) return;
      var rows = container.querySelectorAll("[data-filter-text]");
      if (!q || rows.length === 0) {
        emptyEl.style.display = "none";
        return;
      }
      var anyVisible = false;
      rows.forEach(function (r) {
        if (r.style.display !== "none") anyVisible = true;
      });
      emptyEl.style.display = anyVisible ? "none" : "block";
    });
  }

  function highlightSelectedNode() {
    document.querySelectorAll("[data-node-inspect]").forEach(function (node) {
      node.classList.toggle("is-selected", node.dataset.nodeInspect === state.selectedNodeId);
    });
  }

  function inspectNode(nodeId, switchToTopology) {
    if (!nodeId) return;
    state.selectedNodeId = nodeId;
    if (switchToTopology && state.activeTab !== "topology") {
      setActiveTab("topology");
    }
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
      inspectNode(nodeEl.dataset.nodeInspect, true);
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

  document.addEventListener("keydown", function (e) {
    if (e.key !== "Enter" && e.key !== " ") return;
    var nodeEl = e.target.closest("[data-node-inspect]");
    if (nodeEl) {
      e.preventDefault();
      inspectNode(nodeEl.dataset.nodeInspect, true);
    }
  });

  document.addEventListener("input", function (e) {
    var input = e.target.closest("[data-filter-input]");
    if (input) {
      state.filterText = input.value;
      applyFilter(state.filterText);
    }
  });

  document.addEventListener("htmx:afterSwap", function (e) {
    setActiveTab(state.activeTab);
    if (
      state.selectedNodeId &&
      e.detail &&
      e.detail.target &&
      e.detail.target.id === "topology-panel"
    ) {
      inspectNode(state.selectedNodeId, false);
    } else {
      highlightSelectedNode();
    }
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
