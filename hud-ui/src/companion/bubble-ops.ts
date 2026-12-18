// Pure bubble helpers: fill-block labels, error mapping, micro-pill derivation.

import type { FillBlockReason } from "./tiptap-fill";
import type { CompanionFinal } from "./types";
import type { CompanionViewState } from "./companion-client";
import { narrowAdvisorSettings, type CompanionAdvisorHint, type CompanionDecisionKind } from "./handoff-types";
import type { MascotMicroPill } from "./mascot-anchor";
import { splitDualDraft } from "./chat-history";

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

/** Known gateway codes become fixed plain language — raw error text never leaks. */
export function plainErrorText(code: string, tr: (zh: string, en: string) => string): string {
  switch (code) {
    case "REDACTION_BLOCKED": return tr("这句里有敏感信息，我先拦下来了，换个说法再问我。", "That contains sensitive info — blocked. Please rephrase.");
    case "ADVISOR_NEEDS_INTERACTION": return tr("外援那边需要你先点一下确认，弄好后我再请它。", "The advisor needs your confirmation first.");
    case "DEADLINE_EXCEEDED": return tr("小助手思考超时了，我没自动重试，稍后再试。", "Companion timed out — not retrying automatically.");
    case "COMPANION_UNAVAILABLE": return tr("小助手暂时连不上，我没发出去任何东西，稍等再试。", "Companion is unreachable — nothing was sent.");
    case "BUSY": return tr("我正在处理上一件事，等一下再试。", "Still working on the previous request.");
    case "CANCELLED": return tr("已取消。", "Cancelled.");
    case "INVALID_PARAMS": return tr("这次没带对上下文，我先停在这里，没乱发。", "Missing context — stopped without sending.");
    case "COMPANION_SCOPE_INCOMPLETE":
    case "PROJECT_MISMATCH": return tr("当前会话还没对齐，我先不发请求。", "Session scope not ready — no request sent.");
    default: return tr("小助手出了点问题，我先停在这里。", "Something went wrong — stopping here.");
  }
}

export interface MicroPillSnapshot {
  readonly busyOp: string | null; readonly verdict: CompanionFinal["verdict"] | null;
  readonly decisionKind?: CompanionDecisionKind | null;
  readonly supervising: boolean; readonly muted: boolean;
  readonly hint: CompanionAdvisorHint | null; readonly adviceFresh: boolean;
  readonly autopilotSecs?: number; readonly autopilotEnabled?: boolean;
}

export function deriveMicroPill(s: MicroPillSnapshot): MascotMicroPill | null {
  if ((s.autopilotSecs ?? 0) > 0) return { text: `⚡ ${s.autopilotSecs}s`, tone: "warn" };
  const dk = s.decisionKind ?? null;
  if (s.verdict === "waiting_user" || dk === "ask_decision") return { text: "?", tone: "ask" };
  if (
    s.verdict === "missing_items" || s.verdict === "insufficient_evidence" ||
    dk === "fix_gap" || dk === "verify_risk" || dk === "correct_drift"
  ) {
    return { text: "!", tone: "warn" };
  }
  if (s.adviceFresh || (s.hint?.available && s.hint.triggerReason)) return { text: "!", tone: "warn" };
  return null;
}

export function draftLabel(draft: string): string {
  const { plain, tech } = splitDualDraft(draft);
  const base = plain || tech || draft.trim();
  return base.length > 24 ? `一键填入：${base.slice(0, 24)}…` : `一键填入：${base}`;
}

export function settingOf(target: HTMLElement): string {
  return target.dataset?.["bubbleSetting"] ?? target.getAttribute?.("data-bubble-setting") ?? "";
}

export const EFFORT_OPTIONS: readonly (readonly [string, string])[] = [
  ["low", "low"], ["medium", "medium"], ["high", "high"], ["xhigh", "xhigh"], ["max", "max"],
];

export const STARTER_PILLS: readonly (readonly [string, string])[] = [
  ["starter-progress", "✦ 团队现在忙到哪一步了？有没有跑偏"],
  ["starter-check", "☰ 帮我核对一下：刚才有没有漏掉什么"],
  ["starter-next", "↺ 盘点项目进度，给我下一步建议"],
];

export function starterAskText(action: string, tr: (zh: string, en: string) => string): string | null {
  switch (action) {
    case "starter-progress":
      return tr("团队现在忙到哪一步了？有没有跑偏", "What is the main session doing right now? Is it off track?");
    case "starter-check":
      return tr("帮我核对一下：刚才有没有漏掉什么", "Check for gaps: review current goals, completed items, and omissions, and tell me what is still missing.");
    case "starter-next":
      return tr("盘点项目进度，给我下一步建议", "Scan project progress and help me figure out what to do next.");
    default:
      return null;
  }
}

export function advisorGate(state: CompanionViewState, local: boolean, tr: (zh: string, en: string) => string): { readonly disabled: boolean; readonly text: string | null } {
  const adv = state.settings ? narrowAdvisorSettings(state.settings.advisor) : null;
  if (!local) return { disabled: true, text: tr("外援仅本机可用，远端会话不能调用本机外援。", "Advisor is local-only.") };
  if (adv && !adv.enabled) return { disabled: true, text: tr("外援还没开启，去快捷设置里打开。", "Advisor is off — enable it in quick settings.") };
  if (state.advisorStatus && !state.advisorStatus.available) return { disabled: true, text: tr("外援程序未就绪。", "Advisor program unavailable.") };
  return { disabled: false, text: null };
}
export function advisorCounts(state: CompanionViewState): string | null {
  const hint = state.threadState?.advisorHint;
  const adv = state.settings?.advisor;
  if (!hint || !adv) return null;
  return `本会话 ${hint.threadTurns}/${adv.turnsHygieneThreshold} 轮 · 项目 ${hint.projectTurns}/${adv.projectTurnsThreshold} 轮 · 已用 ${hint.autoRunsUsed}/${hint.maxAutoPerThread || adv.maxAutoPerThread} 次`;
}
