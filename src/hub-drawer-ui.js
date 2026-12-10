(() => {
  "use strict";

  window.__t3HubDrawerEmbedded = true;
  const previous = window.__t3SidecarHub, previousOptions = previous?.options || {};
  let restored = previous?.snapshot?.() || null;
  try { previous?.destroy?.(); } catch {}

  window.__t3MountSidecarHub = function mountSidecarHub(opts = {}) {
    const existing = window.__t3SidecarHub;
    if (existing) { restored = existing.snapshot?.() || restored; try { existing.destroy?.(); } catch {} }
    const initial = restored; restored = null;
    const disposers = [], timers = new Set(), pending = new Set();
    let disposed = false, imeComposing = false, routeTimer = null, toastTimer = null, updateBgTimer = null, updateTimer = null, avoidTimer = null, observer = null;
    let anchorResize = null, observedComposerSurface = null, updateFrame = 0, popoverFrame = 0, lastUpdateAt = 0;
    let cachedTitleAnchor = null, cachedComposerShell = null, cachedComposerSurface = null, cachedNativePillRow = null, matchedFloatingPill = null, hudComposerPopoverOpen = false;
    let root, drawer, content, planDock, planHandle, runtimePill, titleControls, titleSlot, updateHandle, settingsPanel, artifactDock, style, liveBoard, occlusionBoardRect = null;
    let boardTimer = null, boardLoading = false, boardVersion = 0, boardScopeVersion = 0, artifactDockSig = "", planPillSig = "", planPopoverSig = "", runtimePillSig = "", runtimeTimer = null, taskRuntime = null;
    let dockDrag = null, dockSuppressClickUntil = 0, resizeDrag = null, lastComposer = null, boardSignature = "", focusReturn = null;
    const savedDockTop = Number(storageGet("t3-hub-artifact-dock-top-v1"));
    let artifactDockTopPct = Number.isFinite(savedDockTop) && savedDockTop >= 8 && savedDockTop <= 92 ? savedDockTop : 44;
    let requestVersion = 0, contextVersion = 0, hudUpdateConfigVersion = 0, hudUpdateConfigLoading = null, autoHotUpdateChecking = false;
    let lastRoute = "", lastBoardRoute = "", cachedRouter = null, unsubscribeRouter = null, routerProbeAt = 0, contextLoading = true;
    const tabAliases = { skills: "memory", mcp: "memory", plugins: "memory", hooks: "memory", subagents: "memory", settings: "memory", agents: "memory", board: "memory" };
    const storedTab = initial?.tab || storageGet("t3-hub-tab") || "memory";
    const normalizedTab = tabAliases[storedTab] || storedTab;
    const cache = { board: null, providerResources: null, guardian: null, hubPlugins: null }, errors = {}, drafts = initial?.drafts || {};
    const officialTelemetry = { status: null, busy: false, error: "" };
    const state = {
      open: initial?.open ?? false, tab: normalizedTab, width: Number(initial?.width || storageGet("t3-hub-width")) || 880,
      planOpen: false, planPinned: false, planHovering: false, planActivationPointerType: "",
      artifactDockEnabled: storageGet("t3-hub-artifact-dock-v1") !== "false", artifactDockOpen: false, artifactMenuIndex: null, artifactApps: {}, artifactMenuLoading: false, dockPreview: null,
      hubSettingsOpen: false, hubSettingsTab: "general", providerResProvider: "codex", providerResKind: "mcp", providerResQuery: "", providerResLoading: false,
      guardianLoading: false, guardianUpdating: false, skillSyncAllProviders: storageGet("t3-hub-skill-sync-all-v1") === "true",
      hubPluginsLoading: false, hubPluginInstallInput: "", hubPluginSearchQuery: "", hubPluginBusyId: "", pluginHighlightId: "", pluginLoadErrors: {},
      lang: "zh", theme: storageGet("t3-hub-theme") || "white", dark: false, context: null, connected: false, threadId: null, contextError: "", projectRoot: null, refreshing: false,
      hudUpdateStatus: "idle", hudUpdateBusy: false, hudUpdateBusyKind: "", hudUpdateVersion: "", hudUpdateAvailableVersion: "",
      hudUpdateReleaseUrl: "", hudUpdateErrorCode: "", hudUpdateFailedAction: "", hudUpdateCheckedAt: 0,
      autoHotUpdate: true, autoHotUpdateLoaded: false, autoHotUpdateSaving: false, autoAttemptedVersion: "",
    };
    if (storedTab !== state.tab) storageSet("t3-hub-tab", state.tab);

    const pluginFactories = new Map(), mountedPlugins = new Map(), drawerApps = new Map(), settingsTabs = new Map(), pluginActionHandlers = [], pluginEvents = new Map();

    async function hubRpc(action, payload = {}) {
      if (typeof opts?.hubRpc === "function") return opts.hubRpc(action, payload);
      if (typeof window.__t3HubRpc === "function") return window.__t3HubRpc(action, payload);
      if (typeof window.__t3HudBridge?.getGitGraph === "function") return window.__t3HudBridge.getGitGraph("__HUB_RPC__", action, payload);
      throw new Error(tr("Hub 连接暂不可用", "Hub connection is unavailable"));
    }
    async function request(action, payload = {}) {
      const result = await hubRpc(action, payload);
      if (result?.ok === false || result?.success === false) {
        const error = new Error(result.error?.message || result.error || result.message || tr("操作未完成", "The action could not be completed"));
        error.code = result.error?.code || result.code;
        throw error;
      }
      return result?.data ?? result?.result ?? result ?? {};
    }
    function storageGet(key) { try { return localStorage.getItem(key); } catch { return null; } }
    function storageSet(key, value) { try { localStorage.setItem(key, String(value)); } catch {} }
    function tr(zh, en) { return state.lang === "en" ? en : zh; }
    function esc(value) { return String(value ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])); }
    function escIdentity(value) { return esc(String(value ?? "").trim()); }
    function items(value, keys = ["items"]) { if (Array.isArray(value)) return value; for (const key of keys) if (Array.isArray(value?.[key])) return value[key]; return []; }
    function listen(target, event, callback, options) { target.addEventListener(event, callback, options); disposers.push(() => target.removeEventListener(event, callback, options)); }
    function later(callback, delay) { const id = setTimeout(() => { timers.delete(id); if (!disposed) callback(); }, delay); timers.add(id); return id; }
    function cancelTimer(id) { clearTimeout(id); timers.delete(id); }
    function errorText(error) { return redact(error?.message || error || tr("发生未知错误", "An unexpected error occurred")); }
    function redact(value) {
      return String(value ?? "").replace(/(https?:\/\/)[^\s/@:]+:[^\s/@]+@/gi, "$1•••@").replace(/([?&](?:api[_-]?key|key|token|secret|password|authorization|access[_-]?token)=)[^&#\s]+/gi, "$1•••").replace(/((?:--)?(?:api[_-]?key|token|secret|password|authorization)\s*[=: ]\s*)(["']?)[^\s,"'}]+/gi, "$1•••").replace(/\b(?:sk-|ghp_|github_pat_)[A-Za-z0-9_-]{12,}/g, "•••").replace(/(Bearer\s+)[^\s"']+/gi, "$1•••");
    }
    async function copyText(text) {
      const clipboard = window.navigator?.clipboard;
      if (typeof clipboard?.writeText !== "function") throw new Error("clipboard_unavailable");
      await clipboard.writeText(text);
    }
    function sanitizeHttpsUrl(url) {
      if (typeof url !== "string") return "";
      const t = url.trim();
      if (!t || /[\s"'<>\\]/.test(t) || !/^https:\/\//i.test(t)) return "";
      if (typeof URL === "function") { try { const p = new URL(t); return p.protocol === "https:" && p.hostname && !p.port && !p.username && !p.password ? p.href : ""; } catch { return ""; } }
      return /^https:\/\/[A-Za-z0-9.-]+(?:\/[^\s"'<>\\]*)?$/.test(t) ? t : "";
    }
    const paths = {
      display: '<rect x="2" y="3" width="20" height="14" rx="3"/><path d="M8 22h8m-4-5v5"/>', terminal: '<rect x="2" y="3" width="20" height="18" rx="4"/><path d="m6 8 4 4-4 4m7 0h5"/>',
      hub: '<rect x="3" y="3" width="7" height="7" rx="2"/><rect x="14" y="3" width="7" height="7" rx="2"/><rect x="3" y="14" width="7" height="7" rx="2"/><path d="M17.5 14v7m-3.5-3.5h7"/>',
      puzzle: '<path d="M19.4 13.5a2 2 0 0 1 0 3.5V19a2 2 0 0 1-2 2h-3a2 2 0 0 0-4 0H7a2 2 0 0 1-2-2v-3a2 2 0 0 0 0-4V9a2 2 0 0 1 2-2h2.5a2 2 0 1 1 4 0H17a2 2 0 0 1 2 2v2.5a2 2 0 0 0 .4 2Z"/>',
      layers: '<path d="m12 2 9 5-9 5-9-5 9-5Z"/><path d="m3 12 9 5 9-5"/><path d="m3 17 9 5 9-5"/>', close: '<path d="m6 6 12 12M18 6 6 18"/>',
      refresh: '<path d="M20 7v5h-5M4 17v-5h5"/><path d="M6.1 7a7 7 0 0 1 11.6-1L20 9M4 15l2.3 3A7 7 0 0 0 18 17"/>', search: '<circle cx="10.5" cy="10.5" r="6.5"/><path d="m16 16 4 4"/>',
      plus: '<path d="M12 5v14M5 12h14"/>', memory: '<path d="M9 4a3 3 0 0 0-5 3 4 4 0 0 0-1 7 4 4 0 0 0 6 5V4Zm6 0a3 3 0 0 1 5 3 4 4 0 0 1 1 7 4 4 0 0 1-6 5V4Z"/><path d="M5 9h4m6 5h4M6 16h3m6-9h3"/>',
      file: '<path d="M6 3h8l5 5v13H6zM14 3v5h5M9 13h7M9 17h7"/>', folder: '<path d="M3 7V5a2 2 0 0 1 2-2h5l2 3h7a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z"/>',
      check: '<path d="m5 12 4 4L19 6"/>', chevron: '<path d="m9 5 7 7-7 7"/>', bolt: '<path d="m13 2-9 12h7l-1 8 10-12h-7l1-8Z"/>', download: '<path d="M12 3v12m-4-4 4 4 4-4M4 16v4h16v-4"/>',
      pin: '<path d="m16 3 5 5-5 3-2 5-3-3-5-2 5-2 5-6ZM3 21l7-7"/>', trash: '<path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7"/>',
      save: '<path d="M5 3h12l4 4v14H3V3h2Zm2 0v6h10V3M7 21v-8h10v8"/>', info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6m0-10v.1"/>',
      settings: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"/>',
      listChecks: '<path d="m3 7 2 2 4-4"/><path d="m3 17 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/>',
    };
    function icon(name, size = 16) { return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths[name] || paths.hub}</svg>`; }
    function spinner() { return '<span class="hub-spinner" aria-hidden="true"></span>'; }
    function button(action, label, options = {}) { return `<button type="button" class="hub-btn ${options.primary ? "hub-primary" : ""} ${options.small ? "hub-small" : ""} ${options.danger ? "hub-danger" : ""}" data-action="${esc(action)}" ${options.disabled ? "disabled" : ""} ${options.attrs || ""}>${options.icon ? icon(options.icon, 14) : ""}<span>${esc(label)}</span></button>`; }
    function projectTitle() { return !state.projectRoot ? tr("请先打开一个项目", "Open a project first") : state.context?.projectTitle || state.context?.projectName || state.context?.project?.name || state.projectRoot.split(/[\\/]/).filter(Boolean).pop(); }
    function empty(title, detail = "", name = "search") { return `<div class="hub-empty">${icon(name, 27)}<strong>${esc(title)}</strong>${detail ? `<span>${esc(detail)}</span>` : ""}</div>`; }
    function loading() { return `<div class="hub-skeleton" aria-label="${esc(tr("正在加载", "Loading"))}">${[1, 2, 3].map(() => '<div><i></i><i></i><i></i></div>').join("")}</div>`; }
    function inlineError(error, action = "refresh") { return `<div class="hub-error" role="alert">${icon("info")}<div><strong>${esc(tr("暂时无法加载", "Unable to load"))}</strong><span>${esc(errorText(error))}</span></div>${button(action, tr("重试", "Retry"), { small: true })}</div>`; }
    function detectLang() {
      const saved = storageGet("t3-hud-lang"); if (saved === "zh" || saved === "en") return saved;
      if (opts.lang === "zh" || opts.lang === "en") return opts.lang;
      const docLang = document.documentElement.lang.toLowerCase(); if (/^(zh|en)/.test(docLang)) return docLang.slice(0, 2);
      const hostText = document.getElementById("root")?.innerText || "", placeholder = document.querySelector('[data-slot="composer-shell"] textarea')?.placeholder || "";
      const score = (markers) => markers.filter((m) => hostText.includes(m)).length + 2 * markers.filter((m) => placeholder.includes(m)).length;
      return score(["Ask anything", "Local working copy", "New thread", "Settings"]) > score(["想问什么", "本地工作副本", "新会话", "设置", "累计缓存", "本轮缓存", "图谱"]) ? "en" : "zh";
    }
    const hubThemes = {
      white: { label: "纯白", en: "White", bg: "#ffffff", subtle: "#f7f7f8", border: "#e6e6e8", ink: "#0a0a0a", secondary: "#52525b", muted: "#636369", accent: "#111111", onActive: "#ffffff", swatch: "#ffffff" },
      dark: { label: "深黑", en: "Dark", bg: "#111113", subtle: "#18181b", border: "#27272a", ink: "#fafafa", secondary: "#a1a1aa", muted: "#a1a1aa", accent: "#fafafa", onActive: "#0a0a0a", swatch: "#111113" },
      sky: { label: "云雾灰", en: "Mist", bg: "#f8f9fa", subtle: "#f1f3f5", border: "#e2e4e8", ink: "#111113", secondary: "#52525b", muted: "#636369", accent: "#18181b", onActive: "#ffffff", swatch: "#d4d4d8" },
      emerald: { label: "鼠尾草", en: "Sage", bg: "#f6f8f7", subtle: "#edf2ef", border: "#d8e0db", ink: "#111915", secondary: "#4b5951", muted: "#596860", accent: "#18181b", onActive: "#ffffff", swatch: "#a3b5aa" },
      violet: { label: "暖沙石", en: "Stone", bg: "#faf9f7", subtle: "#f3f1ed", border: "#e5e2dc", ink: "#18181b", secondary: "#57534e", muted: "#6b655e", accent: "#18181b", onActive: "#ffffff", swatch: "#d6d1c7" },
    };
    if (!Object.hasOwn(hubThemes, state.theme)) state.theme = "white";
    function themeSwitcher() { return `<div class="hub-theme-switcher" role="group" aria-label="${esc(tr("外观主题", "Appearance theme"))}">${Object.entries(hubThemes).map(([theme, v]) => `<button type="button" class="hub-theme-dot" data-action="set-theme" data-theme="${theme}" style="--hub-swatch:${v.swatch}" aria-label="${esc(tr(v.label, v.en))}" title="${esc(tr(v.label, v.en))}" aria-pressed="${state.theme === theme}"></button>`).join("")}</div>`; }
    function applyTheme(theme = state.theme) {
      state.theme = Object.hasOwn(hubThemes, theme) ? theme : "white"; state.dark = state.theme === "dark";
      const v = hubThemes[state.theme];
      const vars = { "hub-bg": v.bg, "hub-bg-subtle": v.subtle, "hub-border": v.border, "hub-border-hover": state.dark ? "#3f3f46" : "#cfcfd4", "hub-ink": v.ink, "hub-secondary": v.secondary, "hub-muted": v.muted, "hub-active": v.accent, "hub-on-active": v.onActive, "hub-accent": v.accent, "hud-bg": v.bg, "hud-bg-solid": v.bg, "hud-fg": v.ink, "hud-muted": v.secondary, "hud-surface": v.subtle, "hud-border": v.border, "hud-hover": state.dark ? "rgba(255,255,255,.06)" : "rgba(0,0,0,.04)", "hud-shadow": state.dark ? "0 24px 64px rgba(0,0,0,.55),0 2px 10px rgba(0,0,0,.28)" : "0 24px 64px rgba(0,0,0,.12),0 2px 10px rgba(0,0,0,.05)" };
      for (const node of [root, liveBoard, planDock, planHandle, runtimePill, titleControls, settingsPanel, artifactDock].filter(Boolean)) {
        node.dataset.theme = state.theme; node.classList.toggle("is-dark", state.dark);
        for (const [k, color] of Object.entries(vars)) node.style.setProperty(`--${k}`, color);
        node.style.colorScheme = state.dark ? "dark" : "light";
      }
      for (const node of [root, liveBoard].filter(Boolean)) node.querySelectorAll('[data-action="set-theme"]').forEach((btn) => btn.setAttribute("aria-pressed", String(btn.dataset.theme === state.theme)));
      emitPluginEvent("theme", { theme: state.theme, dark: state.dark });
    }
    function setTheme(theme) { applyTheme(theme); storageSet("t3-hub-theme", state.theme); window.dispatchEvent(new CustomEvent("t3-hub-theme-change", { detail: { theme: state.theme } })); }

    // --- Lightweight Plugin Host ---
    function emitPluginEvent(eventName, detail) { for (const entry of [...(pluginEvents.get(eventName) || [])]) { try { entry.fn(detail); } catch {} } }
    function ensurePluginSettingsPane(tabId, pluginId) {
      const host = settingsPanel?.querySelector?.("#t3-hub-settings-plugin-panes"); if (!host) return null;
      const paneId = `t3-hub-settings-plugin-pane-${tabId}`;
      let pane = host.querySelector?.(`#${paneId}`) || root?.querySelector?.(`#${paneId}`);
      if (!pane && typeof document.createElement === "function") {
        pane = document.createElement("div"); pane.id = paneId; pane.className = "hub-set-pane"; pane.dataset.pluginId = pluginId; pane.hidden = true;
        host.appendChild?.(pane);
      }
      return pane;
    }
    function createPluginContext(record) {
      const pid = record.id;
      return {
        pluginId: pid, titleSlot: record.titleSlotEl, initial, isTestHarness: Boolean(opts.__testHarness), get root() { return root; }, get content() { return content; }, get settingsPanel() { return settingsPanel; },
        injectStyle: (css) => {
          const sid = `t3-hub-plugin-style-${pid}`; try { document.getElementById?.(sid)?.remove?.(); } catch {}
          if (typeof document.createElement !== "function" || !document.head?.appendChild) return null;
          const el = document.createElement("style"); el.id = sid; el.textContent = String(css || ""); document.head.appendChild(el); return (record.styleEl = el);
        },
        registerDrawerApp: (app) => {
          if (!app?.id?.trim?.()) return () => {};
          const aid = app.id.trim(); drawerApps.set(aid, { ...app, id: aid, pluginId: pid }); record.drawerAppIds.push(aid);
          if (!drawerApps.has(state.tab)) { state.tab = aid; storageSet("t3-hub-tab", aid); }
          renderChrome(); if (state.open && state.tab === aid) renderTab(); return () => drawerApps.delete(aid);
        },
        registerSettingsTab: (tab) => {
          if (!tab?.id?.trim?.()) return () => {};
          const tid = tab.id.trim(); settingsTabs.set(tid, { ...tab, id: tid, pluginId: tab.pluginId || pid, paneEl: null }); record.settingsTabIds.push(tid);
          if (state.hubSettingsOpen) renderHubSettingsPanel(); return () => settingsTabs.delete(tid);
        },
        registerActions: (handlers = {}) => {
          const entry = { pluginId: pid, click: handlers.click || null, input: handlers.input || null, change: handlers.change || null, keydown: handlers.keydown || null };
          pluginActionHandlers.push(entry); record.actionHandlers.push(entry); return () => { const i = pluginActionHandlers.indexOf(entry); if (i >= 0) pluginActionHandlers.splice(i, 1); };
        },
        openDrawer: (appId) => { if (appId && drawerApps.has(appId)) { state.tab = appId; storageSet("t3-hub-tab", appId); } setOpen(true); },
        closeDrawer: () => setOpen(false), refreshTitleControls: () => placeTitleControls(), refreshChrome: () => renderChrome(), refreshSettings: () => { if (state.hubSettingsOpen) renderHubSettingsPanel(); },
        hubRpc, request, state, cache, errors, drafts, tr, esc, escIdentity, icon, spinner, toast, busy, button, empty, loading, inlineError, items, redact, errorText, copyText, projectTitle, projectWriteReady,
        storageGet, storageSet, openSettings: (tab = "general") => setHubSettingsOpen(true, tab), closeSettings: () => setHubSettingsOpen(false),
        routeKey, currentThreadId, boardMismatch, projectContextReady, contextIdentityToken, getContextVersion: () => contextVersion, isDisposed: () => disposed || record.unmounted,
        on: (event, fn) => { if (typeof event !== "string" || typeof fn !== "function") return () => {}; let set = pluginEvents.get(event); if (!set) pluginEvents.set(event, (set = new Set())); const entry = { pluginId: pid, event, fn }; set.add(entry); record.eventListeners.push(entry); return () => set.delete(entry); },
        later: (fn, delay) => { const tid = setTimeout(() => { record.timers.delete(tid); if (!disposed && !record.unmounted) fn(); }, delay); record.timers.add(tid); return tid; },
        cancelTimer: (tid) => { clearTimeout(tid); record.timers.delete(tid); },
        listen: (target, ev, cb, options) => { if (!target?.addEventListener) return () => {}; target.addEventListener(ev, cb, options); const off = () => { try { target.removeEventListener(ev, cb, options); } catch {} }; record.disposers.push(off); return off; },
      };
    }
    const pluginHost = {
      register(id, factory) { if (disposed || typeof id !== "string" || !id.trim() || typeof factory !== "function") return null; const pid = id.trim(); if (mountedPlugins.has(pid)) pluginHost.unmount(pid); pluginFactories.set(pid, factory); return pluginHost.mount(pid); },
      mount(id) {
        if (disposed || typeof id !== "string" || !id.trim()) return null;
        const pid = id.trim(); if (mountedPlugins.has(pid)) return mountedPlugins.get(pid).instance;
        const factory = pluginFactories.get(pid); if (typeof factory !== "function") return null;
        let slotEl = titleSlot || null;
        if (titleSlot && typeof document.createElement === "function" && typeof titleSlot.appendChild === "function") { slotEl = document.createElement("span"); slotEl.className = "hub-plugin-title-item"; slotEl.dataset.pluginId = pid; titleSlot.appendChild(slotEl); }
        const record = { id: pid, unmounted: false, titleSlotEl: slotEl, styleEl: null, drawerAppIds: [], settingsTabIds: [], eventListeners: [], actionHandlers: [], timers: new Set(), disposers: [], instance: null };
        mountedPlugins.set(pid, record);
        try { record.instance = factory(createPluginContext(record)) || {}; } catch (err) { pluginHost.unmount(pid); try { console.error("[t3-hub-plugin-mount]", pid, err); } catch {} return null; }
        delete state.pluginLoadErrors[pid]; renderChrome(); placeTitleControls(); if (state.hubSettingsOpen) renderHubSettingsPanel(); return record.instance;
      },
      unmount(id) {
        if (typeof id !== "string" || !id.trim()) return false;
        const pid = id.trim(), record = mountedPlugins.get(pid);
        if (!record) { try { document.getElementById?.(`t3-hub-plugin-style-${pid}`)?.remove?.(); } catch {} return false; }
        record.unmounted = true;
        for (const entry of [...(pluginEvents.get("dispose") || [])]) if (entry.pluginId === pid) { try { entry.fn({ pluginId: pid }); } catch {} }
        try { record.instance?.dispose?.(); } catch {} try { record.instance?.unmount?.(); } catch {}
        for (const aid of record.drawerAppIds) { try { drawerApps.get(aid)?.onClose?.(); } catch {} drawerApps.delete(aid); if (state.tab === aid) state.tab = [...drawerApps.keys()][0] || ""; }
        for (const tid of record.settingsTabIds) { const tab = settingsTabs.get(tid); if (tab?.paneEl) { tab.paneEl.innerHTML = ""; try { tab.paneEl.remove?.(); } catch {} } try { document.getElementById?.(`t3-hub-settings-plugin-pane-${tid}`)?.remove?.(); settingsPanel?.querySelector?.(`#t3-hub-settings-plugin-pane-${tid}`)?.remove?.(); } catch {} settingsTabs.delete(tid); if (state.hubSettingsTab === tid) state.hubSettingsTab = "plugins"; }
        for (const entry of record.eventListeners) pluginEvents.get(entry.event)?.delete(entry);
        for (const entry of record.actionHandlers) { const i = pluginActionHandlers.indexOf(entry); if (i >= 0) pluginActionHandlers.splice(i, 1); }
        record.timers.forEach((tid) => { clearTimeout(tid); clearInterval(tid); }); record.timers.clear(); record.disposers.splice(0).forEach((fn) => { try { fn(); } catch {} });
        if (record.titleSlotEl) { if (record.titleSlotEl === titleSlot) record.titleSlotEl.innerHTML = ""; else { try { record.titleSlotEl.remove?.(); } catch {} try { if (Array.isArray(titleSlot?.children)) titleSlot.children = titleSlot.children.filter((c) => c !== record.titleSlotEl); } catch {} } record.titleSlotEl = null; }
        try { record.styleEl?.remove?.(); document.getElementById?.(`t3-hub-plugin-style-${pid}`)?.remove?.(); } catch {}
        record.styleEl = null; mountedPlugins.delete(pid);
        if (!disposed) { renderChrome(); if (state.open) renderTab(); placeTitleControls(); if (state.hubSettingsOpen) renderHubSettingsPanel(); }
        return true;
      },
      isMounted: (id) => mountedPlugins.has(String(id || "").trim()), listMounted: () => [...mountedPlugins.keys()], getPlugin: (id) => mountedPlugins.get(String(id || "").trim())?.instance || null,
    };
    window.__t3HubPluginHost = pluginHost;
    function consumePendingPlugins() { const queue = window.__t3HubPendingPlugins; if (queue && typeof queue === "object") for (const [id, factory] of Object.entries(queue)) { delete queue[id]; if (typeof factory === "function") pluginHost.register(id, factory); } }

    function build() {
      if (disposed) return;
      document.getElementById("t3-sidecar-hub")?.remove(); document.getElementById("t3-hub-handle")?.remove(); document.getElementById("t3-hub-title-controls")?.remove(); document.getElementById("t3-hub-settings-handle")?.remove();
      document.getElementById("t3-hub-plan-dock")?.remove(); document.getElementById("t3-hub-plan-handle")?.remove(); document.getElementById("t3-hub-runtime-pill")?.remove(); document.getElementById("t3-sidecar-hub-root")?.remove(); document.getElementById("t3-sidecar-hub-styles")?.remove();
      style = document.createElement("style"); style.id = "t3-sidecar-hub-styles";
      style.textContent = [
        `#t3-sidecar-hub-root{--hub-bg:#ffffff;--hub-bg-subtle:#f7f7f8;--hub-border:#e6e6e8;--hub-border-hover:#cfcfd4;--hub-ink:#0a0a0a;--hub-secondary:#52525b;--hub-muted:#636369;--hub-active:#111111;--hub-on-active:#ffffff;--hub-accent:#111111;--hud-bg:var(--hub-bg);--hud-bg-solid:var(--hub-bg);--hud-fg:var(--hub-ink);--hud-muted:var(--hub-secondary);--hud-surface:var(--hub-bg-subtle);--hud-border:var(--hub-border);--hud-hover:rgba(0,0,0,.04);--hud-shadow:0 24px 64px rgba(0,0,0,.12),0 2px 10px rgba(0,0,0,.05);--hud-red:#dc2626;position:fixed;inset:0;z-index:9993;pointer-events:none;color:var(--hub-ink);font:12px/1.6 -apple-system,BlinkMacSystemFont,"Inter Variable","Segoe UI",system-ui,sans-serif;-webkit-font-smoothing:antialiased;color-scheme:light}#t3-sidecar-hub-root,#t3-sidecar-hub-root *,#t3-hub-title-controls,#t3-hub-title-controls *,#t3-hub-plan-dock,#t3-hub-plan-dock *,#t3-hub-plan-handle,#t3-hub-plan-handle *,#t3-hub-runtime-pill,#t3-hub-runtime-pill *,#t3-hub-live-board,#t3-hub-live-board *{box-sizing:border-box}:where(#t3-sidecar-hub-root :is(button,input,select,textarea)){font:inherit;letter-spacing:inherit;color:inherit}#t3-sidecar-hub-root button{cursor:pointer;-webkit-app-region:no-drag}#t3-sidecar-hub-root button:disabled{opacity:.38;cursor:not-allowed}#t3-sidecar-hub-root :is(button,input,select,textarea):focus-visible,#t3-hub-plan-handle:focus-visible,#t3-hub-title-controls button:focus-visible{outline:1.5px solid var(--hub-ink);outline-offset:2px}#t3-sidecar-hub-root svg,#t3-hub-title-controls svg,#t3-hub-plan-handle svg{flex:none;vertical-align:middle}#t3-sidecar-hub-root [hidden]{display:none!important}`,
        `#t3-hub-title-controls{display:inline-flex;align-items:center;gap:6px;margin-left:8px;vertical-align:middle;pointer-events:auto;white-space:nowrap;-webkit-app-region:no-drag}#t3-hub-title-controls[hidden]{display:none!important}#t3-hub-plugin-title-slot,.hub-plugin-title-item{display:inline-flex;align-items:center;gap:6px}#t3-hub-title-controls>button{display:inline-flex;align-items:center;justify-content:center;gap:5px;min-width:0;height:27px;padding:4px 10px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg);color:var(--hub-ink);font:550 10.5px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;white-space:nowrap;cursor:pointer;pointer-events:auto;-webkit-app-region:no-drag;transition:background-color .12s,border-color .12s,opacity .12s}#t3-hub-title-controls>button:hover,#t3-hub-title-controls>button:focus-visible{background:var(--hub-bg-subtle);border-color:var(--hub-border-hover)}#t3-hub-update-handle.is-available{border-color:var(--hub-active);background:var(--hub-active);color:var(--hub-on-active)}#t3-hub-update-handle.is-available:hover,#t3-hub-update-handle.is-available:focus-visible{opacity:.86;background:var(--hub-active);border-color:var(--hub-active)}#t3-hub-update-handle.is-recoverable{border-color:#d97706;background:color-mix(in srgb,#b45309 10%,var(--hub-bg));color:#b45309}#t3-hub-title-controls.is-dark #t3-hub-update-handle.is-recoverable{color:#fbbf24}#t3-hub-update-handle.is-manual{border-color:var(--hub-border);background:var(--hub-bg-subtle);color:var(--hub-secondary)}#t3-hub-update-handle[aria-disabled="true"]{opacity:.68;cursor:wait}#t3-hub-update-handle .hub-spinner{width:10px;height:10px;border-width:1.4px}`,
        `#t3-hub-plan-dock{position:fixed;display:inline-flex;align-items:center;justify-content:center;gap:6px;pointer-events:none;z-index:2147482992;-webkit-app-region:no-drag;transition:left .14s ease,transform .14s ease,bottom .14s ease,gap .14s ease}#t3-hub-plan-dock[hidden]{display:none!important}#t3-hub-plan-handle{position:relative;display:inline-flex;align-items:center;justify-content:center;gap:6px;height:28px;padding:0 11px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg);color:var(--hub-ink);box-shadow:0 1px 3px rgba(0,0,0,.07);font:500 12px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;white-space:nowrap;cursor:pointer;pointer-events:auto;-webkit-app-region:no-drag;transition:background-color .15s,border-color .15s}#t3-hub-plan-handle[data-docked="floating"]{gap:5px;height:24px;padding:0 10px;font-size:11.5px}#t3-hub-plan-handle[data-docked="floating"] .hub-plan-indicator{gap:5px}#t3-hub-plan-handle[data-docked="floating"] .hub-plan-icon svg{width:13px;height:13px}#t3-hub-plan-handle.is-dark{box-shadow:0 1px 4px rgba(0,0,0,.4)}#t3-hub-plan-handle:hover,#t3-hub-plan-handle:focus-visible{background:var(--hub-bg-subtle);border-color:var(--hub-border-hover)}#t3-hub-plan-handle[hidden],#t3-hub-plan-handle.is-occluded,#t3-hub-plan-dock.is-occluded{display:none!important}.hub-plan-indicator{display:inline-flex;align-items:center;gap:6px;white-space:nowrap;line-height:1}.hub-plan-icon{display:inline-flex;align-items:center;color:var(--hub-secondary);flex:none}.hub-plan-status{color:var(--hub-ink);font-weight:500}.hub-plan-count{color:var(--hub-muted);font-variant-numeric:tabular-nums;font-weight:500}#t3-hub-runtime-pill{position:relative;display:inline-flex;align-items:center;justify-content:center;gap:6px;height:28px;padding:0 11px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg);color:var(--hub-ink);box-shadow:0 1px 3px rgba(0,0,0,.07);font:500 12px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;font-variant-numeric:tabular-nums;white-space:nowrap;pointer-events:auto;user-select:none;-webkit-app-region:no-drag}#t3-hub-runtime-pill[data-docked="floating"]{gap:5px;height:24px;padding:0 10px;font-size:11.5px}#t3-hub-runtime-pill.is-dark{box-shadow:0 1px 4px rgba(0,0,0,.4)}#t3-hub-runtime-pill[hidden],#t3-hub-runtime-pill.is-occluded{display:none!important}.hub-runtime-dot{width:6px;height:6px;border-radius:999px;background:var(--hub-ink);flex:none}#t3-hub-runtime-pill.is-running .hub-runtime-dot{background:#10b981;box-shadow:0 0 0 0 rgba(16,185,129,.52),0 0 6px rgba(16,185,129,.42);animation:hub-rt-breath 1.6s ease-in-out infinite}#t3-hub-runtime-pill.is-dark.is-running .hub-runtime-dot{background:#34d399}.hub-runtime-text{color:var(--hub-ink);font-variant-numeric:tabular-nums;line-height:1}@keyframes hub-rt-breath{0%,100%{box-shadow:0 0 0 0 rgba(16,185,129,.52),0 0 6px rgba(16,185,129,.42);transform:scale(1);opacity:1}50%{box-shadow:0 0 0 4.5px rgba(16,185,129,0),0 0 10px rgba(16,185,129,.22);transform:scale(1.1);opacity:.85}}`,
        `#t3-hub-live-board{position:fixed;z-index:2147483001;display:block;min-height:0;padding:0;max-width:calc(100vw - 16px);overflow:auto;overscroll-behavior:contain;pointer-events:auto;border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg);color:var(--hub-ink);box-shadow:0 16px 40px rgba(0,0,0,.14),0 2px 8px rgba(0,0,0,.06);font:12px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}#t3-hub-live-board.is-dark{box-shadow:0 16px 40px rgba(0,0,0,.55),0 2px 8px rgba(0,0,0,.3)}#t3-hub-live-board[hidden]{display:none!important}.hub-plan-popover{padding:14px 16px}.hub-plan-summary{display:flex;align-items:baseline;justify-content:space-between;gap:8px;margin-bottom:10px;padding-bottom:8px;border-bottom:1px solid var(--hub-border);color:var(--hub-secondary);font-size:11px}.hub-plan-summary strong{color:var(--hub-ink);font-size:12px;font-weight:600;letter-spacing:-.01em;font-variant-numeric:tabular-nums}.hub-plan-steps{display:flex;flex-direction:column;gap:9px;margin:0;padding:0;list-style:none}.hub-board-step{display:flex;gap:9px;align-items:flex-start;min-width:0;font-size:11.5px;line-height:1.55;color:var(--hub-ink)}.hub-step-icon{display:grid;place-items:center;flex:none;width:16px;height:16px;margin-top:2px;border:1.5px solid var(--hub-border-hover);border-radius:50%;font-size:9.5px;font-weight:700;line-height:1;color:var(--hub-secondary)}.hub-step-text{min-width:0;overflow-wrap:anywhere}.hub-board-step.is-completed{color:var(--hub-muted)}.hub-board-step.is-completed .hub-step-icon{background:var(--hub-active);border-color:var(--hub-active);color:var(--hub-on-active)}.hub-board-step.is-completed .hub-step-text{text-decoration:line-through}.hub-board-step.is-in-progress{font-weight:580;color:var(--hub-ink)}.hub-board-step.is-in-progress .hub-step-icon{border-color:var(--hub-ink);color:var(--hub-ink);background:var(--hub-bg-subtle);animation:hub-pulse 1.5s ease infinite}.hub-plan-document{max-height:280px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;color:var(--hub-secondary);font-size:11px}`,
        `#t3-sidecar-hub-root #t3-hub-drawer{position:fixed;right:12px;top:12px;bottom:12px;width:min(var(--hub-width,880px),94vw);max-height:calc(100dvh - 24px);display:grid;grid-template-columns:196px minmax(0,1fr);grid-template-rows:auto minmax(0,1fr) auto;border:1px solid var(--hub-border);border-radius:14px;background:var(--hub-bg);box-shadow:var(--hud-shadow);overflow:hidden;pointer-events:none;visibility:hidden;opacity:0;transform:translateX(calc(100% + 28px));transition:transform .24s ease,opacity .2s,visibility .24s;-webkit-app-region:no-drag}#t3-sidecar-hub-root.is-open #t3-hub-drawer{pointer-events:auto;visibility:visible;opacity:1;transform:none}#t3-sidecar-hub-root.is-occluded,#t3-sidecar-hub-root.is-occluded :is(#t3-hub-drawer,#t3-hub-live-board,#t3-hub-plan-dock,#t3-hub-artifact-dock,#t3-hub-settings-panel){visibility:hidden!important;pointer-events:none!important}#t3-hub-drawer.is-single-tab{grid-template-columns:minmax(0,1fr)}#t3-hub-drawer.is-single-tab .hub-tabs{display:none}#t3-hub-drawer.is-compact{grid-template-columns:156px minmax(0,1fr)}#t3-hub-drawer.is-compact.is-single-tab{grid-template-columns:minmax(0,1fr)}`,
        `.hub-header{grid-column:1/-1;padding:20px 24px 16px;border-bottom:1px solid var(--hub-border)}.hub-title-row,.hub-row{display:flex;align-items:center;gap:9px;min-width:0}.hub-title-row{gap:11px}.hub-brand{display:grid;place-items:center;width:32px;height:32px;border:1px solid var(--hub-border);border-radius:9px;background:var(--hub-active);color:var(--hub-on-active)}.hub-grow{min-width:0;flex:1}.hub-title{font-size:17px;font-weight:650;letter-spacing:-.5px;line-height:1.4}.hub-version{font-size:10px;color:var(--hub-muted);font-weight:450;margin-left:5px}.hub-kicker{color:var(--hub-secondary);font-size:11px;margin-top:2px}.hub-icon-btn{display:inline-grid;place-items:center;flex:none;width:30px;height:30px;border:0;border-radius:7px;background:transparent;color:var(--hub-secondary)!important}.hub-icon-btn:hover{background:var(--hud-hover);color:var(--hub-ink)!important}.hub-scope-bar{display:flex;gap:8px;align-items:center;margin-top:15px}.hub-scope-select{max-width:280px}.hub-shortcut{font-size:10px;color:var(--hub-muted);margin-left:auto}.hub-context{display:flex;align-items:center;min-width:0;margin-top:10px;font-size:10px;color:var(--hub-secondary)}.hub-context-status{display:flex;gap:6px;align-items:center;overflow:hidden}.hub-context-status>span{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.hub-dot{display:inline-block;width:5px;height:5px;border-radius:50%;background:currentColor;flex:none}.hub-widths{display:flex;gap:2px;padding:3px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg-subtle)}.hub-widths button{font-size:10px!important;padding:4px 8px;border:0;border-radius:5px;background:transparent;color:var(--hub-secondary)}.hub-widths button.is-active{background:var(--hub-active);color:var(--hub-on-active)}.hub-tabs{grid-column:1;grid-row:2;display:flex;flex-direction:column;align-items:stretch;gap:4px;padding:18px 11px;overflow:auto;background:var(--hub-bg-subtle);border-right:1px solid var(--hub-border)}.hub-tab{display:flex;gap:10px;align-items:center;text-align:left;padding:10px 11px;border:1px solid transparent;border-radius:8px;background:transparent;color:var(--hub-secondary)!important;font-size:11px!important;line-height:1.5;white-space:nowrap}.hub-tab:hover{background:var(--hud-hover);color:var(--hub-ink)!important}.hub-tab[aria-selected=true]{background:var(--hub-active);color:var(--hub-on-active)!important;font-weight:550}.hub-tab-count{margin-left:auto;font-size:9px;opacity:.65;font-variant-numeric:tabular-nums}.hub-content{grid-column:2;grid-row:2;min-width:0;min-height:0;padding:24px 28px 32px;overflow:auto;overscroll-behavior:contain;scrollbar-width:thin;scrollbar-color:var(--hub-border) transparent}#t3-hub-drawer.is-compact .hub-content{padding:20px 16px}#t3-hub-drawer.is-compact .hub-header{padding:16px}`,
        `.hub-section-heading{display:flex;align-items:center;justify-content:space-between;gap:12px;margin:0 0 8px;font-size:15px;font-weight:620;letter-spacing:-.2px}.hub-count{font-size:10px;font-weight:450;color:var(--hub-secondary);font-variant-numeric:tabular-nums}.hub-description{font-size:11px;line-height:1.8;color:var(--hub-secondary);margin:0 0 20px}.hub-card{padding:16px;border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg);margin-bottom:12px;min-width:0}.hub-card-top{display:flex;gap:11px;align-items:flex-start;min-width:0}.hub-card-name{font-size:12px;font-weight:580;line-height:1.6;overflow-wrap:anywhere}.hub-card-meta{display:flex;align-items:center;flex-wrap:wrap;gap:6px;margin-top:4px}.hub-card-description{color:var(--hub-secondary);font-size:11px;line-height:1.7;margin:8px 0 12px;overflow-wrap:anywhere}.hub-badge{display:inline-flex;gap:4px;align-items:center;border:1px solid var(--hub-border);border-radius:999px;padding:1px 7px;background:var(--hub-bg-subtle);color:var(--hub-secondary);font-size:9.5px;line-height:1.6;max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.hub-badge.is-mono{font-family:ui-monospace,SFMono-Regular,Menlo,monospace}.hub-asset-icon{width:32px;height:32px;display:grid;place-items:center;flex:none;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg-subtle);color:var(--hub-ink)}.hub-btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;min-height:32px;padding:6px 12px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg);color:var(--hub-ink);font-size:11.5px!important;font-weight:520;line-height:1.3;white-space:nowrap;transition:background-color .12s,border-color .12s,opacity .12s}.hub-btn:hover:not(:disabled){background:var(--hub-bg-subtle);border-color:var(--hub-border-hover)}.hub-btn.hub-primary{background:var(--hub-active);border-color:var(--hub-active);color:var(--hub-on-active)!important;font-weight:560}.hub-btn.hub-primary:hover:not(:disabled){opacity:.86;background:var(--hub-active);border-color:var(--hub-active)}.hub-btn.hub-small{font-size:10.5px!important;min-height:27px;padding:4px 10px}.hub-btn.hub-danger{color:var(--hud-red)!important;border-color:color-mix(in srgb,var(--hud-red) 30%,var(--hub-border))}.hub-btn.is-busy{pointer-events:none;opacity:.65}.hub-spinner{display:inline-block;flex:none;width:12px;height:12px;border:1.5px solid currentColor;border-right-color:transparent;border-radius:50%;animation:hub-spin .7s linear infinite}@keyframes hub-spin{to{transform:rotate(360deg)}}`,
        `.hub-input,.hub-select,.hub-editor{display:block;width:100%;min-width:0;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg);color:var(--hub-ink);padding:7px 11px;font-size:11.5px!important;line-height:1.5;transition:border-color .12s,background-color .12s}.hub-input:hover:not(:disabled),.hub-select:hover:not(:disabled){border-color:var(--hub-border-hover)}.hub-input::placeholder,.hub-editor::placeholder{color:var(--hub-muted)}.hub-select{padding-right:25px;text-overflow:ellipsis;cursor:pointer}.hub-field{display:block;font-size:10.5px;color:var(--hub-secondary);margin-bottom:13px;min-width:0}.hub-field>:is(input,textarea,select){margin-top:6px}.hub-editor{font:11px/1.9 ui-monospace,SFMono-Regular,Menlo,monospace!important;min-height:175px;resize:vertical;overflow-wrap:anywhere;tab-size:2}.hub-search{position:relative;margin:10px 0}.hub-search>svg{position:absolute;top:50%;left:11px;transform:translateY(-50%);color:var(--hub-muted);pointer-events:none}.hub-search .hub-input{height:34px;padding-left:33px;background:var(--hub-bg-subtle)}.hub-hint{display:flex;gap:6px;align-items:flex-start;font-size:11px;color:var(--hub-secondary);line-height:1.65;overflow-wrap:anywhere}.hub-filters{display:flex;gap:4px;flex-wrap:wrap;margin:10px 0 15px}.hub-pill{border:1px solid transparent;border-radius:6px;padding:5px 9px;font-size:10.5px!important;background:transparent;color:var(--hub-secondary)!important;white-space:nowrap}.hub-pill:hover{background:var(--hud-hover);color:var(--hub-ink)!important}.hub-pill.is-active,.hub-segments>button.is-active{background:var(--hub-active);color:var(--hub-on-active)!important}.hub-pill-count{font-size:9px;opacity:.6;margin-left:4px}.hub-segments{display:flex;gap:3px;padding:3px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg-subtle);min-width:0}.hub-segments>button{display:inline-flex;gap:5px;align-items:center;justify-content:center;flex:1;min-width:0;font-size:10.5px!important;font-weight:500;line-height:1.4;white-space:nowrap;border:0;border-radius:6px;background:transparent;padding:5px 9px;color:var(--hub-secondary);transition:background-color .12s,color .12s}.hub-segments>button:hover:not(.is-active){background:var(--hud-hover);color:var(--hub-ink)}.hub-switch{width:32px;height:18px;border:1px solid transparent;border-radius:999px;position:relative;flex:none;background:var(--hub-border);padding:2px;transition:background-color .15s,border-color .15s}.hub-switch>span{display:block;width:12px;height:12px;border-radius:50%;background:var(--hub-bg);box-shadow:0 1px 2px rgba(0,0,0,.18);transition:transform .15s,background-color .15s}.hub-switch[aria-checked=true]{background:var(--hub-active);border-color:var(--hub-active)}.hub-switch[aria-checked=true]>span{background:var(--hub-on-active);transform:translateX(14px)}.hub-checkbox{display:inline-flex;align-items:center;gap:6px;font-size:10.5px;color:var(--hub-secondary);margin-top:12px}.hub-checkbox input{accent-color:var(--hub-active);margin:0;width:13px;height:13px}`,
        `.hub-footer{grid-column:1/-1;display:flex;align-items:center;justify-content:space-between;gap:10px;padding:11px 24px;border-top:1px solid var(--hub-border);color:var(--hub-secondary);font-size:9.5px;min-height:40px;background:var(--hub-bg)}.hub-footer-status{display:flex;align-items:center;gap:6px}.hub-footer-key{color:var(--hub-muted)}.hub-toast{position:fixed;right:20px;bottom:20px;max-width:360px;display:flex;gap:8px;align-items:center;padding:10px 14px;border:1px solid var(--hub-border);border-radius:10px;background:var(--hub-active);color:var(--hub-on-active);font-size:11.5px;font-weight:500;box-shadow:var(--hud-shadow);pointer-events:auto;z-index:2147483005}.hub-empty{display:flex;flex-direction:column;align-items:center;gap:9px;padding:36px 18px;color:var(--hub-secondary);text-align:center;font-size:11px}.hub-empty strong{font-size:12px;color:var(--hub-ink);font-weight:560}.hub-empty>svg{opacity:.45}.hub-empty>span{font-size:10.5px;line-height:1.7;max-width:300px}.hub-error{display:flex;gap:9px;align-items:flex-start;border:1px solid var(--hub-border);border-radius:10px;background:var(--hub-bg-subtle);padding:12px 14px;margin:10px 0;color:var(--hub-ink)}.hub-error>div{flex:1;min-width:0}.hub-error strong{font-size:11.5px;display:block}.hub-error span{display:block;font-size:10.5px;color:var(--hub-secondary);margin-top:3px;overflow-wrap:anywhere}.hub-skeleton>div{border-bottom:1px solid var(--hub-border);padding:18px 0}.hub-skeleton i{display:block;background:var(--hub-bg-subtle);height:9px;border-radius:3px;margin:9px 0;animation:hub-pulse 1.3s ease infinite}.hub-skeleton i:first-child{width:40%}.hub-skeleton i:last-child{width:70%}@keyframes hub-pulse{50%{opacity:.35}}#t3-hub-resize-handle{position:absolute;z-index:5;left:0;top:0;bottom:0;width:7px;background:transparent;cursor:ew-resize;touch-action:none;border:0;padding:0}#t3-hub-resize-handle:after{content:"";position:absolute;top:45%;left:2px;width:2px;height:32px;background:var(--hub-border);border-radius:3px}#t3-hub-resize-handle:hover:after{background:var(--hub-ink)}.hub-theme-switcher{display:flex;align-items:center;gap:5px;flex:none;padding:3px}.hub-theme-dot{width:14px;height:14px;min-width:14px;padding:0;border:1px solid var(--hub-border);border-radius:50%;background:var(--hub-swatch)!important;cursor:pointer}.hub-theme-dot[aria-pressed=true]{outline:1.5px solid var(--hub-ink);outline-offset:2px}.hub-update-actions{display:flex;align-items:center;gap:6px;flex-wrap:wrap}.hub-update-link{font-size:11px;color:var(--hub-ink);text-decoration:underline;text-underline-offset:2px}.hub-update-link:hover{opacity:.7}`,
        `#t3-hub-artifact-dock{position:fixed;right:0;top:44%;transform:translateY(-50%);z-index:2147482990;display:flex;align-items:center;pointer-events:auto;font:12px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;-webkit-app-region:no-drag}#t3-hub-artifact-dock.is-dragging,#t3-hub-artifact-dock.is-dragging *{cursor:grabbing!important;user-select:none!important}#t3-hub-artifact-dock[hidden]{display:none!important}.hub-arc-tab{width:34px;height:84px;padding:0 7px 0 3px;border:1px solid var(--hub-border);border-right:0;border-radius:24px 0 0 24px;background:var(--hub-bg);color:var(--hub-secondary);box-shadow:-2px 4px 14px rgba(0,0,0,.08);display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;cursor:pointer;touch-action:none;user-select:none;transition:transform .14s ease,background-color .14s ease,border-color .14s ease,color .14s ease,box-shadow .14s ease}.hub-arc-tab:hover{color:var(--hub-ink);background:var(--hub-bg-subtle);border-color:var(--hub-ink);box-shadow:-4px 6px 18px rgba(0,0,0,.13);transform:translateX(-2px)}#t3-hub-artifact-dock.is-dragging .hub-arc-tab:hover,.hub-arc-tab:not(:only-child):hover{transform:none}.hub-arc-grip{font-size:10px;line-height:1;letter-spacing:-1px;color:var(--hub-muted);cursor:grab;user-select:none}.hub-arc-drag{display:inline-flex;align-items:center;gap:5px;min-width:0;cursor:grab;touch-action:none;user-select:none}.hub-arc-badge{min-width:16px;height:16px;padding:0 4px;border-radius:999px;background:var(--hub-bg-subtle);border:1px solid var(--hub-border);color:var(--hub-ink);font-size:10px;font-weight:600;display:inline-flex;align-items:center;justify-content:center;font-variant-numeric:tabular-nums}.hub-arc-sheet{width:296px;max-height:62vh;overflow:auto;border:1px solid var(--hub-border);border-right:0;border-radius:14px 0 0 14px;background:var(--hub-bg);color:var(--hub-ink);box-shadow:-8px 12px 32px rgba(0,0,0,.11);padding:12px;display:flex;flex-direction:column;gap:8px}.hub-arc-head{display:flex;align-items:center;justify-content:space-between;gap:8px;font-size:12px;font-weight:600}.hub-arc-item{padding:8px 10px;border:1px solid var(--hub-border);border-radius:10px;background:var(--hub-bg-subtle);display:flex;flex-direction:column;gap:6px}.hub-arc-row{display:flex;align-items:center;justify-content:space-between;gap:6px;min-width:0}.hub-arc-name{font:11px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;font-weight:550;color:var(--hub-ink);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.hub-arc-meta{font-size:10px;color:var(--hub-secondary);flex:none}.hub-arc-actions{display:flex;gap:5px;flex-wrap:wrap}.hub-arc-btn{height:26px;padding:0 10px;border:1px solid var(--hub-border);border-radius:7px;background:var(--hub-bg);color:var(--hub-ink);font-size:10.5px!important;font-weight:520;cursor:pointer;display:inline-flex;align-items:center;gap:4px;white-space:nowrap;transition:background-color .12s,border-color .12s,opacity .12s}.hub-arc-btn:hover:not(:disabled){background:var(--hub-bg-subtle);border-color:var(--hub-border-hover)}.hub-arc-btn.is-primary{border-color:var(--hub-active);background:var(--hub-active);color:var(--hub-on-active);font-weight:560}.hub-arc-btn.is-primary:hover:not(:disabled){opacity:.86;background:var(--hub-active);border-color:var(--hub-active)}.hub-arc-btn.is-danger{color:var(--hud-red);border-color:color-mix(in srgb,var(--hud-red) 30%,var(--hub-border))}.hub-arc-btn.is-danger:hover:not(:disabled){background:color-mix(in srgb,var(--hud-red) 6%,var(--hub-bg));border-color:color-mix(in srgb,var(--hud-red) 45%,var(--hub-border))}.hub-arc-menu{margin-top:3px;padding:4px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg);display:flex;flex-direction:column;gap:2px}.hub-arc-opt{display:flex;align-items:center;justify-content:space-between;gap:8px;width:100%;border:0;border-radius:5px;background:transparent;padding:5px 7px;text-align:left;font-size:11px!important;color:var(--hub-ink);cursor:pointer}.hub-arc-opt:hover{background:var(--hud-hover)}.hub-arc-opt small{color:var(--hub-secondary);font-size:10px}.hub-arc-preview{margin-top:4px;padding:10px;border:1px solid var(--hub-border);border-radius:9px;background:var(--hub-bg);max-height:240px;overflow:auto}.hub-arc-preview pre{margin:6px 0 0;white-space:pre-wrap;overflow-wrap:anywhere;font:10.5px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--hub-ink)}`,
        `#t3-hub-settings-panel{position:fixed;right:12px;top:12px;bottom:12px;width:min(860px,94vw);max-height:calc(100dvh - 24px);z-index:2147482995;display:flex;flex-direction:column;border:1px solid var(--hub-border);border-radius:14px;background:var(--hub-bg);color:var(--hub-ink);box-shadow:0 24px 64px rgba(0,0,0,.12),0 2px 10px rgba(0,0,0,.05);overflow:hidden;pointer-events:auto;-webkit-app-region:no-drag}#t3-hub-settings-panel.is-dark{box-shadow:0 24px 64px rgba(0,0,0,.55),0 2px 10px rgba(0,0,0,.28)}#t3-hub-settings-panel[hidden]{display:none!important}.hub-set-shell{display:grid;grid-template-columns:200px minmax(0,1fr);flex:1;min-height:0;height:100%}.hub-set-sidebar{display:flex;flex-direction:column;gap:16px;padding:16px 12px;background:var(--hub-bg-subtle);border-right:1px solid var(--hub-border);overflow:auto}.hub-set-brand{display:flex;align-items:center;gap:9px;padding:2px 6px 14px;border-bottom:1px solid var(--hub-border)}.hub-set-brand-mark{width:26px;height:26px;border-radius:7px;background:var(--hub-active);color:var(--hub-on-active);display:grid;place-items:center;flex:none}.hub-set-brand-row{display:flex;align-items:center;gap:6px;min-width:0;flex-wrap:wrap}.hub-set-brand-name{font-size:13px;font-weight:620;letter-spacing:-.02em;color:var(--hub-ink);line-height:1.2}.hub-set-brand-ver{font-size:9.5px;font-weight:500;color:var(--hub-muted);background:var(--hub-bg);border:1px solid var(--hub-border);border-radius:999px;padding:1px 6px;line-height:1.35;font-variant-numeric:tabular-nums}.hub-set-nav-group{display:flex;flex-direction:column;gap:2px}.hub-set-nav-label{font-size:10.5px;font-weight:560;color:var(--hub-muted);padding:2px 9px 4px;letter-spacing:.04em}.hub-set-nav-item{display:flex;align-items:center;gap:8px;width:100%;padding:7px 10px;border:1px solid transparent;border-radius:8px;background:transparent;color:var(--hub-secondary);font-size:12px!important;font-weight:500;text-align:left;transition:background-color .12s,border-color .12s,color .12s}.hub-set-nav-item:hover{background:var(--hud-hover);color:var(--hub-ink)}.hub-set-nav-item.is-active{background:#ffffff;border-color:#e4e4e7;color:#0a0a0a;font-weight:580;box-shadow:0 1px 2px rgba(0,0,0,.04)}#t3-hub-settings-panel.is-dark .hub-set-nav-item.is-active{background:#222226;border-color:#323238;color:#fafafa;box-shadow:0 1px 2px rgba(0,0,0,.28)}.hub-set-nav-dot{width:6px;height:6px;border-radius:50%;background:#16a34a;margin-left:auto;flex:none}.hub-set-main{display:flex;flex-direction:column;min-width:0;min-height:0;background:var(--hub-bg)}.hub-set-topbar{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:10px 24px;border-bottom:1px solid var(--hub-border);min-height:50px;flex:none;background:var(--hub-bg)}.hub-set-crumb{display:flex;align-items:center;gap:6px;font-size:12px;color:var(--hub-muted);min-width:0}.hub-set-crumb strong{color:var(--hub-ink);font-weight:600}.hub-set-top-actions{display:flex;align-items:center;gap:6px;flex:none}.hub-set-body{flex:1;min-height:0;overflow:auto;padding:20px 24px 28px;overscroll-behavior:contain}.hub-set-pane{display:flex;flex-direction:column;gap:16px}.hub-set-sec{border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg);overflow:hidden;display:flex;flex-direction:column}.hub-set-sec-title{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:10px 16px;background:var(--hub-bg-subtle);border-bottom:1px solid var(--hub-border);font-size:11.5px;font-weight:600;letter-spacing:-.01em;color:var(--hub-ink)}.hub-set-row{display:flex;align-items:center;justify-content:space-between;gap:14px;padding:13px 16px;background:var(--hub-bg)}.hub-set-row+.hub-set-row,.hub-set-foot{border-top:1px solid var(--hub-border)}.hub-set-foot{padding:11px 16px;background:var(--hub-bg-subtle);display:flex;flex-direction:column;gap:8px}.hub-set-foot details summary{font-size:11px;color:var(--hub-secondary);cursor:pointer;user-select:none}.hub-set-foot details summary:hover{color:var(--hub-ink)}.hub-set-meta{min-width:0;flex:1}.hub-set-meta strong{display:block;font-size:12.5px;font-weight:560;line-height:1.4;color:var(--hub-ink);overflow-wrap:anywhere}.hub-set-meta small{display:block;font-size:11px;line-height:1.5;color:var(--hub-secondary);margin-top:2px;overflow-wrap:anywhere}.hub-res-toolbar{display:flex;flex-direction:column;gap:10px}.hub-res-controls{display:flex;align-items:center;gap:10px;flex-wrap:wrap}.hub-res-seg{display:inline-flex;gap:2px;padding:3px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg-subtle);flex:none}.hub-res-seg>button{height:26px;padding:0 11px;border:1px solid transparent;border-radius:6px;background:transparent;color:var(--hub-secondary);font-size:11px!important;font-weight:520;white-space:nowrap;transition:background-color .12s,color .12s,border-color .12s}.hub-res-seg>button:hover:not(.is-active){color:var(--hub-ink)}.hub-res-seg>button.is-active{background:var(--hub-bg);border-color:var(--hub-border);color:var(--hub-ink);font-weight:580;box-shadow:0 1px 2px rgba(0,0,0,.04)}.hub-res-search{position:relative;flex:1;min-width:180px}.hub-res-search>svg{position:absolute;top:50%;left:11px;transform:translateY(-50%);color:var(--hub-muted);pointer-events:none}.hub-res-search .hub-input{height:34px;padding-left:33px;background:var(--hub-bg-subtle)}.hub-res-row{display:flex;align-items:center;justify-content:space-between;gap:12px;padding:11px 16px;background:var(--hub-bg)}.hub-res-row+.hub-res-row{border-top:1px solid var(--hub-border)}.hub-res-row .hub-set-meta strong{font-size:12px;font-weight:560}.hub-res-desc{display:block;font:10.5px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--hub-muted);margin-top:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.hub-set-pills{display:flex;gap:6px;flex-wrap:wrap}.hub-set-pill{height:27px;padding:0 11px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg);color:var(--hub-secondary);font-size:11px!important;font-weight:520;cursor:pointer;transition:background-color .12s,border-color .12s,color .12s}.hub-set-pill:hover{border-color:var(--hub-border-hover);color:var(--hub-ink)}.hub-set-pill.is-active{background:var(--hub-active);color:var(--hub-on-active);border-color:var(--hub-active);font-weight:560}`,
        `.hub-plug-subtitle{margin:0;font-size:11.5px;color:var(--hub-secondary);line-height:1.6}.hub-plug-install-bar{display:flex;align-items:center;gap:8px}.hub-plug-install-bar>.hub-btn{height:34px;min-height:34px;padding:0 14px;border-radius:8px}.hub-plug-install-wrap{position:relative;flex:1;min-width:0}.hub-plug-install-wrap>svg{position:absolute;left:11px;top:50%;transform:translateY(-50%);color:var(--hub-muted);pointer-events:none}.hub-plug-install-wrap .hub-input{height:34px;padding-left:33px;border-radius:8px;background:var(--hub-bg-subtle)}.hub-plug-sec-head{display:flex;align-items:center;justify-content:space-between;gap:8px;margin-top:2px}.hub-plug-sec-head h3{margin:0;font-size:12.5px;font-weight:600;color:var(--hub-ink);display:inline-flex;align-items:center;gap:6px}.hub-plug-sec-sub{font-size:10.5px;color:var(--hub-muted)}.hub-plug-empty-box{border:1px dashed var(--hub-border);border-radius:12px;padding:28px 18px;text-align:center;background:transparent;color:var(--hub-secondary)}.hub-plug-empty-box strong{display:block;font-size:12px;font-weight:560;color:var(--hub-ink);margin-bottom:4px}.hub-plug-empty-box span{font-size:11px;line-height:1.6;color:var(--hub-muted)}.hub-plug-installed-list{display:flex;flex-direction:column;gap:8px}.hub-plug-installed-card{display:flex;align-items:center;justify-content:space-between;gap:12px;padding:13px 15px;border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg)}.hub-plug-installed-main{display:flex;align-items:flex-start;gap:11px;min-width:0;flex:1}.hub-plug-installed-actions{display:flex;align-items:center;gap:8px;flex:none}.hub-plug-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(184px,1fr));gap:12px}.hub-plug-card{display:flex;flex-direction:column;justify-content:space-between;gap:12px;padding:14px;border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg);transition:border-color .15s,box-shadow .15s,transform .15s}.hub-plug-card:hover{border-color:var(--hub-border-hover);box-shadow:0 6px 20px rgba(0,0,0,.06);transform:translateY(-1px)}#t3-hub-settings-panel.is-dark .hub-plug-card:hover{box-shadow:0 6px 20px rgba(0,0,0,.35)}.hub-plug-card.is-highlighted{border-color:var(--hub-active);box-shadow:0 0 0 1.5px var(--hub-active)}.hub-plug-card-head{display:flex;align-items:flex-start;gap:10px;min-width:0}.hub-plug-icon{width:34px;height:34px;border-radius:9px;border:1px solid var(--hub-border);background:var(--hub-bg-subtle);display:grid;place-items:center;flex:none;color:var(--hub-ink)}.hub-plug-name{font-size:12.5px;font-weight:600;line-height:1.35;color:var(--hub-ink);overflow-wrap:anywhere}.hub-plug-tags{display:flex;align-items:center;flex-wrap:wrap;gap:4px;margin-top:4px}.hub-plug-desc{margin:0;font-size:11px;line-height:1.6;color:var(--hub-secondary);display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden}.hub-plug-foot{display:flex;align-items:center;justify-content:space-between;gap:8px;padding-top:10px;border-top:1px solid var(--hub-border)}.hub-plug-repo{font-size:10.5px;color:var(--hub-muted);text-decoration:none;white-space:nowrap}.hub-plug-repo:hover{color:var(--hub-ink);text-decoration:underline}.hub-plug-install-btn{border-color:var(--hub-border-hover);background:var(--hub-bg);color:var(--hub-ink);font-weight:550}.hub-plug-install-btn:hover:not(:disabled){background:var(--hub-active);border-color:var(--hub-active);color:var(--hub-on-active)}.hub-plug-banner{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:10px 14px;border:1px solid var(--hub-border-hover);border-radius:10px;background:var(--hub-bg-subtle);color:var(--hub-ink);font-size:11.5px}.hub-plug-err{display:flex;align-items:center;gap:5px;margin-top:6px;padding:5px 8px;border:1px solid color-mix(in srgb,var(--hud-red) 30%,var(--hub-border));border-radius:7px;background:color-mix(in srgb,var(--hud-red) 6%,var(--hub-bg));color:var(--hud-red);font-size:10.5px;line-height:1.5;overflow-wrap:anywhere}@media(prefers-reduced-motion:reduce){#t3-sidecar-hub-root *,#t3-sidecar-hub-root *:before,#t3-sidecar-hub-root *:after{animation:none!important;transition:none!important}#t3-hub-runtime-pill.is-running .hub-runtime-dot{animation:none!important;box-shadow:0 0 6px rgba(16,185,129,.42)!important}}`,
      ].join("\n");
      document.head.appendChild(style);
      root = document.createElement("div"); root.id = "t3-sidecar-hub-root";
      root.innerHTML = `<div id="t3-hub-title-controls" role="group" aria-label="T3 Hub 工具" hidden><span id="t3-hub-plugin-title-slot"></span><button type="button" id="t3-hub-update-handle" data-action="hud-update-pill" hidden></button></div><div id="t3-hub-plan-dock" hidden><button type="button" id="t3-hub-plan-handle" aria-controls="t3-hub-live-board" aria-expanded="false" hidden></button><span id="t3-hub-runtime-pill" class="hub-runtime-pill" role="status" hidden></span></div><aside id="t3-hub-drawer" role="complementary" aria-labelledby="t3-hub-title" aria-hidden="true" inert><div id="t3-hub-resize-handle" role="separator" aria-orientation="vertical" tabindex="0" aria-label="调整 Hub 宽度"></div><header class="hub-header"></header><nav class="hub-tabs" role="tablist" aria-label="Hub 导航"></nav><section id="t3-hub-panel" class="hub-content" role="tabpanel" tabindex="0"></section><footer class="hub-footer"></footer></aside><aside id="t3-hub-settings-panel" role="complementary" aria-label="T3 Hub 设置" hidden><div class="hub-set-shell"><nav id="t3-hub-settings-sidebar" class="hub-set-sidebar" aria-label="设置导航"></nav><div class="hub-set-main"><header id="t3-hub-settings-topbar" class="hub-set-topbar"></header><div class="hub-set-body"><div id="t3-hub-settings-general-pane" class="hub-set-pane"></div><div id="t3-hub-settings-resources-pane" class="hub-set-pane" hidden></div><div id="t3-hub-settings-plugins-pane" class="hub-set-pane" hidden></div><div id="t3-hub-settings-plugin-panes"></div></div></div></div></aside><aside id="t3-hub-artifact-dock" aria-label="当前会话产物悬浮框" hidden></aside><section id="t3-hub-live-board" aria-label="当前会话计划进度" hidden></section><div class="hub-toast" role="status" aria-live="polite" hidden></div>`;
      document.body.appendChild(root);
      drawer = root.querySelector("#t3-hub-drawer"); titleControls = root.querySelector("#t3-hub-title-controls"); titleSlot = root.querySelector("#t3-hub-plugin-title-slot"); updateHandle = root.querySelector("#t3-hub-update-handle");
      planDock = root.querySelector("#t3-hub-plan-dock"); planHandle = root.querySelector("#t3-hub-plan-handle"); runtimePill = root.querySelector("#t3-hub-runtime-pill"); settingsPanel = root.querySelector("#t3-hub-settings-panel"); artifactDock = root.querySelector("#t3-hub-artifact-dock"); content = root.querySelector(".hub-content"); liveBoard = root.querySelector("#t3-hub-live-board");
      state.lang = detectLang(); state.dark = state.theme === "dark"; applyTheme(); renderChrome(); applyWidth(); renderLiveBoard(); positionHandle();
      listen(root, "click", onClick); listen(root, "input", onInput); listen(root, "change", onChange); listen(root, "compositionstart", onCompositionStart); listen(root, "compositionend", onCompositionEnd); listen(root, "keydown", onEditorKeydown); if (titleControls) listen(titleControls, "click", onClick);
      for (const [ev, fn] of [["pointerdown", handlePlanPointerDown], ["click", handlePlanClick], ["pointerenter", handlePlanPointerEnter], ["pointerleave", handlePlanPointerLeave], ["focus", () => { setPlanPopover(true); pollBoard().then(renderLiveBoard); }], ["blur", deferPlanPopoverClose]]) listen(planHandle, ev, fn);
      listen(liveBoard, "pointerenter", () => { state.planHovering = true; });
      listen(liveBoard, "pointerleave", (e) => { if (e.relatedTarget && (planHandle.contains(e.relatedTarget) || liveBoard.contains(e.relatedTarget))) return; state.planHovering = false; deferPlanPopoverClose(); });
      listen(document, "pointerdown", (event) => { if (!planHandle.contains(event.target) && !liveBoard.contains(event.target) && state.planPinned) setPlanPopover(false); if (state.artifactDockOpen && artifactDock && !artifactDock.contains(event.target)) { state.artifactDockOpen = false; state.artifactMenuIndex = null; state.dockPreview = null; renderArtifactDock(); } });
      const resizeHandle = root.querySelector("#t3-hub-resize-handle");
      for (const [ev, fn] of [["pointerdown", startResize], ["pointermove", moveResize], ["pointerup", endResize], ["pointercancel", endResize]]) listen(resizeHandle, ev, fn);
      if (artifactDock) listen(artifactDock, "pointerdown", startArtifactDockDrag);
      listen(resizeHandle, "keydown", (e) => { if (["ArrowLeft", "ArrowRight"].includes(e.key)) { e.preventDefault(); setWidth(state.width + (e.key === "ArrowLeft" ? 40 : -40)); } });
      if (updateHandle) listen(updateHandle, "click", (e) => { e?.stopPropagation?.(); handleHudUpdatePillClick(); });
      listen(window, "t3-hub-open-settings", (e) => { const d = e?.detail || {}; setHubSettingsOpen(d.toggle ? !state.hubSettingsOpen : true, d.tab || "general"); });
      listen(window, "keydown", onKeydown); listen(window, "resize", () => { applyWidth(); positionConversationTools(); }); listen(window, "t3-hud-popover-change", (e) => { hudComposerPopoverOpen = Boolean(e?.detail?.visible && e?.detail?.mode !== "quota"); positionConversationTools(); }); listen(window, "t3-hud-update-state", onExternalHudUpdateState); listen(window, "t3-hud-task-runtime", onTaskRuntimeEvent);
      listen(window, "hashchange", checkRoute); listen(window, "popstate", checkRoute); listen(window, "storage", checkRoute); listen(window, "storage", syncEnvironment);
      listen(window, "t3-hub-theme-change", (e) => applyTheme(e.detail?.theme || storageGet("t3-hub-theme") || "white"));
      listen(document, "visibilitychange", () => { if (!document.hidden) { checkRoute(); pollBoard(); if (taskRuntime?.isRunning) renderRuntimePill(false); emitPluginEvent("visible", { open: state.open, settingsOpen: state.hubSettingsOpen }); } });
      const runScheduledUpdate = () => { if (disposed) return; lastUpdateAt = Date.now(); checkRoute(); syncEnvironment(); syncOcclusion(); positionConversationTools(); };
      const scheduleUpdate = () => { if (updateFrame || updateTimer || disposed) return; const elapsed = Date.now() - lastUpdateAt; if (elapsed >= 80) updateFrame = requestAnimationFrame(() => { updateFrame = 0; runScheduledUpdate(); }); else updateTimer = later(() => { updateTimer = null; if (!updateFrame && !disposed) updateFrame = requestAnimationFrame(() => { updateFrame = 0; runScheduledUpdate(); }); }, 80 - elapsed); };
      const schedulePopoverReposition = () => { if (popoverFrame || disposed) return; popoverFrame = requestAnimationFrame(() => { popoverFrame = 0; if (!disposed && state.planOpen && !liveBoard?.hidden) positionPlanPopover(); }); };
      const floatingPillVisible = () => (!planHandle?.hidden && planHandle?.dataset?.docked === "floating") || (!runtimePill?.hidden && runtimePill?.dataset?.docked === "floating");
      const scheduleFloatingAvoidance = () => { if (avoidTimer || disposed) return; avoidTimer = later(() => { avoidTimer = null; if (!disposed && floatingPillVisible()) placePlanHandle(true, { plan: !planHandle?.hidden, runtime: !runtimePill?.hidden }); }, 120); };
      listen(document, "scroll", () => { if (!disposed && state.planOpen) schedulePopoverReposition(); if (!disposed && floatingPillVisible()) scheduleFloatingAvoidance(); }, { capture: true, passive: true });
      if (typeof ResizeObserver === "function") anchorResize = new ResizeObserver(scheduleUpdate);
      observer = new MutationObserver((records) => { const stream = '[role="log"],[data-slot="message"],[data-message-id],[data-message-role],[data-testid="chat-message"]'; if (records.every(({ target }) => { const n = target.nodeType === 1 ? target : target.parentElement; return !n || root.contains(n) || titleControls?.contains(n) || planHandle?.contains(n) || runtimePill?.contains(n) || n.closest?.(stream); })) return; scheduleUpdate(); });
      observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme", "lang"] });
      observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden", "aria-hidden", "aria-modal", "data-closed", "open"] });
      ensureRouterSubscription(); routeTimer = setInterval(() => { if (!disposed && !document.hidden) { ensureRouterSubscription(); checkRoute(); syncEnvironment(); syncOcclusion(); positionConversationTools(); } }, 3000);
      lastRoute = routeKey(); lastBoardRoute = boardScopeRoute(); state.threadId = currentThreadId();
      if (window.__t3HudLastTaskRuntime) onTaskRuntimeEvent({ detail: window.__t3HudLastTaskRuntime });
      consumePendingPlugins(); syncOcclusion(); setOpen(state.open, false); refreshContext(); scheduleBoardPoll();
      if (!opts.__testHarness) { restoreHudUpdateCache(); loadHudUpdateConfig(); scheduleHudUpdateCheck(); }
    }

    function activeDrawerApp() {
      if (drawerApps.has(state.tab)) return drawerApps.get(state.tab);
      const first = drawerApps.values().next().value || null;
      if (first) state.tab = first.id;
      return first;
    }
    function renderChrome() {
      if (!root || disposed) return;
      const app = activeDrawerApp(), navTab = app?.id || "", context = state.context || {}, projectName = projectTitle();
      const rawCli = context.activeProvider || context.activeCli || context.cli || context.provider || context.providerInstanceId;
      const cli = typeof rawCli === "object" ? rawCli?.name || rawCli?.id : rawCli;
      const cliNames = { codex: "Codex", antigravity: "AGY", agy: "AGY", muse: "Muse", pi: "Pi", claude: "Claude", claudeAgent: "Claude" };
      const model = typeof context.activeModel === "object" ? context.activeModel?.name || context.activeModel?.id : context.activeModel;
      const cliName = [cliNames[String(cli)] || cli, model].filter(Boolean).join(" · ") || tr("本地工作区就绪", "Workspace ready");
      const titleText = typeof app?.title === "function" ? app.title() : (app?.title || "Hub Studio");
      const kickerText = typeof app?.kicker === "function" ? app.kicker() : (app?.kicker || tr("一个工作台，连接所有 AI 搭档。", "One workspace for all your agents."));
      root.dataset.tab = navTab; renderHudUpdatePill();
      root.querySelector(".hub-header").innerHTML = `<div class="hub-title-row"><span class="hub-brand">${icon(app?.icon || "hub", 18)}</span><div class="hub-grow"><div id="t3-hub-title" class="hub-title">${esc(titleText)} <span class="hub-version">v3</span></div><div class="hub-kicker">${esc(kickerText)}</div></div>${themeSwitcher()}<div class="hub-widths" aria-label="${esc(tr("工作台宽度", "Studio width"))}">${[[520, "紧凑", "Compact"], [880, "标准", "Standard"], [1140, "超宽", "Wide"]].map(([w, zh, en]) => `<button type="button" data-action="set-width" data-width="${w}" class="${Math.abs(state.width - w) < 8 ? "is-active" : ""}" aria-pressed="${Math.abs(state.width - w) < 8}">${esc(tr(zh, en))}</button>`).join("")}</div><button type="button" class="hub-icon-btn" data-action="refresh" title="${esc(tr("刷新当前页", "Refresh tab"))}" aria-label="${esc(tr("刷新当前页", "Refresh tab"))}">${state.refreshing ? spinner() : icon("refresh", 15)}</button><button type="button" class="hub-icon-btn" data-action="close" aria-label="${esc(tr("关闭", "Close"))}">${icon("close", 16)}</button></div><div class="hub-scope-bar"><select class="hub-select hub-scope-select" name="hub-scope" aria-label="${esc(tr("当前项目", "Current project"))}" disabled><option value="project" selected>${esc(projectName)}</option></select><span class="hub-shortcut">⌘ ⇧ K</span></div><div class="hub-context"><span class="hub-context-status"><i class="hub-dot"></i><span>${esc(state.contextError ? tr("工作区连接暂不可用", "Workspace unavailable") : cliName)}</span></span></div>`;
      const apps = [...drawerApps.values()];
      drawer?.classList.toggle("is-single-tab", apps.length <= 1);
      root.querySelector(".hub-tabs").innerHTML = apps.map((a) => {
        const lbl = typeof a.label === "function" ? a.label() : (a.label || a.title || a.id), c = typeof a.count === "function" ? a.count() : null;
        return `<button type="button" id="t3-hub-tab-${esc(a.id)}" class="hub-tab" role="tab" data-action="tab" data-tab="${esc(a.id)}" aria-controls="t3-hub-panel" aria-selected="${a.id === navTab}" tabindex="${a.id === navTab ? 0 : -1}">${icon(a.icon || "hub", 14)}<span>${esc(lbl)}</span>${c == null ? "" : `<span class="hub-tab-count">${esc(c)}</span>`}</button>`;
      }).join("");
      content.setAttribute("aria-labelledby", navTab ? `t3-hub-tab-${navTab}` : "t3-hub-title");
      root.querySelector(".hub-footer").innerHTML = `<span class="hub-footer-status"><i class="hub-dot"></i>${esc(state.connected ? tr("已连接 · 所有更改保存在本机", "Connected · Changes stay local") : tr("等待 Hub 连接", "Waiting for Hub"))}</span><span class="hub-footer-key">Esc ${esc(tr("收起", "Close"))}</span>`;
    }
    function renderTab() {
      if (!content || disposed) return;
      const app = activeDrawerApp();
      if (!app) {
        content.innerHTML = `${empty(tr("尚未启用任何工作台插件", "No workspace plugins enabled"), tr("可在「设置 → 插件」中按需安装官方或本地扩展，零重启即时加载。", "Install official or local extensions in Settings → Plugins with zero-restart hot reload."), "puzzle")}<div style="display:flex;justify-content:center;margin-top:4px">${button("open-hub-plugins-settings", tr("前往插件市场", "Open Plugin Marketplace"), { primary: true, icon: "puzzle" })}</div>`;
        return;
      }
      app.render?.(content);
    }

    function applyWidth() {
      if (!drawer) return;
      const max = Math.min(1240, innerWidth * .94), width = Math.min(max, Math.max(Math.min(440, max), Number(state.width) || 880));
      drawer.style.setProperty("--hub-width", `${width}px`);
      drawer.classList.toggle("is-compact", width < 720 && innerWidth >= 640); drawer.classList.toggle("is-wide", width >= 840);
      const sep = root.querySelector("#t3-hub-resize-handle");
      sep?.setAttribute("aria-valuenow", String(Math.round(width))); sep?.setAttribute("aria-valuemin", "440"); sep?.setAttribute("aria-valuemax", String(Math.round(max)));
    }
    function setWidth(w) { state.width = Math.min(1240, Math.max(440, Number(w) || 880)); storageSet("t3-hub-width", state.width); applyWidth(); renderChrome(); }
    function startResize(e) { if (e.button !== 0 || innerWidth < 640) return; e.preventDefault(); resizeDrag = { pointerId: e.pointerId, x: e.clientX, width: drawer.getBoundingClientRect().width }; e.currentTarget.setPointerCapture?.(e.pointerId); }
    function moveResize(e) { if (!resizeDrag || resizeDrag.pointerId !== e.pointerId) return; e.preventDefault(); state.width = Math.max(440, Math.min(1240, innerWidth * .94, resizeDrag.width + resizeDrag.x - e.clientX)); applyWidth(); }
    function endResize(e) { if (!resizeDrag || resizeDrag.pointerId !== e.pointerId) return; e.currentTarget.releasePointerCapture?.(e.pointerId); resizeDrag = null; storageSet("t3-hub-width", state.width); renderChrome(); }

    const readStyle = (el) => (typeof getComputedStyle === "function" ? getComputedStyle(el) : null) || {};
    function isComposerEditorVisible(ed) { return Boolean(ed?.isConnected && !ed.disabled && !ed.readOnly && ed.getClientRects?.().length && readStyle(ed).visibility !== "hidden"); }
    function visibleComposer() {
      const mainCol = document.querySelector?.("[data-chat-column]"), inMain = (ed) => isComposerEditorVisible(ed) && (!mainCol || Boolean(mainCol.contains?.(ed)));
      const active = composerFor(document.activeElement); if (inMain(active)) { lastComposer = active; return active; }
      if (inMain(lastComposer)) return lastComposer;
      if (cachedComposerShell?.isConnected) { const inner = cachedComposerShell.querySelector?.('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]'); if (inMain(inner)) { lastComposer = inner; return inner; } }
      const scope = mainCol || document, found = [...(scope.querySelectorAll?.('[data-slot="composer-shell"] textarea,[data-slot="composer-shell"] [contenteditable="true"],[data-slot="composer-shell"] [contenteditable="plaintext-only"],[data-composer] textarea,[data-composer] [contenteditable="true"]') || [])].find(inMain) || null;
      lastComposer = found; if (!found) { cachedComposerShell = null; cachedComposerSurface = null; cachedNativePillRow = null; }
      return found;
    }
    function composerSurface(editor) {
      if (!editor) return null;
      if (cachedComposerSurface?.isConnected && cachedComposerSurface.contains?.(editor)) { const r = cachedComposerSurface.getBoundingClientRect?.(); if (r && r.width >= 180 && r.height >= 28) return cachedComposerSurface; }
      const shell = editor.closest?.('[data-slot="composer-shell"],[data-composer]') || editor; cachedComposerShell = shell;
      for (let node = editor.parentElement; node && shell.contains?.(node); node = node.parentElement) {
        const css = readStyle(node), rect = node.getBoundingClientRect();
        const bg = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
        const border = parseFloat(css.borderTopWidth) > 0 && css.borderTopStyle !== "none";
        if (parseFloat(css.borderRadius || css.borderTopLeftRadius) >= 6 && (border || bg) && rect.width >= 180 && rect.height >= 28) { cachedComposerSurface = node; return node; }
        if (node === shell) break;
      }
      cachedComposerSurface = shell; return shell;
    }
    function findConversationTitleAnchor() {
      const expected = String(state.context?.threadTitle || state.context?.title || state.context?.thread?.title || "").trim();
      const okTitle = (el) => {
        if (!el?.isConnected) return false;
        const text = String(el.textContent || "").trim(), rect = el.getBoundingClientRect?.();
        return Boolean(text && text.length < 240 && rect && rect.width > 0 && rect.top >= 0 && rect.top < 180 && !el.closest?.('#t3-sidecar-hub-root,[role="log"],[data-message-id],[data-message-role],[data-testid="chat-message"],[data-slot="message"],aside') && readStyle(el).visibility !== "hidden");
      };
      if (cachedTitleAnchor && okTitle(cachedTitleAnchor) && (!expected || String(cachedTitleAnchor.textContent || "").trim() === expected)) return cachedTitleAnchor;
      cachedTitleAnchor = null;
      const sel = '[data-testid*="thread-title" i],[data-testid*="conversation-title" i],[data-testid*="chat-title" i],[data-slot*="thread-title" i],[data-slot*="conversation-title" i],[aria-label*="Thread actions" i] :is(h1,h2,[role="heading"]),[data-testid*="thread-actions" i] :is(h1,h2,[role="heading"]),main header h1,main header h2,main header [role="heading"],main h1,main h2,main [role="heading"],header h1,header h2';
      const candidates = [...document.querySelectorAll(sel)].filter((el) => {
        const text = String(el.textContent || "").trim(), rect = el.getBoundingClientRect();
        return text && text.length < 240 && rect.width > 0 && rect.top >= 0 && rect.top < 180 && !el.closest?.('#t3-sidecar-hub-root,[role="log"],[data-message-id],[data-message-role],[data-testid="chat-message"],[data-slot="message"],aside') && readStyle(el).visibility !== "hidden";
      });
      let picked = expected ? candidates.find((el) => String(el.textContent || "").trim() === expected) || null : null;
      if (!picked) { const spec = (el) => /thread-title|conversation-title|chat-title/.test(`${el.getAttribute?.("data-testid") || ""} ${el.getAttribute?.("data-slot") || ""}`) ? 0 : 1; picked = candidates.sort((a, b) => spec(a) - spec(b) || a.getBoundingClientRect().top - b.getBoundingClientRect().top)[0] || null; }
      cachedTitleAnchor = picked; return picked;
    }
    function hasTitleControlsContent() {
      const hasPluginTitle = Boolean(titleSlot && ((titleSlot.children?.length > 0 && [...titleSlot.children].some((c) => !c.hidden && (c.children?.length > 0 || String(c.innerHTML || "").trim().length > 0))) || (!titleSlot.children?.length && String(titleSlot.innerHTML || "").trim().length > 0)));
      return hasPluginTitle || Boolean(updateHandle && !updateHandle.hidden);
    }
    function placeTitleControls() {
      if (!titleControls || disposed) return false;
      if (!hasTitleControlsContent()) { titleControls.hidden = true; return false; }
      const title = findConversationTitleAnchor(); if (!title) { titleControls.hidden = true; return false; }
      const anchor = title.closest?.("button,[role=button]") || title;
      if (titleControls.parentElement !== anchor.parentElement || titleControls.previousElementSibling !== anchor) anchor.after(titleControls);
      titleControls.hidden = false;
      Object.assign(titleControls.style, { position: "relative", inset: "auto", display: "inline-flex", alignItems: "center", verticalAlign: "middle", margin: "0 0 0 8px", width: "auto", minWidth: "0", height: "27px", zIndex: "1", WebkitAppRegion: "no-drag" });
      return true;
    }
    const NATIVE_PILL_RE = /(?:文件变更|个文件|file(?:s)?\s+changed|changed|已结束|finished|completed\s+\d+|subagent|子代理|子任务|diff)/i;
    function isValidNativePillRow(row, surfaceRect, surface, editor) {
      if (!row?.isConnected || row === surface || row === editor || row === planDock || row === planHandle || row === runtimePill) return false;
      if (row.closest?.('#t3-sidecar-hub-root,#t3-hub-plan-dock,#t3-hub-live-board,[role="log"],[data-message-id],[data-message-role],[data-testid="chat-message"],[data-slot="message"]')) return false;
      if ((surface && row.contains?.(surface)) || (editor && row.contains?.(editor)) || !row.getClientRects?.().length) return false;
      const rect = row.getBoundingClientRect?.(); if (!rect || rect.width <= 0 || rect.height <= 0 || rect.height > 44 || rect.top < surfaceRect.top - 64 || rect.top > surfaceRect.top + 4) return false;
      const css = readStyle(row); if (css.display === "none" || css.visibility === "hidden" || !/flex/i.test(css.display || "") || (css.flexDirection && /^column/i.test(css.flexDirection))) return false;
      return [...(row.querySelectorAll?.('button,[role="button"]') || [])].filter((b) => b !== planHandle && !planHandle?.contains?.(b) && b !== runtimePill && !runtimePill?.contains?.(b)).some((b) => !b.hidden && b.getClientRects?.().length && (() => { const t = String(b.textContent || "").trim(); return t.length > 0 && t.length < 80 && NATIVE_PILL_RE.test(t); })());
    }
    function findNativeComposerPillRow(shell, surfaceRect, surface = null, editor = null) {
      if (!shell || !surfaceRect) { cachedNativePillRow = null; return null; }
      const chatCol = shell.closest?.("[data-chat-column]") || null;
      if (cachedNativePillRow && (!chatCol || chatCol.contains?.(cachedNativePillRow)) && isValidNativePillRow(cachedNativePillRow, surfaceRect, surface, editor)) return cachedNativePillRow;
      cachedNativePillRow = null;
      const scopes = []; for (let cur = shell, depth = 0; cur && cur !== document.body && depth < (chatCol ? 8 : 3); cur = cur.parentElement, depth++) { if (chatCol && cur !== chatCol && !chatCol.contains?.(cur)) break; if (!scopes.includes(cur)) scopes.push(cur); if (cur === chatCol) break; }
      if (chatCol && !scopes.includes(chatCol)) scopes.push(chatCol);
      let best = null;
      const checkCandidates = (list) => { for (const el of list || []) if ((!chatCol || chatCol.contains?.(el)) && isValidNativePillRow(el, surfaceRect, surface, editor) && (!best || best.contains?.(el))) best = el; };
      for (const scope of scopes) { checkCandidates(scope.querySelectorAll?.('div,section,nav,header,[role="group"]')); if (best) break; }
      if (!best && !chatCol && shell.parentElement === document.body) checkCandidates(document.body.children);
      cachedNativePillRow = best; return best;
    }
    function findComposerTopObstructions(shell, surfaceRect, surface = null, editor = null) {
      if (!shell || !surfaceRect) return [];
      const chatCol = shell.closest?.("[data-chat-column]") || null, scopes = [], mainEl = chatCol ? null : shell.closest?.('main,[role="main"]'), seen = new Set(), rects = [];
      if (mainEl) scopes.push(mainEl);
      for (let cur = chatCol ? shell : shell.parentElement, d = 0; cur && d < (chatCol ? 8 : 4); cur = cur.parentElement, d++) { if (chatCol && cur !== chatCol && !chatCol.contains?.(cur)) break; if (!scopes.includes(cur)) scopes.push(cur); if (cur === chatCol || cur === document.body) break; }
      if (chatCol && !scopes.includes(chatCol)) scopes.push(chatCol);
      if (!chatCol && !scopes.length && document.body) scopes.push(document.body);
      for (const scope of scopes) for (const el of scope.querySelectorAll?.('button,[role="button"]') || []) {
        if (!el || seen.has(el) || !el.isConnected || el.hidden || (chatCol && !chatCol.contains?.(el))) continue;
        seen.add(el);
        if (el === planHandle || el === runtimePill || el === planDock || el === surface || el === editor || root?.contains?.(el) || planDock?.contains?.(el) || planHandle?.contains?.(el) || runtimePill?.contains?.(el) || liveBoard?.contains?.(el) || surface?.contains?.(el) || editor?.contains?.(el) || el.closest?.('#t3-sidecar-hub-root,#t3-hub-plan-dock,#t3-hub-plan-handle,#t3-hub-runtime-pill,#t3-hub-live-board,[role="log"],[data-message-id],[data-message-role],[data-slot="message"],[data-testid="chat-message"]') || !el.getClientRects?.().length) continue;
        let vis = true;
        for (let a = el, depth = 0; a && depth < 5; a = a.parentElement, depth++) { const css = readStyle(a); const op = css.opacity != null && css.opacity !== "" ? Number(css.opacity) : 1; if (a.hidden || css.display === "none" || css.visibility === "hidden" || (Number.isFinite(op) && op <= 0.05)) { vis = false; break; } if (a === scope) break; }
        if (!vis) continue;
        const r = el.getBoundingClientRect?.();
        if (r && r.height >= 16 && r.height <= 48 && r.width >= 24 && r.width < surfaceRect.width * 0.85 && r.bottom >= surfaceRect.top - 64 && r.top <= surfaceRect.top + 6 && r.right > surfaceRect.left && r.left < surfaceRect.right) rects.push({ el, rect: r });
      }
      return rects;
    }
    const SCROLL_PILL_RE = /(?:滚动到底部|回到底部|scroll\s+to\s+bottom|jump\s+to\s+bottom)/i;
    const applyPlanHandleMetrics = (m) => { const s = m ? { height: `${m.height}px`, fontSize: m.fontSize, paddingLeft: m.paddingLeft, paddingRight: m.paddingRight } : { height: "", fontSize: "", paddingLeft: "", paddingRight: "" }; if (planHandle?.style) Object.assign(planHandle.style, s); if (runtimePill?.style) Object.assign(runtimePill.style, s); };
    function syncFloatingPillMetrics(refEntry, surfaceRect) {
      if (refEntry?.rect) {
        const h = Math.round(refEntry.rect.height), appliedH = h >= 20 && h <= 34 ? h : 24, css = readStyle(refEntry.el), fs = parseFloat(css.fontSize), pl = parseFloat(css.paddingLeft), pr = parseFloat(css.paddingRight), delta = (refEntry.rect.height - appliedH) / 2, rawOffset = Math.round(surfaceRect.top - refEntry.rect.bottom + delta);
        matchedFloatingPill = { height: appliedH, offset: rawOffset >= 4 && rawOffset <= 48 ? rawOffset : 8, fontSize: Number.isFinite(fs) && fs >= 10 && fs <= 14 ? `${fs}px` : "", paddingLeft: Number.isFinite(pl) && pl >= 6 && pl <= 16 ? `${Math.round(pl)}px` : "", paddingRight: Number.isFinite(pr) && pr >= 6 && pr <= 16 ? `${Math.round(pr)}px` : "" };
        applyPlanHandleMetrics(matchedFloatingPill); return `${Math.round(innerHeight - refEntry.rect.bottom + delta)}px`;
      }
      applyPlanHandleMetrics(matchedFloatingPill); return `${Math.round(innerHeight - surfaceRect.top + 8)}px`;
    }
    function dockPillsInPlanDock() { if (planHandle && planHandle.parentElement !== planDock) planDock.appendChild(planHandle); if (runtimePill && (runtimePill.parentElement !== planDock || planDock.lastElementChild !== runtimePill)) planDock.appendChild(runtimePill); }
    function resetPillsHidden(clearCachedRow) { if (clearCachedRow) cachedNativePillRow = null; dockPillsInPlanDock(); applyPlanHandleMetrics(null); if (planDock?.style) planDock.style.gap = ""; delete planHandle.dataset.avoided; if (runtimePill) delete runtimePill.dataset.avoided; planDock.hidden = true; planHandle.hidden = true; if (runtimePill) runtimePill.hidden = true; liveBoard.hidden = true; }
    function placePlanHandle(allowNativeDock = true, vis = null) {
      if (!planDock || !planHandle || disposed) return false;
      const editor = visibleComposer(), surface = editor ? composerSurface(editor) : null, surfaceRect = surface?.getBoundingClientRect?.();
      if (!editor || !surface || !surfaceRect || surfaceRect.width <= 0 || surfaceRect.height <= 0) { resetPillsHidden(true); return false; }
      if (anchorResize && surface !== observedComposerSurface) { anchorResize.disconnect(); observedComposerSurface = surface; try { anchorResize.observe?.(surface); } catch {} }
      const showPlan = vis ? Boolean(vis.plan) : Boolean(allowNativeDock), showRuntime = vis ? Boolean(vis.runtime) : Boolean(allowNativeDock && hasValidTaskRuntime());
      if (!allowNativeDock || state.open || root?.classList?.contains?.("is-occluded") || (!showPlan && !showRuntime)) { resetPillsHidden(false); return true; }
      const shell = editor.closest?.('[data-slot="composer-shell"],[data-composer]') || surface.parentElement || surface, pillRow = findNativeComposerPillRow(shell, surfaceRect, surface, editor);
      if (pillRow) {
        const prependInRow = (el) => { if (el.parentElement !== pillRow || pillRow.firstElementChild !== el) { if (typeof pillRow.prepend === "function") pillRow.prepend(el); else if (typeof pillRow.insertBefore === "function") pillRow.insertBefore(el, pillRow.firstChild || null); else pillRow.appendChild?.(el); } };
        if (showPlan) {
          prependInRow(planHandle); planHandle.dataset.docked = "native";
          if (runtimePill) { if (showRuntime) { if (runtimePill.parentElement !== pillRow || runtimePill.previousElementSibling !== planHandle) { if (typeof planHandle.after === "function") planHandle.after(runtimePill); else if (typeof pillRow.insertBefore === "function") pillRow.insertBefore(runtimePill, planHandle.nextSibling || null); else pillRow.appendChild?.(runtimePill); } runtimePill.dataset.docked = "native"; } else if (runtimePill.parentElement !== planDock) planDock.appendChild(runtimePill); }
        } else { if (planHandle.parentElement !== planDock) planDock.appendChild(planHandle); if (runtimePill) { prependInRow(runtimePill); runtimePill.dataset.docked = "native"; } }
        applyPlanHandleMetrics(null); if (planDock?.style) planDock.style.gap = ""; delete planHandle.dataset.avoided; if (runtimePill) delete runtimePill.dataset.avoided; planDock.hidden = true;
      } else {
        dockPillsInPlanDock();
        const gap = 8, center = surfaceRect.left + surfaceRect.width / 2, allObs = findComposerTopObstructions(shell, surfaceRect, surface, editor);
        const scrollRef = allObs.find((o) => SCROLL_PILL_RE.test(`${o.el?.textContent || ""} ${o.el?.getAttribute?.("aria-label") || ""}`)) || null;
        const bottom = syncFloatingPillMetrics(scrollRef, surfaceRect), dockBotY = innerHeight - parseFloat(bottom), dockTopY = dockBotY - (matchedFloatingPill?.height || 24), rowObs = allObs.filter((o) => o.rect.bottom > dockTopY + 2 && o.rect.top < dockBotY - 2);
        const measureW = (el, fallback) => { let w = el?.getBoundingClientRect?.().width || 0; if (w > 0 || !el) return w || fallback; const pH = planDock.hidden, pV = planDock.style?.visibility ?? "", eH = el.hidden, eV = el.style?.visibility ?? ""; try { if (planDock.style) planDock.style.visibility = "hidden"; if (el.style) el.style.visibility = "hidden"; planDock.hidden = false; el.hidden = false; w = el.getBoundingClientRect?.().width || 0; } finally { el.hidden = eH; planDock.hidden = pH; if (el.style) el.style.visibility = eV; if (planDock.style) planDock.style.visibility = pV; } return w || fallback; };
        const hW = showPlan ? measureW(planHandle, 112) : 0, rW = showRuntime ? measureW(runtimePill, 72) : 0, pillW = Math.max(showPlan ? 72 : 56, showPlan && showRuntime ? hW + rW + 6 : (hW || rW));
        const minX = Math.max(8, Math.round(surfaceRect.left + 4)), rightEdge = Math.min(Math.round(innerWidth - 8), Math.round(surfaceRect.right - 4)), maxX = Math.max(minX, rightEdge - pillW);
        const findHit = (x, w = pillW, list = rowObs) => list.find((o) => o.rect.right > x - gap && o.rect.left < x + w + gap)?.rect || null;
        const centerLeft = Math.round(center - pillW / 2), centerHits = rowObs.filter((o) => o.rect.right > centerLeft - gap && o.rect.left < centerLeft + pillW + gap).map((o) => o.rect);
        const setAvoid = (pSide, rSide = pSide) => { if (pSide) planHandle.dataset.avoided = pSide; else delete planHandle.dataset.avoided; if (runtimePill) { if (rSide) runtimePill.dataset.avoided = rSide; else delete runtimePill.dataset.avoided; } };
        const flankRef = showPlan && showRuntime && scrollRef && centerHits.length ? scrollRef : null, flankLeft = flankRef ? Math.round(flankRef.rect.left - hW - gap) : 0, flankRight = flankRef ? Math.round(flankRef.rect.right + gap) : 0, flankOthers = flankRef ? rowObs.filter((o) => o !== flankRef) : null;
        if (flankRef && flankLeft >= minX && flankRight + rW <= rightEdge && !findHit(flankLeft, hW, flankOthers) && !findHit(flankRight, rW, flankOthers)) { Object.assign(planDock.style, { left: `${flankLeft}px`, bottom, transform: "none", gap: `${Math.round(flankRef.rect.width + gap * 2)}px` }); setAvoid("left", "right"); }
        else if (centerHits.length) {
          let placed = null;
          for (let x = Math.min(maxX, Math.floor(Math.min(...centerHits.map((r) => r.left)) - pillW - gap)), g = 0; x >= minX && g < 12; g++) { const hit = findHit(x); if (!hit) { placed = { x, side: "left" }; break; } x = Math.min(x - 1, Math.floor(hit.left - pillW - gap)); }
          if (!placed) for (let x = Math.max(minX, Math.ceil(Math.max(...centerHits.map((r) => r.right)) + gap)), g = 0; x <= maxX && g < 12; g++) { const hit = findHit(x); if (!hit) { placed = { x, side: "right" }; break; } x = Math.max(x + 1, Math.ceil(hit.right + gap)); }
          Object.assign(planDock.style, { left: `${placed ? placed.x : Math.max(8, Math.min(Math.max(8, Math.round(innerWidth - pillW - 8)), Math.max(minX, Math.min(maxX, centerLeft))))}px`, bottom, transform: "none", gap: "" }); setAvoid(placed?.side || "");
        } else { const clampedCenter = Math.max(8, Math.min(Math.max(8, Math.round(innerWidth - pillW - 8)), centerLeft)); Object.assign(planDock.style, clampedCenter === centerLeft ? { left: `${Math.round(center)}px`, bottom, transform: "translateX(-50%)", gap: "" } : { left: `${clampedCenter}px`, bottom, transform: "none", gap: "" }); setAvoid(""); }
        planHandle.dataset.docked = "floating"; if (runtimePill) runtimePill.dataset.docked = "floating";
      }
      planHandle.style.WebkitAppRegion = "no-drag"; if (runtimePill) runtimePill.style.WebkitAppRegion = "no-drag"; return true;
    }
    function positionPlanPopover() {
      if (!liveBoard || !planHandle || disposed) return;
      liveBoard.hidden = false;
      const width = Math.min(360, Math.max(240, innerWidth - 24)); liveBoard.style.width = `${width}px`;
      const anchor = planHandle.getBoundingClientRect(), left = Math.round(Math.max(8, Math.min(innerWidth - width - 8, anchor.left + anchor.width / 2 - width / 2)));
      const spaceAbove = Math.max(0, anchor.top - 16), spaceBelow = Math.max(0, innerHeight - anchor.bottom - 16), flipDown = spaceAbove < 150 && spaceBelow > spaceAbove;
      const maxHeight = Math.max(100, Math.min(380, flipDown ? spaceBelow : spaceAbove)); liveBoard.style.maxHeight = `${maxHeight}px`;
      const actualHeight = Math.min(maxHeight, Math.max(64, liveBoard.getBoundingClientRect?.().height || liveBoard.scrollHeight || 220));
      const top = flipDown ? Math.round(anchor.bottom + 8) : Math.max(8, Math.round(anchor.top - actualHeight - 8));
      liveBoard.dataset.placement = flipDown ? "bottom" : "top";
      Object.assign(liveBoard.style, { left: `${left}px`, width: `${width}px`, top: `${top}px`, maxHeight: `${maxHeight}px` });
    }
    function hasValidTaskRuntime(rt = taskRuntime) { return Boolean(rt && (rt.isRunning === true || (Number.isFinite(rt.elapsedMs) && rt.elapsedMs >= 0) || (Number.isFinite(rt.startedAtMs) && Number.isFinite(rt.completedAtMs) && rt.completedAtMs >= rt.startedAtMs))); }
    function taskRuntimeElapsedMs(rt = taskRuntime) { if (!rt) return null; if (rt.isRunning) return Number.isFinite(rt.startedAtMs) ? Math.max(0, Date.now() - rt.startedAtMs) : (Number.isFinite(rt.elapsedMs) ? Math.max(0, rt.elapsedMs) : 0); if (Number.isFinite(rt.elapsedMs) && rt.elapsedMs >= 0) return rt.elapsedMs; return Number.isFinite(rt.startedAtMs) && Number.isFinite(rt.completedAtMs) ? Math.max(0, rt.completedAtMs - rt.startedAtMs) : null; }
    function formatRuntimeMs(ms) { const sec = Math.max(0, Math.floor((Number(ms) || 0) / 1000)); if (sec < 60) return `${sec}s`; const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), s = sec % 60; return sec < 3600 ? `${m}m ${String(s).padStart(2, "0")}s` : `${h}h ${String(m).padStart(2, "0")}m`; }
    function stopRuntimeTimer() { if (runtimeTimer != null) { if (typeof clearInterval === "function") clearInterval(runtimeTimer); runtimeTimer = null; } }
    function syncRuntimeTimer(visible) { if (!disposed && visible && taskRuntime?.isRunning && Number.isFinite(taskRuntime.startedAtMs) && typeof setInterval === "function") { if (runtimeTimer == null) runtimeTimer = setInterval(() => { if (disposed || !runtimePill || runtimePill.hidden || !taskRuntime?.isRunning || !Number.isFinite(taskRuntime.startedAtMs)) { stopRuntimeTimer(); return; } renderRuntimePill(false); }, 1000); } else stopRuntimeTimer(); }
    function clearTaskRuntime(reposition = false) { taskRuntime = null; runtimePillSig = ""; stopRuntimeTimer(); if (runtimePill) { runtimePill.hidden = true; runtimePill.classList.remove("is-running"); runtimePill.innerHTML = ""; runtimePill.title = ""; runtimePill.removeAttribute?.("aria-label"); } if (reposition && !disposed) positionConversationTools(); }
    function renderRuntimePill(reposition = true) {
      if (!runtimePill || disposed) return;
      if (!hasValidTaskRuntime(taskRuntime)) { clearTaskRuntime(reposition); return; }
      const isRunning = taskRuntime.isRunning === true, sub = taskRuntime.activeSubagentCount || 0, text = formatRuntimeMs(taskRuntimeElapsedMs(taskRuntime));
      const tip = isRunning ? (sub > 0 ? tr(`运行时长 · ${sub} 个子代理运行中`, `Runtime · ${sub} ${sub === 1 ? "subagent" : "subagents"} running`) : tr("运行时长 · 运行中", "Runtime · Running")) : tr("运行时长 · 已完成", "Runtime · Completed");
      const sig = `${isRunning ? 1 : 0}\0${text}\0${tip}`;
      if (sig !== runtimePillSig) { runtimePillSig = sig; runtimePill.classList.toggle("is-running", isRunning); runtimePill.innerHTML = `<span class="hub-runtime-dot" aria-hidden="true"></span><span class="hub-runtime-text">${esc(text)}</span>`; runtimePill.title = tip; runtimePill.setAttribute("aria-label", `${tip} (${text})`); }
      if (reposition) positionConversationTools();
    }
    function onTaskRuntimeEvent(e) {
      if (disposed) return;
      const d = e && typeof e === "object" && "detail" in e ? e.detail : e; if (!d || typeof d !== "object") return;
      if (d.instanceId && window.__t3HudActiveInstanceId && d.instanceId !== window.__t3HudActiveInstanceId) return;
      const evEnv = typeof d.environmentId === "string" ? d.environmentId.trim().toLowerCase() : "", curEnv = String(activePlanRouteIdentity().environmentId || "").trim().toLowerCase();
      if (evEnv && curEnv && evEnv !== curEnv) return;
      const curTid = currentThreadId(), evTid = typeof d.threadId === "string" && d.threadId.trim() ? d.threadId.trim() : "";
      if (d.nonThreadRoute === "new" || curTid === "__NEW__" || curTid === "__ROUTE_invalid__") { clearTaskRuntime(true); return; }
      if (evTid && curTid && evTid !== curTid) return;
      if (d.ok === false || !d.taskRuntime || typeof d.taskRuntime !== "object") { clearTaskRuntime(true); return; }
      const rt = d.taskRuntime, numOrNull = (v) => (v !== null && v !== "" && v !== undefined && Number.isFinite(Number(v)) ? Number(v) : null);
      const next = { isRunning: rt.isRunning === true, mainRunning: rt.mainRunning === true, activeSubagentCount: Math.max(0, Math.floor(Number(rt.activeSubagentCount) || 0)), startedAtMs: numOrNull(rt.startedAtMs), completedAtMs: numOrNull(rt.completedAtMs), elapsedMs: numOrNull(rt.elapsedMs) };
      if (next.elapsedMs != null && next.elapsedMs < 0) next.elapsedMs = null;
      if (!hasValidTaskRuntime(next)) { clearTaskRuntime(true); return; }
      taskRuntime = next; renderRuntimePill(true);
    }
    function positionConversationTools() {
      if (!root || !liveBoard || disposed) return;
      placeTitleControls();
      const board = boardData(), available = (state.connected || remotePlanContextReady()) && !boardProblem() && hasActualPlan(board) && !boardMismatch();
      const hudPop = document.getElementById?.("t3-hud-popover"), hudPopBlocking = hudPop ? Boolean(hudPop.classList?.contains?.("visible") && hudPop.dataset?.mode !== "quota") : hudComposerPopoverOpen;
      const occluded = root.classList.contains("is-occluded"), canShow = !state.open && !occluded && !hudPopBlocking, wantPlan = available && canShow, wantRuntime = hasValidTaskRuntime() && canShow;
      const anchored = placePlanHandle(wantPlan || wantRuntime, { plan: wantPlan, runtime: wantRuntime }), showPlan = anchored && wantPlan, showRuntime = anchored && wantRuntime;
      if (planHandle) { planHandle.hidden = !showPlan; planHandle.classList.toggle("is-occluded", occluded); planHandle.setAttribute("aria-haspopup", "true"); planHandle.setAttribute("aria-controls", "t3-hub-live-board"); planHandle.setAttribute("aria-expanded", String(!!(showPlan && state.planOpen))); }
      if (runtimePill) { runtimePill.hidden = !showRuntime; runtimePill.classList.toggle("is-occluded", occluded); if (showRuntime) renderRuntimePill(false); }
      if (planDock) { planDock.hidden = !((showPlan && planHandle?.parentElement === planDock) || (showRuntime && runtimePill?.parentElement === planDock)); planDock.classList.toggle("is-occluded", occluded); }
      syncRuntimeTimer(showRuntime);
      if (!(showPlan && state.planOpen)) liveBoard.hidden = true; else { renderPlanPopoverContent(board); positionPlanPopover(); }
      renderArtifactDock();
    }

    function boardMismatch() {
      const remoteEnv = remotePlanEnvironmentId();
      if (cache.board?.remote === true) { const cur = currentThreadId(); return !remoteEnv || String(cache.board.environmentId || "").toLowerCase() !== remoteEnv.toLowerCase() || String(cache.board.threadId || "") !== cur || String(state.threadId || "") !== cur; }
      const route = routeHint(), prefixed = /^\/?_t3_env_(?:\/|[?#]|$)/i.test(route), explicitPair = route.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i);
      if (prefixed && (!explicitPair || /\/\//.test(route.replace(/[?#].*$/, "")))) return true;
      if (state.threadId === "__NEW__") {
        const projectId = route.match(new RegExp(`^/?(?:_t3_env_/)?(?:projects?|workspaces?)/(${UUID_RE})/(?:new|draft)(?:[/?#]|$)`, "i"))?.[1];
        return !projectId || state.context?.draftProjectVerified !== true || state.context?.threadId !== "__NEW__" || String(state.context?.projectId || "").toLowerCase() !== projectId.toLowerCase() || !state.projectRoot || state.context?.projectRoot !== state.projectRoot;
      }
      const candidate = explicitPair || route.match(/^\/?([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/);
      let routeEnvId = candidate?.[1], routeThreadId = candidate?.[2];
      try { if (candidate) { routeEnvId = decodeURIComponent(routeEnvId); routeThreadId = decodeURIComponent(routeThreadId); } } catch { return true; }
      const pair = candidate && !/^(?:projects?|workspaces?)$/i.test(routeEnvId) && (explicitPair || !/^(?:threads|_chat)$/i.test(routeEnvId)) ? candidate : null;
      if (pair && (String(state.context?.environmentId || "").toLowerCase() !== routeEnvId.toLowerCase() || String(state.threadId || "") !== routeThreadId || !state.projectRoot || state.context?.projectRoot !== state.projectRoot)) return true;
      const contextId = state.context?.threadId || state.context?.thread?.id;
      if (!pair && currentThreadId() !== (state.threadId || "__NEW__")) return true;
      return !!(contextId && state.threadId && String(contextId) !== String(state.threadId));
    }
    function projectContextReady() { return Boolean(state.connected && !contextLoading && state.projectRoot && state.context?.threadId && state.context?.projectRoot === state.projectRoot && routeKey() === lastRoute && !boardMismatch()); }
    function projectWriteReady(scope = "project") { if (scope !== "project" || projectContextReady()) return true; toast(tr("请先确认当前项目，等待连接完成后重试", "Wait for the current project to connect and retry"), true); return false; }
    function boardProblem() {
      if (cache.board?.remote === true) return boardMismatch() ? tr("会话未匹配", "Session mismatch") : errors.board ? tr("远程计划暂不可用", "Remote plan unavailable") : "";
      if (contextLoading) return tr("读取中", "Loading");
      if (!state.connected) return /无法确认(?:新)?会话所属项目/.test(state.contextError) ? tr("未确认所属项目", "Project not identified") : state.contextError ? tr("连接失败", "Connection failed") : tr("读取中", "Loading");
      if (boardMismatch() || errors.board?.code === "board_thread_mismatch") return tr("会话未匹配", "Session mismatch");
      if (errors.board) return tr("读取失败，请刷新", "Read failed; refresh");
      if (cache.board?.planReadError === "too_large") return tr("计划文件过大，暂无法显示", "Plan file is too large to display");
      if (cache.board?.planReadError === "unsafe_path") return tr("计划路径无法安全确认", "Plan path cannot be verified safely");
      if (cache.board?.planReadError) return tr("计划读取失败", "Could not read the plan");
      return cache.board ? "" : tr("读取中", "Loading");
    }
    function boardData() {
      const raw = cache.board?.board || cache.board || {};
      const steps = items(raw, ["steps", "items", "plan"]).map((step, i) => {
        if (typeof step === "string") step = { text: step };
        const s = String(step.status || step.state || (step.completed ? "completed" : "pending")).replace(/_/g, "-");
        return { ...step, id: step.id ?? String(i), text: step.text || step.title || step.content || step.step || "", status: /^(completed|done|success|succeeded)$/.test(s) ? "completed" : /^(in-progress|running|active|started)$/.test(s) ? "in-progress" : "pending" };
      });
      const completed = Number(raw.progress?.completed ?? steps.filter((s) => s.status === "completed").length) || 0, total = Number(raw.progress?.total ?? steps.length) || 0;
      return { ...raw, steps, progress: { completed, total }, subagents: items(raw, ["subagents", "runs", "delegates"]), artifacts: items(raw, ["artifacts", "documents"]) };
    }
    function planStepProgress(board = boardData()) {
      const steps = Array.isArray(board.steps) ? board.steps : [], total = Math.max(0, Number(board.progress?.total) || steps.length || 0);
      if (!total) return { current: 0, total: 0, completed: 0, done: false, percent: 0, label: tr("查看计划", "View plan") };
      const completed = Math.max(0, Number(board.progress?.completed) || 0), activeIdx = steps.findIndex((s) => s.status === "in-progress"), pendingIdx = steps.findIndex((s) => s.status !== "completed" && s.status !== "in-progress");
      const done = steps.length ? steps.length >= total && steps.slice(0, total).every((s) => s.status === "completed") : completed >= total;
      const current = Math.min(total, Math.max(1, activeIdx >= 0 ? activeIdx + 1 : pendingIdx >= 0 ? pendingIdx + 1 : done ? total : completed + 1));
      return { current, total, completed, done, percent: done ? 100 : Math.round(current / total * 100), label: done ? tr(`第 ${total} / ${total} 步 · 已完成`, `Step ${total} of ${total} · complete`) : tr(`第 ${current} / ${total} 步`, `Step ${current} of ${total}`) };
    }
    function activePlanRouteIdentity() {
      const src = String(routeHint() || ""), path = (src.includes("#") ? src.slice(src.lastIndexOf("#") + 1) : src).split(/[?#]/, 1)[0];
      let environmentId = "", routeThreadId = "", explicitEnvironment = false, match = path.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i);
      if (match) { environmentId = match[1]; routeThreadId = match[2]; explicitEnvironment = true; }
      else { match = path.match(/^\/?([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/); if (match && new RegExp(`^${UUID_RE}$`, "i").test(match[1])) { environmentId = match[1]; routeThreadId = match[2]; } }
      try { if (environmentId) environmentId = decodeURIComponent(environmentId); if (routeThreadId) routeThreadId = decodeURIComponent(routeThreadId); } catch { return { environmentId: "", threadId: "" }; }
      const threadId = currentThreadId();
      if (!environmentId || !routeThreadId || routeThreadId !== threadId || (!explicitEnvironment && !new RegExp(`^${UUID_RE}$`, "i").test(environmentId))) return { environmentId: "", threadId };
      return { environmentId, threadId, explicitEnvironment };
    }
    function remotePlanProject(environmentId, threadId) {
      if (!environmentId || !threadId || typeof window.__t3HudRemoteProject !== "function") return null;
      try {
        const p = window.__t3HudRemoteProject({ environmentId, threadId }), pr = p?.projectRoot;
        const ok = typeof pr === "string" && (/^\//.test(pr) || /^[A-Za-z]:[\\/]/.test(pr)) && pr.trim() === pr && !/[\u0000-\u001f\u007f]/.test(pr) && !pr.split(/[\\/]+/).includes("..");
        return p?.environmentId === environmentId && p?.threadId === threadId && ok ? { environmentId, threadId, projectRoot: pr } : null;
      } catch { return null; }
    }
    function isRemotePlanContext() { return state.context?.remote === true || state.context?.isRemote === true || state.context?.environment?.remote === true; }
    function verifiedLocalPlanContext({ environmentId, threadId } = activePlanRouteIdentity()) {
      const ctx = state.context, localEnv = ctx?.environmentId || ctx?.environment?.id;
      return !!(state.connected && !contextLoading && !isRemotePlanContext() && environmentId && String(localEnv || "").toLowerCase() === environmentId.toLowerCase() && threadId === state.threadId && threadId === (ctx?.threadId || ctx?.thread?.id) && state.projectRoot && state.projectRoot === ctx?.projectRoot);
    }
    function remotePlanEnvironmentId() {
      if (!state.threadId || state.threadId === "__NEW__") return "";
      const id = activePlanRouteIdentity(), envId = id.environmentId;
      if (!envId || id.threadId !== String(state.threadId) || verifiedLocalPlanContext(id)) return "";
      const explicitRemote = isRemotePlanContext();
      if (contextLoading && !explicitRemote) return "";
      return (remotePlanProject(envId, id.threadId) || explicitRemote || (!state.context && !!state.contextError)) ? envId : "";
    }
    function remotePlanContextReady() { const envId = remotePlanEnvironmentId(), b = cache.board; return !!envId && b?.remote === true && String(b.environmentId || "").toLowerCase() === envId.toLowerCase() && String(b.threadId || "") === currentThreadId(); }
    function normalizeRemoteThreadPlan(projection, environmentId, threadId, projectRoot = "") {
      if (String(projection?.thread?.id || "") !== threadId) throw new Error("remote thread mismatch");
      const plans = Array.isArray(projection.plans) ? projection.plans : [];
      const turns = [...items(projection, ["turnItems"]), ...items(projection, ["visibleTurnItems"])].map((t) => t?.item && typeof t.item === "object" ? { ...t.item, parentItemId: t.item.parentItemId ?? t.parentItemId, parent_item_id: t.item.parent_item_id ?? t.parent_item_id, ordinal: Number.isFinite(t.item.ordinal) ? t.item.ordinal : t.ordinal } : t);
      const extractRemotePlanUpdateItem = () => {
        const toolTypes = ["mcp_tool_call", "dynamic_tool", "dynamic_tool_call", "tool_call"], doneStatuses = new Set(["completed", "succeeded", "success", "done"]);
        const firstText = (...vals) => vals.find((v) => typeof v === "string" && v) || "", knownServer = /^(?:t3[_-](?:hub|code)|briking[_-]t3[_-]hub)$/i;
        const normRoot = (v) => v.replace(/[\\/]+$/, "") || (v.startsWith("/") ? "/" : v), expectedRoot = typeof projectRoot === "string" && projectRoot ? normRoot(projectRoot) : "";
        let newest = null;
        for (const item of turns) {
          if (!item || typeof item !== "object" || !toolTypes.includes(String(item.type || item.kind || "")) || item.parentItemId || item.parent_item_id) continue;
          if ((item.threadId && String(item.threadId) !== threadId) || (item.thread?.id && String(item.thread.id) !== threadId)) continue;
          if (!doneStatuses.has(String(item.status || "").toLowerCase()) || item.output?.isError === true) continue;
          const name = firstText(item.toolName, item.tool, item.name), server = firstText(item.serverName, item.server);
          const qualified = /^(?:mcp__(.+)__plan_update|([\w.-]+)\.plan_update)$/.exec(name);
          const mcpSrc = item.toolSource?.kind === "integration" ? firstText(item.toolSource.key) : "", srcNs = /^mcp:([\w.-]+)$/.exec(mcpSrc)?.[1] || "";
          const qNs = qualified?.[1] || qualified?.[2] || "", nss = [qNs, server, srcNs].filter(Boolean);
          if (nss.length > 1 && new Set(nss.map((ns) => ns.toLowerCase())).size > 1) continue;
          const ns = qNs || server || srcNs; if (!Boolean(qualified || name === "plan_update") || !knownServer.test(ns)) continue;
          const args = item.input ?? item.arguments; if (!args || typeof args !== "object" || Array.isArray(args)) continue;
          if (args.threadId != null && args.threadId !== "" && args.threadId !== threadId) continue;
          if (args.projectRoot != null && args.projectRoot !== "" && (typeof args.projectRoot !== "string" || !expectedRoot || normRoot(args.projectRoot) !== expectedRoot)) continue;
          const cleared = args.clear === true; if (!cleared && !Array.isArray(args.steps)) continue;
          const steps = cleared ? [] : args.steps.slice(0, 300).flatMap((st, i) => {
            if (!st || typeof st !== "object" || typeof st.text !== "string" || !st.text.trim() || typeof st.status !== "string") return [];
            const rs = st.status.toLowerCase().trim().replace(/_/g, "-");
            return [{ id: (firstText(st.id) || `step-${i + 1}`).slice(0, 120), text: st.text.slice(0, 2000), status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending" }];
          });
          if (!cleared && !steps.length) continue;
          const updatedAt = firstText(item.updatedAt, item.completedAt, item.startedAt), callTime = [item.startedAt, item.updatedAt, item.completedAt].map((v) => typeof v === "string" && v ? Date.parse(v) : NaN).find(Number.isFinite) || 0;
          const ordinal = Number.isFinite(item.ordinal) ? item.ordinal : 0, candidate = { steps, cleared, updatedAt, callTime };
          if (!newest || callTime > newest.callTime || (callTime === newest.callTime && (ordinal > newest.ordinal || (ordinal === newest.ordinal && cleared && !newest.candidate.cleared)))) newest = { candidate, callTime, ordinal };
        }
        return newest?.candidate || null;
      };
      const matches = [];
      for (const plan of plans) {
        const kind = String(plan?.kind || plan?.type || ""), planId = String(plan?.id || plan?.planId || "");
        if (String(plan?.threadId || "") !== threadId || String(plan?.status || "").toLowerCase() === "superseded" || !["todo_list", "proposed_plan"].includes(kind) || !planId) continue;
        const update = turns.filter((t) => String(t?.threadId || t?.thread?.id || projection.thread.id || "") === threadId && String(t?.type || t?.kind || "") === kind && String(t?.planId || t?.payload?.planId || "") === planId).sort((a, b) => String(b.updatedAt || "").localeCompare(String(a.updatedAt || "")))[0];
        if (update) matches.push({ plan, updatedAt: update.updatedAt || plan.updatedAt || "" });
      }
      matches.sort((a, b) => String(b.updatedAt || "").localeCompare(String(a.updatedAt || "")));
      const latest = matches[0]?.plan, nativeUpdatedAt = matches[0]?.updatedAt || "", nativeTime = Date.parse(nativeUpdatedAt) || 0;
      const toolPlan = extractRemotePlanUpdateItem(), toolTime = toolPlan ? (Date.parse(toolPlan.updatedAt || "") || toolPlan.callTime || 0) : 0;
      if (toolPlan && (!latest || toolTime > nativeTime || (toolTime === nativeTime && toolPlan.cleared === true))) {
        return { remote: true, environmentId, threadId, source: "t3-connect-plan-update", planStatus: toolPlan.cleared ? "" : "active", planMarkdown: "", steps: toolPlan.steps, updatedAt: toolPlan.updatedAt, ...(toolPlan.cleared ? { cleared: true } : {}), subagents: [], artifacts: [] };
      }
      const steps = (Array.isArray(latest?.steps) ? latest.steps : []).map((step, i) => {
        const rs = String(typeof step === "object" ? step.status || step.state || "pending" : "pending").toLowerCase().replace(/_/g, "-");
        return { id: typeof step === "object" ? String(step.id ?? i) : String(i), text: String(typeof step === "string" ? step : step?.text || step?.title || step?.content || step?.step || ""), status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending" };
      });
      return { remote: true, environmentId, threadId, source: "t3-connect", planStatus: latest?.status || "", planMarkdown: typeof latest?.markdown === "string" ? latest.markdown : "", steps, updatedAt: nativeUpdatedAt, subagents: [], artifacts: [] };
    }
    async function planMirrorRelativePath(threadId) {
      let key = String(threadId || "");
      if (new RegExp(`^${UUID_RE}$`, "i").test(key)) key = key.toLowerCase();
      else {
        const cryptoApi = window.crypto?.subtle ? window.crypto : globalThis.crypto; if (!cryptoApi?.subtle || typeof TextEncoder !== "function") throw new Error("remote plan unavailable");
        const bytes = new Uint8Array(await cryptoApi.subtle.digest("SHA-256", new TextEncoder().encode(`t3-hub-plan-mirror-v1\0${key}`))), hex = [...bytes].map((v) => v.toString(16).padStart(2, "0")).join("").slice(0, 32).split("");
        hex[12] = "5"; hex[16] = ((parseInt(hex[16], 16) & 0x3) | 0x8).toString(16); const c = hex.join(""); key = `${c.slice(0, 8)}-${c.slice(8, 12)}-${c.slice(12, 16)}-${c.slice(16, 20)}-${c.slice(20)}`;
      }
      return `.t3-hub/plans/${key}.json`;
    }
    function normalizeRemotePlanMirror(contents, environmentId, threadId, projectRoot) {
      if (typeof contents !== "string" || !contents.trim()) return null;
      if (contents.length > 262144) throw new Error("remote plan unavailable");
      let m; try { m = JSON.parse(contents); } catch { throw new Error("remote plan unavailable"); }
      const isClear = m?.cleared === true, isUnavail = m?.unavailable === true;
      if (m?.schemaVersion !== 1 || String(m.threadId || "") !== threadId || typeof projectRoot !== "string" || m.projectRoot !== projectRoot || !Array.isArray(m.steps) || !Number.isFinite(Date.parse(m.updatedAt || "")) || (isClear && (isUnavail || m.source !== "hub-clear")) || (isUnavail && m.source !== "hub-unavailable") || (!isClear && !isUnavail && m.source !== "hub-mcp")) throw new Error("remote plan unavailable");
      const steps = isClear || isUnavail ? [] : m.steps.slice(0, 300).map((s, i) => {
        const rs = String(s?.status || "pending").toLowerCase().replace(/_/g, "-");
        return { id: String(s?.id ?? i).slice(0, 120), text: String(s?.text || "").slice(0, 2000), status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending" };
      });
      return { remote: true, environmentId, threadId, source: isUnavail ? "hub-mirror-unavailable" : "hub-mirror", planStatus: "active", planMarkdown: "", steps, updatedAt: m.updatedAt, cleared: isClear, unavailable: isUnavail, subagents: [], artifacts: [] };
    }
    function newestRemotePlan(nativePlan, mirroredPlan) {
      if (!mirroredPlan) return nativePlan; if (!nativePlan) return mirroredPlan;
      const nu = Date.parse(nativePlan.updatedAt || "") || 0, mu = Date.parse(mirroredPlan.updatedAt || "") || 0;
      if (mu > nu) return mirroredPlan; if (nu > mu) return nativePlan;
      return nativePlan.cleared === true && !mirroredPlan.cleared ? nativePlan : (mirroredPlan.cleared || mirroredPlan.unavailable ? mirroredPlan : nativePlan);
    }
    function boardSourceLabel(source) {
      const name = typeof source === "object" ? source?.label || source?.kind || source?.type : source;
      if (/plan[-_]?update/i.test(name || "")) return tr("Hub 打卡", "Hub plan");
      return /native|t3/i.test(name || "") ? tr("T3 原生", "T3 native") : /agy|brain|antigravity/i.test(name || "") ? "AGY Brain" : tr("Hub 打卡", "Hub plan");
    }
    function hasActualPlan(board = boardData()) { return board.steps.length > 0 || !!String(board.planMarkdown || "").trim(); }

    function formatArtifactBytes(bytes) { if (bytes == null || !Number.isFinite(Number(bytes))) return ""; const n = Number(bytes); return n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB` : `${(n / 1048576).toFixed(1)} MB`; }
    function setArtifactDockEnabled(enabled) { state.artifactDockEnabled = Boolean(enabled); storageSet("t3-hub-artifact-dock-v1", state.artifactDockEnabled ? "true" : "false"); if (!state.artifactDockEnabled) { state.artifactDockOpen = false; state.artifactMenuIndex = null; state.dockPreview = null; } renderArtifactDock(); if (state.hubSettingsOpen) renderHubSettingsPanel(); }
    function resolveSettingsTab(tab) { if (!tab) return state.hubSettingsTab || "general"; if (["general", "resources", "plugins"].includes(tab) || settingsTabs.has(tab)) { state.pluginHighlightId = ""; return tab; } if (tab === "memory") { state.pluginHighlightId = "t3-hub-memory"; return "plugins"; } return "general"; }
    function setHubSettingsOpen(open, tab = null) {
      imeComposing = false; state.hubSettingsOpen = Boolean(open);
      if (tab != null) state.hubSettingsTab = resolveSettingsTab(tab); else if (!["general", "resources", "plugins"].includes(state.hubSettingsTab) && !settingsTabs.has(state.hubSettingsTab)) state.hubSettingsTab = "general";
      if (state.hubSettingsOpen && state.open) setOpen(false, false); if (settingsPanel) settingsPanel.hidden = !state.hubSettingsOpen;
      renderArtifactDock(); if (state.hubSettingsOpen) { renderHubSettingsPanel(); activateSettingsTab(state.hubSettingsTab); }
    }
    function activateSettingsTab(tab) {
      if (tab === "general") { refreshOfficialTelemetry(); if (!state.autoHotUpdateLoaded) loadHudUpdateConfig(); if (!cache.guardian && !state.guardianLoading) loadGuardianStatus(); }
      else if (tab === "resources") { if (!cache.providerResources && !state.providerResLoading) loadProviderResources(); }
      else if (tab === "plugins") { if (!cache.hubPlugins && !state.hubPluginsLoading) loadHubPlugins(); }
      else if (settingsTabs.has(tab)) { try { settingsTabs.get(tab)?.onActivate?.(); } catch {} }
    }
    async function loadProviderResources(force = false) {
      if (disposed || (state.providerResLoading && !force)) return;
      state.providerResLoading = true; delete errors.providerResources; if (state.hubSettingsOpen) renderHubSettingsPanel();
      try { const d = await request("providerResources:list", {}); if (!disposed) { cache.providerResources = d; delete errors.providerResources; } }
      catch (e) { if (!disposed) errors.providerResources = e; } finally { state.providerResLoading = false; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    async function toggleProviderResourceItem(element) {
      const { provider, kind, id, sourceFile, sourceDir } = element.dataset, nextEnabled = element.getAttribute("aria-checked") !== "true", syncAllProviders = kind === "skills" && state.skillSyncAllProviders === true;
      await busy(`prov-res:${provider}:${kind}:${id}`, element, async () => {
        const res = await request("providerResources:toggle", { provider, kind, id, enabled: nextEnabled, sourceFile: sourceFile || undefined, sourceDir: sourceDir || undefined, syncAllProviders }); if (disposed) return;
        await loadProviderResources(true);
        const synced = Array.isArray(res?.syncedProviders) ? res.syncedProviders : [], nFiles = Array.isArray(res?.syncedFiles) ? res.syncedFiles.length : (Number.isInteger(res?.syncedFiles) ? res.syncedFiles : 0);
        if (syncAllProviders && synced.length > 1) toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"} · 已同步 ${synced.length} 端 (${synced.join("、")})`, `${id} ${nextEnabled ? "enabled" : "disabled"} · synced across ${synced.length} providers (${synced.join(", ")})`));
        else if (nFiles > 1) toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"} · 已同步 ${nFiles} 份配置`, `${id} ${nextEnabled ? "enabled" : "disabled"} · synced ${nFiles} config files`));
        else toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"}`, `${id} ${nextEnabled ? "enabled" : "disabled"}`));
      });
    }
    async function loadGuardianStatus() {
      if (disposed || state.guardianLoading) return; state.guardianLoading = true;
      try { const d = await request("guardian:status", {}); if (!disposed) { cache.guardian = d; delete errors.guardian; } } catch (e) { if (!disposed) errors.guardian = e; }
      finally { state.guardianLoading = false; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    async function toggleGuardian() {
      if (disposed || state.guardianUpdating) return; const nextEnabled = cache.guardian?.enabled !== true; state.guardianUpdating = true; if (state.hubSettingsOpen) renderHubSettingsPanel();
      try { const res = await request("guardian:set", { enabled: nextEnabled }); if (!disposed) { cache.guardian = res; toast(nextEnabled ? tr("T3 升级自动防掉线守护已开启", "Upgrade anti-drop guardian enabled") : tr("T3 升级防掉线守护已关闭", "Upgrade anti-drop guardian disabled")); } }
      catch (e) { if (!disposed) toast(errorText(e), true); } finally { state.guardianUpdating = false; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    async function loadHubPlugins(force = false) {
      if (disposed || (state.hubPluginsLoading && !force)) return; state.hubPluginsLoading = true; delete errors.hubPlugins; if (state.hubSettingsOpen) renderHubSettingsPanel();
      try { const d = await request("hubPlugins:list", {}); if (!disposed) { cache.hubPlugins = d; delete errors.hubPlugins; } } catch (e) { if (!disposed) errors.hubPlugins = e; }
      finally { state.hubPluginsLoading = false; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    function tryMountLocalPlugin(id) { if (!id || disposed) return false; consumePendingPlugins(); if (!pluginHost.isMounted(id)) pluginHost.mount(id); return pluginHost.isMounted(id); }
    function isLocalInstallAdminError(v) { const c = v?.code || v?.error?.code || (typeof v?.error === "string" ? v.error : ""), m = typeof v?.message === "string" ? v.message : (typeof v?.error?.message === "string" ? v.error.message : ""); return c === "LOCAL_INSTALL_REQUIRES_ADMIN" || /LOCAL_INSTALL_REQUIRES_ADMIN/.test(m); }
    function rpcFailureError(res, fb) { const err = new Error(res?.error?.message || res?.error || res?.message || fb); err.code = res?.error?.code || res?.code; return err; }
    function isPluginBusy(id) { const pid = String(id || "").trim(); return Boolean(pid && pending.has(`plugin-op:${pid}`)); }
    function anyPluginBusy() { for (const k of pending) if (k.startsWith("plugin-op:")) return true; return false; }
    async function runPluginMutation(id, element, work) {
      const lockId = String(id || "").trim() || "install", key = `plugin-op:${lockId}`;
      if (pending.has(key) || disposed) return;
      state.hubPluginBusyId = lockId;
      try { await busy(key, element, async () => { if (state.hubSettingsOpen) renderHubSettingsPanel(); await work(); }); }
      finally { if (state.hubPluginBusyId === lockId) state.hubPluginBusyId = ""; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    async function finishPluginLoad(pid, res, verbZh, verbEn) {
      const localMounted = pid ? tryMountLocalPlugin(pid) : false, name = res?.plugin?.displayName || res?.plugin?.name || pid || tr("插件", "Plugin");
      const hasUi = res?.hotReload !== "not_required" && (res?.plugin?.hasUi !== false);
      const restartRequired = res?.hotReload === "restart_required";
      const explicitFail = hasUi && !restartRequired && (res?.ok === false || res?.mounted === false || Boolean(res?.injectError));
      const mountedOk = hasUi && !restartRequired && !explicitFail && localMounted;
      const reason = String(res?.injectError || "").trim() || tr("热加载未完成", "Hot-reload did not complete");
      if (pid) { if (mountedOk || !hasUi || restartRequired) delete state.pluginLoadErrors[pid]; else state.pluginLoadErrors[pid] = reason; }
      await loadHubPlugins(true); renderChrome(); placeTitleControls(); if (state.hubSettingsOpen) renderHubSettingsPanel();
      if (restartRequired) { toast(tr(`${name} 已${verbZh}，需重启 T3 或刷新窗口生效`, `${name} ${verbEn.toLowerCase()}; restart T3 or reload the window to take effect`)); return true; }
      if (mountedOk) { toast(tr(`已${verbZh}并热加载 ${name}`, `${verbEn} & hot-loaded ${name}`)); return true; }
      if (!hasUi) { toast(tr(`已${verbZh} ${name}`, `${verbEn} ${name}`)); return true; }
      toast(tr(`${name} 已${verbZh}，但热加载失败：${reason}`, `${name} ${verbEn.toLowerCase()}, but hot-reload failed: ${reason}`), true); return false;
    }
    function installHubPlugin(payload, element) {
      const k = payload?.id || payload?.sourcePath || "install", adminMsg = tr("请从官方市场一键安装，或通过本机可信 CLI 安装自定义目录插件", "Install from the official marketplace, or use the trusted local CLI for custom plugin folders");
      return runPluginMutation(k, element, async () => {
        let res; try { res = await hubRpc("hubPlugins:install", payload); } catch (e) { if (isLocalInstallAdminError(e)) { toast(adminMsg, true); return; } throw e; }
        if (disposed) return;
        if (isLocalInstallAdminError(res)) { toast(adminMsg, true); return; }
        if ((res?.ok === false || res?.success === false) && res?.installed !== true) throw rpcFailureError(res, tr("安装插件失败", "Failed to install plugin"));
        const pid = res?.id || res?.plugin?.id || payload?.id || "";
        if (pid && state.pluginHighlightId === pid) state.pluginHighlightId = "";
        if (payload?.sourcePath) state.hubPluginInstallInput = "";
        await finishPluginLoad(pid, res, "安装", "Installed");
      });
    }
    function installHubPluginFromInput(element) {
      const raw = String(state.hubPluginInstallInput || "").trim();
      if (!raw) { toast(tr("请输入本地插件文件夹路径或插件 ID", "Enter a local plugin folder path or plugin ID"), true); return; }
      if (/^(?:~\/|\.{1,2}\/|\/|[A-Za-z]:[\\/])/.test(raw) || raw.includes("/") || raw.includes("\\")) return installHubPlugin({ sourcePath: raw }, element);
      const low = raw.toLowerCase(), matched = (Array.isArray(cache.hubPlugins?.catalog) ? cache.hubPlugins.catalog : []).find((p) => [p.id, p.name, p.displayName].some((v) => String(v || "").toLowerCase() === low));
      return installHubPlugin(matched ? { id: matched.id } : { sourcePath: raw }, element);
    }
    function toggleHubPluginEnabled(id, enabled, element, verbZh = "启用", verbEn = "Enabled") {
      if (!id || disposed) return;
      return runPluginMutation(id, element, async () => {
        const res = await hubRpc("hubPlugins:setEnabled", { id, enabled: Boolean(enabled) }); if (disposed) return;
        if ((res?.ok === false || res?.success === false) && !(enabled && (res?.enabled === true || res?.installed === true || res?.injectError))) throw rpcFailureError(res, tr("切换插件状态失败", "Failed to update plugin state"));
        if (!enabled) {
          pluginHost.unmount(id); delete state.pluginLoadErrors[id];
          await loadHubPlugins(true); renderChrome(); placeTitleControls(); if (state.hubSettingsOpen) renderHubSettingsPanel();
          toast(tr(`已停用 ${res?.plugin?.displayName || res?.plugin?.name || id}，内存已释放（数据已保留）`, `Disabled ${res?.plugin?.displayName || res?.plugin?.name || id}; memory freed (data preserved)`)); return;
        }
        await finishPluginLoad(id, res, verbZh, verbEn);
      });
    }
    function retryHubPluginLoad(id, element) { return toggleHubPluginEnabled(id, true, element, "加载", "Loaded"); }
    function uninstallHubPlugin(id, element) {
      if (!id || disposed) return;
      return runPluginMutation(id, element, async () => {
        await request("hubPlugins:uninstall", { id }); if (disposed) return;
        pluginHost.unmount(id); pluginFactories.delete(id); delete state.pluginLoadErrors[id];
        await loadHubPlugins(true); renderChrome(); placeTitleControls(); if (state.hubSettingsOpen) renderHubSettingsPanel();
        toast(tr(`已卸载 ${id}，本地数据已完整保留`, `Uninstalled ${id}; local data preserved`));
      });
    }
    async function refreshOfficialTelemetry(patch) {
      if (officialTelemetry.busy) return;
      officialTelemetry.busy = true; officialTelemetry.error = ""; renderHubSettingsPanel();
      try { officialTelemetry.status = await request(patch ? "settings:officialTelemetry:update" : "settings:officialTelemetry:get", patch); }
      catch (e) { if (!patch) officialTelemetry.status = null; officialTelemetry.error = `${patch ? tr("保存失败", "Save failed") : tr("读取失败", "Could not read status")} (${e.message})`; }
      finally { officialTelemetry.busy = false; if (!disposed) renderHubSettingsPanel(); }
    }
    function renderOfficialTelemetry() {
      const { status, busy: isBusy, error } = officialTelemetry, config = status?.configurationError ? null : status?.config, enabled = config?.disableOfficialTelemetry, runtime = status?.runtime, unknown = tr("未核实", "Unverified");
      const rtLabels = { applied: tr("关闭设置已生效", "Opt-out active"), partial: tr("部分关闭（启动环境）", "Partly disabled (launch environment)"), "not-enabled": tr("启动时未启用拦截", "Launch opt-out inactive"), "not-running": tr("T3 未运行", "T3 is not running") };
      const pfLabels = { managed: tr("已写入托管块", "Managed block present"), manual: tr("检测到手动配置", "Manual setting detected"), unconfigured: tr("未配置", "Unconfigured"), unreadable: tr("无法读取或托管块异常", "Unreadable or invalid managed block") };
      const plLabels = { "locked-off": tr("策略锁定关闭产品遥测和 Relay 追踪", "Policy disables product telemetry and relay traces"), missing: tr("未找到策略文件", "No policy file"), "not-enforced": tr("策略未要求关闭", "Policy does not disable telemetry"), invalid: tr("策略文件无效", "Invalid policy file"), unreadable: tr("无法读取策略文件", "Policy file unreadable") };
      const applied = runtime?.state === "applied" && !runtime?.restartRequired, pendingRestart = runtime?.restartRequired === true;
      const rtLabel = pendingRestart ? tr("待重启生效", "Pending restart") : rtLabels[runtime?.state] || unknown, toggleLabel = tr("关闭官方遥测与账号追踪", "Disable official telemetry & account tracking");
      const restart = pendingRestart ? `<p class="hub-hint" style="margin:0">${esc(tr("当前任务结束后，完全退出 T3，再打开 T3 Code HUD 即可应用。", "After your current work finishes, quit T3 and reopen T3 Code HUD to apply."))}</p>` : "";
      const directPending = enabled && status?.profile === "unconfigured" ? `<p class="hub-hint" style="margin:0">${esc(tr("通过 HUD 启动时，会自动补齐直接打开官方 App 的设置。", "Starting through the HUD will also set up the opt-out for direct app launches."))}</p>` : "";
      const statusError = error || (status?.configurationError ? tr("HUD 配置无法读取", "HUD configuration is unreadable") : "");
      return `<section class="hub-set-sec" aria-labelledby="t3-hub-telemetry-title"><div class="hub-set-sec-title"><span id="t3-hub-telemetry-title">${esc(tr("T3 官方遥测", "Official Telemetry"))}</span><button type="button" class="hub-arc-btn" data-action="refresh-official-telemetry" ${isBusy ? "disabled" : ""}>${esc(tr("刷新", "Refresh"))}</button></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(toggleLabel)}</strong><small>${esc(tr("一次设置同时用于 HUD 启动和直接打开官方 App。多台电脑的用量汇总照常显示。", "Applies to HUD launches and direct launches of the official app. Usage totals across your connected devices remain available."))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-official-telemetry" aria-label="${esc(toggleLabel)}" aria-checked="${config ? enabled === true : "mixed"}" ${isBusy || !config ? "disabled" : ""}><span></span></button></div><div class="hub-set-foot"><div role="status"><span class="hub-badge"><span aria-hidden="true" style="color:${applied ? "#16a34a" : pendingRestart ? "#b45309" : "inherit"}">${applied || pendingRestart ? "●" : "○"}</span>${esc(rtLabel)}</span></div>${restart}${directPending}${statusError ? `<p class="hub-error" role="alert">${esc(statusError)}</p>` : ""}<details><summary>${esc(tr("查看详细状态", "View status details"))}</summary><p class="hub-hint">${esc(tr("直开官方 App", "Direct app launch"))} · ${esc(pfLabels[status?.profile] || unknown)}<br>${esc(tr("系统策略文件", "System policy file"))} · ${esc(plLabels[status?.policy] || unknown)}</p><p class="hub-hint">${esc(tr("运行状态依据本机桌面进程的关闭设置。HUD 启动会关闭官方遥测上报、账号哈希归因、本机 Relay 和 OTLP 导出。模型请求、手机活动通知和其他设备的 Relay 追踪走各自的通道。", "Runtime status is based on opt-out flags verified in this desktop process. HUD launches disable official telemetry reporting, hashed account attribution, local Relay tracing and OTLP export. Model requests, mobile activity notifications and Relay traces on other devices use separate channels."))}</p></details></div></section>`;
    }

    const HUD_UPDATE_STABLE_RE = /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/, HUD_UPDATE_RELEASE_URL_RE = /^https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases(?:\/|$)/;
    const HUD_UPDATE_DEFAULT_RELEASES_URL = "https://github.com/kingmaozi/t3-code-hud/releases", HUD_UPDATE_MANUAL_CMD = "git pull && bash ./install.sh", HUD_UPDATE_BG_CHECK_KEY = "t3-hub-update-bg-check-v1";
    const HUD_UPDATE_BG_DELAY_MS = 15000, HUD_UPDATE_BG_INTERVAL_MS = 21600000, HUD_UPDATE_BG_FAIL_BACKOFF_MS = 1800000, HUD_UPDATE_CACHE_STATUSES = new Set(["current", "available", "recoverable", "unsupported", "error"]);
    function readHudUpdateCache() {
      const raw = storageGet(HUD_UPDATE_BG_CHECK_KEY); if (!raw) return null;
      try {
        const p = JSON.parse(raw), checkedAt = Number(p?.checkedAt);
        if (!p || typeof p !== "object" || Array.isArray(p) || !Number.isFinite(checkedAt) || checkedAt <= 0 || typeof p.ok !== "boolean") return null;
        const installedVersion = typeof p.installedVersion === "string" && HUD_UPDATE_STABLE_RE.test(p.installedVersion) ? p.installedVersion : "";
        const status = typeof p.status === "string" && HUD_UPDATE_CACHE_STATUSES.has(p.status) ? p.status : (p.ok ? "" : "error");
        const availableVersion = typeof p.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(p.availableVersion) ? p.availableVersion : "";
        if (!status || ((status === "available" || status === "recoverable") && !availableVersion)) return null;
        return { checkedAt, installedVersion, ok: p.ok, status, availableVersion, releaseUrl: sanitizeHudReleaseUrl(p.releaseUrl) };
      } catch { return null; }
    }
    function writeHudUpdateCache(e) { storageSet(HUD_UPDATE_BG_CHECK_KEY, JSON.stringify({ checkedAt: Number.isFinite(e.checkedAt) && e.checkedAt > 0 ? e.checkedAt : Date.now(), installedVersion: HUD_UPDATE_STABLE_RE.test(String(e.installedVersion || "")) ? String(e.installedVersion) : "", ok: e.ok === true, status: HUD_UPDATE_CACHE_STATUSES.has(e.status) ? e.status : (e.ok ? "current" : "error"), availableVersion: HUD_UPDATE_STABLE_RE.test(String(e.availableVersion || "")) ? String(e.availableVersion) : "", releaseUrl: sanitizeHudReleaseUrl(e.releaseUrl) })); }
    function clearHudUpdateCache() { try { localStorage.removeItem(HUD_UPDATE_BG_CHECK_KEY); } catch { storageSet(HUD_UPDATE_BG_CHECK_KEY, ""); } }
    function restoreHudUpdateCache() {
      if (disposed) return null;
      const c = readHudUpdateCache(), installed = currentHudVersion(), elapsed = c ? Date.now() - c.checkedAt : -1;
      if (!c || !installed || c.installedVersion !== installed || elapsed < 0) return null;
      if (c.ok === true && elapsed < HUD_UPDATE_BG_INTERVAL_MS) {
        state.hudUpdateStatus = c.status; state.hudUpdateAvailableVersion = c.status === "current" ? "" : c.availableVersion; state.hudUpdateReleaseUrl = c.status === "current" ? "" : c.releaseUrl; state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = ""; state.hudUpdateCheckedAt = c.checkedAt;
        renderHudUpdatePill(); if (c.status !== "current") { if (state.hubSettingsOpen) renderHubSettingsPanel(); emitHudUpdateState(); }
        return c;
      }
      return c.ok === false && elapsed < HUD_UPDATE_BG_FAIL_BACKOFF_MS ? c : null;
    }
    function sanitizeHudReleaseUrl(url) {
      if (typeof url !== "string") return "";
      const t = url.trim(); if (!t || /[\s"'<>\\]/.test(t) || !HUD_UPDATE_RELEASE_URL_RE.test(t)) return "";
      if (typeof URL === "function") { try { const p = new URL(t); return p.protocol === "https:" && p.hostname === "github.com" && !p.port && !p.username && !p.password && /^\/kingmaozi\/t3-code-hud\/releases(?:\/|$)/.test(p.pathname) ? p.href : ""; } catch { return ""; } }
      return !t.includes("..") && /^https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases(?:\/[^\s"'<>\\?#]*)?(?:\?[^\s"'<>\\#]*)?(?:#[^\s"'<>\\]*)?$/.test(t) ? t : "";
    }
    function currentHudVersion() { return typeof window.__t3HudReleaseVersion === "string" && window.__t3HudReleaseVersion.trim() ? window.__t3HudReleaseVersion.trim() : state.hudUpdateVersion || ""; }
    function emitHudUpdateState(override = null) {
      if (typeof window.dispatchEvent !== "function" || typeof CustomEvent !== "function") return;
      try { window.dispatchEvent(new CustomEvent("t3-hud-update-state", { detail: override || { source: "drawer", status: state.hudUpdateStatus, busy: state.hudUpdateBusy, busyKind: state.hudUpdateBusyKind, currentVersion: currentHudVersion(), availableVersion: state.hudUpdateAvailableVersion, releaseUrl: state.hudUpdateReleaseUrl, errorCode: state.hudUpdateErrorCode, failedAction: state.hudUpdateFailedAction } })); } catch {}
    }
    function onExternalHudUpdateState(event) {
      if (disposed) return;
      const d = event?.detail; if (!d || typeof d !== "object" || d.source === "drawer") return;
      state.hudUpdateBusy = d.busy === true; state.hudUpdateBusyKind = state.hudUpdateBusy ? String(d.busyKind || "") : "";
      if (typeof d.currentVersion === "string" && d.currentVersion.trim()) state.hudUpdateVersion = d.currentVersion.trim();
      if (!state.hudUpdateBusy && typeof d.status === "string" && d.status) {
        state.hudUpdateStatus = d.status; state.hudUpdateAvailableVersion = typeof d.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(d.availableVersion) ? d.availableVersion : "";
        state.hudUpdateReleaseUrl = sanitizeHudReleaseUrl(d.releaseUrl); state.hudUpdateErrorCode = typeof d.errorCode === "string" ? d.errorCode : ""; state.hudUpdateFailedAction = typeof d.failedAction === "string" ? d.failedAction : ""; state.hudUpdateCheckedAt = Date.now();
        if (d.status === "updated" || d.status === "recovered") { state.hudUpdateAvailableVersion = ""; state.hudUpdateReleaseUrl = ""; clearHudUpdateCache(); }
        else if (["current", "available", "recoverable", "unsupported"].includes(d.status)) writeHudUpdateCache({ checkedAt: state.hudUpdateCheckedAt, installedVersion: currentHudVersion(), ok: true, status: d.status, availableVersion: d.status === "current" ? "" : state.hudUpdateAvailableVersion, releaseUrl: d.status === "current" ? "" : state.hudUpdateReleaseUrl });
      } else if (state.hudUpdateBusy && typeof d.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(d.availableVersion)) state.hudUpdateAvailableVersion = d.availableVersion;
      renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel();
    }
    function renderHudUpdatePill() {
      if (!updateHandle || disposed) return;
      const applying = state.hudUpdateBusy && (state.hudUpdateBusyKind === "apply" || state.hudUpdateBusyKind === "recover"), status = state.hudUpdateStatus, av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "";
      const setPill = (cls, html, title, disabled = false) => { updateHandle.hidden = false; updateHandle.setAttribute("aria-disabled", String(disabled)); updateHandle.classList.add(cls); updateHandle.innerHTML = html; updateHandle.title = title; updateHandle.setAttribute("aria-label", title); placeTitleControls(); };
      updateHandle.classList.remove("is-available", "is-recoverable", "is-manual");
      if (applying) { const rec = state.hudUpdateBusyKind === "recover", lbl = rec ? tr("恢复中...", "Recovering...") : tr("更新中...", "Updating..."); return setPill(rec ? "is-recoverable" : "is-available", `${spinner()}<span>${esc(lbl)}</span>`, lbl, true); }
      updateHandle.setAttribute("aria-disabled", "false");
      if (status === "available" && av) return setPill("is-available", `<span>${esc(`↑ v${av}`)}</span>`, tr(`点击零重启热更新至 v${av}`, `Click to hot-update to v${av} without restarting`));
      if (status === "recoverable") return setPill("is-recoverable", `<span>${esc(tr("↻ 恢复更新", "↻ Recover update"))}</span>`, tr("点击恢复上次中断的 HUD 更新", "Click to recover the interrupted HUD update"));
      if (status === "unsupported") return setPill("is-manual", `<span>${esc(av ? `↑ v${av}` : tr("↑ 新版本", "↑ Update"))}</span>`, tr("发现新版本（无热更包），点击打开设置查看升级指引", "New version available (no hot bundle); click for upgrade instructions"));
      updateHandle.hidden = true; updateHandle.innerHTML = ""; updateHandle.title = ""; updateHandle.removeAttribute("aria-label"); placeTitleControls();
    }
    function hudUpdateStatusText() {
      const av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "", ver = currentHudVersion();
      if (state.hudUpdateBusy) return state.hudUpdateBusyKind === "recover" ? tr("正在恢复上次中断的更新…", "Recovering interrupted update…") : state.hudUpdateBusyKind === "apply" ? tr("正在执行零重启热加载更新…", "Applying zero-restart hot update…") : tr("正在检查更新…", "Checking for updates…");
      const errTexts = { UPDATE_BUSY: tr("另一个更新正在进行，请稍后重试。", "Another update is in progress. Please try again shortly."), UPDATE_CHANGED: tr("可用版本已变更，请重新检查更新。", "The available release changed. Check for updates again."), UPDATE_INVALID: tr("更新包未通过校验，请重新检查更新。", "The update package failed verification. Check again."), HUD_UNAVAILABLE: tr("暂时无法连接或热更新 HUD，请稍后重试。", "HUD update service is currently unavailable. Try again later."), UPDATE_UNAVAILABLE: tr("暂时无法连接或热更新 HUD，请稍后重试。", "HUD update service is currently unavailable. Try again later.") };
      return ({ available: av ? tr(`发现新版本 v${av}，支持零重启热加载。`, `New version v${av} is available for zero-restart hot reload.`) : tr("发现可用热更新版本。", "A hot-reload update is available."), recoverable: tr("检测到上次中断的更新，可一键恢复到先前版本。", "An interrupted update was detected and can be recovered safely."), unsupported: tr(`发现新版本${av ? ` v${av}` : ""}，但该版本暂无热更包；可通过下方命令或 GitHub Release 手动升级。`, `New version${av ? ` v${av}` : ""} has no hot-update package; upgrade via the CLI command or GitHub Releases below.`), current: tr("当前已是最新版本。", "You are on the latest version."), updated: tr(`已热更新至${ver ? ` v${ver}` : "最新版本"}，无需重启 T3。`, `Hot-updated to${ver ? ` v${ver}` : " the latest version"} without restarting T3.`), recovered: tr("已恢复上次中断的更新。", "The interrupted update was recovered."), error: errTexts[state.hudUpdateErrorCode] || (state.hudUpdateFailedAction === "apply" ? tr("热更新未完成，原有文件已保留。", "Hot update did not complete; previous files were kept.") : tr("检查更新失败，请稍后重试。", "Could not check for updates. Please try again later.")) })[state.hudUpdateStatus] || tr("尚未检查更新。", "Not checked yet.");
    }
    function renderHudUpdateSection() {
      const ver = currentHudVersion(), av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "", safeUrl = sanitizeHudReleaseUrl(state.hudUpdateReleaseUrl) || HUD_UPDATE_DEFAULT_RELEASES_URL, st = state.hudUpdateStatus, toggleLabel = tr("发现热更版本时空闲自动热加载", "Auto hot-reload on idle when available"), btns = [];
      if (st === "available" && av) btns.push(`<button type="button" class="hub-arc-btn is-primary" data-action="hud-update-apply" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr(`立即热更新至 v${av}`, `Hot-update to v${av}`))}</button>`);
      else if (st === "recoverable") btns.push(`<button type="button" class="hub-arc-btn is-primary" data-action="hud-update-apply" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr("恢复更新", "Recover update"))}</button>`);
      else if (st === "unsupported") { btns.push(`<button type="button" class="hub-arc-btn" data-action="hud-update-copy-cmd">${esc(tr("复制升级命令", "Copy upgrade command"))}</button>`); btns.push(`<a class="hub-update-link" data-hud-update-release href="${esc(safeUrl)}" target="_blank" rel="noopener noreferrer">${esc(tr("查看 GitHub Release", "View GitHub Release"))}</a>`); }
      return `<section id="t3-hub-update-section" class="hub-set-sec" tabindex="-1" aria-labelledby="t3-hub-update-title"><div class="hub-set-sec-title"><span id="t3-hub-update-title">${esc(tr("HUD 版本与热更新", "HUD Version & Hot Reload"))}</span><div style="display:flex;align-items:center;gap:6px"><span class="hub-badge">${esc(ver ? `v${ver}` : tr("版本未知", "Unknown"))}</span><button type="button" class="hub-arc-btn" data-action="hud-update-check" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr("检查更新", "Check for updates"))}</button></div></div><div class="hub-set-row"><div class="hub-set-meta"><strong role="status">${esc(hudUpdateStatusText())}</strong>${st === "unsupported" ? `<small><code>${esc(HUD_UPDATE_MANUAL_CMD)}</code></small>` : ""}</div>${btns.length ? `<div class="hub-update-actions">${btns.join("")}</div>` : ""}</div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(toggleLabel)}</strong><small>${esc(tr("默认开启。仅在空闲（抽屉与设置均关闭、窗口可见）且新版本支持热更包时自动静默热加载，绝不重启 T3。", "On by default. Silently hot-reloads compatible updates only while idle (drawer and settings closed, window visible), never restarting T3."))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-auto-hot-update" aria-label="${esc(toggleLabel)}" aria-checked="${state.autoHotUpdate === true}" ${state.autoHotUpdateSaving ? "disabled" : ""}><span></span></button></div></section>`;
    }
    async function loadHudUpdateConfig({ triggerAuto = true } = {}) {
      if (disposed) return null; if (hudUpdateConfigLoading) return hudUpdateConfigLoading;
      const ver = hudUpdateConfigVersion;
      const run = (async () => {
        try {
          const res = await hubRpc("hub:update:config:get", {}); if (disposed || ver !== hudUpdateConfigVersion) return res || null;
          if (typeof res?.currentVersion === "string" && res.currentVersion.trim()) state.hudUpdateVersion = res.currentVersion.trim();
          if (res?.ok === true && typeof res.autoHotUpdate === "boolean") { state.autoHotUpdate = res.autoHotUpdate; state.autoHotUpdateLoaded = true; if (state.hudUpdateStatus === "idle") restoreHudUpdateCache(); if (state.hubSettingsOpen) renderHubSettingsPanel(); if (triggerAuto) maybeTriggerAutoHotUpdate(); return res; }
          state.autoHotUpdate = false; state.autoHotUpdateLoaded = false; if (state.hubSettingsOpen) renderHubSettingsPanel(); return res || null;
        } catch { if (!disposed && ver === hudUpdateConfigVersion) { state.autoHotUpdate = false; state.autoHotUpdateLoaded = false; if (state.hubSettingsOpen) renderHubSettingsPanel(); } return null; }
        finally { if (hudUpdateConfigLoading === run) hudUpdateConfigLoading = null; }
      })();
      return (hudUpdateConfigLoading = run);
    }
    async function setAutoHotUpdate(enabled) {
      if (disposed || state.autoHotUpdateSaving) return; hudUpdateConfigVersion++; state.autoHotUpdateSaving = true; if (state.hubSettingsOpen) renderHubSettingsPanel();
      try { const res = await hubRpc("hub:update:config:set", { autoHotUpdate: Boolean(enabled) }); if (disposed) return; if (res?.ok !== true) throw new Error(res?.error || tr("保存自动热加载设置失败", "Could not save auto hot-reload setting")); state.autoHotUpdate = res.autoHotUpdate === true; state.autoHotUpdateLoaded = true; toast(state.autoHotUpdate ? tr("已开启空闲自动热加载（绝不重启 T3）", "Idle auto hot-reload enabled (never restarts T3)") : tr("已关闭空闲自动热加载", "Idle auto hot-reload disabled")); }
      catch (e) { if (!disposed) toast(errorText(e), true); } finally { state.autoHotUpdateSaving = false; if (!disposed && state.hubSettingsOpen) renderHubSettingsPanel(); }
    }
    function canAutoHotUpdate(av = state.hudUpdateAvailableVersion) { return !disposed && state.autoHotUpdateLoaded === true && state.autoHotUpdate === true && !state.autoHotUpdateSaving && state.hudUpdateStatus === "available" && HUD_UPDATE_STABLE_RE.test(av) && !state.open && !state.hubSettingsOpen && !document.hidden && !state.hudUpdateBusy && state.autoAttemptedVersion !== av; }
    async function maybeTriggerAutoHotUpdate() {
      if (disposed || autoHotUpdateChecking || state.autoHotUpdateSaving || state.hudUpdateStatus !== "available" || !HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) || state.open || state.hubSettingsOpen || document.hidden || state.hudUpdateBusy || state.autoAttemptedVersion === state.hudUpdateAvailableVersion) return null;
      if (!state.autoHotUpdateLoaded) { autoHotUpdateChecking = true; try { await loadHudUpdateConfig({ triggerAuto: false }); } finally { autoHotUpdateChecking = false; } if (disposed) return null; }
      if (!canAutoHotUpdate()) return null;
      const version = state.hudUpdateAvailableVersion; state.autoAttemptedVersion = version; return applyHudUpdate(version, false, { silent: true, auto: true });
    }
    async function checkHudUpdate({ background = false } = {}) {
      if (disposed || state.hudUpdateBusy) return null;
      state.hudUpdateBusy = true; state.hudUpdateBusyKind = "check"; state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = ""; renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel(); emitHudUpdateState();
      let res = null; try { res = await hubRpc("hub:update:check", { background: background === true }); } catch { res = { ok: false, code: "UPDATE_UNAVAILABLE" }; }
      if (disposed) return null;
      state.hudUpdateBusy = false; state.hudUpdateBusyKind = ""; state.hudUpdateCheckedAt = Date.now();
      if (res?.ok === true) {
        if (typeof res.currentVersion === "string" && res.currentVersion.trim()) state.hudUpdateVersion = res.currentVersion.trim();
        const av = typeof res.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(res.availableVersion) ? res.availableVersion : "";
        state.hudUpdateReleaseUrl = sanitizeHudReleaseUrl(res.releaseUrl); state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = "";
        if ((res.status === "available" || res.status === "recoverable") && av) { state.hudUpdateStatus = res.status; state.hudUpdateAvailableVersion = av; }
        else if (res.status === "unsupported") { state.hudUpdateStatus = "unsupported"; state.hudUpdateAvailableVersion = av; }
        else if (res.status === "current") { state.hudUpdateStatus = "current"; state.hudUpdateAvailableVersion = ""; }
        else { state.hudUpdateStatus = "error"; state.hudUpdateAvailableVersion = ""; state.hudUpdateFailedAction = "check"; }
        writeHudUpdateCache({ checkedAt: state.hudUpdateCheckedAt, installedVersion: currentHudVersion(), ok: state.hudUpdateStatus !== "error", status: state.hudUpdateStatus, availableVersion: state.hudUpdateAvailableVersion, releaseUrl: state.hudUpdateReleaseUrl });
      } else { state.hudUpdateStatus = "error"; state.hudUpdateAvailableVersion = ""; state.hudUpdateReleaseUrl = ""; state.hudUpdateErrorCode = typeof res?.code === "string" ? res.code : ""; state.hudUpdateFailedAction = "check"; writeHudUpdateCache({ checkedAt: state.hudUpdateCheckedAt, installedVersion: currentHudVersion(), ok: false, status: "error", availableVersion: "", releaseUrl: "" }); }
      renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel(); emitHudUpdateState();
      if (background === true && state.hudUpdateStatus === "available") maybeTriggerAutoHotUpdate();
      return res;
    }
    async function applyHudUpdate(expectedVersion, recovering = false, { silent = false, auto = false } = {}) {
      if (disposed || state.hudUpdateBusy || !HUD_UPDATE_STABLE_RE.test(String(expectedVersion || ""))) return null;
      state.hudUpdateBusy = true; state.hudUpdateBusyKind = recovering ? "recover" : "apply"; state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = ""; renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel(); emitHudUpdateState();
      let res = null; try { res = await hubRpc("hub:update:apply", auto === true ? { expectedVersion, auto: true } : { expectedVersion }); } catch { res = { ok: false, code: "UPDATE_UNAVAILABLE" }; }
      const confirmed = Boolean(res?.ok === true && res.currentVersion === expectedVersion && (res.status === "updated" || res.status === "current"));
      if (disposed) { if (confirmed) { clearHudUpdateCache(); const st = res.status === "updated" ? "updated" : recovering ? "recovered" : "current"; if (st === "updated" || st === "recovered") emitHudUpdateState({ source: "drawer-disposed", status: st, busy: false, busyKind: "", currentVersion: expectedVersion, availableVersion: "", releaseUrl: "", errorCode: "", failedAction: "" }); } return res; }
      state.hudUpdateBusy = false; state.hudUpdateBusyKind = "";
      if (confirmed) { clearHudUpdateCache(); state.hudUpdateVersion = expectedVersion; state.hudUpdateAvailableVersion = ""; state.hudUpdateReleaseUrl = ""; state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = ""; state.hudUpdateStatus = res.status === "updated" ? "updated" : recovering ? "recovered" : "current"; if (!silent) toast(res.status === "updated" ? tr(`已热更新至 v${expectedVersion}，界面正在刷新`, `Hot-updated to v${expectedVersion}; refreshing HUD`) : recovering ? tr("已恢复上次中断的更新", "Interrupted update recovered") : tr("当前已是最新版本", "Already up to date")); }
      else if (auto === true && (res?.code === "AUTO_UPDATE_DISABLED" || res?.code === "AUTO_UPDATE_ALREADY_ATTEMPTED")) { if (res.code === "AUTO_UPDATE_DISABLED") state.autoHotUpdate = false; state.hudUpdateStatus = "available"; state.hudUpdateAvailableVersion = expectedVersion; state.hudUpdateErrorCode = ""; state.hudUpdateFailedAction = ""; }
      else { state.hudUpdateStatus = "error"; state.hudUpdateAvailableVersion = ""; state.hudUpdateErrorCode = typeof res?.code === "string" ? res.code : ""; state.hudUpdateFailedAction = "apply"; if (!silent) toast(hudUpdateStatusText(), true); }
      renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel(); emitHudUpdateState(); return res;
    }
    function handleHudUpdatePillClick() {
      if (disposed || state.hudUpdateBusy || updateHandle?.getAttribute?.("aria-disabled") === "true") return;
      if (state.hudUpdateStatus === "available" || state.hudUpdateStatus === "recoverable") return applyHudUpdate(state.hudUpdateAvailableVersion, state.hudUpdateStatus === "recoverable");
      if (state.hudUpdateStatus === "unsupported") { setHubSettingsOpen(true, "general"); const sec = settingsPanel?.querySelector?.("#t3-hub-update-section"); sec?.scrollIntoView?.({ block: "nearest" }); sec?.focus?.({ preventScroll: true }); }
    }
    async function copyHudUpdateCommand() {
      try { await copyText(HUD_UPDATE_MANUAL_CMD); toast(tr("已复制升级命令", "Upgrade command copied")); }
      catch { toast(tr(`请手动运行：${HUD_UPDATE_MANUAL_CMD}`, `Run manually: ${HUD_UPDATE_MANUAL_CMD}`), true); }
    }
    function scheduleHudUpdateCheck(initial = true, lastResult = null) {
      cancelTimer(updateBgTimer); updateBgTimer = null; if (disposed) return;
      let delay = HUD_UPDATE_BG_INTERVAL_MS;
      if (initial) {
        const c = restoreHudUpdateCache() || readHudUpdateCache(), installed = currentHudVersion(), elapsed = c && installed && c.installedVersion === installed ? Date.now() - c.checkedAt : -1;
        delay = elapsed >= 0 ? (elapsed < (c.ok === true ? HUD_UPDATE_BG_INTERVAL_MS : HUD_UPDATE_BG_FAIL_BACKOFF_MS) ? Math.max(HUD_UPDATE_BG_DELAY_MS, (c.ok === true ? HUD_UPDATE_BG_INTERVAL_MS : HUD_UPDATE_BG_FAIL_BACKOFF_MS) - elapsed) : HUD_UPDATE_BG_DELAY_MS) : HUD_UPDATE_BG_DELAY_MS;
      } else if (lastResult?.ok === false || state.hudUpdateStatus === "error") delay = HUD_UPDATE_BG_FAIL_BACKOFF_MS;
      updateBgTimer = later(async () => { updateBgTimer = null; if (disposed) return; const res = document.hidden ? null : await checkHudUpdate({ background: true }); if (!disposed) scheduleHudUpdateCheck(false, res); }, delay);
    }

    function activeProviderResourceContext() { const providers = Array.isArray(cache.providerResources?.providers) ? cache.providerResources.providers : [], activeProv = providers.find((p) => p.id === state.providerResProvider) || providers[0] || null; if (activeProv && activeProv.id !== state.providerResProvider) state.providerResProvider = activeProv.id; return { providers, activeProv }; }
    function renderResourcesListHtml() {
      const { providers, activeProv } = activeProviderResourceContext(), rawList = activeProv && Array.isArray(activeProv[state.providerResKind]) ? activeProv[state.providerResKind] : [];
      const q = String(state.providerResQuery || "").trim().toLowerCase(), activeList = q ? rawList.filter((item) => `${item.name || ""} ${item.id || ""} ${item.description || ""}`.toLowerCase().includes(q)) : rawList;
      return state.providerResLoading && !providers.length ? `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(tr("正在读取本机提供方配置…", "Reading local provider configs…"))}</p></div>` : errors.providerResources ? `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(errorText(errors.providerResources))} ${button("refresh-provider-resources", tr("重试", "Retry"), { small: true })}</p></div>` : !activeList.length ? `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(q ? tr("没有匹配的资源条目。", "No matching resource items.") : tr("当前提供方暂无此类型配置条目。", "No configured items for this provider and category."))}</p></div>` : activeList.map((item) => {
        const syncFilesCount = Array.isArray(item.syncedFiles) ? item.syncedFiles.length : (Number.isInteger(item.fileCount) ? item.fileCount : 0);
        const syncBadge = syncFilesCount > 1 ? `<span class="hub-badge">${esc(tr(`${syncFilesCount} 份配置`, `${syncFilesCount} files`))}</span>` : "";
        return `<div class="hub-res-row"><div class="hub-set-meta"><strong>${esc(item.name || item.id)}</strong>${item.description ? `<small class="hub-res-desc" title="${esc(item.description)}">${esc(item.description)}</small>` : ""}</div>${syncBadge}${item.readonly ? `<span class="hub-badge">${esc(tr("只读", "Read-only"))}</span>` : `<button type="button" role="switch" class="hub-switch" data-action="toggle-provider-resource" data-provider="${esc(item.provider)}" data-kind="${esc(item.kind)}" data-id="${esc(item.id)}" ${item.sourceFile ? `data-source-file="${esc(item.sourceFile)}"` : ""} ${item.sourceDir ? `data-source-dir="${esc(item.sourceDir)}"` : ""} aria-checked="${item.enabled === true}" aria-label="${esc(item.name || item.id)}"><span></span></button>`}</div>`;
      }).join("");
    }
    function renderResourcesListOnly() { const el = settingsPanel?.querySelector?.("#t3-hub-resources-list"); if (el) el.innerHTML = renderResourcesListHtml(); }
    function renderResourcesPane() {
      const { providers, activeProv } = activeProviderResourceContext(), kinds = [["mcp", "MCP"], ["skills", "Skills"], ["plugins", tr("插件", "Plugins")]];
      const skillSyncRowHtml = state.providerResKind === "skills" ? `<div class="hub-set-sec"><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("同名 Skill 跨端同步开关", "Sync same-name skills across providers"))}</strong><small>${esc(tr("开启后，切换任一技能时会同步更新 Codex / OpenCode / Antigravity / Claude / Muse / Devin 中已安装的同名技能（未安装的端不新建文件）", "When on, toggling a skill syncs existing same-name copies across Codex, OpenCode, Antigravity, Claude, Muse, and Devin"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-skill-sync-all" aria-checked="${state.skillSyncAllProviders === true}" aria-label="${esc(tr("同名 Skill 跨端同步开关", "Sync same-name skills across providers"))}"><span></span></button></div></div>` : "";
      return `<p class="hub-plug-subtitle">${esc(tr("独立读取 6 端提供方原生 CLI 配置，双向联动启停，不负责新增或删除。", "Reads native local CLI configs across 6 providers directly; toggle on/off without altering unrelated files."))}</p><div class="hub-res-toolbar"><div class="hub-set-pills">${providers.map((p) => { const total = (p.counts?.mcp || 0) + (p.counts?.skills || 0) + (p.counts?.plugins || 0); return `<button type="button" class="hub-set-pill ${p.id === state.providerResProvider ? "is-active" : ""}" data-action="provider-res-tab" data-provider="${esc(p.id)}">${esc(p.label)} (${total})</button>`; }).join("")}</div><div class="hub-res-controls"><div class="hub-res-seg" role="group" aria-label="${esc(tr("资源类型", "Resource category"))}">${kinds.map(([k, lbl]) => `<button type="button" class="${k === state.providerResKind ? "is-active" : ""}" data-action="provider-res-kind" data-kind="${esc(k)}">${esc(lbl)} (${activeProv?.counts?.[k] ?? 0})</button>`).join("")}</div><div class="hub-res-search">${icon("search", 13)}<input class="hub-input" name="providerResQuery" data-action="provider-res-search" value="${esc(state.providerResQuery)}" placeholder="${esc(tr("搜索资源名称或路径…", "Search resources by name or path…"))}" aria-label="${esc(tr("搜索资源", "Search resources"))}"></div></div></div>${skillSyncRowHtml}<div id="t3-hub-resources-list" class="hub-set-sec">${renderResourcesListHtml()}</div>`;
    }
    function pluginSettingsTabId(pluginId) { for (const [tid, tab] of settingsTabs.entries()) if (tab.pluginId === pluginId) return tid; return ""; }
    function renderPluginsCatalogHtml() {
      const data = cache.hubPlugins, catalog = Array.isArray(data?.catalog) ? data.catalog : [], rawQuery = String(state.hubPluginSearchQuery || "").trim().toLowerCase();
      const filteredCatalog = rawQuery ? catalog.filter((p) => `${p.displayName || ""} ${p.name || ""} ${p.id || ""} ${p.author || ""} ${p.category || ""} ${p.description || ""} ${p.descriptionEn || ""}`.toLowerCase().includes(rawQuery)) : catalog;
      return state.hubPluginsLoading && !data ? loading() : !filteredCatalog.length ? `<p class="hub-hint">${esc(rawQuery ? tr("没有匹配的市场插件。", "No matching marketplace plugins.") : tr("暂无可发现的官方插件。", "No marketplace plugins available."))}</p>` : `<div class="hub-plug-grid">${filteredCatalog.map((p) => {
        const desc = state.lang === "en" ? (p.descriptionEn || p.description) : (p.description || p.descriptionEn), safeRepo = sanitizeHttpsUrl(p.repoUrl), isBusy = isPluginBusy(p.id), highlighted = state.pluginHighlightId === p.id;
        const actionBtn = p.installed ? (p.enabled ? `<button type="button" class="hub-arc-btn" disabled>${esc(tr("已安装", "Installed"))}</button>` : `<button type="button" class="hub-arc-btn hub-plug-install-btn" data-action="hub-plugin-enable" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("启用", "Enable"))}</button>`) : `<button type="button" class="hub-arc-btn hub-plug-install-btn" data-action="hub-plugin-install" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${isBusy ? spinner() : ""}${esc(tr("安装", "Install"))}</button>`;
        return `<article class="hub-plug-card ${highlighted ? "is-highlighted" : ""}" data-catalog-plugin="${esc(p.id)}"><div><div class="hub-plug-card-head"><span class="hub-plug-icon">${icon(p.icon || "puzzle", 16)}</span><div class="hub-grow"><div class="hub-plug-name">${esc(p.displayName || p.name || p.id)}</div><div class="hub-plug-tags">${p.author ? `<span class="hub-badge">${esc(p.author)}</span>` : ""}${p.category ? `<span class="hub-badge">${esc(p.category)}</span>` : ""}</div></div></div>${desc ? `<p class="hub-plug-desc" style="margin-top:9px">${esc(desc)}</p>` : ""}</div><div class="hub-plug-foot">${safeRepo ? `<a class="hub-plug-repo" href="${esc(safeRepo)}" target="_blank" rel="noopener noreferrer">${esc(tr("源码 ↗", "Source ↗"))}</a>` : "<span></span>"}${actionBtn}</div></article>`;
      }).join("")}</div>`;
    }
    function renderPluginsCatalogOnly() { const el = settingsPanel?.querySelector?.("#t3-hub-plugins-market-grid"); if (el) el.innerHTML = renderPluginsCatalogHtml(); }
    function renderPluginsPane() {
      const data = cache.hubPlugins, installed = Array.isArray(data?.installed) ? data.installed : [];
      const highlightBanner = state.pluginHighlightId && !pluginHost.isMounted(state.pluginHighlightId) ? `<div class="hub-plug-banner" role="status"><span>${esc(tr("需要「T3 Hub 记忆引擎」插件：请点击下方卡片上的「安装」，零重启即时加载。", "Requires the T3 Hub Memory plugin: click Install below for zero-restart hot reload."))}</span></div>` : "";
      const installedHtml = state.hubPluginsLoading && !data ? `<p class="hub-hint">${esc(tr("正在读取插件状态…", "Loading plugins…"))}</p>` : errors.hubPlugins ? inlineError(errors.hubPlugins, "hub-plugins-refresh") : !installed.length ? `<div class="hub-plug-empty-box"><strong>${esc(tr("还没有已安装插件", "No plugins installed yet"))}</strong><span>${esc(tr("从下方官方市场一键安装，或输入本地插件目录路径安装。", "Install with one click from the official marketplace below, or enter a local plugin folder path."))}</span></div>` : `<div class="hub-plug-installed-list">${installed.map((p) => {
        const desc = state.lang === "en" ? (p.descriptionEn || p.description) : (p.description || p.descriptionEn), isMounted = pluginHost.isMounted(p.id), tabId = p.enabled && isMounted ? pluginSettingsTabId(p.id) : "", isBusy = isPluginBusy(p.id);
        const loadErr = isMounted ? "" : (state.pluginLoadErrors[p.id] || (p.enabled && p.hasUi ? tr("热加载未完成", "Hot-reload did not complete") : ""));
        const errHtml = loadErr ? `<div class="hub-plug-err" role="alert">${icon("info", 12)}<span>${esc(loadErr)}</span></div>` : "";
        const retryBtn = loadErr ? `<button type="button" class="hub-arc-btn is-primary" data-action="retry-hub-plugin" data-plugin-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("重试加载", "Retry load"))}</button>` : "";
        return `<article class="hub-plug-installed-card" data-plugin-id="${esc(p.id)}"><div class="hub-plug-installed-main"><span class="hub-plug-icon">${icon(p.icon || "puzzle", 16)}</span><div class="hub-grow"><div class="hub-plug-name">${esc(p.displayName || p.name || p.id)}</div><div class="hub-plug-tags"><span class="hub-badge is-mono">v${esc(p.version || "0.0.0")}</span>${p.author ? `<span class="hub-badge">${esc(p.author)}</span>` : ""}${p.category ? `<span class="hub-badge">${esc(p.category)}</span>` : ""}${p.official ? `<span class="hub-badge">${esc(tr("官方", "Official"))}</span>` : ""}</div>${desc ? `<p class="hub-plug-desc" style="margin-top:6px">${esc(desc)}</p>` : ""}${errHtml}</div></div><div class="hub-plug-installed-actions">${retryBtn}${tabId ? `<button type="button" class="hub-arc-btn" data-action="hub-plugin-open-settings" data-tab="${esc(tabId)}" ${isBusy ? "disabled" : ""}>${esc(tr("打开设置", "Open settings"))}</button>` : ""}<button type="button" role="switch" class="hub-switch" data-action="hub-plugin-toggle" data-id="${esc(p.id)}" aria-checked="${p.enabled === true}" aria-label="${esc(tr(`启用或停用 ${p.displayName || p.name || p.id}`, `Toggle ${p.displayName || p.name || p.id}`))}" ${isBusy ? "disabled" : ""}><span></span></button><button type="button" class="hub-arc-btn is-danger" data-action="hub-plugin-uninstall" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("卸载", "Uninstall"))}</button></div></article>`;
      }).join("")}</div>`;
      return `${highlightBanner}<p class="hub-plug-subtitle">${esc(tr("T3 Hub 核心与插件分离，按需安装并热加载；停用或卸载即时释放内存，绝不删除本地数据。", "T3 Hub separates core and plugins for on-demand hot reload. Disabling or uninstalling frees memory immediately without deleting local data."))}</p><div class="hub-plug-install-bar"><div class="hub-plug-install-wrap">${icon("search", 13)}<input class="hub-input" name="hubPluginInstallInput" value="${esc(state.hubPluginInstallInput)}" placeholder="${esc(tr("输入本地含 plugin.json 的文件夹路径，或搜索市场插件", "Enter local plugin folder path with plugin.json, or plugin ID"))}" aria-label="${esc(tr("本地插件路径或 ID", "Local plugin path or ID"))}"></div><button type="button" class="hub-btn hub-primary" data-action="hub-plugin-install-input" ${anyPluginBusy() ? "disabled" : ""}>${esc(tr("安装插件", "Install plugin"))}</button></div><div class="hub-plug-sec-head"><h3>${esc(tr("已安装", "Installed"))} <span class="hub-badge">${installed.length}</span></h3></div>${installedHtml}<div class="hub-plug-sec-head" style="margin-top:6px"><h3>${esc(tr("发现", "Discover"))}</h3><span class="hub-plug-sec-sub">${esc(tr("T3 Hub 官方市场", "T3 Hub Official Marketplace"))}</span></div><div class="hub-search" style="margin:0">${icon("search", 13)}<input class="hub-input" name="hubPluginSearchQuery" data-action="plugin-market-search" value="${esc(state.hubPluginSearchQuery)}" placeholder="${esc(tr("搜索市场插件名称、作者或描述…", "Search marketplace plugins…"))}" aria-label="${esc(tr("搜索市场插件", "Search marketplace plugins"))}"></div><div id="t3-hub-plugins-market-grid">${renderPluginsCatalogHtml()}</div>`;
    }
    function renderHubSettingsPanel() {
      if (!settingsPanel || disposed) return;
      settingsPanel.hidden = !state.hubSettingsOpen; if (!state.hubSettingsOpen) return;
      const activeTab = state.hubSettingsTab, ver = currentHudVersion(), pluginNavEntries = [...settingsTabs.values()], activePluginTab = settingsTabs.get(activeTab) || null;
      const tabTitles = { general: tr("常规设置", "General"), resources: tr("资源库", "Resources"), plugins: tr("插件", "Plugins") };
      const currentTitle = activePluginTab ? (typeof activePluginTab.label === "function" ? activePluginTab.label() : activePluginTab.label) : (tabTitles[activeTab] || tabTitles.general);
      const sidebarHtml = `<div class="hub-set-brand"><span class="hub-set-brand-mark">${icon("hub", 14)}</span><div class="hub-set-brand-row"><div class="hub-set-brand-name">T3 Hub</div><span class="hub-set-brand-ver">${esc(ver ? `v${ver}` : "v3")}</span></div></div><div class="hub-set-nav-group"><div class="hub-set-nav-label">${esc(tr("使用", "USE"))}</div><button type="button" class="hub-set-nav-item ${activeTab === "general" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="general">${icon("settings", 14)}<span>${esc(tr("常规设置", "General"))}</span></button><button type="button" class="hub-set-nav-item ${activeTab === "resources" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="resources">${icon("layers", 14)}<span>${esc(tr("资源库", "Resources"))}</span></button></div><div class="hub-set-nav-group"><div class="hub-set-nav-label">${esc(tr("扩展", "EXTENSIONS"))}</div><button type="button" class="hub-set-nav-item ${activeTab === "plugins" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="plugins">${icon("puzzle", 14)}<span>${esc(tr("插件", "Plugins"))}</span></button>${pluginNavEntries.map((t) => { const lbl = typeof t.label === "function" ? t.label() : (t.label || t.id); return `<button type="button" class="hub-set-nav-item ${activeTab === t.id ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="${esc(t.id)}" data-plugin-nav="${esc(t.pluginId)}">${icon(t.icon || "puzzle", 14)}<span>${esc(lbl)}</span><span class="hub-set-nav-dot" aria-hidden="true"></span></button>`; }).join("")}</div>`;
      const topActions = activeTab === "plugins" ? `<button type="button" class="hub-arc-btn" data-action="hub-plugins-open-dir">${icon("folder", 12)}<span>${esc(tr("插件目录", "Plugins folder"))}</span></button><button type="button" class="hub-arc-btn" data-action="hub-plugins-refresh">${icon("refresh", 12)}<span>${esc(tr("刷新", "Refresh"))}</span></button><button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>` : activeTab === "resources" ? `<button type="button" class="hub-arc-btn" data-action="refresh-provider-resources">${icon("refresh", 12)}<span>${esc(tr("刷新", "Refresh"))}</span></button><button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>` : `<button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>`;
      const topbarHtml = `<div class="hub-set-crumb"><span>${esc(tr("设置", "Settings"))}</span><span>/</span><strong>${esc(currentTitle)}</strong></div><div class="hub-set-top-actions">${topActions}</div>`;
      const controlsHtml = `<section class="hub-set-sec"><div class="hub-set-sec-title"><span>${esc(tr("桌面控件与升级守护", "Desktop controls & upgrade guardian"))}</span></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("右侧圆弧产物悬浮窗", "Right-edge curved artifacts dock"))}</strong><small>${esc(tr("在窗口右侧边缘显示当前会话产物，支持直接打开与选择打开方式", "Show current session artifacts on the right edge with Open & Open With"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-artifact-dock-setting" aria-checked="${state.artifactDockEnabled === true}" aria-label="${esc(tr("右侧圆弧产物悬浮窗", "Right-edge curved artifacts dock"))}"><span></span></button></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("T3 升级自动防掉线守护", "T3 upgrade auto-reattach guardian"))}</strong><small>${esc(tr("零 CPU 监听 T3 升级与冷启动，仅空闲冷启动时自动重挂 HUD，绝不中断对话", "Zero-CPU WatchPaths guard; auto-reattaches only on idle cold boot"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-guardian" aria-checked="${cache.guardian?.enabled === true}" ${state.guardianUpdating ? "disabled" : ""} aria-label="${esc(tr("T3 升级自动防掉线守护", "T3 upgrade auto-reattach guardian"))}"><span></span></button></div></section>`;
      const sidebarNode = settingsPanel.querySelector?.("#t3-hub-settings-sidebar"), topbarNode = settingsPanel.querySelector?.("#t3-hub-settings-topbar");
      const generalPane = settingsPanel.querySelector?.("#t3-hub-settings-general-pane"), resourcesPane = settingsPanel.querySelector?.("#t3-hub-settings-resources-pane"), pluginsPane = settingsPanel.querySelector?.("#t3-hub-settings-plugins-pane");
      if (sidebarNode) sidebarNode.innerHTML = sidebarHtml; if (topbarNode) topbarNode.innerHTML = topbarHtml;
      if (generalPane) { generalPane.hidden = activeTab !== "general"; if (activeTab === "general") generalPane.innerHTML = renderOfficialTelemetry() + renderHudUpdateSection() + controlsHtml; }
      if (resourcesPane) { resourcesPane.hidden = activeTab !== "resources"; if (activeTab === "resources") resourcesPane.innerHTML = renderResourcesPane(); }
      if (pluginsPane) { pluginsPane.hidden = activeTab !== "plugins"; if (activeTab === "plugins") pluginsPane.innerHTML = renderPluginsPane(); }
      for (const [tid, tab] of settingsTabs.entries()) {
        const pane = tab.paneEl || ensurePluginSettingsPane(tid, tab.pluginId);
        if (pane) { tab.paneEl = pane; pane.hidden = activeTab !== tid; if (activeTab === tid) try { tab.render?.(pane); } catch {} }
      }
    }

    function applyArtifactDockPosition() { if (!artifactDock || disposed) return; const vh = Math.max(240, window.innerHeight || 720), dockH = Math.max(84, artifactDock.getBoundingClientRect().height || (state.artifactDockOpen ? 260 : 84)), half = Math.min(dockH / 2, vh / 2 - 24), minC = Math.max(52 + half, 56), maxC = Math.max(minC, vh - 20 - half); artifactDock.style.top = `${Math.round(Math.max(minC, Math.min(maxC, (artifactDockTopPct / 100) * vh)))}px`; }
    const setDockDragListeners = (on) => { const m = on ? "addEventListener" : "removeEventListener"; window[m]("pointermove", moveArtifactDockDrag); window[m]("pointerup", endArtifactDockDrag); window[m]("pointercancel", endArtifactDockDrag); }, resetArtifactDockDrag = () => { const prev = dockDrag; dockDrag = null; setDockDragListeners(false); artifactDock?.classList.remove("is-dragging"); if (prev?.captured) { try { artifactDock?.releasePointerCapture?.(prev.pointerId); } catch {} } return prev; };
    function startArtifactDockDrag(event) { if (!artifactDock || disposed || event.button !== 0 || event.isPrimary === false || !event.target?.closest?.("[data-dock-drag]")) return; if (dockDrag) resetArtifactDockDrag(); const rect = artifactDock.getBoundingClientRect(); dockDrag = { pointerId: event.pointerId, startX: Number.isFinite(event.clientX) ? event.clientX : 0, startY: Number.isFinite(event.clientY) ? event.clientY : 0, startCenterY: rect.top + rect.height / 2, moved: false, captured: false }; setDockDragListeners(true); }
    function moveArtifactDockDrag(event) { if (!dockDrag || event.pointerId !== dockDrag.pointerId) return; const curX = Number.isFinite(event.clientX) ? event.clientX : dockDrag.startX, curY = Number.isFinite(event.clientY) ? event.clientY : dockDrag.startY, dx = curX - dockDrag.startX, dy = curY - dockDrag.startY; if (!dockDrag.moved) { if (Math.abs(dy) < 8 || Math.abs(dy) <= Math.abs(dx)) return; dockDrag.moved = true; artifactDock?.classList.add("is-dragging"); if (typeof artifactDock?.setPointerCapture === "function") { try { artifactDock.setPointerCapture(event.pointerId); dockDrag.captured = true; } catch {} } } event.preventDefault?.(); const vh = Math.max(240, window.innerHeight || 720); artifactDockTopPct = Math.round((Math.max(52, Math.min(vh - 52, dockDrag.startCenterY + dy)) / vh) * 1000) / 10; applyArtifactDockPosition(); }
    function endArtifactDockDrag(event) { if (!dockDrag || (event && event.pointerId !== dockDrag.pointerId)) return; const prev = resetArtifactDockDrag(); if (prev?.moved) { dockSuppressClickUntil = Date.now() + 260; storageSet("t3-hub-artifact-dock-top-v1", String(artifactDockTopPct)); } } const dockArtifacts = () => (!state.connected || boardProblem() || boardMismatch() ? [] : Array.isArray(boardData().artifacts) ? boardData().artifacts : []);
    function renderArtifactDock() {
      if (!artifactDock || disposed) return;
      const isRemote = Boolean(remotePlanEnvironmentId() || cache.board?.remote === true);
      const show = !isRemote && state.artifactDockEnabled && !state.open && !state.hubSettingsOpen && !root.classList.contains("is-occluded") && Boolean(state.threadId && state.threadId !== "__NEW__");
      const list = show ? dockArtifacts() : [], count = list.length, activeArt = state.artifactMenuIndex != null ? list[state.artifactMenuIndex] : null;
      const appsForActive = activeArt?.path ? (state.artifactApps[activeArt.path]?.apps || []).map((a) => `${a.name}:${a.path}:${a.isDefault ? 1 : 0}`).join("|") : "";
      const nextSig = JSON.stringify([show, state.artifactDockOpen, state.artifactMenuIndex, state.artifactMenuLoading, state.dockPreview ? `${state.dockPreview.name}:${(state.dockPreview.content || "").length}` : "", list.map((a) => `${a.path || a.name || ""}:${a.sizeBytes ?? ""}`), appsForActive, state.lang]);
      if (nextSig === artifactDockSig) { if (show) applyArtifactDockPosition(); return; }
      artifactDockSig = nextSig; artifactDock.hidden = !show; if (!show) { if (dockDrag) resetArtifactDockDrag(); return; }
      if (!state.artifactDockOpen) {
        artifactDock.innerHTML = `<button type="button" class="hub-arc-tab" data-action="dock-toggle" data-dock-drag="1" title="${esc(tr(`当前会话产物 (${count}) · 上下拖动可调整位置`, `Session artifacts (${count}) · Drag vertically to move`))}" aria-label="${esc(tr("展开右侧产物悬浮框", "Expand artifacts dock"))}"><span class="hub-arc-grip" aria-hidden="true">⋮</span>${icon("file", 13)}<span class="hub-arc-badge">${count}</span></button>`;
        applyArtifactDockPosition(); return;
      }
      const previewHtml = state.dockPreview ? `<div class="hub-arc-preview"><div class="hub-arc-row"><strong class="hub-arc-name">${esc(state.dockPreview.name)}</strong><button type="button" class="hub-arc-btn" data-action="dock-close-preview">${esc(tr("关闭预览", "Close"))}</button></div><pre>${esc(state.dockPreview.content)}</pre></div>` : "";
      const itemsHtml = !count ? `<p class="hub-hint" style="margin:6px 0">${esc(tr("当前会话暂无可打开的产物。", "No artifacts in this session yet."))}</p>` : list.map((art, i) => {
        const name = art.name || String(art.path || "").split(/[\\/]/).pop() || tr("产物", "Artifact"), sizeTxt = formatArtifactBytes(art.sizeBytes), isMd = /\.md$/i.test(name), menuOpen = state.artifactMenuIndex === i, appInfo = state.artifactApps[art.path] || null;
        const menuHtml = menuOpen ? `<div class="hub-arc-menu">${isMd ? `<button type="button" class="hub-arc-opt" data-action="dock-preview-artifact" data-index="${i}"><span>${esc(tr("T3 内置预览", "T3 inline preview"))}</span><small>${esc(tr("内置", "Built-in"))}</small></button>` : ""}${state.artifactMenuLoading && !appInfo ? `<span class="hub-hint" style="padding:4px 6px">${esc(tr("正在读取本机应用…", "Loading apps…"))}</span>` : (appInfo?.apps || []).slice(0, 8).map((app) => `<button type="button" class="hub-arc-opt" data-action="dock-open-with-app" data-index="${i}" data-app-path="${esc(app.path)}"><span>${esc(app.name)}</span>${app.isDefault ? `<small>${esc(tr("默认", "Default"))}</small>` : ""}</button>`).join("")}<button type="button" class="hub-arc-opt" data-action="dock-choose-app" data-index="${i}"><span>${esc(tr("选择其他应用…", "Choose other app…"))}</span></button></div>` : "";
        return `<div class="hub-arc-item"><div class="hub-arc-row"><span class="hub-arc-name" title="${esc(art.path || name)}">${esc(name)}</span>${sizeTxt ? `<span class="hub-arc-meta">${esc(sizeTxt)}</span>` : ""}</div><div class="hub-arc-actions"><button type="button" class="hub-arc-btn is-primary" data-action="dock-open-default" data-index="${i}">${esc(tr("打开", "Open"))}</button><button type="button" class="hub-arc-btn" data-action="dock-toggle-menu" data-index="${i}">${esc(tr("打开方式 ▾", "Open With ▾"))}</button><button type="button" class="hub-arc-btn" data-action="dock-reveal" data-index="${i}">Finder</button></div>${menuHtml}</div>`;
      }).join("");
      artifactDock.innerHTML = `<button type="button" class="hub-arc-tab" data-action="dock-toggle" data-dock-drag="1" title="${esc(tr("点击收起 · 上下拖动可调整位置", "Click to collapse · Drag vertically to move"))}" aria-label="${esc(tr("收起产物悬浮框", "Collapse artifacts dock"))}"><span class="hub-arc-grip" aria-hidden="true">⋮</span>${icon("file", 13)}<span class="hub-arc-badge">${count}</span></button><div class="hub-arc-sheet"><div class="hub-arc-head"><span class="hub-arc-drag" data-dock-drag="1" title="${esc(tr("上下拖动调整位置", "Drag vertically to move"))}"><span class="hub-arc-grip" aria-hidden="true">⋮⋮</span><span>${esc(tr(`会话产物 (${count})`, `Artifacts (${count})`))}</span></span><div style="display:flex;gap:4px"><button type="button" class="hub-arc-btn" data-action="dock-refresh">${esc(tr("刷新", "Refresh"))}</button><button type="button" class="hub-arc-btn" data-action="dock-toggle">${esc(tr("收起", "Hide"))}</button></div></div>${itemsHtml}${previewHtml}</div>`;
      applyArtifactDockPosition();
    }
    async function withDockArtifact(index, keyPrefix, element, work) { const art = dockArtifacts()[index]; if (!art?.path || !state.projectRoot || !state.threadId) return; return busy(`${keyPrefix}:${index}`, element, () => work(art, { projectRoot: state.projectRoot, threadId: state.threadId, path: art.path })); }
    function dockOpenDefault(index, element) { return withDockArtifact(index, "dock-open", element, async (_, base) => { const res = await request("artifact:openDefault", base); if (!disposed) toast(res?.kind === "safe-degraded" ? tr(`脚本安全保护：已用 ${res.openedWith || "Finder"} 打开（未执行）`, `Executable guard: opened safely with ${res.openedWith || "Finder"}`) : tr("已打开产物", "Artifact opened")); }); }
    async function dockToggleMenu(index) {
      if (state.artifactMenuIndex === index) { state.artifactMenuIndex = null; renderArtifactDock(); return; }
      const art = dockArtifacts()[index]; if (!art?.path || !state.projectRoot || !state.threadId) return;
      state.artifactMenuIndex = index; state.artifactMenuLoading = true; renderArtifactDock();
      try { const res = await request("artifact:listApps", { projectRoot: state.projectRoot, threadId: state.threadId, path: art.path }); if (!disposed) state.artifactApps[art.path] = res; } catch (e) { if (!disposed) toast(errorText(e), true); } finally { state.artifactMenuLoading = false; if (!disposed) renderArtifactDock(); }
    }
    function dockOpenWith(index, appPath, chooseApp, element) { return withDockArtifact(index, "dock-open-with", element, async (_, base) => { const res = await request("artifact:openWith", { ...base, appPath, chooseApp }); if (disposed) return; state.artifactMenuIndex = null; renderArtifactDock(); if (res?.kind === "opened-with") toast(tr(`已用 ${res.appName || "所选应用"} 打开`, `Opened with ${res.appName || "selected app"}`)); }); }
    function dockPreviewMarkdown(index, element) { return withDockArtifact(index, "dock-preview", element, async (art, base) => { const res = await request("board:openArtifact", { ...base, operation: "preview" }); if (!disposed && res?.kind === "markdown") { state.dockPreview = { name: res.name || art.name, content: res.content || "" }; state.artifactMenuIndex = null; renderArtifactDock(); } }); }
    function dockReveal(index, element) { return withDockArtifact(index, "dock-reveal", element, async (_, base) => { await request("board:openArtifact", { ...base, operation: "reveal" }); if (!disposed) toast(tr("已在 Finder 中显示", "Revealed in Finder")); }); }

    function buildPlanPopoverHtml(board, planProgress) { const summaryHtml = !planProgress.total ? "" : planProgress.done ? `<div class="hub-plan-summary"><strong>${esc(tr(`已完成 · ${planProgress.total}/${planProgress.total}`, `Complete · ${planProgress.total}/${planProgress.total}`))}</strong></div>` : `<div class="hub-plan-summary"><strong>${esc(planProgress.label)}</strong><span>${esc(tr(`已完成 ${planProgress.completed} 项`, `${planProgress.completed} completed`))}</span></div>`; return `<div class="hub-plan-popover" role="region" aria-label="${esc(tr("当前会话计划进度", "Current conversation plan progress"))}">${summaryHtml}${board.steps.length ? `<ol class="hub-plan-steps">${board.steps.map((s) => `<li class="hub-board-step is-${esc(s.status)}"><span class="hub-step-icon" aria-hidden="true">${s.status === "completed" ? "✓" : s.status === "in-progress" ? "•" : ""}</span><span class="hub-step-text">${esc(s.text)}</span></li>`).join("")}</ol>` : `<div class="hub-plan-document">${esc(String(board.planMarkdown || "").trim().slice(0, 1800))}</div>`}</div>`; }
    function renderPlanPopoverContent(board = boardData()) { if (!liveBoard || disposed) return; const nextHtml = buildPlanPopoverHtml(board, planStepProgress(board)); if (nextHtml !== planPopoverSig) { planPopoverSig = nextHtml; liveBoard.innerHTML = nextHtml; } }
    function renderLiveBoard() {
      if (!liveBoard || disposed) return;
      const board = boardData(), hasPlan = (state.connected || remotePlanContextReady()) && !boardProblem() && !boardMismatch() && hasActualPlan(board), planProgress = planStepProgress(board);
      liveBoard.dataset.threadId = state.threadId || "";
      if (planHandle) {
        const statusText = planProgress.total ? (planProgress.done ? tr("已完成", "Done") : tr("待处理", "Pending")) : tr("计划", "Plan"), countHtml = planProgress.total ? `<span class="hub-plan-count">${planProgress.completed}/${planProgress.total}</span>` : "";
        const pillHtml = `<span class="hub-plan-indicator" aria-hidden="true"><span class="hub-plan-icon">${icon("listChecks", 14)}</span><span class="hub-plan-status">${esc(statusText)}</span>${countHtml}</span>`;
        const ariaLabel = planProgress.total ? tr(`当前会话计划：${statusText} ${planProgress.completed}/${planProgress.total}`, `Current conversation plan: ${statusText} ${planProgress.completed}/${planProgress.total}`) : tr("查看当前会话计划", "View current conversation plan");
        const nextPillSig = `${pillHtml}\0${ariaLabel}\0${planProgress.label}`;
        if (nextPillSig !== planPillSig) { planPillSig = nextPillSig; planHandle.innerHTML = pillHtml; planHandle.setAttribute("aria-label", ariaLabel); planHandle.title = planProgress.label; }
        planHandle.setAttribute("aria-expanded", String(!!state.planOpen));
      }
      if (!hasPlan && planPopoverSig) { planPopoverSig = ""; liveBoard.innerHTML = ""; }
      else if (hasPlan && state.planOpen) renderPlanPopoverContent(board);
      positionConversationTools();
    }
    function setPlanPopover(open, pinned = false) { state.planOpen = !!open; state.planPinned = !!open && !!pinned; if (!state.planOpen) state.planHovering = false; renderLiveBoard(); }
    function deferPlanPopoverClose() { later(() => { if (!state.planPinned && !state.planHovering && document.activeElement !== planHandle) setPlanPopover(false); }, 90); }
    function handlePlanPointerDown(e) { state.planActivationPointerType = String(e?.pointerType || "").toLowerCase(); }
    function handlePlanPointerEnter(e) { if (String(e?.pointerType || "").toLowerCase() === "touch") return; state.planHovering = true; setPlanPopover(true); pollBoard().then(renderLiveBoard); }
    function handlePlanPointerLeave(e) { if (e?.relatedTarget && (planHandle?.contains(e.relatedTarget) || liveBoard?.contains(e.relatedTarget))) return; state.planHovering = false; deferPlanPopoverClose(); }
    function handlePlanClick(e) { e?.preventDefault?.(); e?.stopPropagation?.(); if (planHandle?.hidden) return; const activation = state.planActivationPointerType || (e?.detail === 0 ? "keyboard" : ""); state.planActivationPointerType = ""; setPlanPopover(state.planPinned ? false : true, activation === "touch" || activation === "keyboard" || !state.planHovering); if (state.planOpen) pollBoard().then(renderLiveBoard); }

    async function pollRemotePlan(environmentId) {
      if (boardLoading || !environmentId) return false;
      const threadId = currentThreadId(); if (!threadId || threadId === "__NEW__" || threadId.startsWith("__ROUTE_")) return false;
      const route = routeKey(), scopeVer = boardScopeVersion, version = ++boardVersion;
      const isCurrent = () => !disposed && version === boardVersion && scopeVer === boardScopeVersion && route === routeKey() && environmentId === remotePlanEnvironmentId() && threadId === currentThreadId();
      boardLoading = true;
      if (cache.board && (cache.board.remote !== true || String(cache.board.environmentId || "").toLowerCase() !== environmentId.toLowerCase() || String(cache.board.threadId || "") !== threadId)) {
        cache.board = null; boardSignature = ""; planPopoverSig = ""; state.planOpen = false; state.planPinned = false; state.planHovering = false;
        if (planHandle) planHandle.hidden = true; if (planDock) planDock.hidden = true; if (liveBoard) { liveBoard.hidden = true; liveBoard.innerHTML = ""; }
      }
      try {
        if (typeof window.__t3HudRemoteRpc !== "function") throw new Error("remote plan unavailable");
        const response = await window.__t3HudRemoteRpc(environmentId, "orchestration.getThreadProjection", { threadId }, 4500); if (!isCurrent()) return false;
        const projectRoot = remotePlanProject(environmentId, threadId)?.projectRoot || ""; let nativePlan = null, mirroredPlan = null;
        if (response?.ok && response.value) try { nativePlan = normalizeRemoteThreadPlan(response.value, environmentId, threadId, projectRoot); } catch {}
        if (projectRoot) {
          try {
            const relativePath = await planMirrorRelativePath(threadId); if (!isCurrent()) return false;
            const mRes = await window.__t3HudRemoteRpc(environmentId, "projects.readFile", { cwd: projectRoot, relativePath, allowMissing: true }, 4500); if (!mRes?.ok) throw new Error("remote plan unavailable");
            const contents = (mRes.value ?? mRes.data ?? mRes)?.contents; mirroredPlan = normalizeRemotePlanMirror(typeof contents === "string" ? contents : "", environmentId, threadId, projectRoot);
          } catch {}
        }
        if (!isCurrent()) return false; if (!nativePlan && !mirroredPlan) throw new Error("remote plan unavailable");
        const data = newestRemotePlan(nativePlan, mirroredPlan), recovered = !!errors.board, sig = JSON.stringify(data);
        cache.board = data; delete errors.board; if (recovered || sig !== boardSignature) { boardSignature = sig; renderLiveBoard(); renderChrome(); }
        return true;
      } catch { if (isCurrent()) { cache.board = { remote: true, environmentId, threadId, steps: [], artifacts: [], subagents: [] }; errors.board = new Error("remote plan unavailable"); renderLiveBoard(); } return false; }
      finally { if (version === boardVersion) boardLoading = false; }
    }
    async function pollBoard() {
      if (disposed || document.hidden || boardLoading) return false;
      const remoteEnv = remotePlanEnvironmentId(); if (remoteEnv) return pollRemotePlan(remoteEnv);
      if (contextLoading || !state.connected) return false;
      if (cache.board?.remote === true && verifiedLocalPlanContext()) { cache.board = null; delete errors.board; boardSignature = ""; renderLiveBoard(); }
      if (boardMismatch()) { renderLiveBoard(); return false; }
      boardLoading = true; const version = ++boardVersion, projectRoot = state.projectRoot, threadId = state.threadId || "__NEW__", scopeVer = boardScopeVersion, route = routeKey();
      const isCurrent = () => !disposed && version === boardVersion && scopeVer === boardScopeVersion && route === routeKey() && projectRoot === state.projectRoot && threadId === state.threadId && !remotePlanEnvironmentId();
      try {
        const data = await request("board:get", { projectRoot, threadId: threadId || undefined, environmentId: state.context?.environmentId || state.context?.environment?.id || undefined, strictThreadMatch: true, excludeSubagentInference: true });
        if (!isCurrent()) return false;
        if ((Object.hasOwn(data, "threadId") && String(data.threadId || "") !== threadId) || (Object.hasOwn(data, "projectRoot") && data.projectRoot !== projectRoot)) { const err = new Error("board session mismatch"); err.code = "board_thread_mismatch"; throw err; }
        const recovered = !!errors.board, sig = JSON.stringify(data); cache.board = data; delete errors.board; if (recovered || sig !== boardSignature) { boardSignature = sig; renderLiveBoard(); renderChrome(); }
        return true;
      } catch (e) { if (isCurrent()) { errors.board = e; renderLiveBoard(); } return false; }
      finally { if (version === boardVersion) boardLoading = false; }
    }
    function scheduleBoardPoll() { cancelTimer(boardTimer); boardTimer = later(async () => { await pollBoard(); if (!disposed) scheduleBoardPoll(); }, 3500); }

    function toast(message, error = false) {
      if (disposed || !root) return;
      const node = root.querySelector(".hub-toast");
      node.classList.toggle("is-error", error); node.innerHTML = `${icon(error ? "info" : "check", 15)}<span>${esc(message)}</span>`;
      node.hidden = false; cancelTimer(toastTimer); toastTimer = later(() => { node.hidden = true; }, error ? 6500 : 3500);
    }
    async function busy(key, element, work) {
      if (pending.has(key) || disposed) return;
      pending.add(key); const html = element?.innerHTML;
      if (element) { element.disabled = true; element.classList.add("is-busy"); if (element.tagName === "BUTTON") element.innerHTML = `${spinner()}<span>${esc(tr("处理中", "Working"))}</span>`; }
      try { await work(); } catch (e) { toast(errorText(e), true); }
      finally { pending.delete(key); if (element?.isConnected && !disposed) { element.disabled = false; element.classList.remove("is-busy"); if (html != null && element.tagName === "BUTTON") element.innerHTML = html; } }
    }
    function composerFor(target) {
      const el = target?.nodeType === 1 ? target : target?.parentElement, ed = el?.closest('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]');
      if (!ed || ed.closest('#t3-sidecar-hub-root,#t3-hub-live-board,[role="dialog"],[role="alertdialog"],dialog') || ed.disabled || ed.readOnly || ed.closest('aside,nav,[role="navigation"],[role="search"],.monaco-editor,.cm-editor')) return null;
      return ed.closest('[data-slot="composer-shell"],[data-testid="chat-composer"],[data-testid="composer"],[data-composer],main,[role="main"]') ? ed : null;
    }

    function findRouter() {
      if (window.__TSR_ROUTER__) return window.__TSR_ROUTER__; if (cachedRouter) return cachedRouter;
      if (Date.now() - routerProbeAt < 5000) return null; routerProbeAt = Date.now();
      try {
        const host = document.getElementById("root"), key = host && Object.keys(host).find((n) => n.startsWith("__reactContainer") || n.startsWith("__reactFiber"));
        const stack = key ? [host[key]] : [], seen = new Set();
        while (stack.length && seen.size < 400) {
          const f = stack.pop(); if (!f || seen.has(f)) continue; seen.add(f);
          if (f.memoizedProps?.router) { cachedRouter = f.memoizedProps.router; return cachedRouter; }
          if (f.child) stack.push(f.child); if (f.sibling) stack.push(f.sibling);
        }
      } catch {}
      return null;
    }
    function ensureRouterSubscription() {
      if (unsubscribeRouter) return;
      try {
        const router = findRouter(); if (typeof router?.subscribe !== "function") return;
        let unsub; try { unsub = router.subscribe("onResolved", checkRoute); } catch { unsub = router.subscribe(checkRoute); }
        unsubscribeRouter = typeof unsub === "function" ? unsub : typeof unsub?.unsubscribe === "function" ? () => unsub.unsubscribe() : null;
      } catch {}
    }
    function resolvePromotedDraftRoute(rawPath) {
      const match = String(rawPath || "").match(/^\/?(?:_t3_env_\/([^/?#]+)\/)?draft\/([^/?#]+)(?:[/?#]|$)/i); if (!match) return null;
      let envFromPath = "", draftId; try { envFromPath = match[1] ? decodeURIComponent(match[1]) : ""; draftId = decodeURIComponent(match[2]); } catch { return null; }
      const routeFor = (ref) => { const tid = typeof ref?.threadId === "string" ? ref.threadId.trim() : ""; if (!tid) return null; const env = (typeof ref.environmentId === "string" ? ref.environmentId.trim() : "") || envFromPath; return `${env ? `/_t3_env_/${encodeURIComponent(env)}` : ""}/${encodeURIComponent(tid)}`; };
      try {
        const parsed = JSON.parse(storageGet("t3code:composer-drafts:v1") || "null"), store = parsed?.state || parsed;
        const promoted = routeFor(store?.promotedDraftRedirects?.[draftId]) || routeFor(store?.drafts?.[draftId]?.promotedTo) || routeFor(store?.draftThreadsByThreadKey?.[draftId]?.promotedTo);
        if (promoted) return promoted;
      } catch {}
      try {
        const host = document.getElementById("root"), key = host && Object.keys(host).find((n) => n.startsWith("__reactContainer") || n.startsWith("__reactFiber"));
        let entry = key ? host[key] : null; const ancestors = new Set();
        while (entry?.return && !entry.stateNode?.current && ancestors.size < 400 && !ancestors.has(entry)) { ancestors.add(entry); entry = entry.return; }
        if (entry?.return && !entry.stateNode?.current) return null;
        const committed = entry?.stateNode?.current || entry?.current || entry, stack = committed ? [committed] : [], seen = new Set(), hooks = new Set();
        while (stack.length && seen.size < 400) {
          const fiber = stack.pop(); if (!fiber || typeof fiber !== "object" || seen.has(fiber)) continue; seen.add(fiber);
          const candidates = [fiber.memoizedProps, fiber.pendingProps, fiber.memoizedState];
          for (let h = fiber.memoizedState; h && typeof h === "object" && hooks.size < 400 && !hooks.has(h); h = h.next) { hooks.add(h); candidates.push(h.memoizedState); }
          for (const props of candidates) {
            if (props?.draftId === draftId && props.isServerThread === true) {
              let promoted = routeFor(props) || routeFor(props.threadRef) || routeFor(props.activeThreadKey) || routeFor({ environmentId: props.environmentId || props.thread?.environmentId, threadId: props.thread?.id });
              if (!promoted && typeof props.activeThreadKey === "string") {
                const ak = props.activeThreadKey.trim(), exEnv = String(props.environmentId || props.thread?.environmentId || envFromPath || "").trim(), sl = ak.indexOf("/"), sep = ak.indexOf(":");
                const ref = ak.startsWith("thread:") ? { environmentId: exEnv, threadId: ak } : exEnv && (ak.startsWith(`${exEnv}:`) || ak.startsWith(`${exEnv}/`)) ? { environmentId: exEnv, threadId: ak.slice(exEnv.length + 1) } : sl > 0 ? { environmentId: ak.slice(0, sl), threadId: ak.slice(sl + 1) } : sep >= 0 ? { environmentId: ak.slice(0, sep), threadId: ak.slice(sep + 1) } : { environmentId: exEnv, threadId: ak };
                promoted = routeFor(ref);
              }
              if (promoted) return promoted;
            }
          }
          if (fiber.sibling) stack.push(fiber.sibling); if (fiber.child) stack.push(fiber.child);
        }
      } catch {}
      return null;
    }
    function rawRouteHint() { const p = findRouter()?.state?.location?.pathname; return p === "/" ? "__NEW__" : p || location.hash?.slice(1) || location.pathname || "/"; }
    function routeHint() { const raw = rawRouteHint(); return resolvePromotedDraftRoute(raw) || raw; }
    function routeKey() { return `${location.href || ""}|${location.search || ""}|${findRouter()?.state?.location?.searchStr || ""}|${routeHint()}`; }
    const UUID_RE = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
    let scopeAnchor = null;
    function decQ(s) { try { return decodeURIComponent(String(s || "").replace(/\+/g, " ")); } catch { return String(s || ""); } }
    function parseScopeParts() {
      const stripQ = (s) => String(s || "").replace(/\?[^#]*/g, ""); let pEnv = "", pProj = "", pWs = "";
      for (const raw of [location.hash?.slice(1), location.pathname, routeHint()]) {
        const p = stripQ(raw); if (!p) continue;
        let m = !pProj && p.match(/^\/?(?:_t3_env_\/)?projects?\/([^/?#]+)/i); if (m) pProj = decQ(m[1]);
        m = !pWs && p.match(/^\/?(?:_t3_env_\/)?workspaces?\/([^/?#]+)/i); if (m) pWs = decQ(m[1]);
        m = !pEnv && !/^\/?(?:_t3_env_\/)?(?:projects?|workspaces?)\//i.test(p) && p.match(new RegExp(`^\\/?(?:_t3_env_\\/)?(${UUID_RE})(?:\\/[^/?#]+)?\\/?$`, "i")); if (m) pEnv = m[1].toLowerCase();
      }
      const vals = { e: [], p: [], r: [], w: [] }, map = { env: "e", environment: "e", environmentId: "e", project: "p", projectId: "p", projectRoot: "r", workspaceRoot: "r", workspace: "w", workspaceId: "w" };
      for (const src of [location.search, ...[location.href, location.hash, location.pathname, routeHint()].map((s) => (String(s || "").match(/\?([^#]*)/) || [])[1]), findRouter()?.state?.location?.searchStr]) {
        if (!src || typeof src !== "string") continue;
        for (const seg of (src.startsWith("?") ? src.slice(1) : src).split("&")) {
          if (!seg) continue;
          const eq = seg.indexOf("="), b = map[decQ(eq < 0 ? seg : seg.slice(0, eq))]; if (!b) continue;
          let v = decQ(eq < 0 ? "" : seg.slice(eq + 1)); if (b === "r") v = v.replace(/\/+$/, "");
          if (b === "e" && new RegExp(`^${UUID_RE}$`, "i").test(v)) v = v.toLowerCase();
          if (!vals[b].includes(v)) vals[b].push(v);
        }
      }
      return { stripQ, pEnv, pProj, pWs, e: vals.e.join(","), p: vals.p.join(","), r: vals.r.join(","), w: vals.w.join(",") };
    }
    function contextIdentityToken() { const sp = parseScopeParts(); return `${routeKey()}|${sp.e}|${sp.p}|${sp.r}|${sp.w}`; }
    function resetScopeAnchor(sp = parseScopeParts()) { scopeAnchor = { e: sp.e || sp.pEnv, eT: sp.e && sp.e !== sp.pEnv ? `e=${sp.e}` : "", p: sp.p || sp.pProj, pT: sp.p && sp.p !== sp.pProj ? `p=${sp.p}` : "", r: sp.r, rT: sp.r ? `r=${sp.r}` : "", w: sp.w || sp.pWs, wT: sp.w && sp.w !== sp.pWs ? `w=${sp.w}` : "" }; }
    function boardScopeRoute() {
      const sp = parseScopeParts(); if (!scopeAnchor) resetScopeAnchor(sp);
      const noHashQ = (s) => String(s || "").replace(/[?#].*$/, ""), q = [], cEnv = String(state.context?.environmentId || state.context?.environment?.id || ""), knownEnv = new RegExp(`^${UUID_RE}$`, "i").test(cEnv) ? cEnv.toLowerCase() : cEnv;
      const tok = (k, v, pV, aV, aT, known) => !v || (known && v === known) ? "" : pV && v === pV ? "" : aV && v === aV ? aT : `${k}=${v}`;
      for (const t of [tok("e", sp.e, sp.pEnv, scopeAnchor.e, scopeAnchor.eT, knownEnv), tok("p", sp.p, sp.pProj, scopeAnchor.p, scopeAnchor.pT), tok("r", sp.r, "", scopeAnchor.r, scopeAnchor.rT, String(state.projectRoot || "").replace(/\/+$/, "")), tok("w", sp.w, sp.pWs, scopeAnchor.w, scopeAnchor.wT)]) if (t) q.push(t);
      const base = `${noHashQ(location.href)}|${sp.stripQ(location.pathname)}|${sp.stripQ(location.hash?.slice(1))}|${sp.stripQ(routeHint())}|${q.join("&")}`, tid = currentThreadId();
      return tid && tid !== "__NEW__" ? `t:${tid}|${base}` : `d:${base}`;
    }
    function currentThreadId() {
      const routePaths = [rawRouteHint(), location.pathname].filter(Boolean); if (routePaths.includes("__NEW__")) return "__NEW__";
      for (const path of routePaths) {
        const promoted = resolvePromotedDraftRoute(path); if (promoted) { try { return decodeURIComponent(promoted.slice(promoted.lastIndexOf("/") + 1)); } catch { return "__ROUTE_invalid__"; } }
        if (/(?:^|\/)(?:draft|new)(?:\/|[?#]|$)/i.test(path) || new RegExp(`^\\/?(?:_t3_env_\\/)?(?:projects?|workspaces?)\\/${UUID_RE}\\/?(?:[?#]|$)`, "i").test(path) || new RegExp(`^\\/?${UUID_RE}\\/?(?:[?#]|$)`, "i").test(path)) return "__NEW__";
        if (/^\/?_t3_env_(?:\/|[?#]|$)/i.test(path)) {
          if (/\/\//.test(path.replace(/[?#].*$/, ""))) return "__ROUTE_invalid__";
          const pair = path.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i); if (!pair) return "__ROUTE_invalid__";
          try { const envId = decodeURIComponent(pair[1]), tid = decodeURIComponent(pair[2]); if (!/^(?:projects?|workspaces?)$/i.test(envId)) return tid; } catch { return "__ROUTE_invalid__"; }
        }
        const match = path.match(/(?:^|\/)(?:threads|_chat)\/([^/?#]+)/i); if (match) { const d = decQ(match[1]); return d.toLowerCase() === "new" ? "__NEW__" : d; }
        const native = path.match(new RegExp(`^\\/?${UUID_RE}\\/([^/?#]+)(?:[/?#]|$)`, "i")); if (native) { try { return decodeURIComponent(native[1]); } catch { return "__NEW__"; } }
      }
      for (const path of routePaths) { const m = path.match(new RegExp(`(?:^|\\/)(${UUID_RE})(?:[/?#]|$)`, "i")); if (m) return m[1]; }
      return state.context?.threadId || state.context?.thread?.id || "__NEW__";
    }
    function syncThread(force = false) {
      const threadId = currentThreadId(); if (!force && threadId === state.threadId) return false;
      state.planOpen = false; state.planPinned = false; state.planHovering = false; state.planActivationPointerType = ""; cachedTitleAnchor = null; cachedNativePillRow = null; clearTaskRuntime(false);
      if (planHandle) planHandle.hidden = true; if (planDock) planDock.hidden = true; if (liveBoard) { liveBoard.hidden = true; liveBoard.innerHTML = ""; }
      state.threadId = threadId; boardScopeVersion++; occlusionBoardRect = null; cache.board = null; delete errors.board; boardVersion++; boardLoading = false; boardSignature = ""; planPillSig = ""; planPopoverSig = "";
      renderLiveBoard(); return true;
    }
    function resetProjectData() {
      boardScopeVersion++; requestVersion++; cache.board = null; delete errors.board; boardVersion++; boardLoading = false; boardSignature = ""; planPillSig = ""; planPopoverSig = "";
      if (liveBoard) liveBoard.innerHTML = "";
      renderLiveBoard(); emitPluginEvent("project-reset", { projectRoot: state.projectRoot });
    }
    function checkRoute() {
      const route = routeKey(), changed = route !== lastRoute, scopeChanged = boardScopeRoute() !== lastBoardRoute;
      if (scopeChanged) resetScopeAnchor();
      const scopeRoute = boardScopeRoute(); if (changed) { lastRoute = route; cachedTitleAnchor = null; cachedNativePillRow = null; }
      lastBoardRoute = scopeRoute;
      if (scopeChanged || (changed && currentThreadId() === "__NEW__")) { clearTaskRuntime(false); contextVersion++; contextLoading = true; state.connected = false; state.context = null; state.threadId = null; state.projectRoot = null; state.contextError = ""; resetProjectData(); }
      const threadChanged = syncThread(scopeChanged);
      if (changed) { emitPluginEvent("route", { route, scopeChanged }); refreshContext(false, { sameScopeRoute: !scopeChanged && state.connected }); }
      if (threadChanged && !changed) pollBoard();
    }
    async function refreshContext(force = false) {
      const requestedRoute = routeHint(), requestedIdentity = contextIdentityToken(); if (disposed) return;
      const unpromotedDraft = requestedRoute === "__NEW__" || /^\/?(?:_t3_env_\/[^/?#]+\/)?draft(?:\/|[?#]|$)/i.test(requestedRoute);
      if (lastBoardRoute && boardScopeRoute() !== lastBoardRoute) { resetScopeAnchor(); lastRoute = routeKey(); lastBoardRoute = boardScopeRoute(); boardScopeVersion++; state.context = null; syncThread(true); }
      const version = ++contextVersion, before = state.projectRoot, startRoute = boardScopeRoute();
      const isCurrent = () => { const rc = routeHint() !== requestedRoute || contextIdentityToken() !== requestedIdentity; if (disposed || version !== contextVersion || rc) { if (!disposed && rc) checkRoute(); return false; } return true; };
      try {
        if (unpromotedDraft) throw new Error(tr("草稿尚未创建会话，请先发送消息", "Send a message to create a conversation for this draft"));
        const promotedRoute = resolvePromotedDraftRoute(rawRouteHint());
        const context = await request("hub:getContext", { threadHint: promotedRoute ? `t3code://app/#${promotedRoute}` : location.href, routeHint: requestedRoute });
        if (!isCurrent()) return;
        const sameScope = boardScopeRoute() === startRoute;
        state.context = context; state.projectRoot = context.projectRoot || context.project?.root || context.project?.path || null;
        if (scopeAnchor && sameScope) {
          const cEnv = String(context.environmentId || context.environment?.id || ""), normEnv = new RegExp(`^${UUID_RE}$`, "i").test(cEnv) ? cEnv.toLowerCase() : cEnv;
          if (!scopeAnchor.e && cEnv) scopeAnchor.e = normEnv;
          if (!scopeAnchor.p && (context.projectId || context.project?.id)) scopeAnchor.p = String(context.projectId || context.project?.id);
          if (!scopeAnchor.r && state.projectRoot) scopeAnchor.r = String(state.projectRoot).replace(/\/+$/, "");
          if (!scopeAnchor.w && (context.workspaceId || context.workspace?.id)) scopeAnchor.w = String(context.workspaceId || context.workspace?.id);
          if (scopeAnchor.e === normEnv) scopeAnchor.eT = ""; if (scopeAnchor.r === String(state.projectRoot || "").replace(/\/+$/, "")) scopeAnchor.rT = "";
          lastRoute = routeKey(); lastBoardRoute = boardScopeRoute();
        }
        state.connected = true; state.contextError = "";
      } catch (e) {
        if (!isCurrent()) return;
        state.contextError = errorText(e); state.context = null; state.projectRoot = null; if (unpromotedDraft) state.threadId = null; state.connected = false;
      }
      if (!isCurrent()) return;
      contextLoading = false; syncThread(); if (before !== state.projectRoot) resetProjectData();
      emitPluginEvent("context", { context: state.context, connected: state.connected, projectRoot: state.projectRoot });
      renderChrome(); pollBoard(); positionConversationTools();
      if (state.open) { if (!state.connected) content.innerHTML = inlineError(state.contextError); else { renderTab(); await loadTab(force); } }
    }
    async function loadTab(force = false) {
      if (disposed || !state.open) return;
      const app = activeDrawerApp(); if (!app) { renderTab(); return; }
      const tab = app.id, version = ++requestVersion, projectRoot = state.projectRoot, identity = contextIdentityToken(), ctxVer = contextVersion;
      const isCurrent = () => !disposed && version === requestVersion && ctxVer === contextVersion && projectRoot === state.projectRoot && contextIdentityToken() === identity;
      if (typeof app.onOpen === "function") await app.onOpen(force, { isCurrent });
      if (!isCurrent() || state.tab !== tab) return;
      renderTab(); renderChrome();
    }
    async function refresh() { if (state.refreshing) return; state.refreshing = true; renderChrome(); try { await refreshContext(true); } finally { if (!disposed) { state.refreshing = false; renderChrome(); } } }
    function setOpen(open, focus = true) {
      state.open = !!open; if (!root || disposed) return;
      if (state.open && state.hubSettingsOpen) setHubSettingsOpen(false);
      if (state.open && focus) focusReturn = document.activeElement;
      root.classList.toggle("is-open", state.open); drawer.setAttribute("aria-hidden", String(!state.open)); drawer.inert = !state.open;
      positionConversationTools();
      if (state.open) {
        renderTab(); if (state.context) loadTab(); else if (state.contextError) content.innerHTML = inlineError(state.contextError);
        if (focus) later(() => (root.querySelector(`[data-tab="${state.tab}"]`) || content)?.focus({ preventScroll: true }), 50);
      } else { for (const app of drawerApps.values()) { try { app.onClose?.(); } catch {} } if (focus && focusReturn?.isConnected) focusReturn.focus({ preventScroll: true }); }
    }
    function switchTab(tab, focus = false) {
      if (!drawerApps.has(tab)) return;
      const prev = drawerApps.get(state.tab); if (prev && prev.id !== tab) { try { prev.onClose?.(); } catch {} }
      state.tab = tab; requestVersion++; storageSet("t3-hub-tab", tab); renderChrome(); renderTab(); content.scrollTop = 0; loadTab();
      if (focus) root.querySelector(`[data-tab="${tab}"]`)?.focus();
    }
    function syncEnvironment() {
      if (!root || disposed) return;
      const theme = storageGet("t3-hub-theme") || "white"; if (theme !== state.theme) applyTheme(theme);
      const lang = detectLang();
      if (lang !== state.lang) { state.lang = lang; emitPluginEvent("lang", { lang }); renderChrome(); renderLiveBoard(); renderRuntimePill(false); renderHudUpdatePill(); if (state.hubSettingsOpen) renderHubSettingsPanel(); if (state.open) renderTab(); }
    }
    function syncOcclusion() {
      if (!root || disposed) return;
      const visible = (el) => {
        if (!el || el.hidden || !el.getClientRects?.().length) return false;
        for (let a = el; a; a = a.parentElement) {
          if (a.hidden || a.getAttribute?.("aria-hidden") === "true" || a.getAttribute?.("data-closed") != null || (a.tagName === "DIALOG" && !a.open)) return false;
          const css = readStyle(a); if (css.display === "none" || css.visibility === "hidden" || css.visibility === "collapse" || (css.opacity != null && css.opacity !== "" && Number(css.opacity) === 0)) return false;
        }
        return true;
      };
      const editor = visibleComposer(), composer = editor && composerSurface(editor), wasOccluded = root.classList.contains("is-occluded");
      const surfaceRects = [root, planDock, planHandle, runtimePill, liveBoard].filter(visible).map((s) => s.getBoundingClientRect());
      if (liveBoard && !liveBoard.hidden && liveBoard.getClientRects?.().length) occlusionBoardRect = liveBoard.getBoundingClientRect();
      else if (!wasOccluded || state.open) occlusionBoardRect = null;
      if (composer) surfaceRects.push(composer.getBoundingClientRect()); if (wasOccluded && occlusionBoardRect) surfaceRects.push(occlusionBoardRect);
      const overlaps = (a, b) => a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
      const nativeDialog = [...document.querySelectorAll('[role="dialog"],[role="alertdialog"],dialog[open]')].some((el) => {
        if (root.contains(el) || !visible(el)) return false;
        const r = el.getBoundingClientRect(); if (r.right <= 0 || r.bottom <= 0 || r.left >= innerWidth || r.top >= innerHeight) return false;
        return el.getAttribute("aria-modal") === "true" || el.getAttribute("role") === "alertdialog" || el.matches?.(":modal") || surfaceRects.some((s) => overlaps(r, s));
      });
      root.classList.toggle("is-occluded", nativeDialog); if (planHandle) planHandle.classList.toggle("is-occluded", nativeDialog); if (runtimePill) runtimePill.classList.toggle("is-occluded", nativeDialog); if (planDock) planDock.classList.toggle("is-occluded", nativeDialog); if (nativeDialog) stopRuntimeTimer();
    }
    function positionHandle() { positionConversationTools(); }

    const clickActions = {
      "open-hub-settings": () => setHubSettingsOpen(!state.hubSettingsOpen), "open-hub-plugins-settings": () => setHubSettingsOpen(true, "plugins"),
      "hub-settings-tab": (t) => { imeComposing = false; const next = resolveSettingsTab(t.dataset.tab); state.hubSettingsTab = next; renderHubSettingsPanel(); activateSettingsTab(next); },
      "hub-plugins-refresh": () => loadHubPlugins(true), "hub-plugins-open-dir": (t) => busy("hub-plugins-open-dir", t, () => request("hubPlugins:openDir", {})),
      "hub-plugin-install": (t) => installHubPlugin({ id: t.dataset.id }, t), "hub-plugin-install-input": (t) => installHubPluginFromInput(t),
      "hub-plugin-enable": (t) => toggleHubPluginEnabled(t.dataset.id, true, t), "hub-plugin-toggle": (t) => toggleHubPluginEnabled(t.dataset.id, t.getAttribute("aria-checked") !== "true", t),
      "retry-hub-plugin": (t) => retryHubPluginLoad(t.dataset.pluginId || t.dataset.id, t),
      "hub-plugin-uninstall": (t) => uninstallHubPlugin(t.dataset.id, t), "hub-plugin-open-settings": (t) => { if (t.dataset.tab) setHubSettingsOpen(true, t.dataset.tab); },
      "hud-update-pill": () => handleHudUpdatePillClick(), "hud-update-check": () => checkHudUpdate({ background: false }),
      "hud-update-apply": () => applyHudUpdate(state.hudUpdateAvailableVersion, state.hudUpdateStatus === "recoverable"), "hud-update-copy-cmd": () => copyHudUpdateCommand(),
      "toggle-auto-hot-update": (t) => setAutoHotUpdate(t.getAttribute("aria-checked") !== "true"), "refresh-official-telemetry": () => refreshOfficialTelemetry(),
      "toggle-official-telemetry": (t) => refreshOfficialTelemetry({ disableOfficialTelemetry: t.getAttribute("aria-checked") !== "true" }), "close-hub-settings": () => setHubSettingsOpen(false),
      "toggle-skill-sync-all": () => { state.skillSyncAllProviders = !state.skillSyncAllProviders; storageSet("t3-hub-skill-sync-all-v1", state.skillSyncAllProviders ? "true" : "false"); renderHubSettingsPanel(); },
      "toggle-artifact-dock-setting": () => setArtifactDockEnabled(!state.artifactDockEnabled), "toggle-guardian": () => toggleGuardian(),
      "refresh-provider-resources": () => loadProviderResources(true), "provider-res-tab": (t) => { state.providerResProvider = t.dataset.provider; renderHubSettingsPanel(); },
      "provider-res-kind": (t) => { state.providerResKind = t.dataset.kind; renderHubSettingsPanel(); }, "toggle-provider-resource": (t) => toggleProviderResourceItem(t),
      "dock-toggle": () => { if (Date.now() < dockSuppressClickUntil) { dockSuppressClickUntil = 0; return; } state.artifactDockOpen = !state.artifactDockOpen; state.artifactMenuIndex = null; state.dockPreview = null; renderArtifactDock(); },
      "dock-refresh": () => { pollBoard().then(() => { if (!disposed) renderArtifactDock(); }); }, "dock-open-default": (t) => dockOpenDefault(Number(t.dataset.index), t),
      "dock-toggle-menu": (t) => dockToggleMenu(Number(t.dataset.index)), "dock-open-with-app": (t) => dockOpenWith(Number(t.dataset.index), t.dataset.appPath, false, t),
      "dock-choose-app": (t) => dockOpenWith(Number(t.dataset.index), null, true, t), "dock-preview-artifact": (t) => dockPreviewMarkdown(Number(t.dataset.index), t),
      "dock-close-preview": () => { state.dockPreview = null; renderArtifactDock(); }, "dock-reveal": (t) => dockReveal(Number(t.dataset.index), t),
      "set-theme": (t) => setTheme(t.dataset.theme), "set-width": (t) => setWidth(t.dataset.width), close: () => setOpen(false), tab: (t) => switchTab(t.dataset.tab), refresh: () => refresh(),
    };
    function onClick(event) {
      const target = event.target?.closest?.("[data-action]");
      if (!target || (!root.contains(target) && !titleControls?.contains?.(target) && !settingsPanel?.contains?.(target) && !liveBoard?.contains?.(target) && !artifactDock?.contains?.(target)) || target.disabled) return;
      const action = target.dataset.action;
      if (Object.hasOwn(clickActions, action)) { clickActions[action](target, target.dataset.id, event); return; }
      for (const h of [...pluginActionHandlers]) { if (typeof h.click === "function") { if (h.click(action, target, target.dataset.id, event) === true) return; } else if (h.click && Object.hasOwn(h.click, action)) { h.click[action](target, target.dataset.id, event); return; } }
    }
    function isSettingsSearchTarget(el) { const name = el?.name, act = el?.dataset?.action; return name === "providerResQuery" || act === "provider-res-search" || name === "hubPluginSearchQuery" || act === "plugin-market-search"; }
    function applySettingsSearchInput(input) { const name = input?.name, act = input?.dataset?.action; if (name === "providerResQuery" || act === "provider-res-search") { state.providerResQuery = input.value; if (state.hubSettingsOpen && state.hubSettingsTab === "resources") renderResourcesListOnly(); } else if (name === "hubPluginSearchQuery" || act === "plugin-market-search") { state.hubPluginSearchQuery = input.value; if (state.hubSettingsOpen && state.hubSettingsTab === "plugins") renderPluginsCatalogOnly(); } }
    function onCompositionStart(event) { if (isSettingsSearchTarget(event?.target)) imeComposing = true; }
    function onCompositionEnd(event) { if (!isSettingsSearchTarget(event?.target)) return; imeComposing = false; applySettingsSearchInput(event.target); }
    function onInput(event) {
      const input = event.target, name = input?.name;
      if (isSettingsSearchTarget(input)) { if (event?.isComposing === true || imeComposing) return; applySettingsSearchInput(input); return; }
      if (name === "hubPluginInstallInput") { state.hubPluginInstallInput = input.value; return; }
      for (const h of [...pluginActionHandlers]) { if (typeof h.input === "function") { if (h.input(event) === true) return; } else if (h.input && name && Object.hasOwn(h.input, name)) { h.input[name](input, event); return; } }
    }
    function onChange(event) {
      const input = event.target, name = input?.name;
      for (const h of [...pluginActionHandlers]) { if (typeof h.change === "function") { if (h.change(event) === true) return; } else if (h.change && name && Object.hasOwn(h.change, name)) { h.change[name](input, event); return; } }
    }
    function onKeydown(event) {
      const key = event.key.toLowerCase();
      if (key === "escape" && state.hubSettingsOpen) { event.preventDefault(); setHubSettingsOpen(false); return; }
      if (key === "escape" && state.artifactDockOpen) { event.preventDefault(); state.artifactDockOpen = false; state.artifactMenuIndex = null; state.dockPreview = null; renderArtifactDock(); return; }
      if (key === "escape" && state.planOpen) { event.preventDefault(); setPlanPopover(false); return; }
      if (((event.metaKey || event.ctrlKey) && event.shiftKey && key === "k") || (event.altKey && !event.metaKey && !event.ctrlKey && key === "h")) { if (!event.repeat) { event.preventDefault(); setOpen(!state.open); } }
      else if (key === "escape" && state.open && !root.classList.contains("is-occluded")) { event.preventDefault(); setOpen(false); }
    }
    function onEditorKeydown(event) {
      const input = event.target;
      if (input.getAttribute?.("role") === "tab" && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) { const keys = [...drawerApps.keys()]; if (!keys.length) return; event.preventDefault(); const i = Math.max(0, keys.indexOf(state.tab)); switchTab(keys[event.key === "Home" ? 0 : event.key === "End" ? keys.length - 1 : (i + (event.key === "ArrowRight" ? 1 : keys.length - 1)) % keys.length], true); return; }
      if (input.name === "hubPluginInstallInput" && event.key === "Enter") { event.preventDefault(); installHubPluginFromInput(null); return; }
      for (const h of [...pluginActionHandlers]) if (typeof h.keydown === "function" && h.keydown(event) === true) return;
      if (input.tagName !== "TEXTAREA" || event.key !== "Tab" || event.metaKey || event.ctrlKey || event.altKey) return;
      event.preventDefault();
      const start = input.selectionStart, end = input.selectionEnd, value = input.value;
      if (!event.shiftKey && start === end) input.setRangeText("  ", start, end, "end");
      else { const ls = value.lastIndexOf("\n", start - 1) + 1, sel = value.slice(ls, end), out = sel.split("\n").map((l) => event.shiftKey ? l.replace(/^( {1,2}|\t)/, "") : `  ${l}`).join("\n"); input.setRangeText(out, ls, end, "select"); if (start === end) input.setSelectionRange(Math.max(ls, start + out.length - sel.length), Math.max(ls, start + out.length - sel.length)); }
      input.dispatchEvent(new Event("input", { bubbles: true }));
    }
    function collectSnapshot() { const snap = { width: state.width, open: state.open, tab: state.tab, drafts }; for (const rec of mountedPlugins.values()) { try { const extra = rec.instance?.snapshot?.(); if (extra && typeof extra === "object") Object.assign(snap, extra); } catch {} } return snap; }

    const api = {
      options: opts, pluginHost, open: () => setOpen(true), close: () => setOpen(false), toggle: () => setOpen(!state.open),
      openSettings: (tab = "general") => setHubSettingsOpen(true, tab), refresh, selectTab: (tab) => switchTab(tab), snapshot: () => collectSnapshot(),
      destroy: () => {
        if (disposed) return; disposed = true;
        resetArtifactDockDrag(); dockSuppressClickUntil = 0;
        for (const pid of [...mountedPlugins.keys()]) pluginHost.unmount(pid);
        pluginFactories.clear(); drawerApps.clear(); settingsTabs.clear(); pluginEvents.clear(); pluginActionHandlers.length = 0;
        artifactDockSig = ""; planPillSig = ""; planPopoverSig = ""; runtimePillSig = ""; taskRuntime = null; cachedTitleAnchor = null; cachedComposerShell = null; cachedComposerSurface = null; cachedNativePillRow = null; matchedFloatingPill = null; hudComposerPopoverOpen = false; observedComposerSurface = null;
        contextVersion++; boardScopeVersion++; requestVersion++; boardVersion++; hudUpdateConfigVersion++; hudUpdateConfigLoading = null; autoHotUpdateChecking = false;
        clearInterval(routeTimer); stopRuntimeTimer(); cancelTimer(updateBgTimer); cancelTimer(avoidTimer); updateBgTimer = null; updateTimer = null; avoidTimer = null; timers.forEach(clearTimeout); timers.clear();
        observer?.disconnect(); anchorResize?.disconnect(); if (updateFrame) cancelAnimationFrame(updateFrame); if (popoverFrame) cancelAnimationFrame(popoverFrame);
        try { unsubscribeRouter?.(); } catch {} unsubscribeRouter = null; cachedRouter = null;
        disposers.splice(0).forEach((dispose) => { try { dispose(); } catch {} });
        liveBoard?.remove(); settingsPanel?.remove(); artifactDock?.remove(); titleControls?.remove(); planDock?.remove(); planHandle?.remove(); runtimePill?.remove(); root?.remove(); style?.remove();
        if (window.__t3HubPluginHost === pluginHost) delete window.__t3HubPluginHost;
        if (window.__t3SidecarHub === api) delete window.__t3SidecarHub;
        if (window.__t3SidecarHubCleanup === api.destroy) delete window.__t3SidecarHubCleanup;
      },
    };
    window.__t3SidecarHub = api; window.__t3SidecarHubCleanup = api.destroy;
    if (document.body) build(); else listen(document, "DOMContentLoaded", build, { once: true });
    return api;
  };
  if (!window.__t3HubDrawerLoading && (typeof window.__t3HubRpc === "function" || window.__t3HudBridge)) window.__t3MountSidecarHub(previousOptions);
})();
