// M8 autopilot: high-risk draft guard, safe composer send, and countdown controller.

import { executionTemplate, type createL2Permit } from "./l2-permit";
import { findMainComposerShell } from "./mascot-anchor";
import {
  collectComposerGuardState,
  evaluateFillGuards,
  inspectDocEmpty,
  safeFillComposer,
  type SafeFillOptions,
} from "./tiptap-fill";
import { companionErrorCode, type CompanionVerdict } from "./types";

const HIGH_RISK_RULES: readonly (readonly [RegExp, string])[] = [
  [/\brm\b(?=[^\n;&|]*(?:-[a-z]*r|--recursive))(?=[^\n;&|]*(?:-[a-z]*f|--force))/i, "包含危险删除命令 (rm -rf)"],
  [/\brm\s+[^\n;&|]*--no-preserve-root\b/i, "包含危险删除命令 (rm --no-preserve-root)"],
  [/\bgit\s+push\b|\bforce\s+push\b|--force\b|--hard\b|\bgit\s+reset\s+--hard\b/i, "包含高风险 Git 推送或重置"],
  [/\b(?:drop\s+table|delete\s+from|truncate\s+table)\b/i, "包含高风险数据库删除语句"],
  [/\bsudo\b/i, "包含提权命令 (sudo)"],
  [/\binstall\.sh\b/i, "包含安装脚本 (install.sh)"],
  [/(?:重启|杀掉)\s*t3/i, "包含重启或终止 T3 指令"],
  [/删除数据库|清空数据库|清空数据|删库|强制推送/, "包含删库或强制推送指令"],
  [/付款|转账|退款|打款|支付|提现/, "包含资金交易敏感词"],
  [/私钥|密码/, "包含私钥或密码敏感词"],
  [/\b(?:api[_-]key|access[_-]token|private[_-]key)\b/i, "包含敏感密钥字段名"],
  [/-----BEGIN\b/i, "包含私钥 BEGIN 标记行"],
];

export function detectHighRiskDraft(text: string): string | null {
  if (!text) return null;
  for (const [pattern, reason] of HIGH_RISK_RULES) {
    if (pattern.test(text)) return reason;
  }
  return null;
}

export function findMainSendButton(doc: Document | null | undefined, pathname?: string): HTMLButtonElement | null {
  const shell = findMainComposerShell(doc, pathname);
  if (!shell || typeof shell.querySelectorAll !== "function") return null;
  let candidates: Element[] = [];
  try {
    candidates = Array.from(shell.querySelectorAll('button[aria-label="发送消息"], button[aria-label="Send message"]'));
  } catch { candidates = []; }
  if (!candidates.length) {
    try { candidates = Array.from(shell.querySelectorAll("button")); } catch { candidates = []; }
  }
  let unique: HTMLButtonElement | null = null;
  for (const el of candidates) {
    const btn = el as HTMLButtonElement;
    const label = btn.getAttribute?.("aria-label") ?? "";
    if (label !== "发送消息" && label !== "Send message") continue;
    if (btn.disabled === true) continue;
    const disabledAttr = typeof btn.getAttribute === "function" ? btn.getAttribute("disabled") : null;
    if (disabledAttr !== null) continue;
    if (btn.getAttribute?.("aria-busy") === "true") continue;
    if (btn.hidden || btn.getAttribute?.("aria-disabled") === "true") continue;
    if (unique) return null;
    unique = btn;
  }
  return unique;
}

export interface SafeSendOptions extends SafeFillOptions {
  readonly waitMs?: number; readonly stepMs?: number; readonly pathname?: string;
  readonly delay?: (ms: number) => Promise<void>; readonly now?: () => number; readonly shouldAbort?: () => boolean;
}

export interface SafeSendResult {
  readonly sent: boolean; readonly filled: boolean; readonly reason?: string; readonly riskReason?: string;
}

export async function safeSendComposer(draft: string, opts: SafeSendOptions = {}): Promise<SafeSendResult> {
  const riskReason = detectHighRiskDraft(draft);
  if (riskReason) return { sent: false, filled: false, reason: "high_risk", riskReason };
  if (opts.shouldAbort?.()) return { sent: false, filled: false, reason: "aborted" };
  const fillRes = safeFillComposer(draft, opts);
  if (!fillRes.filled) return { sent: false, filled: false, reason: fillRes.reason ?? "editor_unavailable" };
  const waitMs = Math.max(0, opts.waitMs ?? 400);
  const stepMs = Math.max(1, opts.stepMs ?? 40);
  const now = opts.now ?? (() => Date.now());
  const delay = opts.delay ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  const doc = opts.document ?? (typeof document !== "undefined" ? document : null);
  const expected = draft;
  const start = now();
  const deadline = start + waitMs;
  const maxSteps = Math.max(1, Math.ceil(waitMs / stepMs) + 2);
  for (let i = 0; i < maxSteps; i += 1) {
    if (opts.shouldAbort?.()) return { sent: false, filled: true, reason: "aborted" };
    const collected = collectComposerGuardState(opts);
    if (!collected.editor) return { sent: false, filled: true, reason: "editor_unavailable" };
    const g = collected.guards;
    if (g.editable === false) return { sent: false, filled: true, reason: "editor_not_editable" };
    if (g.composing) return { sent: false, filled: true, reason: "composing" };
    if (g.hasAttachments) return { sent: false, filled: true, reason: "has_attachments" };
    if (g.hasQueuedTurn) return { sent: false, filled: true, reason: "has_queued_turn" };
    if (g.answeringQuestion) return { sent: false, filled: true, reason: "answering_question" };
    if (g.hasComposerAtom) return { sent: false, filled: true, reason: "composer_atom" };
    if (inspectDocEmpty(collected.editor.state.doc).text !== expected) {
      return { sent: false, filled: true, reason: "draft_changed" };
    }
    if (now() > deadline) break;
    const btn = findMainSendButton(doc, opts.pathname);
    if (btn) {
      if (opts.shouldAbort?.()) return { sent: false, filled: true, reason: "aborted" };
      try { btn.click(); return { sent: true, filled: true }; } catch { return { sent: false, filled: true, reason: "click_failed" }; }
    }
    const remain = deadline - now();
    if (remain <= 0) break;
    await delay(Math.min(stepMs, remain));
  }
  return { sent: false, filled: true, reason: "send_button_unavailable" };
}

export interface AutopilotState {
  readonly active: boolean; readonly remainingSecs: number; readonly draft: string | null;
  readonly round: number; readonly maxRounds: number; readonly pausedReason: string | null;
}

export interface AutopilotEvalInput {
  readonly supervising: boolean; readonly l2AutoSendExperimental: boolean; readonly muted: boolean;
  readonly isRemote: boolean; readonly verdict: CompanionVerdict; readonly draft: string | null | undefined;
  readonly rounds: number; readonly maxRounds: number;
  readonly decisionKind?: string | null;
  readonly protocolVersion?: number | null; readonly schemaVersion: unknown;
  readonly sourceSequence?: number; readonly authGeneration?: number;
  readonly executionIntent?: string | null;
  readonly executionDraft?: unknown;
  readonly draftSource?: string;
}

export interface AutopilotEvalResult { readonly scheduled: boolean; readonly pausedReason: string | null; }

export interface AutopilotDeps {
  readonly permit?: ReturnType<typeof createL2Permit>;
  readonly document?: Document | null; readonly isDisposed?: () => boolean; readonly epoch?: () => number;
  readonly scopeKey?: () => string | null;
  readonly stillActive?: () => boolean; readonly countdownSecs?: number; readonly countdownSeconds?: number;
  readonly later?: (fn: () => void, delay: number) => ReturnType<typeof setTimeout>;
  readonly cancelTimer?: (tid: ReturnType<typeof setTimeout>) => void;
  readonly fillOptions?: () => SafeSendOptions;
  readonly safeSend?: (draft: string, opts?: SafeSendOptions) => Promise<SafeSendResult>;
  readonly onStateChange?: (state: AutopilotState) => void;
  readonly onSent?: (info: { readonly draft: string; readonly round: number; readonly maxRounds: number }) => void;
  readonly onStallEscalate?: () => void;
}

export interface AutopilotController {
  getState(): AutopilotState;
  isPending(): boolean;
  snapshot(): AutopilotState;
  evaluateAndSchedule(input: AutopilotEvalInput): AutopilotEvalResult;
  revalidate(): void; cancel(reason?: string): void;
  hardStop(reason?: string): void;
  clearHardStop(): void;
  isHardStopped(): boolean;
  reset(): void;
  dispose(): void;
}

export function createAutopilotController(deps: AutopilotDeps = {}): AutopilotController {
  const later = deps.later ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const cancelTimer = deps.cancelTimer ?? ((tid: ReturnType<typeof setTimeout>) => clearTimeout(tid));
  const sendFn = deps.safeSend ?? safeSendComposer;
  let disposed = false;
  let hardStopped = false;
  let sending = false, validatePending: (() => boolean) | null = null;
  let token = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const listeners: Array<() => void> = [];
  let consecutiveMissing = 0;
  let state: AutopilotState = { active: false, remainingSecs: 0, draft: null, round: 0, maxRounds: 5, pausedReason: null };

  const isDisposed = (): boolean => disposed || deps.isDisposed?.() === true;
  const getState = (): AutopilotState => ({ ...state });
  const isPending = (): boolean => state.active || sending;
  const emit = (): void => { if (!isDisposed()) deps.onStateChange?.(getState()); };
  const clearListeners = (): void => { for (const off of listeners.splice(0)) { try { off(); } catch { /* detached */ } } };
  const clearPending = (): void => {
    sending = false; validatePending = null;
    if (timer !== null) { cancelTimer(timer); timer = null; }
    clearListeners();
  };
  const pauseWith = (reason: string): AutopilotEvalResult => {
    clearPending();
    state = { ...state, active: false, remainingSecs: 0, pausedReason: reason };
    emit();
    return { scheduled: false, pausedReason: reason };
  };
  const cancel = (reason?: string): void => {
    token += 1;
    const wasPending = isPending();
    clearPending();
    if (!wasPending && reason === undefined) return;
    state = { ...state, active: false, remainingSecs: 0, pausedReason: reason ?? null };
    emit();
  };
  const hardStop = (reason = "已手动暂停托管，保留监工。"): void => {
    hardStopped = true;
    token += 1;
    clearPending();
    state = { ...state, active: false, remainingSecs: 0, pausedReason: reason };
    emit();
  };
  const clearHardStop = (): void => { hardStopped = false; };
  const isHardStopped = (): boolean => hardStopped;
  const attachUserListeners = (doc: Document | null): void => {
    clearListeners();
    if (!doc) return;
    const onVisibilityChange = (): void => {
      if (doc.hidden === true) cancel("页面切到后台，自动托管已暂停。");
    };
    doc.addEventListener?.("visibilitychange", onVisibilityChange);
    listeners.push(() => doc.removeEventListener?.("visibilitychange", onVisibilityChange));
    const shell = findMainComposerShell(doc);
    const editorEl = shell?.querySelector?.('[data-testid="composer-editor"]') ?? null;
    const targets = [shell, editorEl].filter((el, idx, arr): el is Element => Boolean(el) && arr.indexOf(el) === idx);
    const onUserInput = (): void => { cancel("检测到你正在输入，自动托管已暂停。"); };
    for (const target of targets) {
      if (typeof target.addEventListener !== "function") continue;
      for (const ev of ["keydown", "input", "compositionstart"] as const) {
        target.addEventListener(ev, onUserInput, true);
        listeners.push(() => target.removeEventListener(ev, onUserInput, true));
      }
    }
  };
  const evaluateAndSchedule = (input: AutopilotEvalInput): AutopilotEvalResult => {
    if (isDisposed() || sending || deps.permit?.authorizationChanged?.(input)) return { scheduled: false, pausedReason: null };
    if (input.verdict !== "missing_items") consecutiveMissing = 0;
    if (hardStopped) return pauseWith(state.pausedReason ?? "已手动暂停托管，保留监工。");
    if (!input.supervising || !input.l2AutoSendExperimental || input.muted) return { scheduled: false, pausedReason: null };
    clearPending();
    token += 1;
    if (input.isRemote) return pauseWith("自动托管仅支持本机项目会话，远端会话请使用非托管预测。");
    const startedScope = deps.scopeKey ? deps.scopeKey() : undefined;
    if (deps.scopeKey && startedScope === null) {
      token += 1;
      return pauseWith("自动托管仅支持本机项目会话，远端会话请使用非托管预测。");
    }
    const trimmed = executionTemplate(input.executionIntent);
    if (input.decisionKind === "ready_to_close") return pauseWith("已全部完成，托管已结束。");
    if (input.decisionKind === "ask_decision") return pauseWith("主 AI 正在等你拍板，自动托管已暂停。");
    if (input.verdict === "waiting_user") return pauseWith("主 AI 正在等你回答，自动托管已暂停。");
    if (input.verdict === "insufficient_evidence") return pauseWith("证据不足，自动托管已暂停，请人工确认。");
    if (!input.draft?.trim() || !trimmed) return pauseWith("没有可自动发送的草稿，自动托管已暂停。");
    if (typeof input.executionDraft !== "string" || !input.executionDraft || input.executionDraft !== trimmed) return pauseWith("服务端执行草稿不一致，与白名单模板不匹配，已拒绝自动发送。");
    if (input.rounds >= input.maxRounds) return pauseWith(`已达最大托管轮次（${input.maxRounds} 轮），自动托管已暂停。`);
    const doc = deps.document ?? (typeof document !== "undefined" ? document : null);
    if (doc?.hidden === true) return pauseWith("页面在后台，自动托管已暂停。");
    if (input.protocolVersion !== 3 || input.schemaVersion !== 3) return pauseWith("协议版本未就绪（需要 V3），自动托管已暂停。");
    if (input.draftSource === "suggested_reply" || input.draftSource === "primary_action") return pauseWith("建议回复仅供人工采纳，自动托管已暂停。");
    const permit = deps.permit;
    if (!permit?.valid(input) || deps.stillActive?.() === false) return pauseWith("当前会话未满足发送条件，自动托管已暂停。");
    if (input.verdict === "missing_items") {
      consecutiveMissing += 1;
      if (consecutiveMissing >= 2) {
        const res = pauseWith("连续 2 轮仍有遗漏，自动托管已暂停并升级外援梳理。");
        deps.onStallEscalate?.();
        return res;
      }
    }
    const risk = detectHighRiskDraft(input.draft);
    if (risk) return pauseWith(`命中高风险拦截（${risk}），已暂停自动发送，保留手工卡片。`);
    const fillOpts: SafeSendOptions = { document: doc, ...deps.fillOptions?.() };
    const collected = collectComposerGuardState(fillOpts);
    if (!collected.editor || !evaluateFillGuards(collected.guards).ok) return pauseWith("输入框当前不空闲，自动托管已暂停。");
    const totalSecs = Math.max(0, Math.round(deps.countdownSecs ?? deps.countdownSeconds ?? 3));
    const atEpoch = deps.epoch?.() ?? 0;
    const myToken = token;
    const nextRound = input.rounds + 1;
    state = { active: true, remainingSecs: totalSecs, draft: trimmed, round: nextRound, maxRounds: input.maxRounds, pausedReason: null };
    attachUserListeners(doc);
    emit();
    let ownedId: string | undefined;
    const stillValid = (): boolean =>
      !isDisposed() && !hardStopped && myToken === token && doc?.hidden !== true
      && (deps.epoch ? deps.epoch() === atEpoch : true)
      && (deps.scopeKey ? deps.scopeKey() === startedScope : true)
      && (deps.stillActive ? deps.stillActive() : true)
      && input.schemaVersion === 3 && permit.valid(input, ownedId);
    validatePending = stillValid;
    const tick = (): void => {
      timer = null;
      if (!stillValid() || !state.active) {
        clearPending();
        if (state.active) { state = { ...state, active: false, remainingSecs: 0 }; emit(); }
        return;
      }
      const rem = state.remainingSecs - 1;
      if (rem > 0) { state = { ...state, remainingSecs: rem }; emit(); timer = later(tick, 1000); return; }
      if (!stillValid()) { clearPending(); state = { ...state, active: false, remainingSecs: 0 }; emit(); return; }
      state = { ...state, active: false, remainingSecs: 0 };
      const sendOpts: SafeSendOptions = { document: doc, ...deps.fillOptions?.(), shouldAbort: () => !stillValid() };
      sending = true;
      const finishSend = (res: SafeSendResult): void => {
        if (myToken !== token) return;
        clearPending();
        if (isDisposed() || (deps.epoch && deps.epoch() !== atEpoch) || (deps.scopeKey && deps.scopeKey() !== startedScope)) return;
        if (res.sent) {
          state = { ...state, active: false, remainingSecs: 0, draft: null, pausedReason: null };
          emit();
          deps.onSent?.({ draft: trimmed, round: nextRound, maxRounds: input.maxRounds });
        } else {
          const reason = res.riskReason ? `命中高风险拦截（${res.riskReason}），已暂停自动发送。` : `自动发送未执行（${res.reason ?? "unknown"}），已暂停托管。`;
          state = { ...state, active: false, remainingSecs: 0, pausedReason: reason };
          emit();
        }
      };
      const sendOnce = async (): Promise<SafeSendResult> => {
        const attempt = await permit.claim(input, stillValid);
        ownedId = attempt.attemptId;
        let result: SafeSendResult = { sent: false, filled: false, reason: "aborted" };
        try {
          if (stillValid()) {
            clearListeners();
            result = await sendFn(trimmed, sendOpts);
          }
        } finally {
          await permit.report(attempt, result.sent);
        }
        return result;
      };
      void sendOnce().then(result => {
        if (!result.sent && myToken === token) hardStopped = true;
        finishSend(result);
      }, (error) => {
        if (!ownedId && ["STALE_CANDIDATE", "INVALID_PARAMS"].includes(companionErrorCode(error))) {
          if (myToken === token) { consecutiveMissing = 0; cancel(); }
          return;
        }
        if (myToken === token) hardStopped = true;
        finishSend({ sent: false, filled: false, reason: "permit_failed" });
      });
    };
    timer = later(tick, totalSecs > 0 ? 1000 : 0);
    return { scheduled: true, pausedReason: null };
  };
  return {
    revalidate(): void { if (validatePending && !validatePending()) cancel("会话状态已改变，自动托管已暂停。"); },
    getState, isPending, snapshot: getState, evaluateAndSchedule, cancel, hardStop, clearHardStop, isHardStopped,
    reset(): void { hardStopped = false; token += 1; clearPending(); consecutiveMissing = 0; state = { active: false, remainingSecs: 0, draft: null, round: 0, maxRounds: 5, pausedReason: null }; emit(); },
    dispose(): void { disposed = true; token += 1; clearPending(); state = { ...state, active: false, remainingSecs: 0 }; },
  };
}
