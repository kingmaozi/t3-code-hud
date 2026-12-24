import type { PluginContext, PluginInstance } from "../drawer/types";
import { buildBubbleFromFinal, type BubbleController } from "./bubble";
import { createAutopilotController, detectHighRiskDraft, findMainSendButton, safeSendComposer, type AutopilotController } from "./autopilot";
import { deriveMicroPill, fillBlockLabel, type BubbleFlow } from "./bubble-flow";
import { createCompanionActions } from "./companion-actions";
import { createCompanionClient, scopeSignatureOf, type CompanionClient } from "./companion-client";
import {
  findMainComposerShell, isComposerOccludedByModal, renderClaudePixelSvg,
  resolveMascotVisualState, resolveMascotVisualStateForVerdict, selectMuseAsset, type MascotAnchorController,
} from "./mascot-anchor";
import { clampMaxRounds, clampTimeoutSecs } from "./settings-tab";
import { COMPANION_CSS } from "./styles";
import {
  buildRemoteProjectionPayload, createRemoteProjectionReader, normalizeRemoteProjectionPayload, readFiberRemoteProjection,
} from "./remote-projection";
import { createGhostSuggestController, type GhostSuggestController } from "./ghost-suggest";
import { createGhostCandidateStore, narrowTabDirections, type FanSuggestionsController } from "./ghost-candidate";
import { computeAutopilotEffective, createScopeTracker, getCompanionScopeFlags, needsRemoteTabFollowup, nextInitialBackendKey, resetScopedViewState, resolveDisposeAutoStop, restoreTabSuggestion, scopeResetOpts, scopeRouteHint, createL2Trigger, createTabFollowups } from "./scope";
import { humanizeAdvisorTrigger } from "./types";
import { buildAnalyzeExtra, narrowFinalV3, narrowSessionMeta, narrowStrategyCard } from "./protocol-v3";
import { buildCompanionScope, companionErrorCode, extractRouteEnvId, narrowMessages, narrowSettings } from "./types";
import { evaluateFillGuards, inspectDocEmpty, safeFillComposer } from "./tiptap-fill";
import {
  createPaneRenderer, createSupervisionControls, mountCompanionRuntime, mountHostListeners,
  mountTitleButton, registerCompanionSurfaces, scopeEventKeyOf, stableThreadKeyOfPayload,
  type PaneRefs, type SupervisionRefs,
} from "./plugin-lifecycle"; import { mountFleetTower, observeFleetStatus } from "../fleet";
export const PLUGIN_ID = "t3-hub-companion";
export { fillBlockLabel };
export function createCompanionPlugin(ctx: PluginContext): PluginInstance {
  const tr = ctx.tr, esc = ctx.esc;
  const doc = typeof document !== "undefined" ? document : null;
  let disposed = false;
  const scopeTracker = createScopeTracker();
  let sseTimer: ReturnType<typeof setTimeout> | null = null, lastRemoteFollowup = "";
  const listenDisposers: Array<() => void> = [];
  const scopeFlags = getCompanionScopeFlags();
  const refs: SupervisionRefs = { autoArmedScopePayload: scopeFlags.ownedAutoPayload, initialBackendKey: "", scopeSwitched: false };
  const panes: PaneRefs = { drawerEl: null, settingsEl: null };
  let anchor: MascotAnchorController | null = null, bubble: BubbleController | null = null, flow: BubbleFlow | null = null;
  let liveTaskRunning = false, autopilot: AutopilotController | null = null;
  let ghostCtrl: GhostSuggestController | null = null, fanCtrl: FanSuggestionsController | null = null, titleBtn: HTMLButtonElement | null = null, fleet: ReturnType<typeof mountFleetTower> | null = null, fleetEnabled = false;
  let controls: ReturnType<typeof createSupervisionControls> | null = null;
  const manualStoppedThreads = new Set<string>(), autopilotArmedThreads = new Set<string>();
  const isDisposed = (): boolean => disposed || ctx.isDisposed();
  const fail = (error: unknown): void => {
    if (isDisposed() || ["STALE_SCOPE", "COMPANION_SCOPE_INCOMPLETE"].includes(companionErrorCode(error))) return;
    state.errorText = ctx.errorText ? ctx.errorText(error) : String(error ?? "");
  };
  const readRemoteProjection = createRemoteProjectionReader(
    () => (typeof window !== "undefined" ? window.__t3HubCompanionHooks : undefined), doc);
  const client: CompanionClient = createCompanionClient(observeFleetStatus(ctx, (on) => { fleetEnabled = on; fleet?.syncScope(); }), {
    isDisposed,
    onScopeIncomplete: (reason) => {
      if (reason === "local_context_pending") return;
      state.scopeHint = reason === "remote_scope_incomplete" || reason === "route_env_mismatch" || reason === "remote_projection_unavailable"
        ? tr("等待远端会话身份同步，我先不发请求。", "Waiting for the remote session identity to sync — no request sent.")
        : tr("当前会话作用域不完整，我先不发请求。", "This thread's scope is incomplete — no request sent.");
    },
    fail,
    syncMascot: () => syncMascot(),
    renderPanes: () => renderPanes(),
    renderAll: (changed) => { autopilot?.revalidate(); renderAll(false, changed); },
    syncScope: (built) => syncScope(built),
    revalidate: () => {
      autopilot?.revalidate();
      const previous = state.lastFinal?.discussionSequence, current = state.threadState?.sync?.sequence;
      if (previous !== undefined && current !== undefined && current > previous) state.lastFinal = null;
      // Thread metadata arrives before independent ledger and history reads settle.
      if (current !== undefined && state.threadState?.tabSuggestion?.sequence === current) followups.cancel();
      if (state.threadState?.askFinal || state.threadState?.riskAlert) ghostCtrl?.clear();
      else { ghostCtrl?.revalidate(); restoreTab(); }
      fanCtrl?.sync();
    },
    onSettingsLoaded: () => { void controls?.maybeAutoSupervise(); maybeRunL2(); },
    onThreadLoaded: () => {
      const built = client.scopeNow(), curKey = stableThreadKey(built), curSig = built.ok ? scopeSignatureOf(built.scope) : "";
      refs.initialBackendKey = nextInitialBackendKey({ prev: refs.initialBackendKey, curKey, curSig, hasLocalRef: Boolean(refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === curKey), scopeSwitched: refs.scopeSwitched, ts: state.threadState, l2Enabled: state.settings?.supervision.l2AutoSendExperimental, scopeFlags });
      void controls?.maybeAutoSupervise(); maybeRunL2(); ghostCtrl?.revalidate(); restoreTab(); fanCtrl?.sync();
      const rKey = !doc?.hidden ? needsRemoteTabFollowup(client, ghostCtrl, isTaskRunning, isAutopilotEffective) : "";
      if (rKey && rKey !== lastRemoteFollowup) { lastRemoteFollowup = rKey; followups.schedule(true); } fleet?.syncScope();
    },
    isPanelsClosed: () => bubble?.isVisible() !== true,
    readRemoteProjection,
  });
  const state = client.state, callRpc = client.callRpc;
  const isTaskRunning = (): boolean => liveTaskRunning;
  const restoreTab = (): void => restoreTabSuggestion({ client, ghost: ghostCtrl, isTaskRunning, isAutopilotEffective });
  const stableThreadKey = (built: ReturnType<typeof client.scopeNow>): string => (built.ok ? stableThreadKeyOfPayload(built.scope) : "");
  const scopeEventKey = (built: ReturnType<typeof client.scopeNow>): string => scopeEventKeyOf(ctx, built);
  const paneRenderer = createPaneRenderer({ ctx, doc, panes, state, scopeNow: client.scopeNow, syncMascot: () => syncMascot(), getFlow: () => flow, isDisposed, isAutopilotEffective: () => isAutopilotEffective() });
  const { renderPanes, renderAll } = paneRenderer;
  const isAutopilotEffective = (): boolean => {
    const scope = client.scopeNow(), key = stableThreadKey(scope), sig = scope.ok ? scopeSignatureOf(scope.scope) : "";
    return computeAutopilotEffective({ scope, key, sig, hasLocalRef: Boolean(refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === key), ts: state.threadState, l2Enabled: state.settings?.supervision.l2AutoSendExperimental === true, protocolV3: client.isProtocolV3(), hardStopped: autopilot?.isHardStopped() === true, scopeSwitched: refs.scopeSwitched, initialBackendKey: refs.initialBackendKey, autopilotArmedThreads, manualStoppedThreads, scopeFlags });
  };
  const armAutopilot = (): void => {
    ghostCtrl?.clear();
    const built = client.scopeNow(), k = stableThreadKey(built), sig = built.ok ? scopeSignatureOf(built.scope) : "";
    if (k) {
      autopilotArmedThreads.add(k); manualStoppedThreads.delete(k);
      if (refs.autoArmedScopePayload && stableThreadKeyOfPayload(refs.autoArmedScopePayload) === k) refs.autoArmedScopePayload = null;
    }
    if (sig) { scopeFlags.autoArmedScopes.delete(sig); scopeFlags.stoppedScopes.delete(sig); scopeFlags.persist(); }
  };
  const disarmAutopilot = (k = stableThreadKey(client.scopeNow())): void => { if (!k) return; autopilotArmedThreads.delete(k); if (refs.initialBackendKey === k) refs.initialBackendKey = ""; };
  ctx.injectStyle(COMPANION_CSS);
  function syncMascot(): void {
    if (!anchor || isDisposed()) return;
    anchor.setState(resolveMascotVisualState({
      verdict: state.threadState?.riskAlert || state.threadState?.askFinal || state.threadState?.sync?.state === "waiting_user" || state.lastFinal?.decision_kind === "ask_decision" ? "waiting_user" : state.lastFinal?.verdict ?? null, syncState: state.threadState?.sync?.state ?? null,
      busy: state.busyOp !== null, rewriteReady: Boolean(state.lastFinal?.primary_action?.draft_prompt),
    }));
    if (state.settings) { anchor.setSkin(state.settings.skin); anchor.setLively(state.settings.livelyMotion); }
    flow?.syncMicroPill();
  }
  /** Title button prefers the in-place bubble; drawer only without an anchored composer. */
  const toggleMenu = (): void => {
    if (!bubble || !flow || (anchor && anchor.host.hidden)) { ctx.openDrawer("companion"); return; }
    flow.toggle(); fanCtrl?.sync();
  };
  const fillDraft = async (draft: string): Promise<void> => { await flow?.fillDraft(draft); };
  const runAnalyze = async (mode: "verdict" | "translate_question" | "director", text?: string, opts?: { readonly automatic?: boolean }): Promise<void> => {
    await flow?.runAnalyzeUnified(mode, { automatic: opts?.automatic === true, text, source: opts?.automatic ? "auto" : "drawer" });
  };
  const runRewrite = async (text: string): Promise<void> => { await flow?.runRewriteBubble(text); };
  const loadEvidence = async (refOrMessageId: string, byNode = false): Promise<void> => {
    if (!refOrMessageId) return;
    const atEpoch = client.epoch(), startViewToken = flow?.evidenceViewToken?.() ?? 0;
    const stillCurrent = (): boolean => atEpoch === client.epoch() && !isDisposed();
    state.busyOp = "evidence";
    renderAll(false);
    try {
      let result: Record<string, unknown>;
      if (byNode) {
        result = await callRpc("companion:evidence:read", { nodeId: refOrMessageId }, { op: "evidence" });
      } else {
        try {
          result = await callRpc("companion:evidence:read", { messageId: refOrMessageId, around: 2 }, { op: "evidence" });
        } catch (e) {
          if (!stillCurrent() || (flow?.evidenceViewToken?.() ?? 0) !== startViewToken || ["STALE_SCOPE", "CANCELLED"].includes(companionErrorCode(e))) return;
          result = await callRpc("companion:evidence:read", { nodeId: refOrMessageId }, { op: "evidence-node" });
        }
      }
      if (!stillCurrent() || (flow?.evidenceViewToken?.() ?? 0) !== startViewToken) return;
      const messages = narrowMessages(result);
      state.evidencePreview = { refId: refOrMessageId, messages, truncated: result["truncated"] === true };
      if (bubble?.isVisible()) flow?.setEvidenceText(messages.map((m) => m.redactedText).join("\n— —\n") || null);
      renderPanes();
    } catch (e) {
      if (stillCurrent() && (flow?.evidenceViewToken?.() ?? 0) === startViewToken) { fail(e); renderPanes(); }
    } finally {
      if (stillCurrent()) { state.busyOp = null; renderAll(false); }
    }
  };
  const maybeRunL2 = createL2Trigger(client,
    () => !isDisposed() && doc?.hidden !== true && !liveTaskRunning && isAutopilotEffective(),
    (mode) => runAnalyze(mode, undefined, { automatic: true }));
  const followups = createTabFollowups(ctx, client, () => !isDisposed() && !doc?.hidden && !liveTaskRunning);
  const cancelRefresh = (): void => {
    followups.cancel();
    if (sseTimer !== null) ctx.cancelTimer(sseTimer);
    sseTimer = null;
  };
  controls = createSupervisionControls({
    client, isDisposed, refs, manualStoppedThreads, scopeFlags,
    getAutopilot: () => autopilot, getGhost: () => ghostCtrl, getFlow: () => flow,
    syncMascot, syncMicroPill: () => { flow?.syncMicroPill(); }, renderPanes: () => renderPanes(), renderAll, fail,
    stableThreadKey: () => stableThreadKey(client.scopeNow()), scopeEventKey,
    maybeRunSupervision: maybeRunL2, ctx, armAutopilot, disarmAutopilot,
  });
  const { toggleMute, toggleSupervise, setAutopilot } = controls;
  const superviseIntentVersion = controls.intentVersion;
  const syncScope = (built: ReturnType<typeof client.scopeNow>): boolean => {
    const move = scopeTracker.sync(built, scopeEventKey(built), scopeRouteHint(ctx));
    if (!move.changed) return false;
    liveTaskRunning = false; lastRemoteFollowup = ""; cancelRefresh();
    if (move.prevKey) refs.scopeSwitched = true;
    client.bumpEpoch(); client.clearInflight(); controls?.onScopeSwitch();
    if (move.prevPayload && !flow?.hasManualInflight(move.prevPayload)) client.cancelScope(move.prevPayload);
    if (built.ok && !built.remote && refs.autoArmedScopePayload && scopeSignatureOf(refs.autoArmedScopePayload) !== scopeSignatureOf(built.scope)) {
      client.stopScope(refs.autoArmedScopePayload); refs.autoArmedScopePayload = null; scopeFlags.ownedAutoPayload = null;
    }
    const wasVisible = bubble?.isVisible() === true;
    resetScopedViewState(state, move.kind, wasVisible);
    flow?.reset(scopeResetOpts(move.kind, wasVisible)); ghostCtrl?.clear(); fanCtrl?.reset(); fanCtrl?.sync(); syncMascot(); renderPanes();
    return true;
  };
  const onScopeEvent = (): void => {
    if (!isDisposed() && syncScope(client.scopeNow())) void client.loadThread(); fleet?.syncScope();
  };
  const runtime = mountCompanionRuntime({
    doc, tr, esc, ctx, isDisposed, client, fail, onToggleMenu: toggleMenu,
    loadEvidence: (ref) => loadEvidence(ref), toggleMute, toggleSupervise, superviseIntentVersion,
    renderAll: () => renderAll(false), syncMascot, isAutopilotEffective, setAutopilot, isTaskRunning,
    scopeKeyForAutopilot: () => { const b = client.scopeNow(); return b.ok && !b.remote ? scopeEventKey(b) : null; },
    autopilotStillActive: () => doc?.hidden !== true && isAutopilotEffective() && !state.threadState?.riskAlert && !state.threadState?.askFinal && state.threadState?.sync?.state !== "waiting_user",
    toast: (msg) => ctx.toast(msg), copyText: (text) => ctx.copyText(text),
    openDrawer: () => ctx.openDrawer("companion"), openSettings: () => ctx.openSettings("companion"), getFleet: () => fleet,
  });
  anchor = runtime.anchor; bubble = runtime.bubble; autopilot = runtime.autopilot; ghostCtrl = runtime.ghostCtrl; fanCtrl = runtime.fanCtrl; flow = runtime.flow;
  const onTitleClick = (): void => toggleMenu();
  titleBtn = mountTitleButton(ctx, doc, tr, onTitleClick); fleet = mountFleetTower({ ctx, doc, isDisposed, getScope: () => client.scopeNow(), isEnabled: () => fleetEnabled }); listenDisposers.push(fleet.subscribe(() => { if (bubble?.isVisible()) flow?.repaint(); }));
  registerCompanionSurfaces(ctx, {
    pluginId: PLUGIN_ID, tr, esc, panes,
    drawerVm: paneRenderer.drawerVm, settingsVm: paneRenderer.settingsVm,
    onDrawerOpen: () => { void client.loadThread(); if (!state.settings) void client.loadSettings(); },
    onSettingsActivate: () => {
      if (!state.settings) void client.loadSettings();
      if (!state.models.length) void client.loadModelsAndStatus();
      void client.loadAdvisorStatus();
    },
    renderPanes: () => renderPanes(), addListenDisposer: (d) => { listenDisposers.push(d); },
  });
  ctx.registerActions(createCompanionActions({
    ctx, state, client, loadEvidence, fillDraft, runAnalyze, runRewrite, toggleMute, toggleSupervise, setAutopilot,
    runAdvisor: (opts) => flow?.runAdvisor(opts) ?? Promise.resolve(),
    fail, renderPanes: renderAll, syncMascot,
  }));
  const scheduleRefresh = (delay = 600): void => {
    if (isDisposed() || doc?.hidden === true) return;
    if (sseTimer !== null) ctx.cancelTimer(sseTimer);
    const timer = ctx.later(() => {
      if (timer !== sseTimer) return;
      sseTimer = null; if (!isDisposed() && doc?.hidden !== true) void client.loadThread({ steady: true });
    }, delay);
    sseTimer = timer;
  };
  mountHostListeners(ctx, doc, {
    isDisposed, onScopeEvent, renderPanes,
    refreshAnchor: () => { anchor?.refresh(); }, scheduleRefresh,
    onDocumentHidden: cancelRefresh,
    onVisibleWake: (fromVisibilityChange) => {
      if (fromVisibilityChange) { void client.loadThread({ steady: true }); return; }
      void controls?.maybeAutoSupervise(); maybeRunL2(); restoreTab();
    },
    onTaskRuntime: (running) => {
      if (running === null || isDisposed()) return;
      const finished = (liveTaskRunning || (client.scopeNow().remote && state.threadState?.sync?.state === "running")) && !running;
      liveTaskRunning = running;
      if (running) { followups.cancel(); ghostCtrl?.confirmSending(); ghostCtrl?.revalidate(); }
      fanCtrl?.sync(); if (!finished || doc?.hidden) return;
      scheduleRefresh(400);
      followups.schedule(client.scopeNow().remote);
    },
    disposePlugin, listenDisposers,
  });
  syncMascot();
  void client.loadSettings(); void client.loadModelsAndStatus(); void client.loadThread();
  function disposePlugin(): void {
    if (disposed) return;
    disposed = true;
    client.bumpEpoch(); client.clearInflight(); controls?.dispose();
    const lastScopePayload = scopeTracker.lastPayload(), lastScopeRemote = scopeTracker.lastRemote();
    client.cancelScope(lastScopePayload);
    const autoStop = resolveDisposeAutoStop({ lastScopePayload, lastScopeRemote, autoArmedScopePayload: refs.autoArmedScopePayload, curKey: lastScopePayload ? stableThreadKeyOfPayload(lastScopePayload) : "", ts: state.threadState, l2Enabled: state.settings?.supervision.l2AutoSendExperimental === true, autopilotArmedThreads, manualStoppedThreads, scopeFlags });
    if (autoStop) { client.stopScope(autoStop); scopeFlags.ownedAutoPayload = null; }
    else scopeFlags.ownedAutoPayload = refs.autoArmedScopePayload;
    refs.autoArmedScopePayload = null;
    cancelRefresh();
    autopilot?.dispose(); autopilot = null; fanCtrl?.dispose(); fanCtrl = null; ghostCtrl?.dispose(); ghostCtrl = null;
    for (const disposeListener of listenDisposers.splice(0)) {
      try { disposeListener(); } catch { /* already removed */ }
    }
    flow?.reset();
    bubble?.dispose(); bubble = null;
    anchor?.dispose(); anchor = null;
    if (titleBtn) { titleBtn.removeEventListener("click", onTitleClick); titleBtn.remove(); titleBtn = null; } fleet?.dispose(); fleet = null;
    panes.drawerEl = null; panes.settingsEl = null;
  }
  return {
    dispose: disposePlugin,
    snapshot: () => ({ companionVerdict: state.lastFinal?.verdict ?? null, companionBusy: state.busyOp }),
  };
}
export interface CompanionTestHooks {
  readonly buildCompanionScope: typeof buildCompanionScope; readonly extractRouteEnvId: typeof extractRouteEnvId;
  readonly buildRemoteProjectionPayload: typeof buildRemoteProjectionPayload; readonly normalizeRemoteProjectionPayload: typeof normalizeRemoteProjectionPayload;
  readonly readRemoteProjection: (threadId: string) => unknown; readonly evaluateFillGuards: typeof evaluateFillGuards;
  readonly inspectDocEmpty: typeof inspectDocEmpty; readonly safeFillComposer: typeof safeFillComposer; readonly fillBlockLabel: typeof fillBlockLabel;
  readonly selectMuseAsset: typeof selectMuseAsset; readonly resolveMascotVisualState: typeof resolveMascotVisualState;
  readonly resolveMascotVisualStateForVerdict: typeof resolveMascotVisualStateForVerdict; readonly renderClaudePixelSvg: typeof renderClaudePixelSvg;
  readonly findMainComposerShell: typeof findMainComposerShell; readonly isComposerOccludedByModal: typeof isComposerOccludedByModal;
  readonly createCompanionPlugin: typeof createCompanionPlugin; readonly narrowSettings: typeof narrowSettings;
  readonly clampMaxRounds: typeof clampMaxRounds; readonly clampTimeoutSecs: typeof clampTimeoutSecs;
  readonly deriveMicroPill: typeof deriveMicroPill; readonly buildBubbleFromFinal: typeof buildBubbleFromFinal;
  readonly detectHighRiskDraft: typeof detectHighRiskDraft; readonly findMainSendButton: typeof findMainSendButton;
  readonly safeSendComposer: typeof safeSendComposer; readonly createAutopilotController: typeof createAutopilotController;
  readonly createGhostSuggestController: typeof createGhostSuggestController; readonly createGhostCandidateStore: typeof createGhostCandidateStore; readonly narrowTabDirections: typeof narrowTabDirections; readonly humanizeAdvisorTrigger: typeof humanizeAdvisorTrigger;
  readonly narrowFinalV3: typeof narrowFinalV3; readonly narrowStrategyCard: typeof narrowStrategyCard;
  readonly narrowSessionMeta: typeof narrowSessionMeta; readonly buildAnalyzeExtra: typeof buildAnalyzeExtra;
  readonly stableThreadKeyOfPayload: typeof stableThreadKeyOfPayload;
}
declare global {
  interface Window {
    __t3HubCompanionHooks?: CompanionTestHooks;
  }
}
if (typeof window !== "undefined") {
  window.__t3HubCompanionHooks = {
    buildCompanionScope, extractRouteEnvId, buildRemoteProjectionPayload, normalizeRemoteProjectionPayload,
    readRemoteProjection: readFiberRemoteProjection,
    evaluateFillGuards, inspectDocEmpty, safeFillComposer, fillBlockLabel,
    selectMuseAsset, resolveMascotVisualState, resolveMascotVisualStateForVerdict,
    renderClaudePixelSvg, findMainComposerShell, isComposerOccludedByModal, createCompanionPlugin,
    narrowSettings, clampMaxRounds, clampTimeoutSecs, deriveMicroPill, buildBubbleFromFinal,
    detectHighRiskDraft, findMainSendButton, safeSendComposer, createAutopilotController,
    createGhostSuggestController, createGhostCandidateStore, narrowTabDirections, humanizeAdvisorTrigger,
    narrowFinalV3, narrowStrategyCard, narrowSessionMeta, buildAnalyzeExtra, stableThreadKeyOfPayload,
  };
  const host = window.__t3HubPluginHost;
  if (host && typeof host.register === "function") host.register(PLUGIN_ID, createCompanionPlugin);
  else {
    window.__t3HubPendingPlugins = window.__t3HubPendingPlugins || {};
    window.__t3HubPendingPlugins[PLUGIN_ID] = createCompanionPlugin;
  }
}
