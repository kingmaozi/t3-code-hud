import { createCardEffects, type CardEffectsController } from "./card-effects";
import { createEventsChrome } from "./events-chrome";
import {
  buildButtonHtml,
  buildEmptyHtml,
  buildInlineErrorHtml,
  buildLoadingHtml,
  buildThemeSwitcherHtml,
  createInitialDrawerState,
  detectLang,
  errorMessageOf,
  esc,
  formatBoardSourceLabel,
  formatRuntimeMs,
  hubThemes,
  storageGet,
} from "./helpers";
import { createPlanBoard } from "./plan-board";
import { createPluginHost } from "./plugin-host";
import { chatEnvironmentId, createRouterContext, type ScopeAnchor } from "./router-context";
import { createSettingsPanel } from "./settings-panel";
import { DRAWER_SHELL_HTML, DRAWER_STYLE_SEGMENTS, icon, spinner } from "./styles";
import {
  buildWorkStatusItems,
  classifyWorkStatusThread,
  computeWorkStatusSig,
  createWorkStatus,
  extractWorkStatusSnapshot,
  navigateToWorkStatusThread,
  renderWorkStatusHtml,
  type WorkStatusModule,
} from "./work-status";
import type {
  HubRpcAction,
  HubRpcActionMap,
  HubRpcRequest,
  HubRpcResponse,
} from "../generated/protocol";
import type {
  ButtonOptions,
  DrawerCache,
  DrawerErrors,
  DrawerRuntime,
  DrawerSnapshot,
  FloatingPillMetrics,
  HubRpcEnvelope,
  MountSidecarOptions,
  OfficialTelemetryState,
  SidecarHubApi,
  TaskRuntimeState,
  TsrRouterLike,
} from "./types";

const UUID_RE = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

window.__t3HubDrawerEmbedded = true;
const previous = window.__t3SidecarHub;
const previousOptions = previous?.options || {};
let restored: DrawerSnapshot | null = previous?.snapshot?.() || popoutSnapshot || null;
try {
  previous?.destroy?.();
} catch {
  // ignore cleanup errors from prior instance
}

window.__t3MountSidecarHub = function mountSidecarHub(opts: MountSidecarOptions = {}): SidecarHubApi {
  const existing = window.__t3SidecarHub;
  if (existing) {
    restored = existing.snapshot?.() || restored;
    try {
      existing.destroy?.();
    } catch {
      // ignore
    }
  }
  const initial = restored;
  restored = null;
  const disposers: Array<() => void> = [];
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const pending = new Set<string>();
  let disposed = false, imeComposing = false, contextLoading = true, hudComposerPopoverOpen = false;
  let sseBoardFrame = 0;
  let routeTimer: ReturnType<typeof setInterval> | null = null, runtimeTimer: ReturnType<typeof setInterval> | null = null;
  let toastTimer: ReturnType<typeof setTimeout> | null = null, updateBgTimer: ReturnType<typeof setTimeout> | null = null;
  let updateTimer: ReturnType<typeof setTimeout> | null = null, avoidTimer: ReturnType<typeof setTimeout> | null = null;
  let boardTimer: ReturnType<typeof setTimeout> | null = null, observer: MutationObserver | null = null;
  let anchorResize: ResizeObserver | null = null, observedComposerSurface: Element | null = null;
  let updateFrame = 0, popoverFrame = 0, lastUpdateAt = 0, routerProbeAt = 0;
  let cachedTitleAnchor: Element | null = null, cachedComposerShell: Element | null = null;
  let cachedComposerSurface: Element | null = null, cachedNativePillRow: Element | null = null;
  let matchedFloatingPill: FloatingPillMetrics | null = null, lastComposer: Element | null = null;
  let root: HTMLElement | null = null, drawer: HTMLElement | null = null, content: HTMLElement | null = null;
  let planDock: HTMLElement | null = null, planHandle: HTMLElement | null = null, runtimePill: HTMLElement | null = null;
  let titleControls: HTMLElement | null = null, titleSlot: HTMLElement | null = null, updateHandle: HTMLElement | null = null;
  let settingsPanel: HTMLElement | null = null, liveBoard: HTMLElement | null = null;
  let workStatusPanel: HTMLElement | null = null;
  let workStatusMod: WorkStatusModule | null = null;
  let style: HTMLStyleElement | null = null, occlusionBoardRect: DOMRect | null = null;
  let cardEffects: CardEffectsController | null = null;
  let boardLoading = false, boardVersion = 0, boardScopeVersion = 0, requestVersion = 0, contextVersion = 0;
  let hudUpdateConfigVersion = 0, hudUpdateConfigLoading: Promise<unknown> | null = null, autoHotUpdateChecking = false;
  let planPillSig = "", planPopoverSig = "", runtimePillSig = "", boardSignature = "", lastRoute = "", lastBoardRoute = "";
  let taskRuntime: TaskRuntimeState | null = null, cachedRouter: TsrRouterLike | null = null;
  let unsubscribeRouter: (() => void) | null = null, scopeAnchor: ScopeAnchor | null = null;

  const cache: DrawerCache = { board: null, providerResources: null, guardian: null, hubPlugins: null };
  const errors: DrawerErrors = {};
  const drafts: Record<string, unknown> = initial?.drafts || {};
  const officialTelemetry: OfficialTelemetryState = { status: null, busy: false, error: "" };
  const state = createInitialDrawerState(initial);

  async function hubRpc(action: string, payload: Record<string, unknown> = {}): Promise<unknown> {
    if (typeof opts?.hubRpc === "function") return opts.hubRpc(action, payload);
    if (typeof window.__t3HubRpc === "function") return window.__t3HubRpc(action, payload);
    if (typeof window.__t3HudBridge?.getGitGraph === "function") return window.__t3HudBridge.getGitGraph("__HUB_RPC__", action, payload);
    throw new Error(tr("Hub 连接暂不可用", "Hub connection is unavailable"));
  }

  function request<K extends HubRpcAction>(
    action: K,
    payload?: HubRpcRequest<K>,
  ): Promise<HubRpcResponse<K>>;
  function request<T = Record<string, unknown>>(
    action: string,
    payload?: Record<string, unknown>,
  ): Promise<T>;
  async function request(
    action: string,
    payload: HubRpcActionMap[HubRpcAction]["request"] | Record<string, unknown> = {},
  ): Promise<unknown> {
    let body = payload as Record<string, unknown>;
    if (body.projectRoot && (action.startsWith("memory:") || action === "embed:status")) {
      const routeHint = routerMod.routeHint();
      const environmentId = chatEnvironmentId(routeHint) || state.context?.environmentId || state.context?.environment?.id;
      body = { ...body, routeHint, threadId: routerMod.currentThreadId(), ...(environmentId ? { environmentId } : {}) };
    }
    const result = (await hubRpc(action, body)) as HubRpcEnvelope<unknown> | null | undefined;
    if (result?.ok === false || result?.success === false) {
      const errObj = typeof result.error === "object" && result.error ? result.error : null;
      const error = new Error(
        errObj?.message || (typeof result.error === "string" ? result.error : "") || result.message || tr("操作未完成", "The action could not be completed"),
      ) as Error & { code?: string };
      error.code = errObj?.code || result.code;
      throw error;
    }
    return result?.data ?? result?.result ?? result ?? {};
  }

  const tr = (zh: string, en: string): string => (state.lang === "en" ? en : zh);
  const errorText = (error: unknown): string => errorMessageOf(error, tr("发生未知错误", "An unexpected error occurred"));
  const button = (action: string, label: string, options: ButtonOptions = {}): string => buildButtonHtml(action, label, options);
  const empty = (title: string, detail = "", name = "search"): string => buildEmptyHtml(title, detail, name);
  const loading = (): string => buildLoadingHtml(tr("正在加载", "Loading"));
  const inlineError = (error: unknown, action = "refresh"): string =>
    buildInlineErrorHtml(tr("暂时无法加载", "Unable to load"), errorText(error), tr("重试", "Retry"), action);
  const themeSwitcher = (): string => buildThemeSwitcherHtml(state.theme, tr);
  const boardSourceLabel = (source: unknown): string => formatBoardSourceLabel(source, tr);
  const projectTitle = (): string =>
    !state.projectRoot
      ? tr("请先打开一个项目", "Open a project first")
      : state.context?.projectTitle || state.context?.projectName || state.context?.project?.name || state.projectRoot.split(/[\\/]/).filter(Boolean).pop() || "";

  function listen(
    target: EventTarget,
    event: string,
    callback: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ): void {
    target.addEventListener(event, callback, options);
    disposers.push(() => target.removeEventListener(event, callback, options));
  }

  function later(callback: () => void, delay: number): ReturnType<typeof setTimeout> {
    const id = setTimeout(() => {
      timers.delete(id);
      if (!disposed) callback();
    }, delay);
    timers.add(id);
    return id;
  }

  function cancelTimer(id: ReturnType<typeof setTimeout> | null): void {
    if (id != null) {
      clearTimeout(id);
      timers.delete(id);
    }
  }

  function toast(message: string, error = false): void {
    if (disposed || !root) return;
    const node = root.querySelector(".hub-toast") as HTMLElement | null;
    if (!node) return;
    node.classList.toggle("is-error", error);
    node.innerHTML = `${icon(error ? "info" : "check", 15)}<span>${esc(message)}</span>`;
    node.hidden = false;
    cancelTimer(toastTimer);
    toastTimer = later(() => {
      node.hidden = true;
    }, error ? 6500 : 3500);
  }

  async function busy(key: string, element: HTMLElement | null | undefined, work: () => Promise<void> | void): Promise<void> {
    if (pending.has(key) || disposed) return;
    pending.add(key);
    const btnEl = element as (HTMLElement & { disabled?: boolean }) | null | undefined;
    const html = btnEl?.innerHTML;
    if (btnEl) {
      btnEl.disabled = true;
      btnEl.classList.add("is-busy");
      if (btnEl.tagName === "BUTTON") btnEl.innerHTML = `${spinner()}<span>${esc(tr("处理中", "Working"))}</span>`;
    }
    try {
      await work();
    } catch (e) {
      toast(errorText(e), true);
    } finally {
      pending.delete(key);
      if (btnEl?.isConnected && !disposed) {
        btnEl.disabled = false;
        btnEl.classList.remove("is-busy");
        if (html != null && btnEl.tagName === "BUTTON") btnEl.innerHTML = html;
      }
    }
  }

  const rt: DrawerRuntime = {
    opts, initial, state, cache, errors, drafts, officialTelemetry, pending, UUID_RE,
    get disposed() { return disposed; }, set disposed(v) { disposed = v; },
    get imeComposing() { return imeComposing; }, set imeComposing(v) { imeComposing = v; },
    get contextLoading() { return contextLoading; }, set contextLoading(v) { contextLoading = v; },
    get root() { return root; }, set root(v) { root = v; },
    get drawer() { return drawer; }, set drawer(v) { drawer = v; },
    get content() { return content; }, set content(v) { content = v; },
    get planDock() { return planDock; }, set planDock(v) { planDock = v; },
    get planHandle() { return planHandle; }, set planHandle(v) { planHandle = v; },
    get runtimePill() { return runtimePill; }, set runtimePill(v) { runtimePill = v; },
    get titleControls() { return titleControls; }, set titleControls(v) { titleControls = v; },
    get titleSlot() { return titleSlot; }, set titleSlot(v) { titleSlot = v; },
    get updateHandle() { return updateHandle; }, set updateHandle(v) { updateHandle = v; },
    get settingsPanel() { return settingsPanel; }, set settingsPanel(v) { settingsPanel = v; },
    get liveBoard() { return liveBoard; }, set liveBoard(v) { liveBoard = v; },
    get workStatusPanel() { return workStatusPanel; }, set workStatusPanel(v) { workStatusPanel = v; },
    refreshWorkStatus: (force = false) => workStatusMod?.refresh(force),
    get cachedTitleAnchor() { return cachedTitleAnchor; }, set cachedTitleAnchor(v) { cachedTitleAnchor = v; },
    get cachedComposerShell() { return cachedComposerShell; }, set cachedComposerShell(v) { cachedComposerShell = v; },
    get cachedComposerSurface() { return cachedComposerSurface; }, set cachedComposerSurface(v) { cachedComposerSurface = v; },
    get cachedNativePillRow() { return cachedNativePillRow; }, set cachedNativePillRow(v) { cachedNativePillRow = v; },
    get matchedFloatingPill() { return matchedFloatingPill; }, set matchedFloatingPill(v) { matchedFloatingPill = v; },
    get observedComposerSurface() { return observedComposerSurface; }, set observedComposerSurface(v) { observedComposerSurface = v; },
    get lastComposer() { return lastComposer; }, set lastComposer(v) { lastComposer = v; },
    get hudComposerPopoverOpen() { return hudComposerPopoverOpen; }, set hudComposerPopoverOpen(v) { hudComposerPopoverOpen = v; },
    get anchorResize() { return anchorResize; }, set anchorResize(v) { anchorResize = v; },
    get boardTimer() { return boardTimer; }, set boardTimer(v) { boardTimer = v; },
    get boardLoading() { return boardLoading; }, set boardLoading(v) { boardLoading = v; },
    get boardVersion() { return boardVersion; }, set boardVersion(v) { boardVersion = v; },
    get boardScopeVersion() { return boardScopeVersion; }, set boardScopeVersion(v) { boardScopeVersion = v; },
    get boardSignature() { return boardSignature; }, set boardSignature(v) { boardSignature = v; },
    get planPillSig() { return planPillSig; }, set planPillSig(v) { planPillSig = v; },
    get planPopoverSig() { return planPopoverSig; }, set planPopoverSig(v) { planPopoverSig = v; },
    get runtimePillSig() { return runtimePillSig; }, set runtimePillSig(v) { runtimePillSig = v; },
    get runtimeTimer() { return runtimeTimer; }, set runtimeTimer(v) { runtimeTimer = v; },
    get taskRuntime() { return taskRuntime; }, set taskRuntime(v) { taskRuntime = v; },
    get updateBgTimer() { return updateBgTimer; }, set updateBgTimer(v) { updateBgTimer = v; },
    get hudUpdateConfigVersion() { return hudUpdateConfigVersion; }, set hudUpdateConfigVersion(v) { hudUpdateConfigVersion = v; },
    get hudUpdateConfigLoading() { return hudUpdateConfigLoading; }, set hudUpdateConfigLoading(v) { hudUpdateConfigLoading = v; },
    get autoHotUpdateChecking() { return autoHotUpdateChecking; }, set autoHotUpdateChecking(v) { autoHotUpdateChecking = v; },
    getContextVersion: () => contextVersion,
    hubRpc, request, tr, errorText, icon, spinner, button, empty, loading, inlineError, toast, busy, later, cancelTimer, projectTitle,
    projectContextReady: () => routerMod.projectContextReady(),
    projectWriteReady: (scope = "project") => routerMod.projectWriteReady(scope),
    routeHint: () => routerMod.routeHint(),
    routeEnvironmentId: () => chatEnvironmentId(routerMod.routeHint()) || routerMod.parseScopeParts().e,
    routeKey: () => routerMod.routeKey(),
    currentThreadId: () => routerMod.currentThreadId(),
    contextIdentityToken: () => routerMod.contextIdentityToken(),
    setOpen: (open, focus = true) => chromeMod.setOpen(open, focus),
    renderChrome: () => chromeMod.renderChrome(),
    renderTab: () => chromeMod.renderTab(),
    placeTitleControls: () => planBoardMod.placeTitleControls(),
    renderHubSettingsPanel: () => settingsMod.renderHubSettingsPanel(),
    setHubSettingsOpen: (open, tab = null) => settingsMod.setHubSettingsOpen(open, tab),
    boardData: () => planBoardMod.boardData(),
    boardProblem: () => planBoardMod.boardProblem(),
    boardMismatch: () => planBoardMod.boardMismatch(),
    remotePlanEnvironmentId: () => planBoardMod.remotePlanEnvironmentId(),
    pluginHost: () => pluginHostMod.pluginHost,
    consumePendingPlugins: () => pluginHostMod.consumePendingPlugins(),
    ensurePluginSettingsPane: (tabId, pluginId) => pluginHostMod.ensurePluginSettingsPane(tabId, pluginId),
    pluginSettingsTabId: (pluginId) => pluginHostMod.pluginSettingsTabId(pluginId),
    settingsTabs: () => pluginHostMod.settingsTabs,
    pluginFactories: () => pluginHostMod.pluginFactories,
  };

  const pluginHostMod = createPluginHost(rt);
  const planBoardMod = createPlanBoard(rt);
  const settingsMod = createSettingsPanel(rt);
  const routerMod = createRouterContext(rt, {
    get lastRoute() { return lastRoute; }, set lastRoute(v) { lastRoute = v; },
    get lastBoardRoute() { return lastBoardRoute; }, set lastBoardRoute(v) { lastBoardRoute = v; },
    get cachedRouter() { return cachedRouter; }, set cachedRouter(v) { cachedRouter = v; },
    get unsubscribeRouter() { return unsubscribeRouter; }, set unsubscribeRouter(v) { unsubscribeRouter = v; },
    get routerProbeAt() { return routerProbeAt; }, set routerProbeAt(v) { routerProbeAt = v; },
    get scopeAnchor() { return scopeAnchor; }, set scopeAnchor(v) { scopeAnchor = v; },
    get contextVersion() { return contextVersion; }, set contextVersion(v) { contextVersion = v; },
    get requestVersion() { return requestVersion; }, set requestVersion(v) { requestVersion = v; },
    get occlusionBoardRect() { return occlusionBoardRect; }, set occlusionBoardRect(v) { occlusionBoardRect = v; },
    clearTaskRuntime: planBoardMod.clearTaskRuntime,
    renderLiveBoard: planBoardMod.renderLiveBoard,
    renderChrome: () => chromeMod.renderChrome(),
    renderTab: () => chromeMod.renderTab(),
    pollBoard: planBoardMod.pollBoard,
    positionConversationTools: planBoardMod.positionConversationTools,
    loadTab: (force = false) => chromeMod.loadTab(force),
    emitPluginEvent: pluginHostMod.emitPluginEvent,
    boardMismatch: planBoardMod.boardMismatch,
  });
  workStatusMod = createWorkStatus(rt, { findRouter: () => routerMod.findRouter() });
  const workStatusClassifyThread = classifyWorkStatusThread;
  const workStatusBuildItems = buildWorkStatusItems;
  const workStatusRenderHtml = renderWorkStatusHtml;
  const workStatusComputeSig = computeWorkStatusSig;
  const workStatusNavigateThread = navigateToWorkStatusThread;
  const workStatusExtractSnapshot = extractWorkStatusSnapshot;
  const workStatusMountNow = (): boolean => workStatusMod?.mount() ?? false;
  const workStatusRefreshNow = (force = false): void => workStatusMod?.refresh(force);
  const workStatusDestroyNow = (): void => workStatusMod?.destroy();
  const workStatusHandleClickNow = (e: Event): void => workStatusMod?.handleClick(e);
  const getWorkStatusPanel = (): HTMLElement | null => rt.workStatusPanel;
  const chromeMod = createEventsChrome(rt, {
    pluginHostMod,
    planBoardMod,
    settingsMod,
    routerMod,
    get requestVersion() { return requestVersion; }, set requestVersion(v) { requestVersion = v; },
    get occlusionBoardRect() { return occlusionBoardRect; }, set occlusionBoardRect(v) { occlusionBoardRect = v; },
    themeSwitcher,
  });

  const { pluginHost, emitPluginEvent, consumePendingPlugins, mountedPlugins, pluginFactories, drawerApps, settingsTabs, pluginEvents, pluginActionHandlers } = pluginHostMod;
  const {
    composerSurface, findConversationTitleAnchor, placeTitleControls, findNativeComposerPillRow, placePlanHandle, positionPlanPopover,
    stopRuntimeTimer, clearTaskRuntime, renderRuntimePill, onTaskRuntimeEvent, positionConversationTools, boardMismatch, planStepProgress,
    remotePlanEnvironmentId, remotePlanContextReady, normalizeRemoteThreadPlan, planMirrorRelativePath, normalizeRemotePlanMirror, newestRemotePlan,
    renderLiveBoard, setPlanPopover, deferPlanPopoverClose, handlePlanPointerDown, handlePlanPointerEnter, handlePlanPointerLeave, handlePlanClick,
    pollBoard, scheduleBoardPoll,
  } = planBoardMod;
  const {
    setHubSettingsOpen, loadProviderResources, toggleProviderResourceItem, refreshOfficialTelemetry, readHudUpdateCache, restoreHudUpdateCache,
    sanitizeHudReleaseUrl, onExternalHudUpdateState, renderHudUpdatePill, renderHudUpdateSection, loadHudUpdateConfig, setAutoHotUpdate,
    maybeTriggerAutoHotUpdate, checkHudUpdate, applyHudUpdate, handleHudUpdatePillClick, copyHudUpdateCommand, scheduleHudUpdateCheck,
    renderHubSettingsPanel,
  } = settingsMod;
  const {
    ensureRouterSubscription, routeHint, routeKey, parseScopeParts, boardScopeRoute, currentThreadId, syncThread, resetProjectData, checkRoute,
    refreshContext, projectContextReady,
  } = routerMod;
  const {
    applyTheme, setTheme, renderChrome, renderTab, applyWidth, setWidth, startResize, moveResize, endResize, loadTab, refresh, setOpen, switchTab,
    syncEnvironment, syncOcclusion, onClick, onCompositionStart, onCompositionEnd, onInput, onChange, onKeydown, onEditorKeydown,
  } = chromeMod;

  function collectSnapshot(): DrawerSnapshot {
    const snap: DrawerSnapshot = { width: state.width, open: state.open, tab: state.tab, drafts };
    pluginHostMod.collectPluginSnapshots(snap);
    return snap;
  }

  function build(): void {
    if (disposed) return;
    document.getElementById("t3-sidecar-hub")?.remove();
    document.getElementById("t3-hub-handle")?.remove();
    document.getElementById("t3-hub-title-controls")?.remove();
    document.getElementById("t3-hub-settings-handle")?.remove();
    document.getElementById("t3-hub-plan-dock")?.remove();
    document.getElementById("t3-hub-plan-handle")?.remove();
    document.getElementById("t3-hub-runtime-pill")?.remove();
    document.getElementById("t3-hub-artifact-dock")?.remove();
    document.querySelectorAll?.("#t3-hub-artifact-dock").forEach((el) => el.remove());
    document.getElementById("t3-hub-work-status")?.remove();
    document.querySelectorAll?.("#t3-hub-work-status").forEach((el) => el.remove());
    document.getElementById("t3-sidecar-hub-root")?.remove();
    document.getElementById("t3-sidecar-hub-styles")?.remove();
    style = document.createElement("style");
    style.id = "t3-sidecar-hub-styles";
    style.textContent = DRAWER_STYLE_SEGMENTS.join("\n");
    document.head.appendChild(style);
    root = document.createElement("div");
    root.id = "t3-sidecar-hub-root";
    root.innerHTML = DRAWER_SHELL_HTML;
    document.body.appendChild(root);
    drawer = root.querySelector("#t3-hub-drawer");
    titleControls = root.querySelector("#t3-hub-title-controls");
    titleSlot = root.querySelector("#t3-hub-plugin-title-slot");
    updateHandle = root.querySelector("#t3-hub-update-handle");
    planDock = root.querySelector("#t3-hub-plan-dock");
    planHandle = root.querySelector("#t3-hub-plan-handle");
    runtimePill = root.querySelector("#t3-hub-runtime-pill");
    settingsPanel = root.querySelector("#t3-hub-settings-panel");
    content = root.querySelector(".hub-content");
    liveBoard = root.querySelector("#t3-hub-live-board");
    state.lang = detectLang(opts.lang);
    state.dark = state.theme === "dark";
    applyTheme();
    renderChrome();
    applyWidth();
    renderLiveBoard();
    positionConversationTools();
    listen(root, "click", onClick);
    listen(root, "input", onInput);
    listen(root, "change", onChange);
    listen(root, "compositionstart", onCompositionStart);
    listen(root, "compositionend", onCompositionEnd);
    listen(root, "keydown", onEditorKeydown);
    if (titleControls) listen(titleControls, "click", onClick);
    if (planHandle) {
      listen(planHandle, "pointerdown", handlePlanPointerDown as EventListener);
      listen(planHandle, "click", handlePlanClick as EventListener);
      listen(planHandle, "pointerenter", handlePlanPointerEnter as EventListener);
      listen(planHandle, "pointerleave", handlePlanPointerLeave as EventListener);
      listen(planHandle, "focus", () => {
        setPlanPopover(true);
        void pollBoard().then(renderLiveBoard);
      });
      listen(planHandle, "blur", deferPlanPopoverClose);
    }
    if (liveBoard) {
      listen(liveBoard, "pointerenter", () => {
        state.planHovering = true;
      });
      listen(liveBoard, "pointerleave", (e) => {
        const rel = (e as PointerEvent).relatedTarget as Node | null;
        if (rel && (planHandle?.contains(rel) || liveBoard?.contains(rel))) return;
        state.planHovering = false;
        deferPlanPopoverClose();
      });
    }
    listen(document, "pointerdown", (event) => {
      if (!planHandle?.contains(event.target as Node) && !liveBoard?.contains(event.target as Node) && state.planPinned) setPlanPopover(false);
    });
    const resizeHandle = root.querySelector("#t3-hub-resize-handle");
    if (resizeHandle) {
      listen(resizeHandle, "pointerdown", startResize);
      listen(resizeHandle, "pointermove", moveResize);
      listen(resizeHandle, "pointerup", endResize);
      listen(resizeHandle, "pointercancel", endResize);
      listen(resizeHandle, "keydown", (e) => {
        const ke = e as KeyboardEvent;
        if (["ArrowLeft", "ArrowRight"].includes(ke.key)) {
          ke.preventDefault();
          setWidth(state.width + (ke.key === "ArrowLeft" ? 40 : -40));
        }
      });
    }
    cardEffects?.destroy();
    cardEffects = createCardEffects([root, settingsPanel, liveBoard]);
    if (updateHandle) {
      listen(updateHandle, "click", (e) => {
        e?.stopPropagation?.();
        void handleHudUpdatePillClick();
      });
    }
    listen(window, "t3-hub-open-settings", (e) => {
      const d = (e as CustomEvent<{ toggle?: boolean; tab?: string }>)?.detail || {};
      setHubSettingsOpen(d.toggle ? !state.hubSettingsOpen : true, d.tab || "general");
    });
    listen(window, "keydown", onKeydown);
    listen(window, "resize", () => {
      applyWidth();
      positionConversationTools();
    });
    listen(window, "t3-hud-popover-change", (e) => {
      const d = (e as CustomEvent<{ visible?: boolean; mode?: string }>)?.detail;
      hudComposerPopoverOpen = Boolean(d?.visible && d?.mode !== "quota");
      positionConversationTools();
    });
    listen(window, "t3-hud-update-state", onExternalHudUpdateState);
    listen(window, "t3-hud-task-runtime", onTaskRuntimeEvent);
    listen(window, "t3-hub-sse-event", (e) => {
      if (disposed || document.hidden) return;
      const ev = (e as CustomEvent<{ event?: string }>)?.detail?.event;
      if (ev !== "plan:changed" && ev !== "resync") return;
      if (!sseBoardFrame) {
        sseBoardFrame = requestAnimationFrame(() => {
          sseBoardFrame = 0;
          if (!disposed && !document.hidden) void pollBoard().then(renderLiveBoard);
        });
      }
    });
    listen(window, "hashchange", checkRoute);
    listen(window, "popstate", checkRoute);
    listen(window, "storage", checkRoute);
    listen(window, "storage", syncEnvironment);
    listen(window, "t3-hub-theme-change", (e) => {
      const d = (e as CustomEvent<{ theme?: string }>)?.detail;
      applyTheme(d?.theme || storageGet("t3-hub-theme") || "white");
    });
    listen(document, "visibilitychange", () => {
      if (!document.hidden) {
        checkRoute();
        void pollBoard();
        if (taskRuntime?.isRunning) renderRuntimePill(false);
        emitPluginEvent("visible", { open: state.open, settingsOpen: state.hubSettingsOpen });
      }
    });
    const runScheduledUpdate = (): void => {
      if (disposed) return;
      lastUpdateAt = Date.now();
      checkRoute();
      syncEnvironment();
      syncOcclusion();
      positionConversationTools();
      workStatusMod?.mount();
      workStatusMod?.scheduleRefresh();
    };
    const scheduleUpdate = (): void => {
      if (updateFrame || updateTimer || disposed) return;
      const elapsed = Date.now() - lastUpdateAt;
      if (elapsed >= 80) {
        updateFrame = requestAnimationFrame(() => {
          updateFrame = 0;
          runScheduledUpdate();
        });
      } else {
        updateTimer = later(() => {
          updateTimer = null;
          if (!updateFrame && !disposed) {
            updateFrame = requestAnimationFrame(() => {
              updateFrame = 0;
              runScheduledUpdate();
            });
          }
        }, 80 - elapsed);
      }
    };
    const schedulePopoverReposition = (): void => {
      if (popoverFrame || disposed) return;
      popoverFrame = requestAnimationFrame(() => {
        popoverFrame = 0;
        if (!disposed && state.planOpen && !liveBoard?.hidden) positionPlanPopover();
      });
    };
    const floatingPillVisible = (): boolean =>
      (!planHandle?.hidden && planHandle?.dataset?.docked === "floating") || (!runtimePill?.hidden && runtimePill?.dataset?.docked === "floating");
    const scheduleFloatingAvoidance = (): void => {
      if (avoidTimer || disposed) return;
      avoidTimer = later(() => {
        avoidTimer = null;
        if (!disposed && floatingPillVisible()) placePlanHandle(true, { plan: !planHandle?.hidden, runtime: !runtimePill?.hidden });
      }, 120);
    };
    listen(document, "scroll", () => { if (!disposed && state.planOpen) schedulePopoverReposition(); if (!disposed && floatingPillVisible()) scheduleFloatingAvoidance(); }, { capture: true, passive: true });
    if (typeof ResizeObserver === "function") anchorResize = new ResizeObserver(scheduleUpdate);
    observer = new MutationObserver((records) => {
      const stream = '[role="log"],[data-slot="message"],[data-message-id],[data-message-role],[data-testid="chat-message"]';
      if (
        records.every(({ target }) => {
          const n = (target.nodeType === 1 ? target : target.parentElement) as Element | null;
          return !n || root?.contains(n) || titleControls?.contains(n) || planHandle?.contains(n) || runtimePill?.contains(n) || workStatusPanel?.contains(n) || Boolean(n.closest?.("#t3-hub-work-status")) || n.closest?.(stream);
        })
      ) {
        return;
      }
      scheduleUpdate();
    });
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme", "lang"] });
    observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden", "aria-hidden", "aria-modal", "data-closed", "open"] });
    ensureRouterSubscription();
    workStatusMod?.start();
    routeTimer = setInterval(() => {
      if (!disposed && !document.hidden) {
        ensureRouterSubscription();
        checkRoute();
        syncEnvironment();
        syncOcclusion();
        positionConversationTools();
        workStatusMod?.mount();
        workStatusMod?.scheduleRefresh();
      }
    }, 3000);
    lastRoute = routeKey();
    lastBoardRoute = boardScopeRoute();
    state.threadId = currentThreadId();
    if (window.__t3HudLastTaskRuntime) onTaskRuntimeEvent({ detail: window.__t3HudLastTaskRuntime });
    consumePendingPlugins();
    syncOcclusion();
    setOpen(state.open, false);
    void refreshContext();
    scheduleBoardPoll();
    if (!opts.__testHarness && !popoutRouter) {
      restoreHudUpdateCache();
      void loadHudUpdateConfig();
      scheduleHudUpdateCheck();
    }
  }

  if (opts.__testHarness) {
    void [
      hubThemes, formatRuntimeMs, boardSourceLabel, readHudUpdateCache, renderHudUpdateSection, maybeTriggerAutoHotUpdate,
      sanitizeHudReleaseUrl, findConversationTitleAnchor, findNativeComposerPillRow, normalizeRemoteThreadPlan, normalizeRemotePlanMirror,
      newestRemotePlan, planMirrorRelativePath, remotePlanContextReady, planStepProgress, parseScopeParts, syncThread, resetProjectData,
      setTheme, composerSurface, placeTitleControls, clearTaskRuntime, boardMismatch, remotePlanEnvironmentId,
      loadProviderResources, toggleProviderResourceItem, refreshOfficialTelemetry, renderHudUpdatePill, checkHudUpdate, applyHudUpdate,
      copyHudUpdateCommand, renderHubSettingsPanel, routeHint, projectContextReady, loadTab, renderTab, setAutoHotUpdate,
      workStatusClassifyThread, workStatusBuildItems, workStatusRenderHtml, workStatusComputeSig, workStatusNavigateThread, workStatusExtractSnapshot,
      workStatusMountNow, workStatusRefreshNow, workStatusDestroyNow, workStatusHandleClickNow, getWorkStatusPanel,
    ];
  }

  const api: SidecarHubApi = {
    installThreadDrawer: popoutRouter ? null : installT3Drawer,
    options: opts,
    pluginHost,
    open: () => setOpen(true),
    close: () => setOpen(false),
    toggle: () => setOpen(!state.open),
    openSettings: (tab = "general") => setHubSettingsOpen(true, tab),
    refresh,
    selectTab: (tab: string) => switchTab(tab),
    snapshot: () => collectSnapshot(),
    destroy: () => {
      if (disposed) return;
      disposed = true;
      try {
        workStatusMod?.destroy();
      } catch {
        // ignore work-status cleanup errors during drawer teardown
      }
      document.getElementById("t3-hub-artifact-dock")?.remove();
      document.querySelectorAll?.("#t3-hub-artifact-dock").forEach((el) => el.remove());
      document.getElementById("t3-hub-work-status")?.remove();
      document.querySelectorAll?.("#t3-hub-work-status").forEach((el) => el.remove());
      for (const pid of Array.from(mountedPlugins.keys())) pluginHost.unmount(pid);
      pluginFactories.clear();
      drawerApps.clear();
      settingsTabs.clear();
      pluginEvents.clear();
      pluginActionHandlers.length = 0;
      planPillSig = "";
      planPopoverSig = "";
      runtimePillSig = "";
      taskRuntime = null;
      cachedTitleAnchor = null;
      cachedComposerShell = null;
      cachedComposerSurface = null;
      cachedNativePillRow = null;
      matchedFloatingPill = null;
      hudComposerPopoverOpen = false;
      observedComposerSurface = null;
      contextVersion++;
      boardScopeVersion++;
      requestVersion++;
      boardVersion++;
      hudUpdateConfigVersion++;
      hudUpdateConfigLoading = null;
      autoHotUpdateChecking = false;
      if (routeTimer != null) clearInterval(routeTimer);
      stopRuntimeTimer();
      cancelTimer(updateBgTimer);
      cancelTimer(avoidTimer);
      updateBgTimer = null;
      updateTimer = null;
      avoidTimer = null;
      timers.forEach(clearTimeout);
      timers.clear();
      observer?.disconnect();
      anchorResize?.disconnect();
      if (updateFrame) cancelAnimationFrame(updateFrame);
      cardEffects?.destroy();
      cardEffects = null;
      if (popoverFrame) cancelAnimationFrame(popoverFrame);
      if (sseBoardFrame) { cancelAnimationFrame(sseBoardFrame); sseBoardFrame = 0; }
      try {
        unsubscribeRouter?.();
      } catch {
        // ignore
      }
      unsubscribeRouter = null;
      cachedRouter = null;
      disposers.splice(0).forEach((dispose) => {
        try {
          dispose();
        } catch {
          // ignore
        }
      });
      liveBoard?.remove();
      settingsPanel?.remove();
      titleControls?.remove();
      planDock?.remove();
      planHandle?.remove();
      runtimePill?.remove();
      root?.remove();
      style?.remove();
      if (window.__t3HubPluginHost === pluginHost) delete window.__t3HubPluginHost;
      if (window.__t3SidecarHub === api) delete window.__t3SidecarHub;
      if (window.__t3SidecarHubCleanup === api.destroy) delete window.__t3SidecarHubCleanup;
    },
  };
  window.__t3SidecarHub = api;
  window.__t3SidecarHubCleanup = api.destroy;
  if (document.body) build();
  else listen(document, "DOMContentLoaded", build, { once: true });
  return api;
};

if (!window.__t3HubDrawerLoading && (typeof window.__t3HubRpc === "function" || window.__t3HudBridge)) {
  window.__t3MountSidecarHub(previousOptions);
}
