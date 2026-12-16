import type { ArtifactDockModule } from "./artifact-dock";
import { detectLang, esc, hubThemes, isHubThemeKey, readStyle, storageGet, storageSet } from "./helpers";
import type { PlanBoardModule } from "./plan-board";
import type { PluginHostModule } from "./plugin-host";
import type { RouterContextModule } from "./router-context";
import type { SettingsPanelModule } from "./settings-panel";
import type { DrawerRuntime, PluginDrawerApp, ProviderResourceKind } from "./types";

interface ResizeDragState {
  readonly pointerId: number;
  readonly x: number;
  readonly width: number;
}

export interface EventsChromeDeps {
  readonly pluginHostMod: PluginHostModule;
  readonly artifactDockMod: ArtifactDockModule;
  readonly planBoardMod: PlanBoardModule;
  readonly settingsMod: SettingsPanelModule;
  readonly routerMod: RouterContextModule;
  requestVersion: number;
  occlusionBoardRect: DOMRect | null;
  readonly themeSwitcher: () => string;
}

export interface EventsChromeModule {
  applyTheme: (theme?: string) => void;
  setTheme: (theme: string) => void;
  renderChrome: () => void;
  renderTab: () => void;
  applyWidth: () => void;
  setWidth: (w: unknown) => void;
  startResize: (e: Event) => void;
  moveResize: (e: Event) => void;
  endResize: (e: Event) => void;
  loadTab: (force?: boolean) => Promise<void>;
  refresh: () => Promise<void>;
  setOpen: (open: boolean, focus?: boolean) => void;
  switchTab: (tab: string, focus?: boolean) => void;
  syncEnvironment: () => void;
  syncOcclusion: () => void;
  onClick: (event: Event) => void;
  onCompositionStart: (event: Event) => void;
  onCompositionEnd: (event: Event) => void;
  onInput: (event: Event) => void;
  onChange: (event: Event) => void;
  onKeydown: (event: Event) => void;
  onEditorKeydown: (event: Event) => void;
}

export function createEventsChrome(rt: DrawerRuntime, deps: EventsChromeDeps): EventsChromeModule {
  const { state, tr, icon, spinner, button, empty, inlineError, busy, later, request, projectTitle, opts } = rt;
  const { pluginHostMod, artifactDockMod, planBoardMod, settingsMod, routerMod } = deps;
  const { drawerApps, pluginActionHandlers, emitPluginEvent } = pluginHostMod;
  let resizeDrag: ResizeDragState | null = null;
  let focusReturn: Element | null = null;

  function applyTheme(theme: string = state.theme): void {
    state.theme = isHubThemeKey(theme) ? theme : "white";
    state.dark = state.theme === "dark";
    const v = hubThemes[state.theme];
    const vars: Record<string, string> = {
      "hub-bg": v.bg,
      "hub-bg-subtle": v.subtle,
      "hub-border": v.border,
      "hub-border-hover": state.dark ? "#3f3f46" : "#cfcfd4",
      "hub-ink": v.ink,
      "hub-secondary": v.secondary,
      "hub-muted": v.muted,
      "hub-active": v.accent,
      "hub-on-active": v.onActive,
      "hub-accent": v.accent,
      "hud-bg": v.bg,
      "hud-bg-solid": v.bg,
      "hud-fg": v.ink,
      "hud-muted": v.secondary,
      "hud-surface": v.subtle,
      "hud-border": v.border,
      "hud-hover": state.dark ? "rgba(255,255,255,.06)" : "rgba(0,0,0,.04)",
      "hud-shadow": state.dark ? "0 24px 64px rgba(0,0,0,.55),0 2px 10px rgba(0,0,0,.28)" : "0 24px 64px rgba(0,0,0,.12),0 2px 10px rgba(0,0,0,.05)",
    };
    for (const node of [rt.root, rt.liveBoard, rt.planDock, rt.planHandle, rt.runtimePill, rt.titleControls, rt.settingsPanel].filter((n): n is HTMLElement => Boolean(n))) {
      node.dataset.theme = state.theme;
      node.classList.toggle("is-dark", state.dark);
      for (const [k, color] of Object.entries(vars)) node.style.setProperty(`--${k}`, color);
      node.style.colorScheme = state.dark ? "dark" : "light";
    }
    for (const node of [rt.root, rt.liveBoard].filter((n): n is HTMLElement => Boolean(n))) {
      node.querySelectorAll('[data-action="set-theme"]').forEach((btn) => {
        btn.setAttribute("aria-pressed", String((btn as HTMLElement).dataset.theme === state.theme));
      });
    }
    emitPluginEvent("theme", { theme: state.theme, dark: state.dark });
    artifactDockMod.renderArtifactDock();
  }

  function setTheme(theme: string): void {
    applyTheme(theme);
    storageSet("t3-hub-theme", state.theme);
    window.dispatchEvent(new CustomEvent("t3-hub-theme-change", { detail: { theme: state.theme } }));
  }

  function activeDrawerApp(): PluginDrawerApp | null {
    const current = drawerApps.get(state.tab);
    if (current) return current;
    const first = drawerApps.values().next().value || null;
    if (first) state.tab = first.id;
    return first;
  }

  function renderChrome(): void {
    const root = rt.root;
    if (!root || rt.disposed) return;
    const app = activeDrawerApp();
    const navTab = app?.id || "";
    const context = state.context || {};
    const projectName = projectTitle();
    const rawCli = context.activeProvider || context.activeCli || context.cli || context.provider || context.providerInstanceId;
    const cli = typeof rawCli === "object" ? rawCli?.name || rawCli?.id : rawCli;
    const cliNames: Record<string, string> = { codex: "Codex", antigravity: "AGY", agy: "AGY", muse: "Muse", pi: "Pi", claude: "Claude", claudeAgent: "Claude" };
    const model = context.activeModel;
    const cliName = [(cli ? cliNames[String(cli)] : undefined) || cli, model].filter(Boolean).join(" · ") || tr("本地工作区就绪", "Workspace ready");
    const titleText = typeof app?.title === "function" ? app.title() : app?.title || "Hub Studio";
    const kickerText = typeof app?.kicker === "function" ? app.kicker() : app?.kicker || tr("一个工作台，连接所有 AI 搭档。", "One workspace for all your agents.");
    root.dataset.tab = navTab;
    settingsMod.renderHudUpdatePill();
    const headerEl = root.querySelector(".hub-header");
    if (headerEl) {
      headerEl.innerHTML = `<div class="hub-title-row"><span class="hub-brand">${icon(app?.icon || "hub", 18)}</span><div class="hub-grow"><div id="t3-hub-title" class="hub-title">${esc(titleText)} <span class="hub-version">v3</span></div><div class="hub-kicker">${esc(kickerText)}</div></div>${deps.themeSwitcher()}<div class="hub-widths" aria-label="${esc(tr("工作台宽度", "Studio width"))}">${([
        [520, "紧凑", "Compact"],
        [880, "标准", "Standard"],
        [1140, "超宽", "Wide"],
      ] as const)
        .map(([w, zh, en]) => `<button type="button" data-action="set-width" data-width="${w}" class="${Math.abs(state.width - w) < 8 ? "is-active" : ""}" aria-pressed="${Math.abs(state.width - w) < 8}">${esc(tr(zh, en))}</button>`)
        .join("")}</div><button type="button" class="hub-icon-btn" data-action="refresh" title="${esc(tr("刷新当前页", "Refresh tab"))}" aria-label="${esc(tr("刷新当前页", "Refresh tab"))}">${state.refreshing ? spinner() : icon("refresh", 15)}</button><button type="button" class="hub-icon-btn" data-action="close" aria-label="${esc(tr("关闭", "Close"))}">${icon("close", 16)}</button></div><div class="hub-scope-bar"><select class="hub-select hub-scope-select" name="hub-scope" aria-label="${esc(tr("当前项目", "Current project"))}" disabled><option value="project" selected>${esc(projectName)}</option></select><span class="hub-shortcut">⌘ ⇧ K</span></div><div class="hub-context"><span class="hub-context-status"><i class="hub-dot"></i><span>${esc(state.contextError ? tr("工作区连接暂不可用", "Workspace unavailable") : cliName)}</span></span></div>`;
    }
    const apps = [...drawerApps.values()];
    rt.drawer?.classList.toggle("is-single-tab", apps.length <= 1);
    const tabsEl = root.querySelector(".hub-tabs");
    if (tabsEl) {
      tabsEl.innerHTML = apps
        .map((a) => {
          const lbl = typeof a.label === "function" ? a.label() : a.label || (typeof a.title === "string" ? a.title : a.id);
          const c = typeof a.count === "function" ? a.count() : null;
          return `<button type="button" id="t3-hub-tab-${esc(a.id)}" class="hub-tab" role="tab" data-action="tab" data-tab="${esc(a.id)}" aria-controls="t3-hub-panel" aria-selected="${a.id === navTab}" tabindex="${a.id === navTab ? 0 : -1}">${icon(a.icon || "hub", 14)}<span>${esc(lbl)}</span>${c == null ? "" : `<span class="hub-tab-count">${esc(c)}</span>`}</button>`;
        })
        .join("");
    }
    rt.content?.setAttribute("aria-labelledby", navTab ? `t3-hub-tab-${navTab}` : "t3-hub-title");
    const footerEl = root.querySelector(".hub-footer");
    if (footerEl) {
      footerEl.innerHTML = `<span class="hub-footer-status"><i class="hub-dot"></i>${esc(state.connected ? tr("已连接 · 所有更改保存在本机", "Connected · Changes stay local") : tr("等待 Hub 连接", "Waiting for Hub"))}</span><span class="hub-footer-key">Esc ${esc(tr("收起", "Close"))}</span>`;
    }
  }

  function renderTab(): void {
    const content = rt.content;
    if (!content || rt.disposed) return;
    const app = activeDrawerApp();
    if (!app) {
      content.innerHTML = `${empty(tr("尚未启用任何工作台插件", "No workspace plugins enabled"), tr("可在「设置 → 插件」中按需安装官方或本地扩展，零重启即时加载。", "Install official or local extensions in Settings → Plugins with zero-restart hot reload."), "puzzle")}<div style="display:flex;justify-content:center;margin-top:4px">${button("open-hub-plugins-settings", tr("前往插件市场", "Open Plugin Marketplace"), { primary: true, icon: "puzzle" })}</div>`;
      return;
    }
    app.render?.(content);
  }

  function applyWidth(): void {
    const drawer = rt.drawer;
    if (!drawer) return;
    const max = Math.min(1240, (window.innerWidth ?? globalThis.innerWidth) * 0.94);
    const width = Math.min(max, Math.max(Math.min(440, max), Number(state.width) || 880));
    drawer.style.setProperty("--hub-width", `${width}px`);
    drawer.classList.toggle("is-compact", width < 720 && (window.innerWidth ?? globalThis.innerWidth) >= 640);
    drawer.classList.toggle("is-wide", width >= 840);
    const sep = rt.root?.querySelector("#t3-hub-resize-handle");
    sep?.setAttribute("aria-valuenow", String(Math.round(width)));
    sep?.setAttribute("aria-valuemin", "440");
    sep?.setAttribute("aria-valuemax", String(Math.round(max)));
  }

  function setWidth(w: unknown): void {
    state.width = Math.min(1240, Math.max(440, Number(w) || 880));
    storageSet("t3-hub-width", state.width);
    applyWidth();
    renderChrome();
  }

  function startResize(e: Event): void {
    const pe = e as PointerEvent;
    if (pe.button !== 0 || (window.innerWidth ?? globalThis.innerWidth) < 640 || !rt.drawer) return;
    pe.preventDefault();
    resizeDrag = { pointerId: pe.pointerId, x: pe.clientX, width: rt.drawer.getBoundingClientRect().width };
    (pe.currentTarget as HTMLElement | null)?.setPointerCapture?.(pe.pointerId);
  }

  function moveResize(e: Event): void {
    const pe = e as PointerEvent;
    if (!resizeDrag || resizeDrag.pointerId !== pe.pointerId) return;
    pe.preventDefault();
    state.width = Math.max(440, Math.min(1240, (window.innerWidth ?? globalThis.innerWidth) * 0.94, resizeDrag.width + resizeDrag.x - pe.clientX));
    applyWidth();
  }

  function endResize(e: Event): void {
    const pe = e as PointerEvent;
    if (!resizeDrag || resizeDrag.pointerId !== pe.pointerId) return;
    (pe.currentTarget as HTMLElement | null)?.releasePointerCapture?.(pe.pointerId);
    resizeDrag = null;
    storageSet("t3-hub-width", state.width);
    renderChrome();
  }

  async function loadTab(force = false): Promise<void> {
    if (rt.disposed || !state.open) return;
    const app = activeDrawerApp();
    if (!app) {
      renderTab();
      return;
    }
    const tab = app.id;
    const version = ++deps.requestVersion;
    const projectRoot = state.projectRoot;
    const identity = rt.contextIdentityToken();
    const ctxVer = rt.getContextVersion();
    const isCurrent = (): boolean => !rt.disposed && version === deps.requestVersion && ctxVer === rt.getContextVersion() && projectRoot === state.projectRoot && rt.contextIdentityToken() === identity;
    if (typeof app.onOpen === "function") await app.onOpen(force, { isCurrent });
    if (!isCurrent() || state.tab !== tab) return;
    renderTab();
    renderChrome();
  }

  async function refresh(): Promise<void> {
    if (state.refreshing) return;
    state.refreshing = true;
    renderChrome();
    try {
      await routerMod.refreshContext(true);
    } finally {
      if (!rt.disposed) {
        state.refreshing = false;
        renderChrome();
      }
    }
  }

  function setOpen(open: boolean, focus = true): void {
    state.open = !!open;
    const { root, drawer, content } = rt;
    if (!root || rt.disposed) return;
    if (state.open && state.hubSettingsOpen) settingsMod.setHubSettingsOpen(false);
    if (state.open && focus) focusReturn = document.activeElement;
    root.classList.toggle("is-open", state.open);
    drawer?.setAttribute("aria-hidden", String(!state.open));
    if (drawer) (drawer as HTMLElement & { inert: boolean }).inert = !state.open;
    planBoardMod.positionConversationTools();
    if (state.open) {
      renderTab();
      if (state.context) void loadTab();
      else if (state.contextError && content) content.innerHTML = inlineError(state.contextError);
      if (focus) {
        later(() => {
          const target = (root.querySelector(`[data-tab="${state.tab}"]`) || content) as HTMLElement | null;
          target?.focus({ preventScroll: true });
        }, 50);
      }
    } else {
      for (const app of drawerApps.values()) {
        try {
          app.onClose?.();
        } catch {
          // ignore
        }
      }
      if (focus && focusReturn?.isConnected) (focusReturn as HTMLElement).focus?.({ preventScroll: true });
    }
  }

  function switchTab(tab: string, focus = false): void {
    if (!drawerApps.has(tab)) return;
    const prev = drawerApps.get(state.tab);
    if (prev && prev.id !== tab) {
      try {
        prev.onClose?.();
      } catch {
        // ignore
      }
    }
    state.tab = tab;
    deps.requestVersion++;
    storageSet("t3-hub-tab", tab);
    renderChrome();
    renderTab();
    if (rt.content) rt.content.scrollTop = 0;
    void loadTab();
    if (focus) (rt.root?.querySelector(`[data-tab="${tab}"]`) as HTMLElement | null)?.focus();
  }

  function syncEnvironment(): void {
    if (!rt.root || rt.disposed) return;
    const theme = storageGet("t3-hub-theme") || "white";
    if (theme !== state.theme) applyTheme(theme);
    const lang = detectLang(opts.lang);
    if (lang !== state.lang) {
      state.lang = lang;
      emitPluginEvent("lang", { lang });
      renderChrome();
      planBoardMod.renderLiveBoard();
      planBoardMod.renderRuntimePill(false);
      settingsMod.renderHudUpdatePill();
      if (state.hubSettingsOpen) settingsMod.renderHubSettingsPanel();
      if (state.open) renderTab();
    }
  }

  function syncOcclusion(): void {
    const { root, planDock, planHandle, runtimePill, liveBoard } = rt;
    if (!root || rt.disposed) return;
    const visible = (el: HTMLElement | null | undefined): el is HTMLElement => {
      if (!el || el.hidden || !el.getClientRects?.().length) return false;
      for (let a: Element | null = el; a; a = a.parentElement) {
        const h = a as HTMLElement & { open?: boolean };
        if (h.hidden || h.getAttribute?.("aria-hidden") === "true" || h.getAttribute?.("data-closed") != null || (h.tagName === "DIALOG" && !h.open)) return false;
        const css = readStyle(h);
        if (css.display === "none" || css.visibility === "hidden" || css.visibility === "collapse" || (css.opacity != null && css.opacity !== "" && Number(css.opacity) === 0)) return false;
      }
      return true;
    };
    const editor = planBoardMod.visibleComposer();
    const composer = editor && planBoardMod.composerSurface(editor);
    const wasOccluded = root.classList.contains("is-occluded");
    const surfaceRects = [root, planDock, planHandle, runtimePill, liveBoard].filter(visible).map((s) => s.getBoundingClientRect());
    if (liveBoard && !liveBoard.hidden && liveBoard.getClientRects?.().length) deps.occlusionBoardRect = liveBoard.getBoundingClientRect();
    else if (!wasOccluded || state.open) deps.occlusionBoardRect = null;
    if (composer) surfaceRects.push(composer.getBoundingClientRect());
    if (wasOccluded && deps.occlusionBoardRect) surfaceRects.push(deps.occlusionBoardRect);
    const overlaps = (a: DOMRect, b: DOMRect): boolean => a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
    const nativeDialog = ([...document.querySelectorAll('[role="dialog"],[role="alertdialog"],dialog[open]')] as HTMLElement[]).some((el) => {
      if (root.contains(el) || !visible(el)) return false;
      const r = el.getBoundingClientRect();
      if (r.right <= 0 || r.bottom <= 0 || r.left >= (window.innerWidth ?? globalThis.innerWidth) || r.top >= (window.innerHeight ?? globalThis.innerHeight)) return false;
      return el.getAttribute("aria-modal") === "true" || el.getAttribute("role") === "alertdialog" || el.matches?.(":modal") || surfaceRects.some((s) => overlaps(r, s));
    });
    root.classList.toggle("is-occluded", nativeDialog);
    if (planHandle) planHandle.classList.toggle("is-occluded", nativeDialog);
    if (runtimePill) runtimePill.classList.toggle("is-occluded", nativeDialog);
    if (planDock) planDock.classList.toggle("is-occluded", nativeDialog);
    if (rt.artifactDock) rt.artifactDock.classList.toggle("is-occluded", nativeDialog);
    if (nativeDialog) planBoardMod.stopRuntimeTimer();
  }

  const clickActions: Record<string, (t: HTMLElement, id?: string, event?: Event) => void> = {
    "open-hub-settings": () => settingsMod.setHubSettingsOpen(!state.hubSettingsOpen),
    "open-hub-plugins-settings": () => settingsMod.setHubSettingsOpen(true, "plugins"),
    "hub-settings-tab": (t) => {
      rt.imeComposing = false;
      const next = settingsMod.resolveSettingsTab(t.dataset.tab);
      state.hubSettingsTab = next;
      settingsMod.renderHubSettingsPanel();
      settingsMod.activateSettingsTab(next);
    },
    "hub-plugins-refresh": () => void settingsMod.loadHubPlugins(true),
    "hub-plugins-open-dir": (t) => void busy("hub-plugins-open-dir", t, async () => { await request("hubPlugins:openDir", {}); }),
    "hub-plugin-install": (t) => void settingsMod.installHubPlugin({ id: t.dataset.id }, t),
    "hub-plugin-install-input": (t) => void settingsMod.installHubPluginFromInput(t),
    "hub-plugin-enable": (t) => void settingsMod.toggleHubPluginEnabled(t.dataset.id || "", true, t),
    "hub-plugin-toggle": (t) => void settingsMod.toggleHubPluginEnabled(t.dataset.id || "", t.getAttribute("aria-checked") !== "true", t),
    "retry-hub-plugin": (t) => void settingsMod.retryHubPluginLoad(t.dataset.pluginId || t.dataset.id || "", t),
    "hub-plugin-uninstall": (t) => void settingsMod.uninstallHubPlugin(t.dataset.id || "", t),
    "hub-plugin-open-settings": (t) => {
      if (t.dataset.tab) settingsMod.setHubSettingsOpen(true, t.dataset.tab);
    },
    "hud-update-pill": () => void settingsMod.handleHudUpdatePillClick(),
    "hud-update-check": () => void settingsMod.checkHudUpdate({ background: false }),
    "hud-update-apply": () => void settingsMod.applyHudUpdate(state.hudUpdateAvailableVersion, state.hudUpdateStatus === "recoverable"),
    "hud-update-copy-cmd": () => void settingsMod.copyHudUpdateCommand(),
    "toggle-auto-hot-update": (t) => void settingsMod.setAutoHotUpdate(t.getAttribute("aria-checked") !== "true"),
    "refresh-official-telemetry": () => void settingsMod.refreshOfficialTelemetry(),
    "toggle-official-telemetry": (t) => void settingsMod.refreshOfficialTelemetry({ disableOfficialTelemetry: t.getAttribute("aria-checked") !== "true" }),
    "close-hub-settings": () => settingsMod.setHubSettingsOpen(false),
    "toggle-skill-sync-all": () => {
      state.skillSyncAllProviders = !state.skillSyncAllProviders;
      storageSet("t3-hub-skill-sync-all-v1", state.skillSyncAllProviders ? "true" : "false");
      settingsMod.renderHubSettingsPanel();
    },
    "toggle-artifact-dock-setting": () => artifactDockMod.setArtifactDockEnabled(!state.artifactDockEnabled),
    "toggle-prompt-suggestion": () => void settingsMod.updatePromptSettings("enabled"),
    "recover-prompt-settings": () => void settingsMod.updatePromptSettings("recover"),
    "refresh-prompt-models": () => void settingsMod.loadPromptSettings(),
    "toggle-guardian": () => void settingsMod.toggleGuardian(),
    "refresh-provider-resources": () => void settingsMod.loadProviderResources(true),
    "provider-res-tab": (t) => {
      if (t.dataset.provider) state.providerResProvider = t.dataset.provider;
      settingsMod.renderHubSettingsPanel();
    },
    "provider-res-kind": (t) => {
      const k = t.dataset.kind;
      if (k === "mcp" || k === "skills" || k === "plugins") state.providerResKind = k as ProviderResourceKind;
      settingsMod.renderHubSettingsPanel();
    },
    "toggle-provider-resource": (t) => void settingsMod.toggleProviderResourceItem(t),
    "dock-toggle": () => artifactDockMod.handleDockToggleClick(),
    "dock-toggle-dir": (t) => artifactDockMod.handleDockToggleDir(t.dataset.dirKey || ""),
    "dock-refresh": () => {
      void planBoardMod.pollBoard().then(() => {
        if (!rt.disposed) artifactDockMod.renderArtifactDock();
      });
    },
    "dock-open-default": (t) => void artifactDockMod.dockOpenDefault(Number(t.dataset.index), t),
    "dock-toggle-menu": (t) => void artifactDockMod.dockToggleMenu(Number(t.dataset.index)),
    "dock-open-with-app": (t) => void artifactDockMod.dockOpenWith(Number(t.dataset.index), t.dataset.appPath || null, false, t),
    "dock-choose-app": (t) => void artifactDockMod.dockOpenWith(Number(t.dataset.index), null, true, t),
    "dock-preview-artifact": (t) => void artifactDockMod.dockPreviewMarkdown(Number(t.dataset.index), t),
    "dock-reveal": (t) => void artifactDockMod.dockReveal(Number(t.dataset.index), t),
    "set-theme": (t) => setTheme(t.dataset.theme || "white"),
    "set-width": (t) => setWidth(t.dataset.width),
    close: () => setOpen(false),
    tab: (t) => {
      if (t.dataset.tab) switchTab(t.dataset.tab);
    },
    refresh: () => void refresh(),
  };

  function onClick(event: Event): void {
    const handled = event as Event & { __t3HubClickHandled?: boolean };
    if (handled.__t3HubClickHandled) return;
    handled.__t3HubClickHandled = true;
    const rawTarget = event.target as Element | null;
    const target = rawTarget?.closest?.("[data-action]") as (HTMLElement & { disabled?: boolean }) | null;
    if (!target || (!rt.root?.contains(target) && !rt.titleControls?.contains?.(target) && !rt.settingsPanel?.contains?.(target) && !rt.liveBoard?.contains?.(target) && !rt.artifactDock?.contains?.(target)) || target.disabled) return;
    const action = target.dataset.action || "";
    if (Object.hasOwn(clickActions, action)) {
      clickActions[action]?.(target, target.dataset.id, event);
      return;
    }
    for (const h of Array.from(pluginActionHandlers)) {
      if (typeof h.click === "function") {
        if (h.click(action, target, target.dataset.id, event) === true) return;
      } else if (h.click && Object.hasOwn(h.click, action)) {
        h.click[action]?.(target, target.dataset.id, event);
        return;
      }
    }
  }

  function isSettingsSearchTarget(el: EventTarget | null): boolean {
    const inp = el as (HTMLInputElement & { dataset?: DOMStringMap }) | null;
    const name = inp?.name;
    const act = inp?.dataset?.action;
    return name === "providerResQuery" || act === "provider-res-search" || name === "hubPluginSearchQuery" || act === "plugin-market-search";
  }

  function applySettingsSearchInput(input: HTMLInputElement | null): void {
    if (!input) return;
    const name = input.name;
    const act = input.dataset?.action;
    if (name === "providerResQuery" || act === "provider-res-search") {
      state.providerResQuery = input.value;
      if (state.hubSettingsOpen && state.hubSettingsTab === "resources") settingsMod.renderResourcesListOnly();
    } else if (name === "hubPluginSearchQuery" || act === "plugin-market-search") {
      state.hubPluginSearchQuery = input.value;
      if (state.hubSettingsOpen && state.hubSettingsTab === "plugins") settingsMod.renderPluginsCatalogOnly();
    }
  }

  function onCompositionStart(event: Event): void {
    if (isSettingsSearchTarget(event?.target)) rt.imeComposing = true;
  }

  function onCompositionEnd(event: Event): void {
    if (!isSettingsSearchTarget(event?.target)) return;
    rt.imeComposing = false;
    applySettingsSearchInput(event.target as HTMLInputElement | null);
  }

  function onInput(event: Event): void {
    const input = event.target as HTMLInputElement | null;
    const name = input?.name;
    if (isSettingsSearchTarget(input)) {
      if ((event as InputEvent)?.isComposing === true || rt.imeComposing) return;
      applySettingsSearchInput(input);
      return;
    }
    if (name === "hubPluginInstallInput" && input) {
      state.hubPluginInstallInput = input.value;
      return;
    }
    for (const h of Array.from(pluginActionHandlers)) {
      if (typeof h.input === "function") {
        if (h.input(event) === true) return;
      } else if (h.input && name && input && Object.hasOwn(h.input, name)) {
        h.input[name]?.(input, event);
        return;
      }
    }
  }

  function onChange(event: Event): void {
    const input = event.target as HTMLInputElement | HTMLSelectElement | null;
    const name = input?.name;
    if (input && (name === "promptSuggestionModel" || name === "promptSuggestionSource" || name === "promptSuggestionThinking")) {
      const field = name === "promptSuggestionModel" ? "model" : name === "promptSuggestionSource" ? "source" : "thinking";
      void settingsMod.updatePromptSettings(field, input.value);
      return;
    }
    for (const h of Array.from(pluginActionHandlers)) {
      if (typeof h.change === "function") {
        if (h.change(event) === true) return;
      } else if (h.change && name && input && Object.hasOwn(h.change, name)) {
        h.change[name]?.(input, event);
        return;
      }
    }
  }

  function onKeydown(event: Event): void {
    const ke = event as KeyboardEvent;
    const key = ke.key.toLowerCase();
    if (key === "escape" && state.hubSettingsOpen) {
      ke.preventDefault();
      settingsMod.setHubSettingsOpen(false);
      return;
    }
    if (key === "escape" && state.planOpen) {
      ke.preventDefault();
      planBoardMod.setPlanPopover(false);
      return;
    }
    if (((ke.metaKey || ke.ctrlKey) && ke.shiftKey && key === "k") || (ke.altKey && !ke.metaKey && !ke.ctrlKey && key === "h")) {
      if (!ke.repeat) {
        ke.preventDefault();
        setOpen(!state.open);
      }
    } else if (key === "escape" && state.open && !rt.root?.classList.contains("is-occluded")) {
      ke.preventDefault();
      setOpen(false);
    }
  }

  function onEditorKeydown(event: Event): void {
    const ke = event as KeyboardEvent;
    const input = ke.target as HTMLTextAreaElement;
    if (input.getAttribute?.("role") === "tab" && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(ke.key)) {
      const keys = [...drawerApps.keys()];
      if (!keys.length) return;
      ke.preventDefault();
      const i = Math.max(0, keys.indexOf(state.tab));
      const nextKey = keys[ke.key === "Home" ? 0 : ke.key === "End" ? keys.length - 1 : (i + (ke.key === "ArrowRight" ? 1 : keys.length - 1)) % keys.length];
      if (nextKey) switchTab(nextKey, true);
      return;
    }
    if (input.name === "hubPluginInstallInput" && ke.key === "Enter") {
      ke.preventDefault();
      void settingsMod.installHubPluginFromInput(null);
      return;
    }
    for (const h of Array.from(pluginActionHandlers)) if (typeof h.keydown === "function" && h.keydown(ke) === true) return;
    if (input.tagName !== "TEXTAREA" || ke.key !== "Tab" || ke.metaKey || ke.ctrlKey || ke.altKey) return;
    ke.preventDefault();
    const start = input.selectionStart;
    const end = input.selectionEnd;
    const value = input.value;
    if (!ke.shiftKey && start === end) {
      input.setRangeText("  ", start, end, "end");
    } else {
      const ls = value.lastIndexOf("\n", start - 1) + 1;
      const sel = value.slice(ls, end);
      const out = sel.split("\n").map((l) => (ke.shiftKey ? l.replace(/^( {1,2}|\t)/, "") : `  ${l}`)).join("\n");
      input.setRangeText(out, ls, end, "select");
      if (start === end) input.setSelectionRange(Math.max(ls, start + out.length - sel.length), Math.max(ls, start + out.length - sel.length));
    }
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }

  return {
    applyTheme,
    setTheme,
    renderChrome,
    renderTab,
    applyWidth,
    setWidth,
    startResize,
    moveResize,
    endResize,
    loadTab,
    refresh,
    setOpen,
    switchTab,
    syncEnvironment,
    syncOcclusion,
    onClick,
    onCompositionStart,
    onCompositionEnd,
    onInput,
    onChange,
    onKeydown,
    onEditorKeydown,
  };
}
