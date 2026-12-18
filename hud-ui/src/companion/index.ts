import type { PluginContext, PluginInstance } from "../drawer/types";
import { buildBubbleFromFinal, createBubbleController, type BubbleController } from "./bubble";
import { createAutopilotController, detectHighRiskDraft, findMainSendButton, safeSendComposer, type AutopilotController } from "./autopilot";
import { createBubbleFlow, deriveMicroPill, fillBlockLabel, type BubbleFlow } from "./bubble-flow";
import { createCompanionActions } from "./companion-actions";
import { createCompanionClient, rec, scopeSignatureOf, strVal, type CompanionClient } from "./companion-client";
import { renderCompanionDrawer, type CompanionDrawerViewState } from "./drawer-panel";
import {
  createMascotAnchor, findMainComposerShell, isComposerOccludedByModal, renderClaudePixelSvg,
  resolveMascotVisualState, resolveMascotVisualStateForVerdict, selectMuseAsset, type MascotAnchorController,
} from "./mascot-anchor";
import { clampMaxRounds, clampTimeoutSecs, renderCompanionSettings, updateSettingsControls, type CompanionSettingsViewState } from "./settings-tab";
import { routeKey } from "./scope";
import { COMPANION_CSS } from "./styles";
import {
  buildRemoteProjectionPayload, createRemoteProjectionReader, normalizeRemoteProjectionPayload, readFiberRemoteProjection,
} from "./remote-projection";
import { createSupervisionController, type SupervisionController } from "./supervision";
import { createGhostSuggestController } from "./ghost-suggest";
import { humanizeAdvisorTrigger } from "./handoff-types";
import { buildCompanionScope, companionErrorCode, extractRouteEnvId, isRecord, narrowMessages, narrowSettings } from "./types";
import { evaluateFillGuards, inspectDocEmpty, safeFillComposer } from "./tiptap-fill";
export const PLUGIN_ID = "t3-hub-companion";
export { fillBlockLabel };
export function createCompanionPlugin(ctx: PluginContext): PluginInstance {
  const tr = ctx.tr;
  const esc = ctx.esc;
  const doc = typeof document !== "undefined" ? document : null;
  let disposed = false;
  let lastScopeKey = "";
  let lastScopePayload: Record<string, string> | null = null;
  let flow: BubbleFlow | null = null;
  let drawerEl: HTMLElement | null = null;
  let settingsEl: HTMLElement | null = null;
  let sseTimer: ReturnType<typeof setTimeout> | null = null;
  const listenDisposers: Array<() => void> = [];
  let anchor: MascotAnchorController | null = null;
  let bubble: BubbleController | null = null;
  let titleBtn: HTMLButtonElement | null = null;
  const isDisposed = (): boolean => disposed || ctx.isDisposed();
  const fail = (error: unknown): void => {
    if (isDisposed() || ["STALE_SCOPE", "COMPANION_SCOPE_INCOMPLETE"].includes(companionErrorCode(error))) return;
    state.errorText = ctx.errorText ? ctx.errorText(error) : String(error ?? "");
  };
  let supervision: SupervisionController | null = null;
  let autopilot: AutopilotController | null = null;
  let ghostCtrl: ReturnType<typeof createGhostSuggestController> | null = null;
  let lastAutoSuperviseKey = "", scopeSwitched = false, initialBackendKey = "";
  let autoArmedScopePayload: Record<string, string> | null = null;
  const manualStoppedThreads = new Set<string>(), autopilotArmedThreads = new Set<string>();
  const stableKeyOfPayload = (p: Record<string, string>): string => JSON.stringify([p["environmentId"] ?? "local", p["projectId"] ?? "", p["threadId"] ?? ""]);
  const readRemoteProjection = createRemoteProjectionReader(
    () => (typeof window !== "undefined" ? window.__t3HubCompanionHooks : undefined), doc);
  const client: CompanionClient = createCompanionClient(ctx, {
    isDisposed,
    onScopeIncomplete: (reason) => {
      state.scopeHint = reason === "remote_scope_incomplete" || reason === "route_env_mismatch" || reason === "remote_projection_unavailable"
        ? tr("等待远端会话身份同步，我先不发请求。", "Waiting for the remote session identity to sync — no request sent.")
        : tr("当前会话作用域不完整，我先不发请求。", "This thread's scope is incomplete — no request sent.");
    },
    fail,
    syncMascot: () => syncMascot(),
    renderPanes: () => renderPanes(),
    renderAll: changed => renderAll(false, changed),
    syncScope: built => syncScope(built),
    onThreadLoaded: () => {
      const curKey = stableThreadKey(client.scopeNow());
      if (state.threadState?.supervising === true && !scopeSwitched && curKey && (!autoArmedScopePayload || stableKeyOfPayload(autoArmedScopePayload) !== curKey)) initialBackendKey = curKey;
      void maybeAutoSupervise(); void supervision?.maybeRun();
      ghostCtrl?.revalidate();
    },
    readRemoteProjection,
  });
  const state = client.state, callRpc = client.callRpc;
  const stableThreadKey = (built: ReturnType<typeof client.scopeNow>): string => (built.ok ? stableKeyOfPayload(built.scope) : "");
  const isAutopilotEffective = (): boolean => {
    const key = stableThreadKey(client.scopeNow());
    return Boolean(key && state.settings?.supervision.l2AutoSendExperimental && !autopilot?.isHardStopped()
      && (autopilotArmedThreads.has(key) || (!scopeSwitched && initialBackendKey === key)) && !manualStoppedThreads.has(key));
  };
  const armAutopilot = (): void => { ghostCtrl?.clear(); const k = stableThreadKey(client.scopeNow()); if (k) { autopilotArmedThreads.add(k); manualStoppedThreads.delete(k); } };
  const disarmAutopilot = (): void => { const k = stableThreadKey(client.scopeNow()); if (!k) return; autopilotArmedThreads.delete(k); if (initialBackendKey === k) initialBackendKey = ""; };
  ctx.injectStyle(COMPANION_CSS);
  function syncMascot(): void {
    if (!anchor || isDisposed()) return;
    anchor.setState(resolveMascotVisualState({
      verdict: state.lastFinal?.verdict ?? null,
      syncState: state.threadState?.sync?.state ?? null,
      busy: state.busyOp !== null,
      rewriteReady: Boolean(state.lastFinal?.primary_action?.draft_prompt),
    }));
    if (state.settings) {
      anchor.setSkin(state.settings.skin);
      anchor.setLively(state.settings.livelyMotion);
    }
    flow?.syncMicroPill();
  }
  /** Title button prefers the in-place bubble; drawer only without an anchored composer. */
  const toggleMenu = (): void => {
    if (!bubble || !flow || (anchor && anchor.host.hidden)) { ctx.openDrawer("companion"); return; }
    flow.toggle();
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
      if (bubble?.isVisible()) {
        flow?.setEvidenceText(messages.map((m) => m.redactedText).join("\n— —\n") || null);
      }
      renderPanes();
    } catch (e) {
      if (stillCurrent() && (flow?.evidenceViewToken?.() ?? 0) === startViewToken) { fail(e); renderPanes(); }
    } finally {
      if (stillCurrent()) { state.busyOp = null; renderAll(false); }
    }
  };
  supervision = createSupervisionController({
    isDisposed,
    epoch: client.epoch,
    snapshot: () => ({ threadState: state.threadState, settings: state.settings, busyOp: state.busyOp }),
    runAnalyze: (mode, opts) => runAnalyze(mode, undefined, opts),
    runAdvisor: (opts) => flow?.runAdvisor(opts) ?? Promise.resolve(),
    refresh: () => client.loadThread(),
    isDocumentHidden: () => doc?.hidden === true,
    later: (fn, delay) => ctx.later(fn, delay),
    cancelTimer: (tid) => ctx.cancelTimer(tid),
    isAutopilotEffective,
  });
  const toggleMute = async (): Promise<void> => {
    const settings = state.settings;
    const threadId = client.currentScopeInput().threadId;
    if (!settings || !threadId) return;
    const atEpoch = client.epoch();
    await client.saveSettings(({ mutedThreads }) => ({ mutedThreads: mutedThreads.includes(threadId)
      ? mutedThreads.filter(t => t !== threadId) : [...mutedThreads, threadId] }));
    if (atEpoch !== client.epoch() || isDisposed()) return;
    if (state.threadState) state.threadState = { ...state.threadState, muted: state.settings?.mutedThreads.includes(threadId) === true }; if (state.threadState?.muted) ghostCtrl?.clear();
    renderPanes();
    flow?.syncMicroPill();
    flow?.repaint();
  };
  let superviseIntentSeq = 0;
  async function maybeAutoSupervise(): Promise<void> {
    if (isDisposed()) return;
    const built = client.scopeNow();
    if (!built.ok || built.remote) return;
    const ts = state.threadState;
    if (!ts || ts.supervising || ts.muted) return;
    const stableKey = stableThreadKey(built);
    if (stableKey && manualStoppedThreads.has(stableKey)) return;
    const key = `${client.epoch()}|${scopeEventKey(built)}`;
    if (key === lastAutoSuperviseKey) return;
    lastAutoSuperviseKey = key;
    const atEpoch = client.epoch();
    const armedScope = { ...built.scope };
    autoArmedScopePayload = armedScope; // A switch can invalidate the reply after the server starts supervising.
    let res: Record<string, unknown>;
    try {
      res = await callRpc("companion:supervise:start", {}, { op: "supervise-auto" });
    } catch (error) {
      if (autoArmedScopePayload !== armedScope || atEpoch !== client.epoch() || companionErrorCode(error) === "STALE_SCOPE") return;
      autoArmedScopePayload = null; lastAutoSuperviseKey = "";
      return;
    }
    if (atEpoch !== client.epoch() || isDisposed() || autoArmedScopePayload !== armedScope) return;
    if (res["supervising"] !== true) autoArmedScopePayload = null;
    else if (state.threadState) state.threadState = { ...state.threadState, supervising: true };
    syncMascot(); renderPanes();
    if (res["supervising"] === true) void supervision?.maybeRun();
  }
  const toggleSupervise = async (next: boolean): Promise<void> => {
    const stableKey = stableThreadKey(client.scopeNow());
    if (!next) {
      if (stableKey) { manualStoppedThreads.add(stableKey); autopilotArmedThreads.delete(stableKey); if (initialBackendKey === stableKey) initialBackendKey = ""; }
      autopilot?.cancel();
    } else if (stableKey) manualStoppedThreads.delete(stableKey);
    superviseIntentSeq += 1;
    const atEpoch = client.epoch();
    state.busyOp = "supervise";
    try {
      await callRpc(next ? "companion:supervise:start" : "companion:supervise:stop", {}, { op: "supervise" });
      if (atEpoch !== client.epoch() || isDisposed()) return;
      if (!next && autoArmedScopePayload && stableKeyOfPayload(autoArmedScopePayload) === stableKey) autoArmedScopePayload = null;
      if (state.threadState) state.threadState = { ...state.threadState, supervising: next };
    } catch (e) {
      if (atEpoch === client.epoch() && !isDisposed()) fail(e);
    } finally {
      if (atEpoch === client.epoch() && !isDisposed()) { state.busyOp = null; renderAll(false); }
    }
  };
  const drawerVm = (): CompanionDrawerViewState => {
    const built = client.scopeNow();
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
  const settingsVm = (): CompanionSettingsViewState => ({
    settings: state.settings, models: state.models, route: state.route,
    probeResult: state.probeResult, redactionTestText: state.redactionTestText,
    redactionOutcome: state.redactionOutcome, busyOp: state.busyOp, errorText: state.scopeHint || state.errorText,
    rulePrefix: state.rulePrefix, ruleAction: state.ruleAction, savingRule: state.savingRule, refreshingRoute: state.refreshingRoute,
    advisorStatus: state.advisorStatus,
  });
  function renderPanes(explicit = false, routeChanged = false): void {
    if (isDisposed()) return;
    if (drawerEl) { try { drawerEl.innerHTML = renderCompanionDrawer(drawerVm(), { tr, esc, button: ctx.button }); } catch { /* detached */ } }
    const active = doc?.activeElement;
    const switching = routeChanged && /^companion(Backend|Model)$/.test(active?.getAttribute?.("name") || "");
    if (!explicit && !switching && active && settingsEl?.contains(active) && /^(INPUT|SELECT|TEXTAREA)$/.test(active.tagName)) {
      updateSettingsControls(settingsEl, settingsVm(), { tr, esc }, routeChanged);
      return;
    }
    if (settingsEl) { try { settingsEl.innerHTML = renderCompanionSettings(settingsVm(), { tr, esc }); } catch { /* detached */ } }
  }
  /** Full repaint after busy release: panes + mascot + visible bubble. */
  function renderAll(explicit = false, routeChanged = false): void {
    renderPanes(explicit, routeChanged);
    syncMascot();
    flow?.repaint();
  }
  const scopeEventKey = (built: ReturnType<typeof client.scopeNow>): string =>
    JSON.stringify([routeKey(ctx), ctx.currentThreadId(), ctx.state?.threadId, built]);
  const syncScope = (built: ReturnType<typeof client.scopeNow>): boolean => {
    const key = scopeEventKey(built);
    if (key === lastScopeKey) return false;
    const prevKey = lastScopeKey, prev = lastScopePayload;
    lastScopeKey = key;
    if (prevKey) scopeSwitched = true;
    client.bumpEpoch(); client.clearInflight();
    if (prev) client.cancelScope(prev);
    if (built.ok && !built.remote && autoArmedScopePayload && scopeSignatureOf(autoArmedScopePayload) !== scopeSignatureOf(built.scope)) {
      client.stopScope(autoArmedScopePayload); autoArmedScopePayload = null;
    }
    lastScopePayload = built.ok ? built.scope : null;
    state.threadState = null; state.claims = []; state.ledgerRevision = 0; state.lastFinal = null;
    state.evidencePreview = null; state.redactionStats = null; state.rewriteText = ""; state.forgetTerm = "";
    state.errorText = state.scopeHint = ""; state.busyOp = null; state.brief = null; state.briefMarkdown = "";
    state.lastAdvice = null; state.briefRuleText = ""; state.chatTurns = []; state.projectChatTurns = []; state.projectChatLoaded = false;
    flow?.reset(); ghostCtrl?.clear(); syncMascot(); renderPanes();
    return true;
  };
  const onScopeEvent = (): void => {
    if (!isDisposed() && syncScope(client.scopeNow())) void client.loadThread();
  };
  try {
    if (doc && doc.body && typeof doc.createElement === "function") {
      anchor = createMascotAnchor({ document: doc, onClick: () => toggleMenu(), initialSkin: "muse-3d", livelyMotion: true });
      bubble = createBubbleController({
        host: anchor.bubbleHost, tr, esc,
        onPrimary: () => { void flow?.handlePrimary(); },
        onDismiss: () => {
          if (autopilot?.isPending()) {
            autopilot.cancel(tr("已关闭提示，自动托管倒计时已取消。", "Dismissed — autopilot countdown cancelled."));
            flow?.syncMicroPill();
          }
        },
        onToggleSkin: () => {
          void (async (): Promise<void> => {
            const atEpoch = client.epoch();
            const next = state.settings?.skin === "claude-pixel" ? "muse-3d" : "claude-pixel";
            await client.saveSettings({ skin: next });
            if (atEpoch !== client.epoch() || isDisposed()) return;
            flow?.repaint();
          })();
        },
        onOpenEvidence: (refId) => { void loadEvidence(refId); },
        onMenuAction: (action) => { flow?.handleMenuAction(action); },
        onBubbleAction: (action, target) => { flow?.handleAction(action, target); },
        onBubbleInput: (target) => { const v = (target as HTMLInputElement).value; if (target.getAttribute?.("data-steward-rule-input") === "true") flow?.setRuleDraft(typeof v === "string" ? v : ""); else flow?.setAskDraft(typeof v === "string" ? v : ""); },
        onBubbleChange: (target) => { flow?.handleQuickChange(target); },
        onBubbleSubmitInput: (target) => { flow?.submitBubbleInput(target); },
      });
      autopilot = createAutopilotController({
        document: doc, isDisposed, epoch: client.epoch,
        scopeKey: () => { const b = client.scopeNow(); return b.ok && !b.remote ? scopeEventKey(b) : null; },
        stillActive: () => Boolean(doc?.hidden !== true && state.threadState?.supervising && isAutopilotEffective()
          && !state.threadState.muted && state.threadState.sync?.state !== "waiting_user"),
        later: (fn, delay) => ctx.later(fn, delay), cancelTimer: (tid) => ctx.cancelTimer(tid),
        onStateChange: () => { flow?.repaint(); },
        onSent: ({ round, maxRounds }) => {
          ctx.toast(tr(`已自动发送给主 AI（第 ${round}/${maxRounds} 轮）`, `Auto-sent to main AI (round ${round}/${maxRounds})`));
          flow?.repaint();
        },
        onStallEscalate: () => { void flow?.runAdvisor({ automatic: true, trigger: "consecutive_missing" }); },
      });
      ghostCtrl = createGhostSuggestController({ document: doc });
      flow = createBubbleFlow({
        tr, esc, client, isDisposed, bubble: () => bubble, ghost: ghostCtrl,
        setMicroPill: (pill) => { anchor?.setMicroPill(pill); },
        toast: (msg) => ctx.toast(msg), copyText: (text) => ctx.copyText(text),
        openDrawer: () => ctx.openDrawer("companion"), openSettings: () => ctx.openSettings("companion"),
        toggleMute, toggleSupervise, superviseIntentVersion: () => superviseIntentSeq, renderPanes: () => renderAll(false), syncMascot: () => syncMascot(),
        fail, loadEvidence: (ref) => loadEvidence(ref), autopilot, isAutopilotEffective, armAutopilot, disarmAutopilot,
      });
      flow.syncMicroPill();
    }
  } catch {
    ghostCtrl?.dispose(); ghostCtrl = null;
    anchor = null;
    bubble = null;
  }
  const onTitleClick = (): void => toggleMenu();
  try {
    const slot = ctx.titleSlot;
    if (slot && doc && typeof doc.createElement === "function") {
      titleBtn = doc.createElement("button");
      titleBtn.className = "t3-comp-title-btn";
      titleBtn.type = "button";
      titleBtn.textContent = tr("小助手", "Companion");
      titleBtn.setAttribute("aria-label", tr("打开伴随小助手", "Open companion"));
      titleBtn.addEventListener("click", onTitleClick);
      slot.appendChild(titleBtn);
    }
  } catch {
    titleBtn = null;
  }
  ctx.registerDrawerApp({
    id: "companion",
    title: () => tr("小助手工作台", "Companion workspace"),
    kicker: () => tr("核对每一轮，记住你的约定。", "Check every turn, remember your agreements."),
    label: () => tr("小助手", "Companion"),
    icon: "layers",
    render: (el) => { drawerEl = el; el.innerHTML = renderCompanionDrawer(drawerVm(), { tr, esc, button: ctx.button }); },
    onOpen: () => { void client.loadThread(); if (!state.settings) void client.loadSettings(); },
    onClose: () => { drawerEl = null; },
  });
  ctx.registerSettingsTab({
    id: "companion",
    pluginId: PLUGIN_ID,
    label: () => tr("伴随小助手", "Companion"),
    icon: "layers",
    render: (el) => {
      if (settingsEl !== el) listenDisposers.push(ctx.listen(el, "focusout", () => ctx.later(() => renderPanes(), 0)));
      settingsEl = el;
      el.innerHTML = renderCompanionSettings(settingsVm(), { tr, esc });
    },
    onActivate: () => {
      if (!state.settings) void client.loadSettings();
      if (!state.models.length) void client.loadModelsAndStatus();
      void client.loadAdvisorStatus();
    },
  });
  ctx.registerActions(createCompanionActions({
    ctx, state, client, loadEvidence, fillDraft, runAnalyze, runRewrite, toggleMute, toggleSupervise, autopilot,
    runAdvisor: (opts) => flow?.runAdvisor(opts) ?? Promise.resolve(),
    fail, renderPanes: renderAll, syncMascot,
  }));
  const scheduleRefresh = (delay = 600): void => {
    if (isDisposed() || doc?.hidden === true) return;
    if (sseTimer) ctx.cancelTimer(sseTimer);
    sseTimer = ctx.later(() => {
      sseTimer = null; if (!isDisposed() && doc?.hidden !== true) void client.loadThread();
    }, delay);
  };
  ctx.on("route", () => onScopeEvent());
  ctx.on("context", () => onScopeEvent());
  ctx.on("project-reset", () => onScopeEvent());
  ctx.on("lang", () => renderPanes());
  ctx.on("theme", () => renderPanes());
  ctx.on("visible", () => anchor?.refresh());
  ctx.on("t3-hub-sse-event", (detail) => {
    const d = rec(detail);
    const type = strVal(d["event"]) || strVal(d["type"]) || strVal(d["action"]);
    if (type === "telemetry:changed" || type === "plan:changed" || type === "resync" || /companion|thread/.test(type)) {
      scheduleRefresh(600);
    }
  });
  ctx.on("dispose", () => disposePlugin());
  if (typeof window !== "undefined") {
    listenDisposers.push(ctx.listen(window, "t3-hub-sse-event", (event) => {
      const detail = rec((event as CustomEvent<unknown>).detail);
      const type = strVal(detail["event"]) || strVal(detail["type"]) || strVal(detail["action"]);
      if (type === "telemetry:changed" || type === "plan:changed" || type === "resync") scheduleRefresh(600);
    }));
    listenDisposers.push(ctx.listen(window, "t3-hud-task-runtime", (event) => {
      const detail = rec((event as CustomEvent<unknown>).detail);
      const runtime = rec(detail["taskRuntime"]);
      const running = typeof runtime["isRunning"] === "boolean"
        ? runtime["isRunning"]
        : typeof detail["isRunning"] === "boolean" ? detail["isRunning"] : null;
      if (supervision?.onTaskRuntime(running)) scheduleRefresh(400);
    }));
  }
  supervision?.startFallback();
  syncMascot();
  void client.loadSettings();
  void client.loadModelsAndStatus();
  void client.loadThread();
  function disposePlugin(): void {
    if (disposed) return;
    disposed = true;
    client.bumpEpoch();
    client.clearInflight();
    client.cancelScope(lastScopePayload);
    client.stopScope(autoArmedScopePayload); autoArmedScopePayload = null;
    supervision?.dispose();
    supervision = null;
    autopilot?.dispose();
    autopilot = null;
    ghostCtrl?.dispose();
    ghostCtrl = null;
    for (const disposeListener of listenDisposers.splice(0)) {
      try { disposeListener(); } catch { /* already removed */ }
    }
    if (sseTimer) { ctx.cancelTimer(sseTimer); sseTimer = null; }
    flow?.reset();
    bubble?.dispose();
    bubble = null;
    anchor?.dispose();
    anchor = null;
    if (titleBtn) {
      titleBtn.removeEventListener("click", onTitleClick);
      titleBtn.remove();
      titleBtn = null;
    }
    drawerEl = null;
    settingsEl = null;
  }
  return {
    dispose: disposePlugin,
    snapshot: () => ({ companionVerdict: state.lastFinal?.verdict ?? null, companionBusy: state.busyOp }),
  };
}
export interface CompanionTestHooks {
  readonly buildCompanionScope: typeof buildCompanionScope;
  readonly extractRouteEnvId: typeof extractRouteEnvId;
  readonly buildRemoteProjectionPayload: typeof buildRemoteProjectionPayload;
  readonly normalizeRemoteProjectionPayload: typeof normalizeRemoteProjectionPayload;
  readonly readRemoteProjection: (threadId: string) => unknown;
  readonly evaluateFillGuards: typeof evaluateFillGuards;
  readonly inspectDocEmpty: typeof inspectDocEmpty;
  readonly safeFillComposer: typeof safeFillComposer;
  readonly fillBlockLabel: typeof fillBlockLabel;
  readonly selectMuseAsset: typeof selectMuseAsset;
  readonly resolveMascotVisualState: typeof resolveMascotVisualState;
  readonly resolveMascotVisualStateForVerdict: typeof resolveMascotVisualStateForVerdict;
  readonly renderClaudePixelSvg: typeof renderClaudePixelSvg;
  readonly findMainComposerShell: typeof findMainComposerShell;
  readonly isComposerOccludedByModal: typeof isComposerOccludedByModal;
  readonly createCompanionPlugin: typeof createCompanionPlugin;
  readonly narrowSettings: typeof narrowSettings; readonly clampMaxRounds: typeof clampMaxRounds;
  readonly clampTimeoutSecs: typeof clampTimeoutSecs; readonly deriveMicroPill: typeof deriveMicroPill; readonly buildBubbleFromFinal: typeof buildBubbleFromFinal;
  readonly detectHighRiskDraft: typeof detectHighRiskDraft;
  readonly findMainSendButton: typeof findMainSendButton;
  readonly safeSendComposer: typeof safeSendComposer;
  readonly createAutopilotController: typeof createAutopilotController;
  readonly createGhostSuggestController: typeof createGhostSuggestController;
  readonly humanizeAdvisorTrigger: typeof humanizeAdvisorTrigger;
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
    createGhostSuggestController, humanizeAdvisorTrigger,
  };
  const host = window.__t3HubPluginHost;
  if (host && typeof host.register === "function") host.register(PLUGIN_ID, createCompanionPlugin);
  else {
    window.__t3HubPendingPlugins = window.__t3HubPendingPlugins || {};
    window.__t3HubPendingPlugins[PLUGIN_ID] = createCompanionPlugin;
  }
}
