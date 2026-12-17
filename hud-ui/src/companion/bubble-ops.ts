// Pure bubble helpers: fill-block labels, error mapping, micro-pill derivation.

import type { FillBlockReason } from "./tiptap-fill";
import type { CompanionFinal } from "./types";
import type { CompanionAdvisorHint } from "./handoff-types";
import type { MascotMicroPill } from "./mascot-anchor";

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
  readonly supervising: boolean; readonly muted: boolean;
  readonly hint: CompanionAdvisorHint | null; readonly adviceFresh: boolean;
  readonly autopilotSecs?: number; readonly autopilotEnabled?: boolean;
}

export function deriveMicroPill(s: MicroPillSnapshot): MascotMicroPill {
  if ((s.autopilotSecs ?? 0) > 0) return { text: `⚡ ${s.autopilotSecs}s 自动发`, tone: "warn" };
  if (s.busyOp === "advisor") return { text: "🧠 外援分析中…", tone: "advisor" };
  if (s.busyOp === "ask") return { text: "思考中…", tone: "checking" };
  if (s.busyOp === "analyze" || s.busyOp === "rewrite" || s.busyOp === "brief" || s.busyOp === "brief-refresh") {
    return { text: "核对中…", tone: "checking" };
  }
  if (s.adviceFresh || (s.hint?.available && s.hint.triggerReason)) return { text: "🧠 外援建议", tone: "advisor" };
  switch (s.verdict) {
    case "missing_items": return { text: "! 有漏项", tone: "warn" };
    case "insufficient_evidence": return { text: "! 证据不足", tone: "warn" };
    case "waiting_user": return { text: "? 帮选方案", tone: "ask" };
    case "complete": return { text: "✓ 达标", tone: "ok" };
    default: break;
  }
  if (s.supervising && !s.muted) return s.autopilotEnabled ? { text: "⚡ 托管监工中", tone: "ok" } : { text: "● 监工中", tone: "idle" };
  return { text: "小助手", tone: "idle" };
}

export function draftLabel(draft: string): string {
  const t = draft.trim();
  return t.length > 24 ? `一键填入：${t.slice(0, 24)}…` : `一键填入：${t}`;
}

export function settingOf(target: HTMLElement): string {
  return target.dataset?.["bubbleSetting"] ?? target.getAttribute?.("data-bubble-setting") ?? "";
}

export const EFFORT_OPTIONS: readonly (readonly [string, string])[] = [
  ["low", "low"], ["medium", "medium"], ["high", "high"], ["xhigh", "xhigh"], ["max", "max"],
];
