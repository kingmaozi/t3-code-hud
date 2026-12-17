import type { PluginContext, PluginInstance } from "../drawer/types";
import { buildBubbleFromFinal, createBubbleController, routeLabelOf, type BubbleController, type BubbleViewModel } from "./bubble";
import { createCompanionActions } from "./companion-actions";
import { createCompanionClient, rec, strVal, type CompanionClient } from "./companion-client";
import { renderCompanionDrawer, type CompanionDrawerViewState } from "./drawer-panel";
import {
  createMascotAnchor, findMainComposerShell, isComposerOccludedByModal, renderClaudePixelSvg,
  resolveMascotVisualState, resolveMascotVisualStateForVerdict, selectMuseAsset, type MascotAnchorController,
} from "./mascot-anchor";
import { renderCompanionSettings, updateSettingsControls, type CompanionSettingsViewState } from "./settings-tab";
import { routeKey } from "./scope";
import { COMPANION_CSS } from "./styles";
import {
  buildRemoteProjectionPayload, createRemoteProjectionReader, normalizeRemoteProjectionPayload, readFiberRemoteProjection,
} from "./remote-projection";
import { createSupervisionController, type SupervisionController } from "./supervision";
import {
  buildCompanionScope, companionErrorCode, extractRouteEnvId, isRecord, narrowFinal, narrowMessages,
  type CompanionFinal,
} from "./types";
import { evaluateFillGuards, inspectDocEmpty, safeFillComposer, type FillBlockReason } from "./tiptap-fill";
export const PLUGIN_ID = "t3-hub-companion";
export function fillBlockLabel(reason: FillBlockReason, tr: (zh: string, en: string) => string): string {
  switch (reason) {
    case "non_empty_doc": return tr("输入框里已经有字了，我不覆盖它。", "The composer already has text — I won't overwrite it.");
    case "composer_atom": return tr("输入框里有引用或附件卡片，我不覆盖它。", "The composer has mentions/attachments — I won't overwrite it.");
    case "composing": return tr("你正在输入，我等一下再填。", "You're still composing — try again in a moment.");
    case "answering_question": return tr("AI 正在等你回答，我不打扰。", "AI is waiting for your answer — I won't intrude.");
    case "has_attachments": return tr("输入框有附件，我不覆盖它。", "The composer has attachments — I won't overwrite it.");
    case "has_queued_turn": return tr("还有排队的消息，我先不填。", "A turn is already queued — holding off.");
    case "editor_unavailable": return tr("没找到输入框编辑器，我不硬填。", "Composer editor not found — I won't force it.");
    case "editor_not_editable": return tr("输入框暂时不能编辑，我不硬填。", "The composer isn't editable right now — I won't force it.");
    case "empty_text": return tr("没有可填的内容。", "Nothing to fill.");
    case "dispatch_failed": return tr("填入失败了，我不重试发送。", "Fill failed — I won't retry a send.");
  }
}
export function createCompanionPlugin(ctx: PluginContext): PluginInstance {
  const tr = ctx.tr;
  const esc = ctx.esc;
  const doc = typeof document !== "undefined" ? document : null;
  let disposed = false;
  let lastScopeKey = "";
  let lastScopePayload: Record<string, string> | null = null;
  let bubbleVm: BubbleViewModel | null = null;
  let bubbleMode: "menu" | "final" | null = null;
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
    onThreadLoaded: () => { void supervision?.maybeRun(); },
    readRemoteProjection,
  });
  const state = client.state;
  const callRpc = client.callRpc;
  ctx.injectStyle(COMPANION_CSS);
  const routeLabel = (): string => routeLabelOf(state.route, state.settings?.modelId ?? strVal(rec(state.route)["modelId"]));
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
  }
  const showBubbleVm = (vm: BubbleViewModel): void => {
    bubbleVm = vm;
    bubbleMode = "final";
    bubble?.show(vm);
  };
  const showMenu = (): void => {
    bubbleMode = "menu";
    bubble?.showMenu({
      routeLabel: routeLabel(),
      skinLabel: state.settings?.skin === "claude-pixel" ? tr("Claude 像素小橘人", "Claude pixel") : tr("Muse 毛绒团子", "Muse plush"),
      muted: state.threadState?.muted === true,
    });
  };
  const toggleMenu = (): void => {
    if (!bubble) { ctx.openDrawer("companion"); return; }
    if (bubble.isVisible() && bubbleMode === "menu") bubble.hide();
    else showMenu();
  };
  const fillDraft = async (draft: string): Promise<void> => {
    const atEpoch = client.epoch();
    const stillCurrent = (): boolean => atEpoch === client.epoch() && !isDisposed();
    const result = safeFillComposer(draft, state.lastFinal?.verdict === "waiting_user" ? { answeringQuestion: true } : {});
    if (!stillCurrent()) return;
    if (result.filled) {
      ctx.toast(tr("已填入输入框，未自动发送，确认后回车即可（填错按 Cmd+Z 撤销）", "Filled into the composer — not sent. Press Enter to send, Cmd+Z to undo."));
      if (bubbleVm) showBubbleVm({ ...bubbleVm, statusText: tr("已填入输入框，未自动发送，确认后回车即可。填错了按 Cmd+Z 撤销。", "Filled into the composer — not sent. Press Enter when ready; Cmd+Z undoes."), showDraftPreview: true });
      return;
    }
    const reason = result.reason ?? "editor_unavailable";
    let copied = false;
    try { await ctx.copyText(draft); copied = true; } catch { copied = false; }
    if (!stillCurrent()) return;
    const status = `${fillBlockLabel(reason, tr)} ${copied ? tr("已复制到剪贴板，草稿预览如下。", "Copied to clipboard — preview below.") : tr("复制也失败了，草稿预览如下。", "Copy failed too — preview below.")}`;
    if (bubbleVm) showBubbleVm({ ...bubbleVm, statusText: status, showDraftPreview: true });
    else showBubbleVm({
      tone: "warn", title: tr("草稿已备好", "Draft ready"), body: status, routeLabel: routeLabel(),
      draftPrompt: draft, refs: [], primaryLabel: tr("知道了", "Got it"),
      secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"),
      statusText: status, evidenceText: null, showDraftPreview: true,
    });
  };
  const loadEvidence = async (refOrMessageId: string, byNode = false): Promise<void> => {
    if (!refOrMessageId) return;
    const atEpoch = client.epoch();
    const stillCurrent = (): boolean => atEpoch === client.epoch() && !isDisposed();
    state.busyOp = "evidence";
    try {
      let result: Record<string, unknown>;
      if (byNode) {
        result = await callRpc("companion:evidence:read", { nodeId: refOrMessageId }, { op: "evidence" });
      } else {
        try {
          result = await callRpc("companion:evidence:read", { messageId: refOrMessageId, around: 2 }, { op: "evidence" });
        } catch (e) {
          if (!stillCurrent() || ["STALE_SCOPE", "CANCELLED"].includes(companionErrorCode(e))) return;
          result = await callRpc("companion:evidence:read", { nodeId: refOrMessageId }, { op: "evidence-node" });
        }
      }
      if (!stillCurrent()) return;
      const messages = narrowMessages(result);
      state.evidencePreview = { refId: refOrMessageId, messages, truncated: result["truncated"] === true };
      if (bubbleVm && bubble?.isVisible()) {
        showBubbleVm({ ...bubbleVm, evidenceText: messages.map((m) => m.redactedText).join("\n— —\n") || null });
      }
      renderPanes();
    } catch (e) {
      if (stillCurrent()) { fail(e); renderPanes(); }
    } finally {
      if (stillCurrent()) { state.busyOp = null; syncMascot(); renderPanes(); }
    }
  };
  const applyFinal = (result: Record<string, unknown>): CompanionFinal | null => {
    const final = narrowFinal(isRecord(result["analysis"]) ? result["analysis"] : result);
    if (!final) return null;
    state.lastFinal = final;
    if (typeof result["revision"] === "number") state.ledgerRevision = Math.max(state.ledgerRevision, result["revision"]);
    if (state.threadState && typeof result["rounds"] === "number") {
      state.threadState = { ...state.threadState, rounds: result["rounds"] as number };
    }
    if (final.verdict === "complete") {
      bubbleVm = null;
      bubbleMode = null;
      bubble?.hide();
    } else {
      const vm = buildBubbleFromFinal(final, routeLabel(), tr);
      if (vm) showBubbleVm(vm);
    }
    syncMascot();
    renderPanes();
    return final;
  };
  const runAnalyze = async (mode: "verdict" | "translate_question", text?: string, opts?: { readonly automatic?: boolean }): Promise<void> => {
    const atEpoch = client.epoch();
    const stillCurrent = (): boolean => atEpoch === client.epoch() && !isDisposed();
    state.busyOp = "analyze";
    syncMascot();
    try {
      const built = client.scopeNow();
      if (built.ok && built.remote) {
        const reported = await client.ensureRemoteProjection();
        if (!stillCurrent()) return;
        if (reported !== "reported" && reported !== "current") return;
      }
      const res = await callRpc("companion:analyze", { mode, automatic: opts?.automatic === true, ...(text ? { text } : {}) }, { op: `analyze-${mode}` });
      if (!stillCurrent()) return;
      applyFinal(res);
    } catch (e) {
      if (stillCurrent()) { fail(e); renderPanes(); }
    } finally {
      if (stillCurrent()) { state.busyOp = null; syncMascot(); renderPanes(); }
    }
  };
  const runRewrite = async (text: string): Promise<void> => {
    if (!text.trim()) { ctx.toast(tr("先写一句大白话，我再帮你说清楚。", "Write a plain sentence first.")); return; }
    const atEpoch = client.epoch();
    const stillCurrent = (): boolean => atEpoch === client.epoch() && !isDisposed();
    state.busyOp = "rewrite";
    syncMascot();
    try {
      const res = await callRpc("companion:rewrite", { text, automatic: false }, { op: "rewrite" });
      if (!stillCurrent()) return;
      applyFinal(res);
    } catch (e) {
      if (stillCurrent()) { fail(e); renderPanes(); }
    } finally {
      if (stillCurrent()) { state.busyOp = null; syncMascot(); renderPanes(); }
    }
  };
  supervision = createSupervisionController({
    isDisposed,
    epoch: client.epoch,
    snapshot: () => ({ threadState: state.threadState, settings: state.settings, busyOp: state.busyOp }),
    runAnalyze: (mode, opts) => runAnalyze(mode, undefined, opts),
    refresh: () => client.loadThread(),
    isDocumentHidden: () => doc?.hidden === true,
    later: (fn, delay) => ctx.later(fn, delay),
    cancelTimer: (tid) => ctx.cancelTimer(tid),
  });
  const toggleMute = async (): Promise<void> => {
    const settings = state.settings;
    const threadId = client.currentScopeInput().threadId;
    if (!settings || !threadId) return;
    const atEpoch = client.epoch();
    await client.saveSettings(({ mutedThreads }) => ({ mutedThreads: mutedThreads.includes(threadId)
      ? mutedThreads.filter(t => t !== threadId) : [...mutedThreads, threadId] }));
    if (atEpoch !== client.epoch() || isDisposed()) return;
    if (state.threadState) state.threadState = { ...state.threadState, muted: state.settings?.mutedThreads.includes(threadId) === true };
    renderPanes();
  };
  const drawerVm = (): CompanionDrawerViewState => ({
    settings: state.settings, route: state.route, refreshingRoute: state.refreshingRoute, threadState: state.threadState,
    lastFinal: state.lastFinal, claims: state.claims, ledgerRevision: state.ledgerRevision,
    redactionStats: state.redactionStats, evidencePreview: state.evidencePreview,
    rewriteText: state.rewriteText, forgetTerm: state.forgetTerm,
    busyOp: state.busyOp, errorText: state.scopeHint || state.errorText, scopeReady: client.scopeNow().ok,
  });
  const settingsVm = (): CompanionSettingsViewState => ({
    settings: state.settings, models: state.models, route: state.route,
    probeResult: state.probeResult, redactionTestText: state.redactionTestText,
    redactionOutcome: state.redactionOutcome, busyOp: state.busyOp, errorText: state.scopeHint || state.errorText,
    rulePrefix: state.rulePrefix, ruleAction: state.ruleAction, savingRule: state.savingRule, refreshingRoute: state.refreshingRoute,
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
    if (bubble?.isVisible()) {
      if (bubbleMode === "menu") showMenu();
      else if (bubbleVm) bubble.show(bubbleVm);
    }
  }
  const scopeEventKey = (built: ReturnType<typeof client.scopeNow>): string =>
    JSON.stringify([routeKey(ctx), ctx.currentThreadId(), ctx.state?.threadId, built]);
  const syncScope = (built: ReturnType<typeof client.scopeNow>): boolean => {
    const key = scopeEventKey(built);
    if (key === lastScopeKey) return false;
    const prev = lastScopePayload;
    lastScopeKey = key;
    client.bumpEpoch();
    client.clearInflight();
    if (prev) client.cancelScope(prev);
    lastScopePayload = built.ok ? built.scope : null;
    state.threadState = null;
    state.claims = [];
    state.ledgerRevision = 0;
    state.lastFinal = null;
    state.evidencePreview = null;
    state.redactionStats = null;
    state.rewriteText = "";
    state.forgetTerm = "";
    state.errorText = state.scopeHint = "";
    state.busyOp = null;
    bubble?.hide();
    bubbleVm = null;
    bubbleMode = null;
    syncMascot();
    renderPanes();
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
        onPrimary: () => {
          void (async (): Promise<void> => {
            const draft = bubbleVm?.draftPrompt ?? state.lastFinal?.primary_action?.draft_prompt ?? null;
            if (draft) await fillDraft(draft);
            else ctx.openDrawer("companion");
          })();
        },
        onDismiss: () => undefined,
        onToggleSkin: () => {
          void (async (): Promise<void> => {
            const atEpoch = client.epoch();
            const next = state.settings?.skin === "claude-pixel" ? "muse-3d" : "claude-pixel";
            await client.saveSettings({ skin: next });
            if (atEpoch !== client.epoch() || isDisposed()) return;
            if (bubbleMode === "menu") showMenu();
            else if (bubbleVm && bubble?.isVisible()) bubble.show(bubbleVm);
          })();
        },
        onOpenEvidence: (refId) => { void loadEvidence(refId); },
        onMenuAction: (action) => {
          bubble?.hide();
          bubbleMode = null;
          if (action === "menu-rewrite") {
            ctx.openDrawer("companion");
            ctx.toast(tr("在账本页输入大白话，我帮你说清楚。", "Type plainly on the companion page — I'll phrase it clearly."));
          } else if (action === "menu-analyze") void runAnalyze("verdict");
          else if (action === "menu-ledger") ctx.openDrawer("companion");
          else if (action === "menu-mute") void toggleMute();
          else if (action === "menu-settings") ctx.openSettings("companion");
        },
      });
    }
  } catch {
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
    },
  });
  ctx.registerActions(createCompanionActions({
    ctx, state, client, loadEvidence, fillDraft, runAnalyze, runRewrite, toggleMute,
    fail, renderPanes: renderAll, syncMascot,
  }));
  const scheduleRefresh = (delay = 600): void => {
    if (isDisposed()) return;
    if (sseTimer) ctx.cancelTimer(sseTimer);
    sseTimer = ctx.later(() => { sseTimer = null; void client.loadThread(); }, delay);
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
    supervision?.dispose();
    supervision = null;
    for (const disposeListener of listenDisposers.splice(0)) {
      try { disposeListener(); } catch { /* already removed */ }
    }
    if (sseTimer) { ctx.cancelTimer(sseTimer); sseTimer = null; }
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
  };
  const host = window.__t3HubPluginHost;
  if (host && typeof host.register === "function") host.register(PLUGIN_ID, createCompanionPlugin);
  else {
    window.__t3HubPendingPlugins = window.__t3HubPendingPlugins || {};
    window.__t3HubPendingPlugins[PLUGIN_ID] = createCompanionPlugin;
  }
}
