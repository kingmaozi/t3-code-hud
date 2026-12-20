// Pure markup for the Demo-style companion bubble. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { CompanionAdvisorAdvice, CompanionAskTurn, CompanionBotSkillsSettings, CompanionCtoMode } from "./types";
import { formatCompanionBodyHtml, plainDraftText, renderChatHistoryHtml, renderOptionCardsHtml, renderDraftStrip, turnGrid } from "./chat-history";
import { renderChatComposerMarkup, renderChatTopBar, renderL2PauseBar, renderQuickChips, renderQuickSkillBar } from "./chat-view";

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

export function renderBubbleDynamicMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const refs = vm.refs.length
    ? `<div class="t3-comp-bubble-refs">${vm.refs.map((r) => `<button type="button" class="t3-comp-bubble-ref" data-bubble-action="evidence" data-ref-id="${esc(r)}">${esc(tr("看原话", "Evidence"))}</button>`).join("")}</div>`
    : "";
  const cleanDraft = vm.draftPrompt ? (vm.isHandoff ? vm.draftPrompt : plainDraftText(vm.draftPrompt)) : "";
  const compact = cleanDraft && vm.body && !vm.bodyInTurns && !vm.isHandoff && !vm.autopilotSecs && vm.primaryLabel;
  let draft = "";
  if (!compact && cleanDraft && (vm.showDraftPreview || !vm.bodyInTurns)) {
    draft = `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(cleanDraft)}</pre></div>`;
  }
  const evidence = vm.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>` : "";
  const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
  const error = vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "";
  const loading = vm.loadingText
    ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>`
    : "";
  const turnList = vm.turns ?? [];
  const historyHtml = vm.chatHistoryHtml ?? "";
  const fillLabel = tr("一键填入主输入框", "Fill main composer");
  const turns = !historyHtml ? renderChatHistoryHtml(turnList, { tr, esc, busy: vm.busy }) : "";
  const advice = vm.advice
    ? `<div class="t3-comp-advice-card"><p class="t3-comp-bubble-body">${esc(vm.advice.summary)}</p>` +
      (vm.advice.driftDetected ? `<p class="t3-comp-bubble-status">${esc(tr("检测到进度偏离主线", "Drift detected"))}</p>` : "") +
      (vm.advice.memoryHygieneNeeded ? `<p class="t3-comp-bubble-status">${esc(tr("交接本该整理了", "Handoff brief needs tidying"))}</p>` : "") +
      (vm.advice.nextSuggestion ? `<p class="t3-comp-bubble-body">${esc(vm.advice.nextSuggestion)}</p>` : "") + `</div>`
    : "";
  const primaryRow = !compact && (vm.primaryLabel || vm.autopilotSecs)
    ? `<div class="t3-comp-bubble-actions"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="dismiss">${esc(vm.secondaryLabel)}</button>` +
      (vm.primaryLabel ? `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="primary">${esc(vm.primaryLabel)}</button>` : "") + `</div>`
    : "";
  const isWelcome = (vm.adviceView === false || (!vm.discussionHtml && !vm.advice)) && turnList.length === 0 && !vm.chatHistoryHtml && !vm.grillHtml && !vm.strategyCandidateHtml && !vm.body && !vm.loadingText && !vm.errorText && !vm.memoryBookOpen && !cleanDraft && !vm.primaryLabel && !vm.evidenceText && !vm.statusText && vm.refs.length === 0;
  const bodyHtml = vm.body && !vm.bodyInTurns
    ? turnGrid(`<div class="t3-comp-bubble-body">${formatCompanionBodyHtml(vm.body, esc)}</div>` + renderOptionCardsHtml(vm.body, esc, vm.busy) +
        (compact ? renderDraftStrip(cleanDraft, tr, esc) : ""),
        `<button type="button" class="t3-comp-turn-fill-arrow" data-bubble-action="current-fill-draft" title="${esc(fillLabel)}" aria-label="${esc(fillLabel)}">↗</button>`)
    : "";
  const adviceEmpty = vm.adviceView === true && !vm.discussionHtml && !advice && !bodyHtml && !draft
    ? `<div class="t3-comp-advice-empty"><p>${esc(tr("暂无红线冲突或待拍板建议，主会话运转正常", "No redline conflicts or pending decisions — main session is running smoothly"))}</p><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="wiki-panorama-open">${esc(tr("打开 760px+ 宽屏全景台", "Open 760px+ Panorama"))}</button></div>`
    : "";
  const scrollBody = vm.memoryBookOpen && vm.memoryBookHtml
    ? error + evidence + status + draft + vm.memoryBookHtml
    : vm.adviceView === false
      ? (isWelcome ? renderQuickChips(vm, helpers) : "") +
        loading + error + (historyHtml || turns) + (vm.grillHtml ?? "") + bodyHtml + (vm.strategyCandidateHtml ?? "") +
        refs + draft + evidence + status + (vm.armoryNudgeHtml ?? "") + primaryRow
      : vm.adviceView === true
        ? loading + error + (historyHtml || turns) + (vm.discussionHtml ?? "") + advice + adviceEmpty + (vm.grillHtml ?? "") + bodyHtml +
          (vm.strategyCandidateHtml ?? "") + refs + draft + evidence + status + (vm.armoryNudgeHtml ?? "") + primaryRow
        : (isWelcome ? renderQuickChips(vm, helpers) : "") +
          loading + error + (historyHtml || turns) + (vm.grillHtml ?? "") + bodyHtml + advice + (vm.strategyCandidateHtml ?? "") +
          (vm.discussionHtml ?? "") + refs + draft + evidence + status + (vm.armoryNudgeHtml ?? "") + primaryRow;
  return renderChatTopBar(vm, helpers) + renderL2PauseBar(vm, helpers) + `<div class="t3-comp-bubble-scroll">` + scrollBody + `</div>` + renderQuickSkillBar(vm, helpers);
}

export function renderBubbleBottomMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  return `<div class="t3-comp-armory-slot"${vm.armoryHtml ? "" : " hidden"}>${vm.armoryHtml ?? ""}</div>` + renderChatComposerMarkup(vm, helpers);
}

export function renderBubbleMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { esc } = helpers;
  return `<div class="t3-comp-bubble ${vm.docked === true ? "is-sidechat" : "is-floating"} is-wide" role="dialog" aria-label="${esc(vm.title)}">` +
    `<div class="t3-comp-bubble-dynamic">${renderBubbleDynamicMarkup(vm, helpers)}</div>` +
    renderBubbleBottomMarkup(vm, helpers) + `</div>`;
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
