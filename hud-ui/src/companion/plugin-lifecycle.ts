// Companion plugin lifecycle factories: surfaces, host listeners, pane renderer,
// runtime mounting (mascot/bubble/autopilot/ghost/flow), and supervision controls.

import type { PluginContext } from "../drawer/types";
import { isRecord, type CompanionScopeResult } from "./types";
import { rec, staleError, strVal, type CompanionClient, type CompanionViewState } from "./companion-client";
import { createBubbleFlow, type BubbleFlow } from "./bubble-flow";
import { createL2Permit } from "./l2-permit";
import { createAutopilotController, type AutopilotController } from "./autopilot";
import { createGhostSuggestController, type GhostSuggestController } from "./ghost-suggest";
import { createFanSuggestionsController, type FanSuggestionsController } from "./ghost-candidate";
import { createBubbleController, type BubbleController } from "./bubble";
import { createMascotAnchor, type MascotAnchorController } from "./mascot-anchor";
import { renderCompanionDrawer, type CompanionDrawerViewState } from "./drawer-panel";
import { renderCompanionSettings, updateSettingsControls, type CompanionSettingsViewState } from "./settings-tab";
import { isLiveTarget, routeKey, type ScopeFlagStore } from "./scope";
import { isProtocolV3, narrowSupervisionPreferences, scopeSignatureOf } from "./protocol-v3"; import type { FleetTowerHandle } from "../fleet";

export function stableThreadKeyOfPayload(p: Record<string, unknown>): string {
  const s = (k: string, d = "") => (typeof p[k] === "string" ? p[k] : d);
  return JSON.stringify([s("environmentId", "local"), s("projectId"), s("worktreeId"), s("threadId")]);
}

export function scopeEventKeyOf(ctx: PluginContext, built: CompanionScopeResult): string {
  return JSON.stringify([routeKey(ctx), ctx.currentThreadId(), ctx.state?.threadId, built]);
}

export interface PaneRefs { drawerEl: HTMLElement | null; settingsEl: HTMLElement | null; }
export interface SupervisionRefs { autoArmedScopePayload: Record<string, unknown> | null; initialBackendKey: string; scopeSwitched: boolean; }

export function mountTitleButton(ctx: PluginContext, doc: Document | null, tr: (zh: string, en: string) => string, onClick: () => void): HTMLButtonElement | null {
  try {
    const slot = ctx.titleSlot;
    if (slot && doc && typeof doc.createElement === "function") {
      const titleBtn = doc.createElement("button");
      titleBtn.className = "t3-comp-title-btn"; titleBtn.type = "button";
      titleBtn.textContent = tr("小助手", "Companion");
      titleBtn.setAttribute("aria-label", tr("打开伴随小助手", "Open companion"));
      titleBtn.addEventListener("click", (event: Event) => { event?.stopPropagation?.(); onClick(); });
      slot.appendChild(titleBtn);
      return titleBtn;
    }
  } catch { return null; }
  return null;
}

export interface RegisterCompanionSurfacesDeps {
  readonly pluginId?: string; readonly tr: (zh: string, en: string) => string; readonly esc: (value: unknown) => string;
  readonly panes: PaneRefs; readonly drawerVm: () => CompanionDrawerViewState; readonly settingsVm: () => CompanionSettingsViewState;
  readonly onDrawerOpen: () => void; readonly onSettingsActivate: () => void; readonly renderPanes: () => void; readonly addListenDisposer: (d: () => void) => void;
}

export function registerCompanionSurfaces(ctx: PluginContext, deps: RegisterCompanionSurfacesDeps): void {
  const { tr, esc, panes } = deps;
  ctx.registerDrawerApp({
    id: "companion",
    title: () => tr("小助手工作台", "Companion workspace"),
    kicker: () => tr("核对每一轮，记住你的约定。", "Check every turn, remember your agreements."),
    label: () => tr("小助手", "Companion"),
    icon: "layers",
    render: (el) => {
      panes.drawerEl = el;
      el.innerHTML = renderCompanionDrawer(deps.drawerVm(), { tr, esc, button: ctx.button });
    },
    onOpen: () => { deps.onDrawerOpen(); },
    onClose: () => { panes.drawerEl = null; },
  });
  ctx.registerSettingsTab({
    id: "companion",
    pluginId: deps.pluginId ?? (ctx.pluginId || "t3-hub-companion"),
    label: () => tr("伴随小助手", "Companion"),
    icon: "layers",
    render: (el) => {
      if (panes.settingsEl !== el) {
        deps.addListenDisposer(ctx.listen(el, "focusout", () => ctx.later(() => deps.renderPanes(), 0)));
      }
      panes.settingsEl = el;
      el.innerHTML = renderCompanionSettings(deps.settingsVm(), { tr, esc });
    },
    onActivate: () => { deps.onSettingsActivate(); },
  });
}

export interface MountHostListenersDeps {
  readonly isDisposed: () => boolean; readonly onScopeEvent: () => void; readonly renderPanes: (explicit?: boolean) => void;
  readonly refreshAnchor: () => void; readonly scheduleRefresh: (delay?: number) => void;
  readonly onDocumentHidden?: () => void; readonly onVisibleWake?: (fromVisibilityChange?: boolean) => void;
  readonly onTaskRuntime: (running: boolean | null) => void; readonly disposePlugin: () => void; readonly listenDisposers: Array<() => void>;
}

const AUTO_RETRY_DELAYS_MS = [5000, 15000, 30000] as const;
const autoRetryResets = new WeakMap<object, () => void>();

export function mountHostListeners(ctx: PluginContext, doc: Document | null, deps: MountHostListenersDeps): void {
  ctx.on("route", () => deps.onScopeEvent());
  ctx.on("context", () => deps.onScopeEvent());
  ctx.on("project-reset", () => deps.onScopeEvent());
  ctx.on("lang", () => deps.renderPanes());
  ctx.on("theme", () => deps.renderPanes());
  ctx.on("visible", () => { if (deps.isDisposed() || doc?.hidden === true) return; autoRetryResets.get(ctx)?.(); deps.refreshAnchor(); deps.scheduleRefresh(150); deps.onVisibleWake?.(false); });
  if (doc) {
    deps.listenDisposers.push(ctx.listen(doc, "visibilitychange", () => {
      if (deps.isDisposed()) return;
      if (doc.hidden === true) deps.onDocumentHidden?.();
      else { autoRetryResets.get(ctx)?.(); deps.refreshAnchor(); deps.onVisibleWake?.(true); }
    }));
  }
  ctx.on("t3-hub-sse-event", (detail) => {
    const d = rec(detail);
    const type = strVal(d["event"]) || strVal(d["type"]) || strVal(d["action"]);
    if (type === "telemetry:changed" || type === "plan:changed" || type === "resync" || /companion|thread/.test(type)) {
      deps.scheduleRefresh(600);
    }
  });
  ctx.on("dispose", () => deps.disposePlugin());
  if (typeof window !== "undefined") {
    deps.listenDisposers.push(ctx.listen(window, "t3-hub-sse-event", (event) => {
      const detail = rec((event as CustomEvent<unknown>).detail);
      const type = strVal(detail["event"]) || strVal(detail["type"]) || strVal(detail["action"]);
      if (type === "telemetry:changed" || type === "plan:changed" || type === "resync") deps.scheduleRefresh(600);
    }));
    deps.listenDisposers.push(ctx.listen(window, "t3-hud-task-runtime", (event) => {
      const detail = rec((event as CustomEvent<unknown>).detail);
      const runtime = rec(detail["taskRuntime"]);
      const running = typeof runtime["isRunning"] === "boolean"
        ? runtime["isRunning"]
        : typeof detail["isRunning"] === "boolean" ? detail["isRunning"] : null;
      deps.onTaskRuntime(running);
    }));
  }
}

export interface PaneRendererDeps {
  readonly ctx: PluginContext;
  readonly doc: Document | null;
  readonly panes: PaneRefs;
  readonly state: CompanionViewState;
  readonly scopeNow: () => CompanionScopeResult;
  readonly isAutopilotEffective: () => boolean;
  readonly syncMascot: () => void;
  readonly getFlow: () => BubbleFlow | null;
  readonly isDisposed?: () => boolean;
}

export function createPaneRenderer(deps: PaneRendererDeps) {
  const { ctx, doc, panes, state } = deps;
  const tr = ctx.tr; const esc = ctx.esc;
  const checkDisposed = deps.isDisposed ?? (() => ctx.isDisposed());
  let settingsScopeSig: string | null = null; let settingsScopeEl: HTMLElement | null = null;

  const drawerVm = (): CompanionDrawerViewState => {
    const built = deps.scopeNow();
    return {
      settings: state.settings, route: state.route, refreshingRoute: state.refreshingRoute, threadState: state.threadState,
      lastFinal: state.lastFinal, claims: state.claims, ledgerRevision: state.ledgerRevision,
      redactionStats: state.redactionStats, evidencePreview: state.evidencePreview,
      rewriteText: state.rewriteText, forgetTerm: state.forgetTerm,
      busyOp: state.busyOp, errorText: state.scopeHint || state.errorText, scopeReady: built.ok,
      brief: state.brief, briefMarkdown: state.briefMarkdown, lastAdvice: state.lastAdvice,
      advisorStatus: state.advisorStatus, briefRuleText: state.briefRuleText, localOnly: built.ok && !built.remote,
    };
  };

  const settingsVm = (): CompanionSettingsViewState => {
    const built = deps.scopeNow();
    const strategyMode = state.strategyCard?.mode ?? (state.threadState?.strategySummary?.["mode"] === "active" ? "active" : "stable");
    const strategyScopeSig = built.ok ? encodeURIComponent(scopeSignatureOf(built.scope)) : "";
    if (panes.settingsEl && (settingsScopeSig === null || settingsScopeEl !== panes.settingsEl)) {
      settingsScopeEl = panes.settingsEl; settingsScopeSig = strategyScopeSig;
    }
    return {
      settings: state.settings && { ...state.settings, supervision: { ...state.settings.supervision, l2AutoSendExperimental: deps.isAutopilotEffective() } },
      models: state.models, route: state.route,
      probeResult: state.probeResult, redactionTestText: state.redactionTestText,
      redactionOutcome: state.redactionOutcome, busyOp: state.busyOp, errorText: state.scopeHint || state.errorText,
      rulePrefix: state.rulePrefix, ruleAction: state.ruleAction, savingRule: state.savingRule, refreshingRoute: state.refreshingRoute,
      advisorStatus: state.advisorStatus, strategyMode, strategyScopeSig,
      supervisionPreferences: narrowSupervisionPreferences(state.strategyCard?.preferences),
      remoteMode: built.remote,
      strategyEditable: isProtocolV3(state.statusProtocolVersion, state.threadProtocolVersion) && built.ok && !built.remote,
    };
  };

  function renderPanes(explicit = false, routeChanged = false): void {
    if (checkDisposed()) return;
    if (panes.drawerEl) {
      try { panes.drawerEl.innerHTML = renderCompanionDrawer(drawerVm(), { tr, esc, button: ctx.button }); } catch { /* detached */ }
    }
    const built = deps.scopeNow();
    const nextScopeSig = built.ok ? encodeURIComponent(scopeSignatureOf(built.scope)) : "";
    const scopeChanged = settingsScopeSig !== null && nextScopeSig !== settingsScopeSig;
    const active = doc?.activeElement;
    const switching = routeChanged && /^companion(Backend|Model)$/.test(active?.getAttribute?.("name") || "");
    if (!explicit && !switching && !scopeChanged && active && panes.settingsEl?.contains(active) && /^(INPUT|SELECT|TEXTAREA)$/.test(active.tagName)) {
      if (active.getAttribute("name") === "companionL2Experimental" && state.busyOp !== "config") (active as HTMLInputElement).checked = deps.isAutopilotEffective();
      updateSettingsControls(panes.settingsEl, settingsVm(), { tr, esc }, routeChanged);
      return;
    }
    if (panes.settingsEl) {
      try {
        panes.settingsEl.innerHTML = renderCompanionSettings(settingsVm(), { tr, esc });
        settingsScopeEl = panes.settingsEl; settingsScopeSig = nextScopeSig;
      } catch { /* detached */ }
    }
  }

  /** Full repaint after busy release: panes + mascot + visible bubble. */
  function renderAll(explicit = false, routeChanged = false): void {
    renderPanes(explicit, routeChanged); deps.syncMascot(); deps.getFlow()?.repaint();
  }

  return { drawerVm, settingsVm, renderPanes, renderAll };
}

export type CompanionClientLike = CompanionClient;

export interface MountCompanionRuntimeDeps {
  readonly doc: Document | null; readonly tr: (zh: string, en: string) => string; readonly esc: (value: unknown) => string;
  readonly ctx: PluginContext; readonly isDisposed: () => boolean; readonly client: CompanionClientLike;
  readonly fail: (e: unknown) => void; readonly onToggleMenu: () => void; readonly loadEvidence: (ref: string) => Promise<void>;
  readonly toggleMute: () => Promise<void>; readonly toggleSupervise: (n: boolean) => Promise<void>; readonly superviseIntentVersion: () => number;
  readonly renderAll: () => void; readonly syncMascot: () => void; readonly isAutopilotEffective: () => boolean;
  readonly setAutopilot: (on: boolean, reason?: string) => Promise<boolean>; readonly scopeKeyForAutopilot: () => string | null;
  readonly autopilotStillActive: () => boolean; readonly toast: (msg: string) => void; readonly copyText: (t: string) => Promise<void>;
  readonly openDrawer: () => void; readonly openSettings: () => void; readonly isTaskRunning?: () => boolean; readonly getFleet?: () => FleetTowerHandle | null;
}
export interface CompanionRuntimeHandles {
  readonly anchor: MascotAnchorController | null; readonly bubble: BubbleController | null;
  readonly autopilot: AutopilotController | null; readonly ghostCtrl: GhostSuggestController | null;
  readonly fanCtrl: FanSuggestionsController | null; readonly flow: BubbleFlow | null;
}
export function mountCompanionRuntime(deps: MountCompanionRuntimeDeps): CompanionRuntimeHandles {
  const { doc, tr, esc, ctx, isDisposed, client } = deps, state = client.state;
  let anchor: MascotAnchorController | null = null, bubble: BubbleController | null = null, autopilot: AutopilotController | null = null, ghostCtrl: GhostSuggestController | null = null, fanCtrl: FanSuggestionsController | null = null, flow: BubbleFlow | null = null;
  const syncFan = (): void => { fanCtrl?.sync(); };
  try {
    if (doc && doc.body && typeof doc.createElement === "function") {
      anchor = createMascotAnchor({ document: doc, onClick: () => deps.onToggleMenu(), initialSkin: "muse-3d", livelyMotion: true, onLayoutChange: syncFan });
      const rawBubble = createBubbleController({
        host: anchor.bubbleHost, tr, esc,
        onPrimary: () => { void flow?.handlePrimary(); },
        onDismiss: () => {
          flow?.clearDiscussion();
          if (autopilot?.isPending()) { autopilot.cancel(tr("已关闭提示，自动托管倒计时已取消。", "Dismissed — autopilot countdown cancelled.")); flow?.syncMicroPill(); }
          syncFan();
        },
        onToggleSkin: () => {
          void (async (): Promise<void> => {
            const atEpoch = client.epoch(), next = state.settings?.skin === "claude-pixel" ? "muse-3d" : "claude-pixel";
            await client.saveSettings({ skin: next }); if (atEpoch !== client.epoch() || isDisposed()) return; flow?.repaint();
          })();
        },
        onOpenEvidence: (refId) => { void deps.loadEvidence(refId); },
        onMenuAction: (action) => { flow?.handleMenuAction(action); },
        onBubbleAction: (action, target) => { flow?.handleAction(action, target); },
        onBubbleInput: (target) => {
          const v = (target as HTMLInputElement).value;
          if (target.getAttribute?.("data-memory-edit-input") === "true") flow?.setEditDraft(typeof v === "string" ? v : "");
          else if (target.getAttribute?.("data-steward-rule-input") === "true") flow?.setRuleDraft(typeof v === "string" ? v : "");
          else if (target.getAttribute?.("data-enrich-input") === "true") flow?.setEnrichDraft(typeof v === "string" ? v : "");
          else flow?.setAskDraft(typeof v === "string" ? v : "");
        },
        onBubbleChange: (target) => { flow?.handleQuickChange(target); },
        onBubbleSubmitInput: (target) => { flow?.submitBubbleInput(target); },
      });
      bubble = { ...rawBubble, show: (vm) => { rawBubble.show(vm); syncFan(); }, showUnified: (vm) => { rawBubble.showUnified(vm); syncFan(); }, showMenu: (m) => { rawBubble.showMenu(m); syncFan(); }, hide: () => { rawBubble.hide(); syncFan(); }, dispose: () => { fanCtrl?.dispose(); rawBubble.dispose(); } };
      autopilot = createAutopilotController({
        document: doc, isDisposed, epoch: client.epoch,
        scopeKey: deps.scopeKeyForAutopilot,
        stillActive: deps.autopilotStillActive,
        permit: createL2Permit(client, () => {
          const button = anchor?.bubbleHost.querySelector<HTMLButtonElement>('[data-bubble-action="autopilot-stop"]');
          return !!bubble?.isVisible() && !!button?.isConnected && !button.disabled && !button.hidden
            && !anchor?.host.hidden && !anchor?.bubbleHost.hidden && !button.closest("[hidden]")
            && (typeof button.checkVisibility !== "function" || button.checkVisibility({ opacityProperty: true, visibilityProperty: true }));
        }),
        later: (fn, delay) => ctx.later(fn, delay), cancelTimer: (tid) => ctx.cancelTimer(tid),
        onStateChange: () => { flow?.repaint(); },
        onSent: ({ round, maxRounds }) => { deps.toast(tr(`已自动发送给主 AI（第 ${round}/${maxRounds} 轮）`, `Auto-sent to main AI (round ${round}/${maxRounds})`)); flow?.repaint(); },
      });
      const rawGhost = createGhostSuggestController({
        document: doc,
        onAutoDismiss: (info: { readonly scopeSignature: string; readonly sequence: number }) => {
          const tsNow = deps.client.state.threadState, target = deps.client.loadedScope();
          if (!target || target.sig !== info.scopeSignature || tsNow?.sync?.sequence !== info.sequence || tsNow?.tabSuggestion?.sequence !== info.sequence) return;
          void deps.client.callRpc("companion:session:apply", { op: "dismissTabSuggestion" }, { liveBase: true, target, livePatch: (next) => { if (deps.client.state.threadState?.sync?.sequence !== info.sequence) throw staleError(); return next; } }).catch(() => undefined);
        },
      });
      ghostCtrl = { ...rawGhost, show: (t, o) => { const r = rawGhost.show(t, o); syncFan(); return r; }, showCandidate: (c) => { const r = rawGhost.showCandidate(c); syncFan(); return r; }, showLive: (d, c, a, o) => { const r = rawGhost.showLive(d, c, a, o); syncFan(); return r; }, suspend: () => { rawGhost.suspend(); syncFan(); }, invalidate: () => { rawGhost.invalidate(); syncFan(); }, dismiss: () => { rawGhost.dismiss(); syncFan(); }, clear: () => { rawGhost.clear(); syncFan(); }, reset: () => { rawGhost.reset(); syncFan(); } };
      const aRef = anchor, bRef = bubble, gRef = ghostCtrl;
      fanCtrl = createFanSuggestionsController({
        host: aRef.fanHost, mascotHost: aRef.host, esc, getThreadState: () => state.threadState, isBubbleVisible: () => bRef.isVisible(),
        isTaskRunning: deps.isTaskRunning ?? (() => false), isAutopilotEffective: deps.isAutopilotEffective, isComposerEmpty: () => gRef.isComposerEmpty(),
        getRightAvail: () => aRef.getRightAvail(), getViewportWidth: () => doc.defaultView?.innerWidth || (typeof window !== "undefined" ? window.innerWidth : 0) || 0,
        onPick: (item) => new Promise<boolean>((resolve) => {
          if (!flow) { resolve(false); return; }
          let settled = false;
          const finish = (ok: boolean): void => { if (!settled) { settled = true; resolve(ok); } };
          void flow.fillDraft(item.prompt, { raw: false, quietOnFill: true, onOutcome: finish })
            .then(() => finish(false), () => finish(false));
        }),
        setFanAim: (idx) => aRef.setFanAim(idx), onFilled: () => aRef.triggerPoke?.(), onSuspendGhost: () => gRef.suspend(),
      });
      flow = createBubbleFlow({
        hubRpc: (a, p) => ctx.hubRpc(a, p),
        tr, esc, client, isDisposed, bubble: () => bubble, ghost: ghostCtrl,
        setMicroPill: (pill) => { anchor?.setMicroPill(pill); },
        toast: deps.toast, copyText: deps.copyText,
        openDrawer: deps.openDrawer, openSettings: deps.openSettings,
        toggleMute: deps.toggleMute, toggleSupervise: deps.toggleSupervise,
        superviseIntentVersion: deps.superviseIntentVersion, renderPanes: deps.renderAll, syncMascot: deps.syncMascot,
        fail: deps.fail, loadEvidence: deps.loadEvidence, autopilot,
        isAutopilotEffective: deps.isAutopilotEffective, setAutopilot: deps.setAutopilot, getFleet: deps.getFleet,
      });
      flow.syncMicroPill(); syncFan();
    }
  } catch { fanCtrl?.dispose(); ghostCtrl?.dispose(); return { anchor: null, bubble: null, autopilot: null, ghostCtrl: null, fanCtrl: null, flow: null }; }
  return { anchor, bubble, autopilot, ghostCtrl, fanCtrl, flow };
}

export interface SupervisionControlsDeps {
  readonly client: CompanionClient; readonly isDisposed: () => boolean; readonly refs: SupervisionRefs;
  readonly manualStoppedThreads: Set<string>; readonly scopeFlags?: ScopeFlagStore;
  readonly getAutopilot: () => AutopilotController | null; readonly getGhost: () => { clear(): void } | null; readonly getFlow: () => BubbleFlow | null;
  readonly syncMascot: () => void; readonly syncMicroPill: () => void; readonly renderPanes: () => void;
  readonly renderAll: (explicit?: boolean, routeChanged?: boolean) => void; readonly fail: (e: unknown) => void;
  readonly stableThreadKey: () => string; readonly scopeEventKey: (built: CompanionScopeResult) => string;
  readonly maybeRunSupervision: () => void; readonly armAutopilot: () => void; readonly disarmAutopilot: (key?: string) => void;
  readonly ctx: Pick<PluginContext, "toast" | "tr" | "later" | "cancelTimer">;
}

export function createSupervisionControls(deps: SupervisionControlsDeps) {
  const { client, isDisposed, refs, manualStoppedThreads } = deps;
  const scopeFlags: ScopeFlagStore = deps.scopeFlags ?? { autoArmedScopes: new Set<string>(), stoppedScopes: new Set<string>(), autoArmedOverflow: false, ownedAutoPayload: null, persist() {} };
  const state = client.state;
  let lastAutoSuperviseKey = "", superviseIntentGen = 0, apGen = 0, autoRetryTimer: ReturnType<typeof setTimeout> | null = null, autoRetryScopeSig = "";
  const autoFailAt = new Map<string, number>(), autoFailCount = new Map<string, number>();
  const cancelAutoRetry = (): void => { if (autoRetryTimer !== null) { deps.ctx.cancelTimer(autoRetryTimer); autoRetryTimer = null; } autoRetryScopeSig = ""; };
  const clearAutoRetryState = (scopeSig?: string): void => {
    if (scopeSig !== undefined) { autoFailAt.delete(scopeSig); autoFailCount.delete(scopeSig); if (autoRetryScopeSig === scopeSig) cancelAutoRetry(); return; }
    cancelAutoRetry(); autoFailAt.clear(); autoFailCount.clear();
  };
  autoRetryResets.set(deps.ctx, () => clearAutoRetryState());
  const scheduleAutoRetry = (scopeSig: string, delayMs: number): void => {
    cancelAutoRetry();
    autoRetryScopeSig = scopeSig;
    autoRetryTimer = deps.ctx.later(() => {
      autoRetryTimer = null; autoRetryScopeSig = ""; autoFailAt.delete(scopeSig);
      if (!isDisposed()) void maybeAutoSupervise();
    }, Math.max(1, delayMs));
    const t = autoRetryTimer;
    if (isRecord(t) && typeof t["unref"] === "function") t["unref"].call(t);
  };

  const toggleMute = async (): Promise<void> => {
    const settings = state.settings, threadId = client.currentScopeInput().threadId;
    if (!settings || !threadId) return;
    const atEpoch = client.epoch();
    await client.saveSettings(({ mutedThreads }) => ({
      mutedThreads: mutedThreads.includes(threadId) ? mutedThreads.filter((t) => t !== threadId) : [...mutedThreads, threadId],
    }));
    if (atEpoch !== client.epoch() || isDisposed()) return;
    if (state.threadState) state.threadState = { ...state.threadState, muted: state.settings?.mutedThreads.includes(threadId) === true };
    if (state.threadState?.muted) deps.getGhost()?.clear();
    deps.renderPanes(); deps.syncMicroPill(); deps.getFlow()?.repaint();
  };

  async function maybeAutoSupervise(): Promise<void> {
    if (isDisposed()) return;
    const built = client.scopeNow(), ts = state.threadState;
    if (!built.ok || built.remote || !ts || ts.supervising || ts.muted || ts.manualStopped === true || !state.settings) return;
    const stableKey = stableThreadKeyOfPayload(built.scope), scopeSig = scopeSignatureOf(built.scope);
    if ((stableKey && manualStoppedThreads.has(stableKey)) || (scopeSig && scopeFlags.stoppedScopes.has(scopeSig))) return;
    const fails = autoFailCount.get(scopeSig) ?? 0;
    if (fails > AUTO_RETRY_DELAYS_MS.length) return;
    const failAt = autoFailAt.get(scopeSig);
    if (failAt !== undefined) {
      const delay = AUTO_RETRY_DELAYS_MS[Math.min(Math.max(fails - 1, 0), AUTO_RETRY_DELAYS_MS.length - 1)] ?? 5000;
      const elapsed = Date.now() - failAt;
      if (elapsed < delay) {
        if (autoRetryScopeSig !== scopeSig || autoRetryTimer === null) scheduleAutoRetry(scopeSig, delay - elapsed);
        return;
      }
      autoFailAt.delete(scopeSig);
    }
    const key = `${client.epoch()}|${deps.scopeEventKey(built)}`;
    if (key === lastAutoSuperviseKey) return;
    lastAutoSuperviseKey = key;
    const atEpoch = client.epoch(), armedScope: Record<string, unknown> = { ...built.scope, level: "l1", auto: true };
    refs.autoArmedScopePayload = armedScope; // A switch can invalidate the reply after the server starts supervising.
    if (scopeSig) { scopeFlags.autoArmedScopes.add(scopeSig); scopeFlags.persist(); }
    let res: Record<string, unknown>;
    try {
      res = await client.callRpc("companion:supervise:start", { level: "l1", auto: true }, { op: "supervise-auto" });
    } catch {
      if (refs.autoArmedScopePayload !== armedScope || atEpoch !== client.epoch() || isDisposed()) return;
      refs.autoArmedScopePayload = null; lastAutoSuperviseKey = "";
      // Fail closed: keep scopeSig in autoArmedScopes on uncertain RPC failure so a lost reply after backend start never inherits L2 across remount.
      const nextFails = (autoFailCount.get(scopeSig) ?? 0) + 1;
      autoFailCount.set(scopeSig, nextFails);
      if (nextFails <= AUTO_RETRY_DELAYS_MS.length) {
        autoFailAt.set(scopeSig, Date.now());
        scheduleAutoRetry(scopeSig, AUTO_RETRY_DELAYS_MS[nextFails - 1] ?? 5000);
      } else { autoFailAt.delete(scopeSig); cancelAutoRetry(); }
      return;
    }
    if (atEpoch !== client.epoch() || isDisposed() || refs.autoArmedScopePayload !== armedScope) return;
    clearAutoRetryState(scopeSig);
    if (res["supervising"] !== true) {
      refs.autoArmedScopePayload = null;
      if (scopeSig) { scopeFlags.autoArmedScopes.delete(scopeSig); scopeFlags.persist(); }
    }
    deps.syncMascot(); deps.renderPanes();
    if (res["supervising"] === true) deps.maybeRunSupervision();
  }

  const runToggleSupervise = async (next: boolean, level: "l1" | "l2" = "l1"): Promise<boolean> => {
    const stableKey = deps.stableThreadKey(), built = client.scopeNow();
    const scopeSig = built.ok ? scopeSignatureOf(built.scope) : "";
    if (scopeSig) clearAutoRetryState(scopeSig);
    if (!next) {
      if (stableKey) { manualStoppedThreads.add(stableKey); deps.disarmAutopilot(stableKey); }
      if (refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === stableKey) refs.autoArmedScopePayload = null;
      if (scopeSig) { scopeFlags.stoppedScopes.add(scopeSig); scopeFlags.autoArmedScopes.delete(scopeSig); scopeFlags.persist(); }
      deps.getAutopilot()?.cancel();
    } else {
      if (stableKey) manualStoppedThreads.delete(stableKey);
      if (scopeSig) {
        scopeFlags.stoppedScopes.delete(scopeSig);
        if (level === "l1") scopeFlags.autoArmedScopes.add(scopeSig);
        else scopeFlags.autoArmedScopes.delete(scopeSig);
        scopeFlags.persist();
      }
      if (level === "l2" && refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === stableKey) refs.autoArmedScopePayload = null;
    }
    superviseIntentGen += 1;
    const atEpoch = client.epoch();
    state.busyOp = "supervise";
    try {
      await client.callRpc(next ? "companion:supervise:start" : "companion:supervise:stop", next ? { level } : {}, { op: "supervise" });
      if (atEpoch !== client.epoch() || isDisposed()) return false;
      if (!next && refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === stableKey) {
        refs.autoArmedScopePayload = null;
      }
      return true;
    } catch (e) {
      if (atEpoch === client.epoch() && !isDisposed()) deps.fail(e);
      return false;
    } finally {
      if (atEpoch === client.epoch() && !isDisposed()) {
        state.busyOp = null;
        deps.renderAll(false);
      }
    }
  };
  const toggleSupervise = async (next: boolean, level: "l1" | "l2" = "l1"): Promise<void> => { await runToggleSupervise(next, level); };

  const setAutopilot = async (on: boolean, reason?: string): Promise<boolean> => {
    const gen = ++apGen, epoch = client.epoch(), intent = superviseIntentGen, key = deps.stableThreadKey();
    const target = client.loadedScope(), ap = deps.getAutopilot(), { toast, tr } = deps.ctx;
    const current = () => !isDisposed() && epoch === client.epoch() && gen === apGen && !!target && isLiveTarget(client, target);
    const allowed = () => current() && !target?.remote && client.isProtocolV3() && state.threadState?.muted === false;
    const repaint = () => { if (!isDisposed()) { deps.renderAll(); deps.getFlow()?.repaint(); } };
    if (!on) {
      ap?.cancel(); ap?.hardStop(reason ?? tr("已手动暂停托管，保留监工。", "Autopilot paused — supervision kept."));
      deps.disarmAutopilot(key);
      const ok = await client.saveSettings({ supervision: { l2AutoSendExperimental: false } });
      repaint(); return ok && current();
    }
    if (!allowed()) {
      toast(tr("托管需要本机、未静音且已连接 V3 的会话。", "Autopilot requires a local, unmuted V3 session."));
      repaint(); return false;
    }
    const builtNow = client.scopeNow(), sigNow = builtNow.ok ? scopeSignatureOf(builtNow.scope) : "";
    const wasAutoArmed = Boolean(sigNow && scopeFlags.autoArmedScopes.has(sigNow)), hadOverflow = scopeFlags.autoArmedOverflow;
    const ok = await client.saveSettings({ supervision: { l2AutoSendExperimental: true } });
    if (!ok || !allowed() || intent !== superviseIntentGen) {
      if (!ok && current()) { ap?.hardStop(); deps.disarmAutopilot(key); }
      repaint(); return false;
    }
    ap?.clearHardStop(); deps.armAutopilot();
    const start = !state.threadState?.supervising || state.threadState?.supervisionLevel === "l1" || wasAutoArmed || hadOverflow;
    const startedOk = start ? await runToggleSupervise(true, "l2") : true;
    const tsAfter = state.threadState;
    const active = allowed() && startedOk && superviseIntentGen === intent + Number(start)
      && tsAfter?.supervising === true && tsAfter.supervisionLevel !== "l1" && tsAfter.supervisionLevel !== "off";
    if (!active) {
      if (wasAutoArmed && sigNow) { scopeFlags.autoArmedScopes.add(sigNow); scopeFlags.persist(); }
      if (gen === apGen || key !== deps.stableThreadKey()) { deps.disarmAutopilot(key); if (current()) ap?.hardStop(); }
    }
    repaint(); return active;
  };
  return { toggleMute, maybeAutoSupervise, toggleSupervise, setAutopilot, intentVersion: () => superviseIntentGen, onScopeSwitch: () => clearAutoRetryState(), dispose: () => { autoRetryResets.delete(deps.ctx); clearAutoRetryState(); } };
}
