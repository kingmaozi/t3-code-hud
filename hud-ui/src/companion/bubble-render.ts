// Pure markup for the Demo-style companion bubble. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { CompanionAdvisorAdvice, CompanionAskTurn, CompanionBotSkillsSettings, CompanionCtoMode } from "./types";
import { formatCompanionBodyHtml, plainDraftText, renderChatHistoryHtml, renderDraftStrip, renderOptionCardsHtml } from "./chat-history";
import { renderChatComposerMarkup, renderChatPaneHead, renderChatTopBar, renderL2PauseBar, renderQuickChips, renderQuickSkillBar } from "./chat-view";

export type BubbleTone = "ok" | "warn" | "info" | "ask" | "checking" | "advisor" | "rewrite";

export interface BubbleViewModel {
  readonly tone: BubbleTone;
  readonly title: string;
  readonly body: string;
  readonly routeLabel: string;
  readonly draftPrompt: string | null;
  readonly isHandoff?: boolean;
  readonly refs: readonly string[];
  readonly primaryLabel: string;
  readonly secondaryLabel: string;
  readonly statusText: string | null;
  readonly evidenceText: string | null;
  readonly showDraftPreview: boolean;
  readonly tagTone?: string;
  readonly skinLabel?: string;
  readonly loadingText?: string | null;
  readonly busy?: boolean;
  readonly errorText?: string | null;
  readonly turns?: readonly CompanionAskTurn[];
  readonly askDraft?: string;
  readonly quickSettingsOpen?: boolean;
  readonly livelyMotion?: boolean;
  readonly muted?: boolean;
  readonly supervising?: boolean;
  readonly autopilotEnabled?: boolean;
  readonly autopilotSecs?: number;
  readonly autopilotRound?: number;
  readonly autopilotMaxRounds?: number;
  readonly rounds?: number;
  readonly maxRounds?: number;
  readonly advisorEnabled?: boolean;
  readonly advisorCountsText?: string | null;
  readonly advisorDisabled?: boolean;
  readonly advisorDisabledText?: string | null;
  readonly backendOptions?: readonly (readonly [string, string])[];
  readonly backendValue?: string;
  readonly modelOptions?: readonly (readonly [string, string])[];
  readonly modelValue?: string;
  readonly effortOptions?: readonly (readonly [string, string])[];
  readonly effortValue?: string;
  readonly advice?: CompanionAdvisorAdvice | null;
  readonly memoryBookOpen?: boolean;
  readonly memoryBookHtml?: string;
  readonly anchoredCount?: number;
  readonly inlineMemoryHtml?: string;
  readonly ctoMode?: CompanionCtoMode | null;
  readonly advisorBusy?: boolean;
  readonly remoteMode?: boolean;
  readonly docked?: boolean;
  readonly bodyInTurns?: boolean;
  readonly chatHistoryHtml?: string;
  readonly grillHtml?: string;
  readonly strategyCandidateHtml?: string;
  readonly strategyMode?: "stable" | "active";
  readonly memoryAttention?: boolean;
  readonly botSkills?: CompanionBotSkillsSettings;
  readonly armoryHtml?: string;
  readonly discussionHtml?: string;
  readonly armoryNudgeHtml?: string;
  readonly adviceView?: boolean;
  readonly adviceCount?: number;
  readonly compactLayout?: boolean;
  readonly historyDraftsHtml?: string;
}

export interface BubbleMenuModel {
  readonly routeLabel: string;
  readonly skinLabel: string;
  readonly muted: boolean;
  readonly turns?: readonly CompanionAskTurn[];
  readonly askDraft?: string;
  readonly quickSettingsOpen?: boolean;
  readonly livelyMotion?: boolean;
  readonly supervising?: boolean;
  readonly autopilotEnabled?: boolean;
  readonly autopilotSecs?: number;
  readonly autopilotRound?: number;
  readonly autopilotMaxRounds?: number;
  readonly rounds?: number;
  readonly maxRounds?: number;
  readonly advisorEnabled?: boolean;
  readonly advisorCountsText?: string | null;
  readonly advisorDisabled?: boolean;
  readonly advisorDisabledText?: string | null;
  readonly backendOptions?: readonly (readonly [string, string])[];
  readonly backendValue?: string;
  readonly modelOptions?: readonly (readonly [string, string])[];
  readonly modelValue?: string;
  readonly effortOptions?: readonly (readonly [string, string])[];
  readonly effortValue?: string;
  readonly advice?: CompanionAdvisorAdvice | null;
  readonly errorText?: string | null;
  readonly loadingText?: string | null;
  readonly busy?: boolean;
  readonly memoryBookOpen?: boolean;
  readonly memoryBookHtml?: string;
  readonly anchoredCount?: number;
  readonly inlineMemoryHtml?: string;
  readonly ctoMode?: CompanionCtoMode | null;
  readonly advisorBusy?: boolean;
  readonly remoteMode?: boolean;
  readonly chatHistoryHtml?: string;
  readonly grillHtml?: string;
  readonly strategyCandidateHtml?: string;
  readonly strategyMode?: "stable" | "active";
  readonly memoryAttention?: boolean;
}

export interface BubbleEscHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
}

const PANO_BOARDS: readonly (readonly [string, string, string])[] = [
  ["arch", "🏗️ 架构流程图", "🏗️ Architecture"],
  ["radar", "🔍 改动纠偏", "🔍 Change radar"],
  ["rules", "🚦 红绿灯规则", "🚦 Rules wall"],
  ["reqs", "📋 需求看板", "📋 Requirements"],
  ["accept", "✅ 验收打勾", "✅ Acceptance"],
];

export function renderBubbleTopMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  return renderChatTopBar(vm, helpers) + renderL2PauseBar(vm, helpers);
}

export function renderBubbleDynamicMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const error = vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "";
  if (vm.memoryBookOpen && vm.memoryBookHtml) {
    const cleanDraft = vm.draftPrompt ? (vm.isHandoff ? vm.draftPrompt : plainDraftText(vm.draftPrompt)) : "";
    const draft = cleanDraft && (vm.showDraftPreview || !vm.bodyInTurns)
      ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(cleanDraft)}</pre></div>` : "";
    const evidence = vm.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>` : "";
    const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
    return `<div class="t3-comp-bubble-scroll">` + error + evidence + status + draft + vm.memoryBookHtml + `</div>`;
  }
  const loading = vm.loadingText
    ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>`
    : "";
  const turnList = vm.turns ?? [];
  const historyHtml = vm.chatHistoryHtml ?? "";
  const turns = !historyHtml ? renderChatHistoryHtml(turnList, { tr, esc, busy: vm.busy }) : "";
  const bodyHtml = vm.body && !vm.bodyInTurns
    ? `<div class="t3-comp-ask-turn is-assistant"><div class="t3-comp-bubble-body t3-comp-chat-body is-formatted">${formatCompanionBodyHtml(vm.body, esc)}</div>${renderOptionCardsHtml(vm.body, esc, vm.busy)}</div>`
    : "";
  const isWelcome = turnList.length === 0 && !historyHtml && !bodyHtml && !vm.loadingText && !vm.errorText && !vm.strategyCandidateHtml;
  const scrollBody = (isWelcome ? renderQuickChips(vm, helpers) : "") + loading + error + (historyHtml || turns) + bodyHtml + (vm.strategyCandidateHtml ?? "");
  return renderChatPaneHead(vm, helpers) + `<div class="t3-comp-bubble-scroll">` + scrollBody + `</div>` + renderQuickSkillBar(vm, helpers);
}

export function renderBubbleTrayMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  if (vm.memoryBookOpen) return "";
  const { tr, esc } = helpers;
  const refs = vm.refs.length
    ? `<div class="t3-comp-bubble-refs">${vm.refs.map((r) => `<button type="button" class="t3-comp-bubble-ref" data-bubble-action="evidence" data-ref-id="${esc(r)}">${esc(tr("看原话", "Evidence"))}</button>`).join("")}</div>`
    : "";
  const evidence = vm.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>` : "";
  const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
  const advice = vm.advice
    ? `<div class="t3-comp-advice-card"><p class="t3-comp-bubble-body">${esc(vm.advice.summary)}</p>` +
      (vm.advice.driftDetected ? `<p class="t3-comp-bubble-status">${esc(tr("检测到进度偏离主线", "Drift detected"))}</p>` : "") +
      (vm.advice.memoryHygieneNeeded ? `<p class="t3-comp-bubble-status">${esc(tr("交接本该整理了", "Handoff brief needs tidying"))}</p>` : "") +
      (vm.advice.nextSuggestion ? `<p class="t3-comp-bubble-body">${esc(vm.advice.nextSuggestion)}</p>` : "") + `</div>`
    : "";
  const amberBody = (vm.discussionHtml ?? "") + (vm.grillHtml ?? "") + advice + (vm.armoryNudgeHtml ?? "") + refs + evidence + status;
  const cleanDraft = vm.draftPrompt ? (vm.isHandoff ? vm.draftPrompt : plainDraftText(vm.draftPrompt)) : "";
  const compact = Boolean(cleanDraft && vm.body && !vm.bodyInTurns && !vm.isHandoff && !vm.autopilotSecs && vm.primaryLabel);
  const historyDrafts = vm.historyDraftsHtml ?? "";
  const dupHistory = Boolean(cleanDraft && !vm.isHandoff && historyDrafts.includes(`<pre class="t3-comp-bubble-draft">${esc(cleanDraft)}</pre>`));
  const currentDraftStrip = compact && !dupHistory ? renderDraftStrip(cleanDraft, tr, esc) : "";
  const showRawDraft = Boolean(!compact && cleanDraft && (vm.isHandoff || vm.autopilotSecs || (!dupHistory && (vm.showDraftPreview || !vm.bodyInTurns))));
  const rawDraft = showRawDraft ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(cleanDraft)}</pre></div>` : "";
  const primaryRow = !compact && (vm.primaryLabel || vm.autopilotSecs)
    ? `<div class="t3-comp-bubble-actions"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="dismiss">${esc(vm.secondaryLabel)}</button>` +
      (vm.primaryLabel ? `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="primary">${esc(vm.primaryLabel)}</button>` : "") + `</div>`
    : "";
  const blueBody = historyDrafts + currentDraftStrip + rawDraft + primaryRow;
  const hasPending = Boolean(amberBody || blueBody);
  const badge = hasPending
    ? `<span class="t3-comp-tray-pill is-amber">${esc(tr("有待看", "Pending"))}</span>`
    : `<span class="t3-comp-tray-pill is-green">${esc(tr("运转平稳", "All clear"))}</span>`;
  const amberCard = amberBody
    ? `<section class="t3-comp-tray-card is-amber"><div class="t3-comp-tray-card-h"><span>${esc(tr("⚖️ 探讨与待拍板 / 红线提醒", "⚖️ Decisions & alerts"))}</span><span class="t3-comp-tray-pill is-amber">${esc(tr("需确认", "Action"))}</span></div>${amberBody}</section>`
    : "";
  const blueCard = blueBody
    ? `<section class="t3-comp-tray-card is-blue"><div class="t3-comp-tray-card-h"><span>${esc(tr("📋 可直接发给主 AI 的草稿", "📋 Drafts for main AI"))}</span><span class="t3-comp-tray-pill is-blue">${esc(tr("只填不发", "Fill only"))}</span></div>${blueBody}</section>`
    : "";
  const calmCard = !hasPending
    ? `<section class="t3-comp-tray-card is-calm"><p class="t3-comp-tray-card-p">${esc(tr("✅ 主会话运转平稳 · 暂无红线冲突或待填草稿。在左侧随时和 Muse 探讨，生成的行动草稿会自动归集到这里。", "✅ Main session is running smoothly — no redline conflicts or pending drafts. Chat on the left and generated drafts will appear here."))}</p></section>`
    : "";
  const boardsHtml = PANO_BOARDS.map(([tab, zh, en]) =>
    `<button type="button" class="t3-comp-tray-board-btn" data-bubble-action="wiki-panorama-open" data-pano-tab="${esc(tab)}">${esc(tr(zh, en))}</button>`).join("");
  const greenCard = `<section class="t3-comp-tray-card is-green">` +
    `<div class="t3-comp-tray-card-h"><span>${esc(tr("🗺️ 项目可视化全景台 · 5 大看板", "🗺️ Project Panorama · 5 Boards"))}</span><span class="t3-comp-tray-pill is-green">${esc(tr("宽屏", "Wide"))}</span></div>` +
    `<p class="t3-comp-tray-card-p">${esc(tr("一次看清架构流程图、改动纠偏、红绿灯规则、需求进度与验收打勾。", "View architecture, change radar, rules, requirements and acceptance in one wide canvas."))}</p>` +
    `<div class="t3-comp-tray-boards" role="group" aria-label="${esc(tr("直达 5 大可视化看板", "Jump to 5 visual boards"))}">${boardsHtml}</div>` +
    `<button type="button" class="t3-comp-tray-cta" data-bubble-action="wiki-panorama-open">${esc(tr("⛶ 打开 920px 宽屏全景台 →", "⛶ Open 920px Panorama →"))}</button></section>`;
  return `<div class="t3-comp-pane-bar">` +
    `<span class="t3-comp-pane-title">${esc(tr("💡 建议与待拍板", "💡 Advice & Decisions"))}</span>${badge}</div>` +
    `<div class="t3-comp-tray-body">${amberCard}${blueCard}${calmCard}${greenCard}</div>`;
}

export function renderBubbleBottomMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  return `<div class="t3-comp-armory-slot"${vm.armoryHtml ? "" : " hidden"}>${vm.armoryHtml ?? ""}</div>` + renderChatComposerMarkup(vm, helpers);
}

export function renderBubbleMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const compact = vm.compactLayout === true;
  const memOpen = vm.memoryBookOpen === true;
  const showChat = memOpen || !compact || vm.adviceView !== true;
  const showTray = !memOpen && (!compact || vm.adviceView === true);
  const cls = `t3-comp-bubble ${vm.docked === true ? "is-sidechat" : "is-floating"} ${compact ? "is-compact" : "is-wide"}`;
  return `<div class="${cls}" role="dialog" aria-label="${esc(vm.title)}">` +
    `<div class="t3-comp-topbar-slot">${renderBubbleTopMarkup(vm, helpers)}</div>` +
    `<div class="t3-comp-split-body${!showChat || !showTray ? " is-single" : ""}">` +
    `<div class="t3-comp-pane-chat" role="region" aria-label="${esc(tr("侧边私聊", "Side-chat"))}"${showChat ? "" : " hidden"}>` +
    `<div class="t3-comp-bubble-dynamic">${renderBubbleDynamicMarkup(vm, helpers)}</div>` +
    renderBubbleBottomMarkup(vm, helpers) + `</div>` +
    `<div class="t3-comp-pane-tray" role="region" aria-label="${esc(tr("建议与待拍板", "Advice and decisions"))}"${showTray ? "" : " hidden"}>${showTray ? renderBubbleTrayMarkup(vm, helpers) : ""}</div>` +
    `</div></div>`;
}

export function bubbleMenuToViewModel(model: BubbleMenuModel, tr: BubbleEscHelpers["tr"]): BubbleViewModel {
  return {
    tone: "ok", title: tr("技术总监 · 随时汇报", "Director · ask me anything"), body: "", routeLabel: model.routeLabel,
    draftPrompt: null, refs: [], primaryLabel: "", secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"),
    statusText: null, evidenceText: null, showDraftPreview: false, skinLabel: model.skinLabel,
    turns: model.turns, chatHistoryHtml: model.chatHistoryHtml, grillHtml: model.grillHtml, strategyCandidateHtml: model.strategyCandidateHtml, askDraft: model.askDraft, quickSettingsOpen: model.quickSettingsOpen, livelyMotion: model.livelyMotion,
    muted: model.muted, supervising: model.supervising, advisorEnabled: model.advisorEnabled,
    autopilotEnabled: model.autopilotEnabled, autopilotSecs: model.autopilotSecs, autopilotRound: model.autopilotRound,
    autopilotMaxRounds: model.autopilotMaxRounds, rounds: model.rounds, maxRounds: model.maxRounds,
    advisorCountsText: model.advisorCountsText, advisorDisabled: model.advisorDisabled, advisorDisabledText: model.advisorDisabledText,
    backendOptions: model.backendOptions, backendValue: model.backendValue, modelOptions: model.modelOptions, modelValue: model.modelValue,
    effortOptions: model.effortOptions, effortValue: model.effortValue,
    advice: model.advice, errorText: model.errorText, loadingText: model.loadingText, busy: model.busy,
    memoryBookOpen: model.memoryBookOpen, memoryBookHtml: model.memoryBookHtml,
    anchoredCount: model.anchoredCount, inlineMemoryHtml: model.inlineMemoryHtml,
    ctoMode: model.ctoMode, advisorBusy: model.advisorBusy, remoteMode: model.remoteMode,
    strategyMode: model.strategyMode, memoryAttention: model.memoryAttention,
  };
}

export function renderBubbleMenuMarkup(model: BubbleMenuModel, helpers: BubbleEscHelpers): string {
  return renderBubbleMarkup(bubbleMenuToViewModel(model, helpers.tr), helpers);
}
