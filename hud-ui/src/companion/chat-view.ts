// Pure chat-view markup & bubble helper functions. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { BubbleEscHelpers, BubbleViewModel } from "./bubble-render";
import type { AutopilotState } from "./autopilot";
import type { FillBlockReason } from "./tiptap-fill";
import type { CompanionViewState } from "./companion-client";
import {
  humanizeAdvisorTrigger, narrowAdvisorSettings, isRecord,
  type CompanionAdvisorAdvice, type CompanionAdvisorHint, type CompanionBrief,
  type CompanionDecisionKind, type CompanionFinal, type CompanionThreadState,
} from "./types";
import type { MascotMicroPill } from "./mascot-anchor";
import { extractProseOptions, plainDraftText, type CompanionChatTurn } from "./chat-history";
import { isBotSkillDisabled, QUICK_BOT_ACTIONS } from "./armory-menu";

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
    case "CLI_NOT_FOUND": return tr("本机未安装当前选中的底座 CLI，请点右上角 ⚙ 设置切换已安装的底座（Muse Code / Claude Code / Codex）。", "The selected backend CLI is not installed on this machine. Open ⚙ Settings to switch to an installed backend (Muse Code / Claude Code / Codex).");
    case "BUSY": return tr("我正在处理上一件事，等一下再试。", "Still working on the previous request.");
    case "CANCELLED": return tr("已取消。", "Cancelled.");
    case "INVALID_PARAMS": return tr("这次没带对上下文，我先停在这里，没乱发。", "Missing context — stopped without sending.");
    case "COMPANION_SCOPE_INCOMPLETE":
    case "PROJECT_MISMATCH": return tr("当前会话还没对齐，我先不发请求。", "Session scope not ready — no request sent.");
    case "REVISION_CONFLICT": return tr("项目记忆刚被更新过，我已刷新到最新版，草稿还留着，请再点一次。", "Project memory just changed — refreshed to the latest. Your draft is kept; please try again.");
    case "SIZE_LIMIT_EXCEEDED": return tr("项目战略卡太满了，这条没存下，我没有丢掉任何一条旧记录。", "The strategy card is full — this entry was not saved and nothing old was dropped.");
    case "PROTOCOL_RETIRED": return tr("小助手前后端版本不对齐，这次没发出去任何东西，刷新或更新后再试。", "Companion client and backend versions do not match — nothing was sent. Reload or update and try again.");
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
  if (
    s.verdict === "missing_items" || s.verdict === "insufficient_evidence" ||
    dk === "fix_gap" || dk === "verify_risk" || dk === "correct_drift"
  ) {
    return { text: "!", tone: "warn" };
  }
  if (s.adviceFresh) return { text: "!", tone: "warn" };
  return null;
}

export function draftLabel(draft: string): string {
  const base = plainDraftText(draft);
  if (!base) return "";
  return base.length > 24 ? `一键填入：${base.slice(0, 24)}…` : `一键填入：${base}`;
}

export function settingOf(target: HTMLElement): string {
  return target.dataset?.["bubbleSetting"] ?? target.getAttribute?.("data-bubble-setting") ?? "";
}

export function starterAskText(action: string, tr: (zh: string, en: string) => string): string | null {
  switch (action) {
    case "starter-progress":
      return tr("团队现在忙到哪一步了？有没有跑偏", "What is the main session doing right now? Is it off track?");
    case "starter-scout":
      return tr("/scout 帮我自动去 GitHub 查找比对更先进、可吸收的开源技术方案", "/scout Search GitHub for better open-source solutions to compare and adopt");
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

export function bubblePresentation(vm: BubbleViewModel, state: CompanionViewState, ap: AutopilotState | null,
  local: boolean, autopilotEnabled: boolean, adviceFresh: boolean, tr: BubbleEscHelpers["tr"]): BubbleViewModel {
  const { settings, threadState, lastFinal } = state;
  const active = ap?.active && ap.remainingSecs > 0;
  const gate = advisorGate(state, local, tr);
  const maxRounds = settings?.supervision.maxRounds ?? 5;
  return {
    ...vm, ...modelCapsule(state), botSkills: settings?.botSkills,
    ...(active && ap.draft ? { draftPrompt: ap.draft, isHandoff: false } : {}),
    skinLabel: settings?.skin === "claude-pixel" ? tr("换 Muse 团子", "Switch to Muse") : tr("换 Claude 小橘人", "Switch to Claude"),
    livelyMotion: settings?.livelyMotion ?? true, muted: threadState?.muted === true,
    supervising: threadState?.supervising === true, autopilotEnabled,
    autopilotSecs: active ? ap.remainingSecs : 0, autopilotRound: ap?.round ?? 0, autopilotMaxRounds: ap?.maxRounds ?? maxRounds,
    rounds: threadState?.rounds ?? 0, maxRounds, showDraftPreview: vm.showDraftPreview || Boolean(active),
    statusText: vm.statusText ?? ap?.pausedReason ?? null,
    advisorEnabled: settings?.advisor.enabled ?? true, advisorDisabled: gate.disabled, advisorDisabledText: gate.text,
    advisorBusy: state.busyOp === "advisor", ctoMode: threadState?.ctoMode ?? state.brief?.ctoMode ?? "milestone", remoteMode: !local,
    memoryAttention: adviceFresh || lastFinal?.verdict === "missing_items" || lastFinal?.verdict === "waiting_user" ||
      ["ask_decision", "fix_gap", "verify_risk", "correct_drift"].includes(lastFinal?.decision_kind ?? ""),
  };
}

export function compactModelLabel(id: string): string {
  return id.replace(/^.*\//, "").replace(/^muse-/, "").replace(/\[(?:1m|200k)\]$/i, "");
}

export function optionsHtml(
  pairs: readonly (readonly [string, string])[] | undefined,
  current: string | undefined,
  esc: BubbleEscHelpers["esc"],
): string {
  return (pairs ?? []).map(([v, label]) => `<option value="${esc(v)}"${v === current ? " selected" : ""}>${esc(label)}</option>`).join("");
}

export function renderChatTopBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
  const hasAlert = Boolean(vm.adviceCount && vm.adviceCount > 0) || vm.memoryAttention === true;
  const navItems: readonly (readonly [string, string, string])[] = [
    ["chat", "侧聊", "Chat"], ["arch", "架构", "Arch"], ["reqs", "功能", "Features"],
    ["rules", "边界", "Rules"], ["changes", "改动", "Changes"], ["memory", "记忆", "Memory"],
  ];
  const navHtml = navItems.map(([key, zh, en]) => {
    const on = page === key;
    const alertCls = key === "chat" && hasAlert ? " has-alert" : "";
    return `<button type="button" class="t3-comp-nav-btn${on ? " on" : ""}${alertCls}" role="tab" tabindex="${on ? "0" : "-1"}" data-bubble-action="nav-page" data-page="${esc(key)}" aria-selected="${esc(String(on))}">${esc(tr(zh, en))}</button>`;
  }).join("");
  const liveLabel = vm.remoteMode === true ? tr("只读旁听", "Read-only") : tr("旁听中", "Listening");
  const setOn = page === "settings";
  const curForm = vm.layoutForm ?? "single";
  const formSeg = `<div class="t3-comp-form-seg" role="group" aria-label="${esc(tr("展示形式", "Layout form"))}">` +
    ([["suggest", "框", "Box", "轻量建议框", "Compact advice box"], ["single", "单", "1C", "单栏工作台（默认）", "Single-column workbench"], ["dual", "双", "2C", "双栏工作台", "Dual-column workbench"]] as const).map(([k, zh, en, tzh, ten]) =>
      `<button type="button" class="t3-comp-form-btn${curForm === k ? " on" : ""}" data-bubble-action="layout-form" data-form="${k}" aria-pressed="${esc(String(curForm === k))}" title="${esc(tr(tzh, ten))}">${esc(tr(zh, en))}</button>`).join("") +
    `</div>`;
  return `<header class="t3-comp-topbar">` +
    `<span class="t3-comp-suggest-title">${esc(tr("建议框", "Advice"))}</span>` +
    `<nav class="t3-comp-nav" role="tablist" aria-label="${esc(tr("工作台页面", "Studio pages"))}">${navHtml}</nav>` +
    `<div class="t3-comp-top-right">` +
    `<span class="t3-comp-live-chip"><span class="t3-comp-live-dot" aria-hidden="true"></span>${esc(liveLabel)}</span>` +
    formSeg +
    `<button type="button" class="t3-comp-icon-btn${setOn ? " on" : ""}" data-bubble-action="nav-page" data-page="settings" title="${esc(tr("设置（底座与模型）", "Settings (provider & model)"))}" aria-label="${esc(tr("设置", "Settings"))}" aria-pressed="${esc(String(setOn))}">⚙</button>` +
    `<button type="button" class="t3-comp-icon-btn" data-bubble-action="close" title="${esc(tr("收起", "Close"))}" aria-label="${esc(tr("收起", "Close"))}">×</button>` +
    `</div></header>`;
}

export const SPLIT_VIZ_CSS: string = [
  `.t3-comp-topbar-inner{display:flex;flex-direction:column;min-width:0}`,
  `.t3-comp-single-tabs{display:none;flex:none;align-items:center;gap:4px;padding:6px 10px;border-bottom:1px solid var(--t3-comp-border);background:var(--t3-comp-bg)}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open) .t3-comp-single-tabs,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open) .t3-comp-single-tabs{display:flex}`,
  `.t3-comp-bubble.is-form-dual .t3-comp-single-tabs,.t3-comp-bubble.is-form-suggest .t3-comp-single-tabs,.t3-comp-bubble.is-board-open .t3-comp-single-tabs{display:none}`,
  `.t3-comp-stab{flex:1 1 0;min-width:0;height:28px;border:1px solid transparent;border-radius:999px;background:rgba(127,127,127,.07);color:var(--t3-comp-secondary);font:600 12px/1 inherit;display:inline-flex;align-items:center;justify-content:center;padding:0 10px;cursor:pointer;white-space:nowrap;transition:background .14s ease,color .14s ease,border-color .14s ease,box-shadow .14s ease}`,
  `.t3-comp-stab:hover{color:var(--t3-comp-ink);background:rgba(127,127,127,.12)}`,
  `.t3-comp-stab.on{background:var(--t3-comp-bg);color:var(--t3-comp-ink);border-color:var(--t3-comp-border);box-shadow:0 1px 3px rgba(15,23,42,.09)}`,
  `.t3-comp-stab[data-bubble-action="view-advice"].is-calm::after{content:"";width:6px;height:6px;margin-left:6px;border-radius:999px;background:#16a34a;flex:none}`,
  `.t3-comp-stab[data-bubble-action="view-advice"][data-advice-count]::after{content:attr(data-advice-count);min-width:16px;height:16px;margin-left:6px;padding:0 5px;border-radius:999px;background:#d97706;color:#fff;font-size:10px;font-weight:700;line-height:16px;text-align:center;flex:none}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-pane-tray,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-pane-tray{order:0;flex:1 1 0;height:auto;max-height:none;border-bottom:0;overflow:hidden}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-pane-tray .t3-comp-subhead,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-pane-tray .t3-comp-subhead{height:auto;padding:10px 16px 6px}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-tray-body,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-tray-body{display:flex}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-tray-calm-inline,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-tray-calm-inline,.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-tray-toggle,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-tray-toggle{display:none}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-pane-chat,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-pane-chat{display:none}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-pane-tray,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-pane-tray{display:none}`,
  `.t3-comp-tray-to-chat{display:none;align-items:center;justify-content:space-between;gap:8px;margin-top:auto;padding:10px 12px;border:1px solid var(--t3-comp-border);border-radius:12px;background:rgba(127,127,127,.045);font-size:12px;color:var(--t3-comp-secondary)}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-advice .t3-comp-tray-to-chat,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-advice .t3-comp-tray-to-chat{display:flex}`,
  `.t3-comp-subhead-acts{display:inline-flex;align-items:center;gap:6px;flex:none}`,
  `.t3-comp-chat-advice-link{display:none;align-items:center;border:1px solid rgba(217,119,6,.32);border-radius:999px;padding:2px 8px;background:rgba(217,119,6,.1);color:#b45309;font:600 11px/1.4 inherit;cursor:pointer;white-space:nowrap}`,
  `.t3-comp-chat-advice-link:hover{background:rgba(217,119,6,.18)}`,
  `.t3-comp-bubble.is-form-single:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-chat-advice-link,.t3-comp-bubble.is-right-dock.is-stacked:not(.is-board-open).is-single-chat:not(.is-tray-calm):not(.is-tray-expanded) .t3-comp-chat-advice-link{display:inline-flex}`,
  `.t3-comp-bubble.is-form-dual .t3-comp-pane-tray{background:rgba(15,23,42,.028)}.t3-comp-bubble.is-form-dual .t3-comp-pane-chat{border-right:1px solid var(--t3-comp-border);background:var(--t3-comp-bg)}.t3-comp-bubble.is-form-dual .t3-comp-tray-card{box-shadow:0 2px 10px rgba(15,23,42,.05)}`,
  `.t3-comp-pane-tray .t3-comp-draft-strip{border:1px solid rgba(37,99,235,.18);border-left:3px solid #2563eb;border-radius:12px;padding:10px 12px;background:rgba(37,99,235,.04)}.t3-comp-pane-tray .t3-comp-draft-card-head{gap:8px;margin-bottom:6px}.t3-comp-pane-tray .t3-comp-draft-card-actions{gap:5px}`,
  `.t3-comp-md-h.is-progress,.t3-comp-md-h.is-risk,.t3-comp-md-h.is-decide{display:flex;align-items:center;gap:6px;padding:2px 0 2px 8px;border-left:3px solid currentColor;border-radius:2px}.t3-comp-md-h.is-progress{color:#15803d;border-left-color:#16a34a}.t3-comp-md-h.is-risk{color:#b45309;border-left-color:#d97706}.t3-comp-md-h.is-decide{color:#1d4ed8;border-left-color:#2563eb}`,
  `.t3-comp-md-sub{display:flex;align-items:baseline;gap:7px;padding:6px 10px;border:1px solid var(--t3-comp-border);border-radius:10px;background:rgba(127,127,127,.045)}.t3-comp-md-num{display:inline-flex;align-items:center;justify-content:center;min-width:20px;height:19px;padding:0 5px;margin-right:0;border-radius:6px;background:rgba(37,99,235,.11);color:#1d4ed8;font-size:11px;font-weight:700;flex:none}`,
  `.t3-comp-md-ul{list-style:none;padding-left:0;display:flex;flex-direction:column;gap:4px}.t3-comp-md-ul li{position:relative;padding-left:14px}.t3-comp-md-ul li::before{content:"";position:absolute;left:2px;top:.62em;width:5px;height:5px;border-radius:50%;background:#3b82f6}`,
  `.t3-comp-fmt-fold{margin:10px 0 4px;border:1px solid rgba(217,119,6,.26);border-left:3px solid #d97706;border-radius:12px;background:rgba(245,158,11,.06);overflow:hidden}.t3-comp-fmt-fold-sum{list-style:none;display:flex;align-items:center;justify-content:space-between;gap:8px;padding:8px 11px;font-size:12px;font-weight:650;color:#b45309;cursor:pointer;user-select:none}.t3-comp-fmt-fold-sum::-webkit-details-marker{display:none}.t3-comp-fmt-fold-sum::after{content:"展开 ▾";font-size:10.5px;font-weight:600;opacity:.85;flex:none}.t3-comp-fmt-fold[open] .t3-comp-fmt-fold-sum::after{content:"收起 ▴"}.t3-comp-fmt-fold-body{padding:2px 11px 10px;border-top:1px dashed rgba(217,119,6,.22)}.t3-comp-fmt-fold-body .t3-comp-md-h{margin:6px 0;font-size:12.5px}.t3-comp-fmt-fold-body>.t3-comp-md-h:first-child{display:none}.t3-comp-fmt-fold-body .t3-comp-md-ul li::before{background:#d97706}`,
  `@media (prefers-color-scheme:dark){.t3-comp-bubble.is-form-dual .t3-comp-pane-tray{background:rgba(255,255,255,.03)}.t3-comp-bubble.is-form-dual .t3-comp-tray-card{box-shadow:0 2px 12px rgba(0,0,0,.32)}.t3-comp-pane-tray .t3-comp-draft-strip{border-color:rgba(96,165,250,.28);border-left-color:#60a5fa;background:rgba(59,130,246,.1)}.t3-comp-chat-advice-link{border-color:rgba(251,191,36,.38);background:rgba(245,158,11,.16);color:#fbbf24}.t3-comp-md-h.is-progress{color:#4ade80;border-left-color:#4ade80}.t3-comp-md-h.is-risk{color:#fbbf24;border-left-color:#fbbf24}.t3-comp-md-h.is-decide{color:#60a5fa;border-left-color:#60a5fa}.t3-comp-md-sub{background:rgba(255,255,255,.04)}.t3-comp-md-num{background:rgba(96,165,250,.2);color:#bfdbfe}.t3-comp-fmt-fold{border-color:rgba(251,191,36,.28);border-left-color:#fbbf24;background:rgba(245,158,11,.09)}.t3-comp-fmt-fold-sum{color:#fbbf24}}`,
].join("\n");

export function renderSingleSplitButtons(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const count = Number.isFinite(vm.adviceCount) && (vm.adviceCount ?? 0) > 0 ? Math.floor(vm.adviceCount!) : 0;
  const adviceOn = vm.adviceView === true;
  const adviceAria = count > 0 ? tr(`建议与拍板（${count} 项待看）`, `Advice & decisions (${count} pending)`) : tr("建议与拍板（平稳）", "Advice & decisions (calm)");
  const adviceAttr = count > 0 ? ` data-advice-count="${esc(count)}"` : "";
  return `<button type="button" class="t3-comp-stab${adviceOn ? " on" : ""}${count > 0 ? " is-has-advice" : " is-calm"}" data-bubble-action="view-advice"${adviceAttr} aria-pressed="${esc(String(adviceOn))}" aria-label="${esc(adviceAria)}">${esc(tr("建议与拍板", "Advice"))}</button>` +
    `<button type="button" class="t3-comp-stab${adviceOn ? "" : " on"}" data-bubble-action="single-pane-chat" aria-pressed="${esc(String(!adviceOn))}">${esc(tr("侧边私聊", "Side-chat"))}</button>`;
}

export function renderSingleSplitBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
  if (page !== "chat") return "";
  return `<div class="t3-comp-single-tabs" role="group" aria-label="${helpers.esc(helpers.tr("单栏视图切换", "Single-column view"))}">${renderSingleSplitButtons(vm, helpers)}</div>`;
}

export function renderChatPaneHead(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  if (vm.activePage === undefined && vm.memoryBookOpen) return "";
  const { tr, esc } = helpers;
  const clearDisabled = vm.busy && !vm.loadingText ? " disabled" : "";
  const label = vm.remoteMode === true
    ? tr("侧边私聊 · 远端只读旁听", "Side-chat · remote read-only")
    : tr("侧边私聊 · 不影响主会话", "Side-chat · won't affect main chat");
  const count = Number.isFinite(vm.adviceCount) && (vm.adviceCount ?? 0) > 0 ? Math.floor(vm.adviceCount!) : 0;
  const adviceLink = count > 0
    ? `<button type="button" class="t3-comp-chat-advice-link" data-bubble-action="view-advice">${esc(tr(`待看建议 (${count}) →`, `Pending advice (${count}) →`))}</button>`
    : "";
  return `<div class="t3-comp-subhead">` +
    `<span class="t3-comp-eyebrow">${esc(label)}</span>` +
    `<div class="t3-comp-subhead-acts">${adviceLink}<button type="button" class="t3-comp-ghost" data-bubble-action="chat-clear"${clearDisabled}>${esc(tr("清屏", "Clear"))}</button></div>` +
    `</div>`;
}

export function renderL2PauseBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  if (vm.autopilotEnabled !== true) return "";
  const { tr, esc } = helpers;
  const round = vm.autopilotRound ?? 1;
  const maxRounds = vm.autopilotMaxRounds ?? vm.maxRounds ?? 5;
  const statusText = (vm.autopilotSecs ?? 0) > 0
    ? tr(
        `⚡ ${vm.autopilotSecs}s 后自动发送给主 AI（第 ${round}/${maxRounds} 轮）`,
        `⚡ Auto-sending in ${vm.autopilotSecs}s (round ${round}/${maxRounds})`,
      )
    : tr("L2 自动托管中", "L2 autopilot on");
  return `<div class="t3-comp-l2-bar" role="status"><span>${esc(statusText)}</span>` +
    `<button type="button" class="t3-comp-l2-stop" data-bubble-action="autopilot-stop">${esc(tr("立即暂停", "Pause now"))}</button></div>`;
}

export function renderQuickChips(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busy = Boolean(vm.loadingText || vm.busy);
  const busyDisabled = busy ? " disabled" : "";
  const cards: readonly (readonly [string, string, string, string])[] = [
    ["starter-progress", "is-green", tr("问进度", "Check progress"), tr("看开发完成度与待收尾项", "See completion and remaining items")],
    ["starter-scout", "is-blue", tr("查更好方案", "Scout better"), tr("自动去 GitHub 找更先进的开源方案比对，提炼可吸收亮点", "Search GitHub for better open-source solutions to adopt")],
    ["starter-check", "is-amber", tr("查漏防偏", "Spot gaps"), tr("核对有没有漏测或碰红线", "Check missing tests or redlines")],
  ];
  const cardsHtml = cards.map(([action, tone, label, sub]) =>
    `<div class="t3-comp-starter ${tone}${busy ? " is-disabled" : ""}">` +
    `<button type="button" class="t3-comp-starter-btn" data-bubble-action="${esc(action)}"${busyDisabled}>${esc(label)}</button>` +
    `<span class="t3-comp-starter-sub">${esc(sub)}</span></div>`).join("");
  return `<div class="t3-comp-welcome"><div>` +
    `<h2>${esc(tr("随时和我聊聊项目进展", "Chat about project progress anytime"))}</h2>` +
    `<p>${esc(tr("我在旁听主会话，这里只留纯对话，不打扰主 AI 干活。", "Listening quietly — pure side-chat without disturbing the main AI."))}</p></div>` +
    `<div class="t3-comp-starters">${cardsHtml}</div></div>`;
}

export function renderQuickSkillBar(_vm: BubbleViewModel, _helpers: BubbleEscHelpers): string {
  void QUICK_BOT_ACTIONS; void isBotSkillDisabled;
  return "";
}

export function renderChatComposerMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busyDisabled = (vm.loadingText || vm.busy) ? " disabled" : "";
  return `<div class="t3-comp-composer">` +
    `<button type="button" class="t3-comp-slash-btn" data-bubble-action="open-armory" aria-label="${esc(tr("/ 指令菜单", "/ Commands"))}">/</button>` +
    `<input class="t3-comp-bubble-input" type="text" data-bubble-input="true" value="${esc(vm.askDraft ?? "")}" placeholder="${esc(tr("随时侧聊探讨，不会发给主会话…", "Chat privately here — never sent to main chat…"))}">` +
    `<button type="button" class="t3-comp-bubble-ask" data-bubble-action="bubble-ask"${busyDisabled} aria-label="${esc(tr("发送", "Send"))}">↑</button>` +
    `</div>`;
}

export function observationsOf(input: {
  readonly brief: CompanionBrief | null;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly advice: CompanionAdvisorAdvice | null;
  readonly tr: (zh: string, en: string) => string;
}): string[] {
  const { brief, threadState, lastFinal, advice, tr } = input;
  const out: string[] = [];
  const snap = brief?.workspaceSnapshot ?? threadState?.workspaceSummary;
  if (snap && Number.isFinite(snap.dirtyFiles)) {
    out.push(
      snap.dirtyFiles > 0
        ? tr(`当前有 ${snap.dirtyFiles} 处改动待验收`, `${snap.dirtyFiles} changed files awaiting review`)
        : tr("当前没有待验收的改动", "No pending changes awaiting review"),
    );
  }
  if (snap && (snap.planTitle || snap.planTotal > 0)) {
    out.push(
      snap.planTotal > 0
        ? tr(
            `计划推进：已完成 ${snap.planCompleted}/${snap.planTotal} 步${snap.planTitle ? `（${snap.planTitle}）` : ""}`,
            `Plan progress: ${snap.planCompleted}/${snap.planTotal} steps done${snap.planTitle ? ` (${snap.planTitle})` : ""}`,
          )
        : tr(`当前计划：${snap.planTitle}`, `Current plan: ${snap.planTitle}`),
    );
  }
  if (threadState) {
    out.push(tr(`已自动核对 ${threadState.rounds} 轮`, `Auto-checked ${threadState.rounds} rounds`));
  }
  const seen = new Set<string>();
  for (const obs of threadState?.observations ?? []) {
    if (!obs.kind) continue;
    const label = tr(`${obs.kind} · 命中 ${obs.hitCount} 次`, `${obs.kind} · hit ${obs.hitCount}x`);
    if (seen.has(label)) continue;
    seen.add(label);
    out.push(label);
  }
  let gapCount = 0;
  for (const g of brief?.openGaps ?? []) {
    const t = g.text.trim();
    if (!t || seen.has(t)) continue;
    seen.add(t);
    out.push(t);
    if (++gapCount >= 6) break;
  }
  if (lastFinal?.verdict === "missing_items") {
    const t = lastFinal.text.trim();
    if (t && !seen.has(t)) { seen.add(t); out.push(t); }
  }
  const note = brief?.advisorNotes[0];
  if (note?.summary?.trim()) {
    out.push(note.summary.trim());
    const trig = humanizeAdvisorTrigger(note.trigger, tr);
    if (trig) out.push(trig);
  } else if (advice) {
    if (advice.summary.trim()) out.push(advice.summary.trim());
    if (advice.nextSuggestion?.trim()) out.push(advice.nextSuggestion.trim());
  }
  return out.slice(0, 8);
}

export interface DiscussionCard {
  readonly verdict: "waiting_user" | "ask_decision" | "discussion";
  readonly boundary: string;
  readonly question: string;
  readonly options: readonly { id: string; label: string; recommended: boolean }[];
}

const clean = (value: unknown): string => typeof value === "string" ? value.trim() : "";

export function narrowDiscussionCard(final: unknown, tr: BubbleEscHelpers["tr"] = zh => zh): DiscussionCard | null {
  if (!isRecord(final)) return null;
  const raw = isRecord(final["discussion"]) ? final["discussion"] : null;
  if (!raw && final["verdict"] !== "waiting_user" && final["decision_kind"] !== "ask_decision") return null;
  const text = clean(final["text"]);
  const question = clean(raw?.["question"]) || text || tr("接下来要怎么做？", "How should we proceed?");
  const boundary = clean(raw?.["boundary"]) || tr("AI 在等你回答。先讨论需要你决定的范围，是否采用由你确认。", "The AI is waiting for your answer. You decide what to adopt.");
  const choices: { label: string; recommended: boolean }[] = [];
  const add = (label: string, recommended = false): void => {
    if (label && choices.length < 3 && !choices.some(c => c.label === label)) choices.push({ label, recommended });
  };
  if (Array.isArray(raw?.["options"])) {
    for (const item of raw["options"]) {
      if (isRecord(item)) add(clean(item["label"]) || clean(item["text"]), item["recommended"] === true);
      else add(clean(item));
      if (choices.length === 3) break;
    }
  }
  if (choices.length < 3) for (const option of extractProseOptions(text)) add(option.detail, option.recommended);
  add(tr("先确认最小可行方案和验收标准", "Clarify the smallest viable plan and acceptance criteria"));
  add(tr("比较两种做法的风险和代价", "Compare risks and costs of the alternatives"));
  add(tr("先列出缺失的信息，再做决定", "List what is missing before deciding"));
  const picked = Math.max(0, choices.findIndex(c => c.recommended));
  const verdict = final["verdict"] === "waiting_user" ? "waiting_user" : final["decision_kind"] === "ask_decision" ? "ask_decision" : "discussion";
  return { verdict, boundary, question, options: choices.map(({ label }, i) => ({ id: String(i + 1), label, recommended: i === picked })) };
}

export function renderDiscussionCardHtml(card: DiscussionCard, selectedId: string, esc: BubbleEscHelpers["esc"], tr: BubbleEscHelpers["tr"], customText = ""): string {
  const options = card.options.map(o => {
    const badge = o.recommended ? `<span class="t3-comp-opt-badge">${esc(tr("推荐", "Recommended"))}</span>` : "";
    return `<div class="t3-comp-opt-item"><button type="button" class="t3-comp-discussion-choice" role="radio" aria-checked="${esc(String(o.id === selectedId))}" data-bubble-action="discussion-select" data-discussion-id="${esc(o.id)}">${esc(o.label)}</button>${badge}</div>`;
  }).join("");
  const isCustom = selectedId === "custom";
  const customOpt = `<div class="t3-comp-opt-item"><button type="button" class="t3-comp-discussion-choice" role="radio" aria-checked="${esc(String(isCustom))}" data-bubble-action="discussion-select" data-discussion-id="custom">${esc(tr("自定义", "Custom"))}</button></div>`;
  const customBox = isCustom
    ? `<input type="text" class="t3-comp-discussion-custom-input" data-discussion-custom-input="true" value="${esc(customText)}" placeholder="${esc(tr("输入你的决定…", "Type your decision…"))}">`
    : "";
  return `<section class="t3-comp-discussion"><strong>${esc(tr("需先和你对齐（仅私聊探讨）", "Decide together in private chat only"))}</strong>` +
    `<p>${esc(card.boundary)}</p><b>${esc(card.question)}</b><div class="t3-comp-opt-cards" role="radiogroup" aria-label="${esc(card.question)}">${options}${customOpt}</div>${customBox}` +
    `<div class="t3-comp-row-end"><button type="button" class="t3-comp-mbtn" data-bubble-action="discussion-later">${esc(tr("稍后", "Later"))}</button>` +
    `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="discussion-submit">${esc(tr("记下并继续聊", "Note & continue"))}</button></div></section>`;
}

export function discussionForSnapshot(state: CompanionViewState, tr: BubbleEscHelpers["tr"]): DiscussionCard | null {
  const ts = state.threadState;
  if (!ts?.sync || ts.sync.state === "running" || ts.grill?.step === "question" || ts.grill?.step === "reframe") return null;
  const card = narrowDiscussionCard(ts.askFinal, tr);
  if (card || ts.sync.state !== "waiting_user") return card;
  const last = state.chatTurns.at(-1);
  return narrowDiscussionCard({ verdict: "waiting_user", text: last?.role === "assistant" &&
    (last.verdict === "waiting_user" || last.decisionKind === "ask_decision") ? last.text : "" }, tr);
}

export function clearStewardRuleInput(target: HTMLElement): void {
  try {
    if (target.dataset) delete target.dataset["stewardRuleText"];
    const input = target.getAttribute?.("data-steward-rule-input") === "true" ? target as HTMLInputElement :
      target.closest?.(".t3-comp-memory-book, .t3-comp-bubble-dynamic, .t3-comp-bubble")?.querySelector<HTMLInputElement>('[data-steward-rule-input="true"]');
    if (input) input.value = "";
  } catch { /* the editor may have been detached during a refresh */ }
}

export interface PendingManualOp {
  readonly opId: number; readonly projectKey: string; readonly originScope: Record<string, string>;
  readonly userText: string; readonly loadingText: string; readonly createdAtMs: number;
}
const UUID_KEY_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export function localProjectKeyOfScope(scope: Record<string, string> | null | undefined): string {
  if (!scope) return "";
  const rawEnv = (scope["environmentId"] ?? "").trim() || "local";
  const envKey = UUID_KEY_RE.test(rawEnv) ? rawEnv.toLowerCase() : rawEnv;
  const projId = (scope["projectId"] ?? "").trim();
  if (projId) return `${envKey}|p:${projId}`;
  const tid = (scope["threadId"] ?? "").trim();
  return tid ? `${envKey}|t:${tid}` : "";
}
export function sameScopePayload(a: Record<string, string> | null | undefined, b: Record<string, string> | null | undefined): boolean {
  if (!a || !b) return false;
  const ka = Object.keys(a).sort(), kb = Object.keys(b).sort();
  return ka.length === kb.length && ka.every((k, i) => k === kb[i] && a[k] === b[k]);
}
export function turnsWithPendingUser(turns: readonly CompanionChatTurn[], pending: Pick<PendingManualOp, "userText" | "createdAtMs"> | null | undefined): readonly CompanionChatTurn[] {
  const text = (pending?.userText ?? "").trim();
  if (!text) return turns;
  const tail = turns[turns.length - 1], prev = turns[turns.length - 2];
  if (tail?.role === "user" && tail.text.trim() === text) return turns;
  if (tail?.role === "assistant" && prev?.role === "user" && prev.text.trim() === text) return turns;
  return [...turns, { role: "user", text, createdAtMs: pending?.createdAtMs }];
}
export function createPendingManualStore(scopeNow: () => { readonly ok: boolean; readonly remote: boolean; readonly scope?: Record<string, string>; readonly reason?: string }) {
  const pending = new Map<string, PendingManualOp>();
  let lastKey = "";
  const curKey = (): string => {
    const b = scopeNow();
    if (b.ok && !b.remote && b.scope) { lastKey = localProjectKeyOfScope(b.scope); return lastKey; }
    return !b.ok && !b.remote && (b.reason === "thread_missing" || b.reason === "local_context_pending") ? lastKey : "";
  };
  return {
    start(opId: number, userText: string, loadingText: string): PendingManualOp | null {
      const b = scopeNow(), key = b.ok && !b.remote && b.scope ? localProjectKeyOfScope(b.scope) : "";
      if (!key || !b.ok || !b.scope) return null;
      const op: PendingManualOp = { opId, projectKey: key, originScope: { ...b.scope }, userText: userText.trim(), loadingText, createdAtMs: Date.now() };
      pending.set(key, op); lastKey = key; return op;
    },
    active: (): PendingManualOp | null => { const k = curKey(); return k ? (pending.get(k) ?? null) : null; },
    isAlive: (op: PendingManualOp): boolean => pending.get(op.projectKey) === op,
    isViewing: (key: string): boolean => Boolean(key) && curKey() === key,
    clearLast: (): void => { lastKey = ""; },
    finish(op: PendingManualOp): boolean { if (pending.get(op.projectKey) !== op) return false; pending.delete(op.projectKey); return true; },
    hasInflight(prevPayload?: Record<string, string> | null): boolean {
      if (pending.size === 0) return false;
      if (!prevPayload) return true;
      const k = localProjectKeyOfScope(prevPayload);
      return Boolean(k && pending.has(k));
    },
    cancel(op: PendingManualOp | null, cancelOrigin: (scope: Record<string, string>) => void, forceCancel = false): boolean {
      if (!op) return true;
      if (pending.get(op.projectKey) === op) pending.delete(op.projectKey);
      const cur = scopeNow(), same = cur.ok && !cur.remote && Boolean(cur.scope) && sameScopePayload(op.originScope, cur.scope);
      if (forceCancel || !same) cancelOrigin(op.originScope);
      return same;
    },
  };
}
export function manualReplyDraftOf(final: CompanionFinal): string | null {
  const s = typeof final.suggested_reply === "string" ? final.suggested_reply : null;
  return (s ? (plainDraftText(s) || null) : null) ?? (final.primary_action?.draft_prompt ? (plainDraftText(final.primary_action.draft_prompt) || null) : null);
}
export function offTargetReplyMeta(final: CompanionFinal, tr: (zh: string, en: string) => string): { title: string; tone: BubbleViewModel["tone"]; draftPrompt: string | null; primaryLabel: string; refs: readonly string[] } {
  const draftPrompt = manualReplyDraftOf(final), ok = final.verdict === "complete";
  return {
    title: ok ? tr("技术总监 · 随时汇报", "Director · ask me anything") : tr("技术总监回复", "Director reply"),
    tone: ok ? "ok" : final.verdict === "waiting_user" ? "ask" : "warn",
    draftPrompt, primaryLabel: draftPrompt ? draftLabel(draftPrompt) : "", refs: final.refs.slice(0, 4),
  };
}

export function modelCapsule(state: CompanionViewState) {
  const modelValue = state.sessionMeta?.modelOverride?.modelId ?? state.settings?.modelId ?? "";
  const modelOptions = state.models.map(({ modelId }) => [modelId, compactModelLabel(modelId)] as const);
  if (modelValue && !modelOptions.some(([v]) => v === modelValue)) modelOptions.unshift([modelValue, compactModelLabel(modelValue)]);
  return { modelValue, modelOptions };
}
