// Bubble state, private discussion, quick actions and handoff.
import { createWikiController, dismissCompanionWikiAlert, riskAlertToDiscussionCard, sameRisk, type CompanionRiskAlert } from "./wiki-panel";
import { buildBubbleFromFinal, friendlyModelLabel, type BubbleController, type BubbleEscHelpers, type BubbleViewModel } from "./bubble";
import { createMemoryBookController, renderMemoryBookHtml } from "./memory-book";
import { createGrillController, narrowStrategyCandidate } from "./grill-cards";
import { createCancelBarrier, isLiveTarget, liveTargetSnapshot } from "./scope";
import { createBubbleMemoryActions, packHandoffBrief } from "./companion-actions";
import { executionTemplate } from "./l2-permit";
import { safeFillComposer } from "./tiptap-fill";
import { buildAnalyzeExtra, companionErrorCode, isRecord, narrowAdvisorAdvice, narrowFinal, narrowProjectBrief, type CompanionFinal } from "./types";
import type { CompanionClient, LoadedScope } from "./companion-client";
import type { GhostSuggestController } from "./ghost-suggest";
import type { MascotMicroPill } from "./mascot-anchor";
import type { AutopilotController } from "./autopilot";
import { clearStewardRuleInput, modelCapsule, narrowDiscussionCard, discussionForSnapshot, renderDiscussionCardHtml, type DiscussionCard, advisorGate, deriveMicroPill, draftLabel, fillBlockLabel, observationsOf, plainErrorText, settingOf, starterAskText, type MicroPillSnapshot } from "./chat-view";
import { appendFinalChatTurns, followupPromptFromTarget, historyFillTextFromTarget, optionPromptFromTarget, plainDraftText, renderChatHistoryHtml } from "./chat-history";
import { armoryCommandForIntent, armoryFilterForDraft, botSkillPrompt, isBotSkillDisabled, parseArmoryCommand, renderArmoryMenu, renderArmoryNudge, skillIntentFromTarget } from "./armory-menu";

export { deriveMicroPill, fillBlockLabel, plainErrorText } from "./chat-view";
export type { MicroPillSnapshot } from "./chat-view";

export interface BubbleFlowDeps {
  readonly tr: (zh: string, en: string) => string; readonly esc: BubbleEscHelpers["esc"]; readonly client: CompanionClient;
  readonly isDisposed: () => boolean; readonly bubble: () => BubbleController | null;
  readonly setMicroPill: (pill: MascotMicroPill | null) => void; readonly toast: (msg: string) => void;
  readonly copyText: (text: string) => Promise<void>; readonly openDrawer: () => void; readonly openSettings: () => void;
  readonly toggleMute: () => Promise<void>; readonly toggleSupervise: (next: boolean) => Promise<void>; readonly superviseIntentVersion?: () => number; readonly renderPanes: () => void;
  readonly syncMascot: () => void; readonly fail: (error: unknown) => void; readonly loadEvidence: (ref: string) => Promise<void>; readonly autopilot?: AutopilotController | null;
  readonly ghost?: (Pick<GhostSuggestController, "show" | "clear" | "reset" | "suspend"> & Partial<Pick<GhostSuggestController, "showLive">>) | null;
  readonly isAutopilotEffective?: () => boolean; readonly setAutopilot: (on: boolean, reason?: string) => Promise<boolean>;
}

export interface BubbleFlow {
  toggle(): void; showMenuBubble(): void; repaint(): void; reset(): void; syncMicroPill(): void;
  setAskDraft(value: string): void; setRuleDraft(value: string): void; submitBubbleInput(target: HTMLElement): void;
  handleAction(action: string, target: HTMLElement): void; handleMenuAction(action: string): void;
  handleQuickChange(target: HTMLElement): void; handlePrimary(): Promise<void>; setEvidenceText(text: string | null): void; evidenceViewToken(): number;
  fillDraft(draft: string, opts?: { readonly handoff?: boolean; readonly title?: string; readonly primaryLabel?: string; readonly fromHistory?: boolean; readonly target?: LoadedScope }): Promise<void>;
  runAnalyzeUnified(mode: "verdict" | "translate_question" | "ask" | "predict_next" | "director", opts?: { readonly automatic?: boolean; readonly text?: string; readonly source?: string; readonly intent?: string }): Promise<void>;
  runRewriteBubble(text: string): Promise<void>; runBriefHandoff(): Promise<void>;
  runAdvisor(opts: { readonly automatic: boolean; readonly trigger?: string; readonly question?: string }): Promise<void>;
}

export function createBubbleFlow(deps: BubbleFlowDeps): BubbleFlow {
  const { tr, client, ghost } = deps, { state } = client;
  const autoPopupSeen = new Set<string>();
  let discussion: { card: DiscussionCard; selected: string; seq?: number; generation: number; activeRiskAlert?: CompanionRiskAlert } | null = null;
  let renderedScopeSig: string | null = null, vm: BubbleViewModel | null = null, askDraft = "", lastGrillText = "";
  let loadingText: string | null = null, errorText: string | null = null, autoBusyOp: "analyze" | "advisor" | null = null, ruleDraft = "";
  let quickSettingsOpen = false, memoryBookOpen = false, adviceVisible = false, adviceFresh = false, manualBusy = false, docked = false, armoryOpen = false, hasOpenedBubble = false;
  let opSeq = 0, autoSeq = 0, activeAutoId = 0, historyRenderSeq = 0, evidenceViewSeq = 0;
  const barrier = createCancelBarrier(client);
  const isManualBusy = (): boolean => manualBusy; let memIsBusy: () => boolean = () => false;
  const isConfigBusy = (): boolean => client.isConfigSaving?.() === true || state.busyOp === "config";
  const isOpBusy = (allowSupervise = false): boolean => memIsBusy() || manualBusy || Boolean(loadingText)
    || (state.busyOp !== null && state.busyOp !== "config" && state.busyOp !== autoBusyOp && !(allowSupervise && state.busyOp === "supervise"));
  const isAnyBusy = (): boolean => isOpBusy() || isConfigBusy();
  const preemptAuto = async (alive: () => boolean, onlyAnalyze = false): Promise<boolean> => {
    if (onlyAnalyze ? autoBusyOp === "analyze" : autoBusyOp !== null) { if (onlyAnalyze && state.busyOp === "analyze") { state.busyOp = null; deps.syncMascot(); } autoBusyOp = null; activeAutoId = 0; barrier.start(); }
    if (await barrier.wait() === "timeout") {
      if (alive()) { errorText = plainErrorText("DEADLINE_EXCEEDED", tr); showCurrent(); }
      return false;
    }
    return alive();
  };
  const makeAlive = (atEpoch: number, myOp: number, myAutoId = 0): (() => boolean) => () => atEpoch === client.epoch() && !deps.isDisposed() && myOp === opSeq && (myAutoId === 0 || activeAutoId === myAutoId);
  const routeLabel = (): string => friendlyModelLabel(state.settings?.modelId ?? "");
  const isLocal = (): boolean => { const b = client.scopeNow(); return b.ok && !b.remote; };
  const isAutopilotEffective = (): boolean => deps.isAutopilotEffective ? deps.isAutopilotEffective() : (state.settings?.supervision.l2AutoSendExperimental === true && !deps.autopilot?.isHardStopped());
  const liveView = (): boolean => {
    const loaded = client.loadedScope();
    if (loaded && renderedScopeSig === loaded.sig && isLiveTarget(client, loaded)) return true;
    void client.loadThread(); return false;
  };
  const strategyModeNow = (): "stable" | "active" => { const ss = state.threadState?.strategySummary; if (state.strategyCard?.mode) return state.strategyCard.mode; return ss && typeof ss["mode"] === "string" && ss["mode"] === "active" ? "active" : "stable"; };
  const currentVm = (): BubbleViewModel | null => {
    if (!vm) return null;
    const s = state.settings;
    const ap = deps.autopilot?.getState() ?? null;
    const apActive = Boolean(ap && ap.active && ap.remainingSecs > 0), apDraft = apActive && ap?.draft ? ap.draft : null;
    const gate = advisorGate(state, isLocal(), tr);
    const lastChat = state.chatTurns[state.chatTurns.length - 1];
    const histTurns = vm.body && !vm.bodyInTurns && lastChat?.role === "assistant" && lastChat.text === vm.body ? state.chatTurns.slice(0, -1) : state.chatTurns;
    return {
      ...vm, ...(apDraft ? { draftPrompt: apDraft, isHandoff: false } : {}),
      discussionHtml: discussion ? renderDiscussionCardHtml(discussion.card, discussion.selected, deps.esc, tr) : undefined,
      turns: state.chatTurns.length ? histTurns.map((t) => ({ role: t.role, text: t.text })) : [],
      chatHistoryHtml: memoryBookOpen ? undefined : (renderChatHistoryHtml(histTurns, { busy: isAnyBusy(), gen: ++historyRenderSeq, tr, esc: deps.esc }) || undefined),
      grillHtml: memoryBookOpen ? undefined : (grillController.render(state.threadState?.grill ?? state.sessionMeta?.grill ?? null, isAnyBusy()) || undefined),
      strategyCandidateHtml: memoryBookOpen ? undefined : (grillController.candidateHtml() || undefined),
      askDraft, loadingText, busy: isAnyBusy(), errorText, quickSettingsOpen,
      skinLabel: s?.skin === "claude-pixel" ? tr("换 Muse 团子", "Switch to Muse") : tr("换 Claude 小橘人", "Switch to Claude"),
      livelyMotion: s?.livelyMotion ?? true, muted: state.threadState?.muted === true, advisorEnabled: s?.advisor.enabled ?? true,
      supervising: state.threadState?.supervising === true, autopilotEnabled: isAutopilotEffective(),
      autopilotSecs: apActive ? ap!.remainingSecs : 0, autopilotRound: ap?.round ?? 0, autopilotMaxRounds: ap?.maxRounds ?? s?.supervision.maxRounds ?? 5,
      rounds: state.threadState?.rounds ?? 0, maxRounds: s?.supervision.maxRounds ?? 5, showDraftPreview: Boolean(apDraft) || vm.showDraftPreview || apActive, statusText: vm.statusText ?? ap?.pausedReason ?? null,
      advisorDisabled: gate.disabled, advisorDisabledText: gate.text,
      ...modelCapsule(state), botSkills: s?.botSkills,
      advice: adviceVisible ? state.lastAdvice : null, memoryBookOpen,
      memoryBookHtml: memoryBookOpen ? renderMemoryBookHtml({ ...wiki.render(), strategyCard: state.strategyCard, brief: state.brief, threadState: state.threadState, lastFinal: state.lastFinal, advice: adviceVisible ? state.lastAdvice : null, workingState: state.threadState?.workingState ?? null, lockedConstraints: state.threadState?.lockedConstraints ?? [], observations: observationsOf({ brief: state.brief, threadState: state.threadState, lastFinal: state.lastFinal, advice: adviceVisible ? state.lastAdvice : null, tr }), selectedIds: memoryBookController.selectedIds(), editingRuleId: memoryBookController.editingRuleId(), mutedObservations: memoryBookController.mutedObservations(), editDraft: memoryBookController.editDraft(), busy: isAnyBusy(), localProject: isLocal(), ruleDraft, projectChatTurns: state.projectChatTurns, projectChatLoaded: state.projectChatLoaded, tr, esc: deps.esc }) : undefined,
      advisorBusy: state.busyOp === "advisor", ctoMode: state.threadState?.ctoMode ?? state.brief?.ctoMode ?? "milestone", remoteMode: !isLocal(), docked,
      strategyMode: strategyModeNow(), armoryHtml: armoryOpen ? renderArmoryMenu({ open: true, query: armoryFilterForDraft(askDraft).query, botSkills: s?.botSkills, tr, esc: deps.esc }) : "", armoryNudgeHtml: renderArmoryNudge(state.lastSupervision?.armoryNudge ?? null, { tr, esc: deps.esc }),
      memoryAttention: adviceFresh || state.lastFinal?.verdict === "missing_items" || state.lastFinal?.verdict === "waiting_user" || state.lastFinal?.decision_kind === "ask_decision" || state.lastFinal?.decision_kind === "fix_gap" || state.lastFinal?.decision_kind === "verify_risk" || state.lastFinal?.decision_kind === "correct_drift",
    };
  };
  const showCurrent = (): void => {
    const b = deps.bubble(), next = b ? currentVm() : null;
    if (next && b) { renderedScopeSig = client.loadedScope()?.sig ?? null; hasOpenedBubble = true; b.show(next); }
  };
  const syncMicroPill = (): void => {
    const ap = deps.autopilot?.getState() ?? null;
    deps.setMicroPill(deriveMicroPill({
      busyOp: state.busyOp, verdict: state.lastFinal?.verdict ?? null, decisionKind: state.lastFinal?.decision_kind ?? null,
      supervising: state.threadState?.supervising === true, muted: state.threadState?.muted === true,
      hint: state.threadState?.advisorHint ?? null, adviceFresh,
      autopilotSecs: ap?.active ? ap.remainingSecs : 0, autopilotEnabled: isAutopilotEffective(),
    }));
  };
  const enterChat = (explicit = false): void => { if (discussion || explicit) memoryBookOpen = false; discussion = null; };
  const dismissRisk = () => { if (discussion?.activeRiskAlert) void dismissCompanionWikiAlert(client, discussion.activeRiskAlert).then(ok => { if (ok && !deps.isDisposed()) deps.renderPanes(); }); };
  const openDiscussion = (card: DiscussionCard | null, explicit = false, activeRiskAlert?: CompanionRiskAlert): void => {
    const ts = state.threadState, target = client.loadedScope(), b = deps.bubble();
    if (!card || !ts || (!ts.sync && !activeRiskAlert) || !target || !b || !isLiveTarget(client, target) || deps.isDisposed()) return;
    const seq = ts.sync?.sequence, key = activeRiskAlert ? `${target.sig}:${activeRiskAlert.sequence}:risk:${activeRiskAlert.fingerprint}` : `${target.sig}:${seq}:${card.verdict}`;
    if (!explicit && (state.settings?.supervision.autoPopupOnAsk !== true || ts.muted || (!activeRiskAlert && b.isVisible())
      || autoPopupSeen.has(key) || (typeof document !== "undefined" && document.hidden))) return;
    autoPopupSeen.add(key);
    for (const verdict of ["waiting_user", "ask_decision", "discussion"]) autoPopupSeen.add(`${target.sig}:${seq}:${verdict}`);
    ghost?.clear();
    discussion = { card, selected: card.options.find(o => o.recommended)?.id ?? "1", seq, generation: ts.generation, activeRiskAlert };
    memoryBookOpen = adviceVisible = armoryOpen = false;
    vm = baseVm(tr("需先和你对齐", "Private discussion"), "ask");
    deps.autopilot?.cancel(); showCurrent();
  };
  const currentDiscussion = () => discussion && discussion.generation === state.threadState?.generation &&
    (discussion.activeRiskAlert ? sameRisk(discussion.activeRiskAlert, state.threadState.riskAlert) : discussion.seq === state.threadState.sync?.sequence);
  const repaint = (): void => {
    const ts = state.threadState;
    if (!currentDiscussion()) discussion = null;
    if (ts?.riskAlert && (!state.busyOp || state.busyOp === autoBusyOp)) openDiscussion(riskAlertToDiscussionCard(ts.riskAlert), false, ts.riskAlert);
    if (deps.bubble()?.isVisible()) showCurrent();
    else if (!state.busyOp && !ts?.riskAlert) openDiscussion(discussionForSnapshot(state, tr));
    syncMicroPill();
  };
  const baseVm = (title: string, tone: BubbleViewModel["tone"]): BubbleViewModel => ({
    tone, title, body: "", routeLabel: routeLabel(), draftPrompt: null, refs: [], primaryLabel: "",
    secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"), statusText: null, evidenceText: null, showDraftPreview: false,
  });
  const showMenuBubble = (): void => { adviceVisible = false; vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); syncMicroPill(); };
  const toggle = (): void => {
    const b = deps.bubble();
    if (!b) { deps.openDrawer(); return; }
    if (b.isVisible()) {
      if (deps.autopilot?.isPending()) { deps.autopilot.cancel(tr("已收起提示，自动托管倒计时已取消。", "Closed — autopilot countdown cancelled.")); syncMicroPill(); }
      b.hide(); return;
    }
    const shouldReload = hasOpenedBubble || client.needsFullRefresh?.() === true;
    adviceFresh = false;
    if (vm) showCurrent(); else showMenuBubble();
    syncMicroPill();
    if (shouldReload) void client.loadThread();
  };
  const fillDraft: BubbleFlow["fillDraft"] = async (draft, opts) => {
    if (isManualBusy() && !opts?.handoff) return;
    const loaded = client.loadedScope();
    if (!loaded || !isLiveTarget(client, loaded)) { void client.loadThread(); return; }
    const atEpoch = client.epoch(), myOp = opSeq, alive = makeAlive(atEpoch, myOp);
    if (!alive() || (opts?.target && !isLiveTarget(client, opts.target))) return;
    const textToFill = opts?.handoff === true ? draft : plainDraftText(draft); if (!textToFill) return;
    const result = safeFillComposer(textToFill, state.lastFinal?.verdict === "waiting_user" ? { answeringQuestion: true } : {});
    if (!alive()) return;
    if (result.filled) {
      if (deps.ghost?.suspend) deps.ghost.suspend(); else deps.ghost?.clear();
      deps.toast(tr("已填入输入框，未自动发送，确认后回车即可（填错按 Cmd+Z 撤销）", "Filled — not sent. Enter to send, Cmd+Z to undo."));
      const filledStatus = tr("已填入输入框，未自动发送，确认后回车即可。填错了按 Cmd+Z 撤销。", "Filled — not sent.");
      if (opts?.fromHistory) { if (vm) { vm = { ...vm, statusText: filledStatus }; showCurrent(); } return; }
      if (vm || opts?.handoff || opts?.title) {
        if (opts?.handoff) adviceVisible = false;
        const base = opts?.handoff ? baseVm(opts.title ?? tr("项目交接单已备好", "Handoff brief ready"), "ok") : (vm ?? baseVm(opts?.title ?? tr("草稿已备好", "Draft ready"), "ok"));
        vm = { ...base, ...(opts?.title ? { title: opts.title } : {}), ...(opts?.primaryLabel !== undefined ? { primaryLabel: opts.primaryLabel } : {}),
          statusText: filledStatus, showDraftPreview: true, draftPrompt: textToFill, isHandoff: opts?.handoff === true };
        showCurrent();
      }
      return;
    }
    const reason = result.reason ?? "editor_unavailable"; let copied = false;
    try { await deps.copyText(textToFill); copied = true; } catch { copied = false; }
    if (!alive() || (opts?.target && !isLiveTarget(client, opts.target))) return;
    if (opts?.handoff) adviceVisible = false;
    const prefix = opts?.handoff ? tr("交接单已备好。", "Handoff brief ready. ") : "";
    const status = `${prefix}${fillBlockLabel(reason, tr)} ${copied ? tr("已复制到剪贴板，草稿预览如下。", "Copied — preview below.") : tr("复制也失败了，草稿预览如下。", "Copy failed — preview below.")}`;
    if (opts?.fromHistory) { if (vm) { vm = { ...vm, statusText: status }; showCurrent(); } return; }
    const base = opts?.handoff ? baseVm(opts.title ?? tr("项目交接单已备好", "Handoff brief ready"), "warn") : (vm ?? baseVm(opts?.title ?? tr("草稿已备好", "Draft ready"), "warn"));
    vm = { ...base, ...(opts?.title ? { title: opts.title } : {}), ...(opts?.primaryLabel !== undefined ? { primaryLabel: opts.primaryLabel } : {}),
      draftPrompt: textToFill, statusText: status, showDraftPreview: true, isHandoff: opts?.handoff === true };
    showCurrent();
  };
  const applyFinal = (final: CompanionFinal, res: Record<string, unknown>, mode: string, automatic: boolean, askText?: string, sourceSequence?: number, authGeneration?: number, intent?: string): void => {
    const analysisRec = isRecord(res["analysis"]) ? res["analysis"] : res;
    const translating = automatic && mode === "translate_question";
    if (automatic && (state.threadState?.riskAlert || (translating && sourceSequence !== state.threadState?.sync?.sequence))) return;
    const card = intent === "grill" ? null : narrowDiscussionCard(translating ? { ...analysisRec, verdict: "waiting_user" } : analysisRec, tr);
    if (!automatic || !card) discussion = null;
    state.lastFinal = card ? { ...final, discussionSequence: sourceSequence ?? state.threadState?.sync?.sequence,
      decision_kind: "ask_decision", primary_action: null, suggested_reply: null, execution_intent: null } : final;
    grillController.setCandidate(automatic ? null : narrowStrategyCandidate(analysisRec["strategy_candidate"]));
    if (typeof res["revision"] === "number") state.ledgerRevision = Math.max(state.ledgerRevision, res["revision"] as number);
    adviceVisible = false;
    const dk = final.decision_kind ?? null, suggestedRaw = typeof final.suggested_reply === "string" ? final.suggested_reply : null;
    const suggested = suggestedRaw ? (plainDraftText(suggestedRaw) || null) : null;
    const legacyRaw = final.primary_action?.draft_prompt ?? null, legacyDraft = legacyRaw ? (plainDraftText(legacyRaw) || null) : null;
    const manualDraft = card ? null : suggested ?? legacyDraft, executionIntent = final.execution_intent ?? null;
    const executionText = executionTemplate(executionIntent);
    if (!automatic && final.text.trim()) {
      state.chatTurns = appendFinalChatTurns(state.chatTurns, askText, { role: "assistant", text: final.text, draftPrompt: mode === "translate_question" ? null : manualDraft, verdict: final.verdict, decisionKind: dk, refs: final.refs.slice(0, 4), createdAtMs: Date.now() });
    }
    const cto = state.threadState?.ctoMode ?? state.brief?.ctoMode ?? "milestone", l2Before = isAutopilotEffective(), bubbleVisible = deps.bubble()?.isVisible() === true;
    const isCompleteStop = dk === "ready_to_close" || (final.verdict === "complete" && !manualDraft && !executionText);
    const milestone = automatic && dk === "propose_next_scope" && !l2Before && cto === "milestone";
    const shouldShow = Boolean(manualDraft && client.isProtocolV3() && !l2Before && mode !== "translate_question" && final.verdict !== "waiting_user" && dk !== "ask_decision"
      && (!automatic || milestone || dk === "ready_to_close" || dk === "fix_gap" || dk === "verify_risk" || dk === "correct_drift" || mode === "director" || mode === "ask"));
    if (shouldShow && manualDraft) {
      if (ghost?.showLive) ghost.showLive(manualDraft, client, isAutopilotEffective, { automatic });
      else ghost?.show(manualDraft, { sequence: automatic ? state.threadState?.sync?.sequence : undefined });
    } else { ghost?.clear(); }
    if (card) { deps.autopilot?.cancel(); openDiscussion(card, !automatic || Boolean(discussion && bubbleVisible)); }
    else if ((automatic && isCompleteStop) || milestone) {
      if (!bubbleVisible) vm = null;
      if (isCompleteStop && l2Before) {
        const reason = tr("用户需求已全部完成，托管自动结束。", "Requirements complete — autopilot finished.");
        void deps.setAutopilot(false, reason);
        deps.toast(reason);
      }
    } else if (mode === "ask" || (mode === "director" && askText)) {
      vm = { ...baseVm(final.verdict === "complete" ? tr("技术总监 · 随时汇报", "Director · ask me anything") : tr("技术总监回复", "Director reply"),
          final.verdict === "complete" ? "ok" : final.verdict === "waiting_user" ? "ask" : "warn"),
        body: final.text, bodyInTurns: true, draftPrompt: manualDraft, refs: final.refs.slice(0, 4), primaryLabel: manualDraft ? draftLabel(manualDraft) : "" };
      showCurrent();
    } else {
      const built = buildBubbleFromFinal(final, routeLabel(), tr, { automatic, mode });
      if (!built) { if (!bubbleVisible) vm = null; } else { vm = built; showCurrent(); }
    }
    const effective = isAutopilotEffective();
    if (!card && automatic && effective && deps.autopilot && mode !== "ask") {
      const brakeWaiting = mode === "translate_question" || state.threadState?.sync?.state === "waiting_user";
      const builtScope = client.scopeNow();
      deps.autopilot.evaluateAndSchedule({
        supervising: state.threadState?.supervising === true, l2AutoSendExperimental: effective, muted: state.threadState?.muted === true,
        isRemote: !builtScope.ok || builtScope.remote, verdict: brakeWaiting ? "waiting_user" : final.verdict, decisionKind: dk,
        draft: (dk === "ask_decision" || brakeWaiting) ? null : executionText, protocolVersion: client.protocolVersion(), schemaVersion: final.schema_version, executionIntent, sourceSequence, authGeneration,
        draftSource: executionIntent ? "execution_intent" : (suggested ? "suggested_reply" : (legacyDraft ? "primary_action" : "execution_intent")),
        rounds: state.threadState?.rounds ?? 0, maxRounds: state.settings?.supervision.maxRounds ?? 5, executionDraft: res["executionDraft"],
      });
    }
    deps.syncMascot(); deps.renderPanes();
  };
  const finishBusy = (atEpoch: number, myOp: number, myAutoId = 0, myAutoKind?: "analyze" | "advisor"): void => {
    if (atEpoch !== client.epoch() || deps.isDisposed()) return;
    if (myAutoId > 0) {
      if (activeAutoId !== myAutoId) return;
      autoBusyOp = null; activeAutoId = 0; if (state.busyOp === myAutoKind) state.busyOp = null;
    } else {
      if (myOp !== opSeq) return;
      manualBusy = false; loadingText = null; if (state.busyOp !== autoBusyOp) state.busyOp = null;
    }
    deps.syncMascot(); deps.renderPanes(); syncMicroPill();
  };
  const failBubble = (e: unknown): void => { errorText = plainErrorText(companionErrorCode(e), tr); deps.fail(e); if (deps.bubble()?.isVisible() || vm) showCurrent(); };
  const memoryActions = createBubbleMemoryActions({ tr, client, isDisposed: deps.isDisposed, isConfigBusy, isBusy: isAnyBusy, preemptAutoAnalyze: (alive) => preemptAuto(alive, true), toast: deps.toast, fail: failBubble, repaint, getRenderedScopeSig: () => renderedScopeSig, onChatClearConfirmed: () => { deps.autopilot?.cancel(); syncMicroPill(); }, onChatCleared: () => { discussion = null; deps.ghost?.clear(); opSeq += 1; historyRenderSeq += 1; evidenceViewSeq += 1; adviceVisible = false; errorText = null; vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); } });
  memIsBusy = () => memoryActions.isBusy();
  const wiki = createWikiController({ client, tr, esc: deps.esc, repaint, isDisposed: deps.isDisposed });
  const grillController = createGrillController({ client, tr, esc: deps.esc, toast: deps.toast, fail: failBubble, repaint, fillDraft: (draft, opts) => fillDraft(draft, opts), runGrillAnalyze: (text?: string) => { deps.autopilot?.cancel(); void runAnalyzeUnified("ask", { automatic: false, text: text || lastGrillText || "/grill", source: "bubble", intent: "grill" }); } });
  const memoryBookController = createMemoryBookController({ client, tr, esc: deps.esc, toast: deps.toast, fail: failBubble, repaint, fillDraft: (draft, opts) => fillDraft(draft, opts), addRule: (text, kind) => memoryActions.addRule(text, kind), dismissRule: (id) => memoryActions.dismissRule(id), onRuleAdded: (submitted, target) => { if (ruleDraft.trim() === submitted) { ruleDraft = ""; clearStewardRuleInput(target); repaint(); } }, getRenderedScopeSig: () => renderedScopeSig });
  const runAnalyzeUnified: BubbleFlow["runAnalyzeUnified"] = async (mode, opts) => {
    if (isConfigBusy()) return; if (isManualBusy()) return;
    const automatic = opts?.automatic === true, atEpoch = client.epoch(), myOp = automatic ? opSeq : ++opSeq, myAutoId = automatic ? ++autoSeq : 0;
    if (automatic) { activeAutoId = myAutoId; autoBusyOp = "analyze"; } else { enterChat(); manualBusy = true; }
    const alive = makeAlive(atEpoch, myOp, myAutoId), fromBubble = opts?.source === "bubble";
    state.busyOp = mode === "ask" ? "ask" : "analyze"; errorText = null;
    loadingText = automatic ? null
      : mode === "ask" ? tr("正在整理你的问题…", "Thinking…") : mode === "director" ? tr("正在结合项目和对话梳理…", "Reviewing the project and chat…")
      : mode === "translate_question" ? tr("正在翻译 AI 的问题…", "Translating the AI question…") : mode === "predict_next" ? tr("正在结合项目进度预测你的下一步需求…", "Predicting your next step from project progress…")
      : tr("正在翻看聊天记录和 Git 改动…", "Reviewing chat and Git changes…");
    if (fromBubble || deps.bubble()?.isVisible()) { if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); }
    deps.syncMascot(); syncMicroPill();
    try {
      if (!automatic && !(await preemptAuto(alive))) return;
      const target = liveTargetSnapshot(client, renderedScopeSig, state.chatTurns.length > 0); if (!target) return;
      const built = client.scopeNow();
      if (built.ok && built.remote && mode !== "ask") {
        const reported = await client.ensureRemoteProjection();
        if (!alive() || (reported !== "reported" && reported !== "current") || !isLiveTarget(client, target)) return;
      }
      const extra = buildAnalyzeExtra({ mode, automatic, protocolVersion: 3, ...(opts?.text ? { text: opts.text } : {}), ...(opts?.intent ? { intent: opts.intent } : {}) });
      if (!isLiveTarget(client, target)) { void client.loadThread(); return; }
      const source = state.threadState;
      const res = await client.callRpc("companion:analyze", extra, { op: `analyze-${mode}`, target });
      if (!alive() || !isLiveTarget(client, target)) return;
      const final = narrowFinal(res["analysis"] ?? res);
      if (!final) { errorText = plainErrorText("COMPANION_UNAVAILABLE", tr); showCurrent(); return; }
      const reply = opts?.source === "discussion" ? { ...final, primary_action: null, suggested_reply: null, execution_intent: null } : final;
      applyFinal(reply, res, mode, automatic, opts?.text, source?.sync?.sequence, source?.authGeneration, opts?.intent);
    } catch (e) {
      if (alive() && !(automatic && companionErrorCode(e) === "CANCELLED")) failBubble(e);
    } finally { finishBusy(atEpoch, myOp, myAutoId, "analyze"); }
  };
  const runRewriteBubble = async (text: string): Promise<void> => {
    if (isConfigBusy()) return; if (isManualBusy()) return;
    if (!text.trim()) { deps.toast(tr("先写一句大白话，我再帮你说清楚。", "Write a plain sentence first.")); return; }
    const atEpoch = client.epoch(), myOp = ++opSeq, alive = makeAlive(atEpoch, myOp);
    enterChat(); manualBusy = true; state.busyOp = "rewrite"; loadingText = tr("正在帮你说清楚…", "Rewriting clearly…"); errorText = null;
    if (deps.bubble()?.isVisible()) showCurrent(); deps.syncMascot(); syncMicroPill();
    try {
      if (!(await preemptAuto(alive))) return;
      const target = liveTargetSnapshot(client, renderedScopeSig, state.chatTurns.length > 0);
      if (!target) return; if (!isLiveTarget(client, target)) { void client.loadThread(); return; }
      const payload = buildAnalyzeExtra({ text, automatic: false, protocolVersion: 3 });
      const res = await client.callRpc("companion:rewrite", payload, { op: "rewrite", target });
      if (!alive() || !isLiveTarget(client, target)) return;
      const final = narrowFinal(res["analysis"] ?? res);
      if (!final) { errorText = plainErrorText("COMPANION_UNAVAILABLE", tr); showCurrent(); return; }
      applyFinal(final, res, "rewrite", false, text);
    } catch (e) { if (alive()) failBubble(e); } finally { finishBusy(atEpoch, myOp); }
  };
  const runAdvisor: BubbleFlow["runAdvisor"] = async (opts) => {
    if (isConfigBusy()) return; if (isManualBusy()) return;
    const auto = opts.automatic === true;
    if (!auto) enterChat();
    if (!isLocal()) {
      if (!auto) { errorText = tr("外援仅本机可用，远端会话不能调用本机外援。", "Advisor is local-only."); if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); }
      return;
    }
    const gate = advisorGate(state, isLocal(), tr);
    if (gate.disabled) {
      if (!auto) { errorText = gate.text; if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); }
      return;
    }
    const atEpoch = client.epoch(), myOp = auto ? opSeq : ++opSeq, myAutoId = auto ? ++autoSeq : 0, alive = makeAlive(atEpoch, myOp, myAutoId);
    if (auto) { activeAutoId = myAutoId; autoBusyOp = "advisor"; } else manualBusy = true;
    state.busyOp = "advisor"; loadingText = auto ? null : tr("正在请 Gemini.app Neon 外援深度梳理（不占 AGY 额度）…", "Asking the Neon advisor (separate quota)…"); errorText = null;
    if (!auto) { if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); }
    deps.syncMascot(); syncMicroPill();
    try {
      if (!auto && !(await preemptAuto(alive))) return;
      const req = client.callRpc("companion:advisor:run", { automatic: auto, ...(opts.trigger ? { trigger: opts.trigger } : {}), ...(opts.question ? { question: opts.question } : {}) }, { op: "advisor-run" });
      const atBriefSeq = client.briefWriteSeq(), res = await req;
      if (!alive()) return;
      const advice = narrowAdvisorAdvice(res["advice"]);
      if (res["brief"] && atBriefSeq === client.briefWriteSeq()) {
        state.brief = narrowProjectBrief(res["brief"]);
        state.briefMarkdown = typeof res["markdown"] === "string" ? res["markdown"] : state.briefMarkdown;
      }
      if (!advice) { if (!auto) { errorText = plainErrorText("COMPANION_UNAVAILABLE", tr); showCurrent(); } return; }
      state.lastAdvice = advice;
      const pendingAp = deps.autopilot?.isPending() === true, waitingUser = state.lastFinal?.verdict === "waiting_user";
      const readyToClose = state.lastFinal?.decision_kind === "ready_to_close", adviceDraft = advice.draftPrompt ? (plainDraftText(advice.draftPrompt) || null) : null;
      if (!auto || !pendingAp) adviceFresh = true;
      if (auto && client.isProtocolV3() && !pendingAp && !waitingUser && !readyToClose && adviceDraft && !isAutopilotEffective()) {
        deps.ghost?.showLive ? deps.ghost.showLive(adviceDraft, client, isAutopilotEffective, { automatic: true }) : deps.ghost?.show(adviceDraft, { sequence: state.threadState?.sync?.sequence });
      }
      if (!auto || (!pendingAp && !waitingUser && state.chatTurns.length === 0 && !manualBusy)) {
        adviceVisible = true;
        vm = { ...baseVm(tr("外援深度建议 · Neon", "Advisor deep dive · Neon"), "advisor"), body: advice.nextSuggestion ?? advice.summary,
          draftPrompt: adviceDraft, primaryLabel: adviceDraft ? draftLabel(adviceDraft) : "" };
        showCurrent();
      }
    } catch (e) { if (alive() && !auto) failBubble(e); } finally { finishBusy(atEpoch, myOp, myAutoId, "advisor"); }
  };
  const runBriefHandoff = async (): Promise<void> => {
    if (isConfigBusy()) return; if (isManualBusy()) return;
    enterChat();
    if (!isLocal()) { errorText = tr("交接单仅本机项目可用，远端会话请继续用当前对话。", "Handoff brief is local-only."); if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); return; }
    const atEpoch = client.epoch(), myOp = ++opSeq, alive = makeAlive(atEpoch, myOp);
    manualBusy = true; state.busyOp = "brief"; loadingText = tr("正在整理交接单…", "Preparing handoff brief…"); errorText = null;
    showCurrent(); deps.syncMascot(); syncMicroPill();
    try {
      if (!(await preemptAuto(alive))) return;
      const markdown = await packHandoffBrief(client, { alive });
      if (!alive()) return;
      loadingText = null;
      if (markdown) {
        await fillDraft(markdown, { handoff: true, title: tr("项目交接单已备好", "Handoff brief ready"), primaryLabel: tr("一键填入：项目进度交接单", "Fill in: project handoff brief") });
      } else if (alive()) { errorText = tr("交接单暂时是空的，请先在记忆本里添加几条项目约定再试。", "Handoff brief is still empty — add a few project rules first."); showCurrent(); }
    } catch (e) { if (alive()) failBubble(e); } finally { finishBusy(atEpoch, myOp); }
  };
  const runAsk = (text: string, clearInput = true, privateAsk = false): void => {
    deps.autopilot?.cancel();
    if (isAnyBusy()) return;
    const trimmed = text.trim();
    if (!trimmed) { deps.toast(tr("先写一句，我再帮你看。", "Type something first.")); return; }
    const intent = privateAsk ? undefined : parseArmoryCommand(trimmed)?.intent ?? (trimmed.startsWith("/btw") ? "btw" : undefined);
    if (intent?.startsWith("bot:") && isBotSkillDisabled(state.settings?.botSkills, intent)) { deps.toast(tr("该技能已关闭，可在设置中开启。", "This skill is off. Enable it in settings.")); return; }
    if (intent === "grill") lastGrillText = trimmed;
    armoryOpen = false; if (clearInput) { askDraft = ""; deps.bubble()?.clearInput(); }
    const useAsk = privateAsk || intent !== undefined || state.threadState?.grill?.step === "reframe" || state.threadState?.grill?.step === "question";
    void runAnalyzeUnified(useAsk ? "ask" : "director", { automatic: false, text: trimmed, source: privateAsk ? "discussion" : "bubble", ...(intent ? { intent } : {}) });
  };
  const startAutopilot = (): void => {
    if (!isLocal()) { errorText = tr("自动托管仅支持本机项目会话，远端会话请使用非托管预测。", "Autopilot is local-only; use Assist · Predict for remote sessions."); if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); return; }
    errorText = null;
    void deps.setAutopilot(true).then(repaint);
  };
  return {
    toggle, showMenuBubble, repaint,
    reset(): void {
      discussion = null; renderedScopeSig = null; deps.autopilot?.reset(); deps.ghost?.reset();
      opSeq += 1; historyRenderSeq += 1; evidenceViewSeq += 1; manualBusy = false; autoBusyOp = null; activeAutoId = 0; barrier.clear(); vm = null; askDraft = ""; lastGrillText = "";
      loadingText = null; errorText = null; quickSettingsOpen = false; memoryBookOpen = false; adviceVisible = false; adviceFresh = false; docked = false; armoryOpen = false; hasOpenedBubble = false; ruleDraft = "";
      wiki.reset(); grillController.reset(); memoryBookController.reset(); deps.bubble()?.clearInput(); deps.bubble()?.hide();
    },
    syncMicroPill,
    setAskDraft(value: string): void { askDraft = value; const prev = armoryOpen; armoryOpen = armoryFilterForDraft(value).open; if (armoryOpen !== prev || armoryOpen) repaint(); }, setRuleDraft(value: string): void { ruleDraft = value; },
    submitBubbleInput(target: HTMLElement): void { const v = (target as HTMLInputElement).value; runAsk(typeof v === "string" && v ? v : askDraft); },
    handlePrimary(): Promise<void> { if (discussion || !liveView()) return Promise.resolve(); deps.autopilot?.cancel(); const fromVm = vm?.draftPrompt; const draft = fromVm ?? state.lastFinal?.suggested_reply ?? state.lastFinal?.primary_action?.draft_prompt ?? state.lastAdvice?.draftPrompt ?? null; return draft ? fillDraft(draft, fromVm && vm?.isHandoff ? { handoff: true, title: vm.title, primaryLabel: vm.primaryLabel } : undefined) : Promise.resolve(); },
    setEvidenceText(text: string | null): void { if (!vm) return; vm = { ...vm, evidenceText: text }; if (deps.bubble()?.isVisible()) showCurrent(); }, evidenceViewToken(): number { return evidenceViewSeq; },
    fillDraft, runAnalyzeUnified, runRewriteBubble, runAdvisor, runBriefHandoff,
    handleAction(action: string, target: HTMLElement): void {
      if (["mode-assist", "mode-autopilot", "toggle-autopilot"].includes(action) && !liveView()) {
        if (action !== "mode-assist" && !isLocal()) startAutopilot();
        return;
      }
      if (action.startsWith("wiki-")) { if (memoryBookOpen && liveView()) wiki.handle(action, target); return; }
      if (action.startsWith("grill-") || action === "strategy-candidate-add") { grillController.handle(action, target); return; }
      if (action.startsWith("memory-") || action === "steward-add-rule" || action === "steward-dismiss-rule") { memoryBookController.handle(action, target); return; }
      switch (action) {
        case "discussion-later": dismissRisk(); enterChat(); toggle(); break;
        case "discussion-select": case "discussion-submit": {
          if (!discussion || !liveView() || isAnyBusy() || !currentDiscussion()) break;
          const select = action === "discussion-select", id = select ? target.getAttribute("data-discussion-id") : discussion.selected;
          const { card } = discussion, choice = card.options.find(o => o.id === id);
          if (!choice) break;
          if (select) { discussion.selected = choice.id; showCurrent(); break; }
          dismissRisk(); discussion = null; runAsk([tr("仅私聊探讨", "Discuss privately"), card.boundary, card.question, choice.label].join("\n"), false, true); break;
        }
        case "current-copy-draft": if (!discussion && vm?.draftPrompt && liveView()) void deps.copyText(plainDraftText(vm.draftPrompt)).then(() => deps.toast(tr("草稿已复制。", "Draft copied."))).catch(() => {}); break;
        case "current-rephrase-draft": if (!discussion && vm?.draftPrompt && liveView()) { deps.autopilot?.cancel(); void runRewriteBubble(plainDraftText(vm.draftPrompt)); } break;
        case "current-fill-draft": if (!discussion && vm && liveView()) { deps.autopilot?.cancel(); void fillDraft(vm.draftPrompt || vm.body, { fromHistory: true }); } break;
        case "quick-progress": deps.autopilot?.cancel(); void runAnalyzeUnified("director", { automatic: false, text: tr("看看现在的项目进度、最近的 Git 改动，还有什么没完成。", "Where does this project stand, what changed lately, what remains?"), source: "bubble" }); break;
        case "quick-check": deps.autopilot?.cancel(); void runAnalyzeUnified("verdict", { automatic: false, source: "bubble" }); break;
        case "quick-predict": deps.autopilot?.cancel(); void runAnalyzeUnified("predict_next", { automatic: false, source: "bubble" }); break;
        case "quick-translate": deps.autopilot?.cancel(); void runAnalyzeUnified("translate_question", { automatic: false, text: state.lastFinal?.text || undefined, source: "bubble" }); break;
        case "quick-advisor": { deps.autopilot?.cancel(); const q = askDraft.trim(); void runAdvisor({ automatic: false, ...(q ? { question: q } : {}) }); break; }
        case "toggle-supervise": { const next = state.threadState?.supervising !== true; if (!next) deps.autopilot?.cancel(); void deps.toggleSupervise(next).then(() => { syncMicroPill(); repaint(); }); break; }
        case "mode-assist": {
          const atEpoch = client.epoch(), intentAtStart = deps.superviseIntentVersion?.() ?? 0;
          void deps.setAutopilot(false).then(ok => {
            if (!ok || atEpoch !== client.epoch() || deps.isDisposed() || (deps.superviseIntentVersion?.() ?? 0) !== intentAtStart) return;
            if (state.threadState?.supervising !== true) return deps.toggleSupervise(true);
          }).then(() => { if (atEpoch === client.epoch() && !deps.isDisposed()) repaint(); }); break;
        }
        case "mode-autopilot": startAutopilot(); break;
        case "autopilot-stop": void deps.setAutopilot(false); break;
        case "toggle-autopilot": if (isAutopilotEffective()) void deps.setAutopilot(false); else startAutopilot(); break;
        case "toggle-memory-book": case "view-steward": { const opening = !memoryBookOpen; if (opening) wiki.openCards(); memoryBookOpen = opening || action === "view-steward";
          evidenceViewSeq += 1; state.evidencePreview = null; if (vm && vm.evidenceText !== null) vm = { ...vm, evidenceText: null }; repaint(); if (opening && client.needsFullRefresh?.()) void client.loadThread(); break; }
        case "view-chat": evidenceViewSeq += 1; enterChat(true); state.evidencePreview = null; if (vm && vm.evidenceText !== null) vm = { ...vm, evidenceText: null }; repaint(); break;
        case "chat-clear": enterChat(); void memoryActions.clearChatHistory(); break;
        case "steward-load-project-chat": void memoryActions.loadProjectChatHistory(); break;
        case "history-fill-draft": { const snap = liveTargetSnapshot(client, renderedScopeSig, state.chatTurns.length > 0), text = snap ? historyFillTextFromTarget(state.chatTurns, historyRenderSeq, target) : ""; if (!snap || !text) break; deps.autopilot?.cancel(); syncMicroPill(); void fillDraft(text, { fromHistory: true, target: snap }); break; }
        case "history-copy-draft": { const text = historyFillTextFromTarget(state.chatTurns, historyRenderSeq, target); if (text) void deps.copyText(text).then(() => deps.toast(tr("草稿已复制。", "Draft copied."))).catch(() => {}); break; }
        case "history-rephrase-draft": { const text = historyFillTextFromTarget(state.chatTurns, historyRenderSeq, target); if (text) { deps.autopilot?.cancel(); void runRewriteBubble(text); } break; }
        case "history-pick-option": case "followup-ask": { const prompt = action === "history-pick-option" ? optionPromptFromTarget(target) : followupPromptFromTarget(target); if (prompt) runAsk(prompt, false); break; }
        case "bot-skill-run": { if (isAnyBusy()) break;
          const intent = skillIntentFromTarget(target), prompt = botSkillPrompt(intent, tr, state.settings?.botSkills); if (prompt) { deps.autopilot?.cancel(); void runAnalyzeUnified("ask", { automatic: false, text: prompt, source: "bubble", intent }); } break; }
        case "strategy-mode-toggle": { if (!isLocal()) { liveView(); errorText = tr("远端会话只读：项目模式请在本机项目会话中修改。", "Remote sessions are read-only — change project mode in a local session."); if (!vm) vm = baseVm(tr("技术总监 · 随时汇报", "Director · ask me anything"), "ok"); showCurrent(); break; } if (!liveView() || isAnyBusy()) break; const snap = client.loadedScope(); const atEpoch = client.epoch(); const next = strategyModeNow() === "active" ? "stable" : "active"; void client.setProjectMode(next).then(() => repaint(), (e) => { if (snap && atEpoch === client.epoch() && isLiveTarget(client, snap)) failBubble(e); repaint(); }); break; }
        case "bubble-ask": deps.autopilot?.cancel(); runAsk(askDraft); break;
        case "open-armory": armoryOpen = !armoryOpen; repaint(); break;
        case "armory-close": armoryOpen = false; repaint(); break;
        case "armory-pick": { const cmd = target?.getAttribute?.("data-armory-command") ?? target?.dataset?.["armoryCommand"] ?? "", t = askDraft.trim(), first = t.split(/\s+/)[0] ?? "", suffix = t.startsWith("/") ? t.slice(first.length) : ""; armoryOpen = false; if (cmd) runAsk(cmd + suffix); else repaint(); break; }
        case "armory-nudge": { const intent = target?.getAttribute?.("data-armory-intent") ?? target?.dataset?.["armoryIntent"] ?? "", cmd = armoryCommandForIntent(intent); armoryOpen = false; if (cmd) runAsk(cmd); else repaint(); break; }
        case "bubble-rewrite": deps.autopilot?.cancel(); void runRewriteBubble(askDraft); break;
        case "bubble-cancel": opSeq += 1; manualBusy = false; autoBusyOp = null; activeAutoId = 0; loadingText = null; state.busyOp = null; barrier.start(); deps.syncMascot(); repaint(); break;
        case "bubble-handoff": void runBriefHandoff(); break;
        case "toggle-dock": docked = !docked; repaint(); break;
        case "starter-progress": case "starter-check": case "starter-next": { const t = starterAskText(action, tr); if (t) runAsk(t, false); break; }
        case "open-settings": deps.openSettings(); break;
        case "open-drawer": deps.openDrawer(); break;
        default: break;
      }
    },
    handleMenuAction(action: string): void {
      if (action === "menu-rewrite") {
        if (!deps.bubble()?.isVisible()) showMenuBubble();
        deps.toast(tr("在下面输入框里写大白话，点「帮我说清楚」。", "Type plainly below and tap Say it clearly."));
      } else if (action === "menu-analyze") void runAnalyzeUnified("verdict", { automatic: false });
      else if (action === "menu-ledger") deps.openDrawer();
      else if (action === "menu-mute") void deps.toggleMute().then(() => repaint());
      else if (action === "menu-settings") deps.openSettings();
    },
    handleQuickChange(target: HTMLElement): void {
      const setting = settingOf(target), checked = (target as HTMLInputElement).checked === true;
      const raw = (target as HTMLInputElement | HTMLSelectElement).value, value = typeof raw === "string" ? raw : "";
      if (setting === "livelyMotion") void client.saveSettings({ livelyMotion: checked }).then(() => repaint());
      else if (setting === "muted") void deps.toggleMute().then(() => repaint());
      else if (setting === "supervising") { if (!checked) deps.autopilot?.cancel(); void deps.toggleSupervise(checked).then(() => { syncMicroPill(); repaint(); }); }
      else if (setting === "modelOverride") { if (!liveView()) return; if (isOpBusy(true) || isConfigBusy()) { repaint(); return; } void client.setSessionModelOverride(value).then(() => repaint(), (e) => { failBubble(e); repaint(); }); repaint(); }
    },
  };
}
