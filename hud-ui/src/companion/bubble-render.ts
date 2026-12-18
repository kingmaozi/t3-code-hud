// Pure markup for the Demo-style companion bubble. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { CompanionAdvisorAdvice, CompanionAskTurn, CompanionCtoMode } from "./handoff-types";
import { STARTER_PILLS } from "./bubble-ops";
import { splitDualDraft } from "./chat-history";

export type BubbleTone = "ok" | "warn" | "info" | "ask" | "checking" | "advisor" | "rewrite";

export interface BubbleViewModel {
  readonly tone: BubbleTone;
  readonly title: string;
  readonly body: string;
  readonly routeLabel: string;
  readonly draftPrompt: string | null;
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
  readonly advisorAuto?: boolean;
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
  readonly advisorAuto?: boolean;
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
}

export interface BubbleEscHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
}

function tagSuffix(vm: BubbleViewModel): string {
  if (vm.tagTone) return vm.tagTone.startsWith("is-") ? ` ${vm.tagTone}` : ` is-${vm.tagTone}`;
  switch (vm.tone) {
    case "warn": return " is-warn";
    case "ok": return " is-ok";
    case "ask": return " is-ask";
    case "checking": return " is-checking";
    case "advisor": return " is-advisor";
    case "rewrite": return " is-rewrite";
    default: return "";
  }
}

function optionsHtml(pairs: readonly (readonly [string, string])[] | undefined, current: string | undefined, esc: BubbleEscHelpers["esc"]): string {
  return (pairs ?? []).map(([v, label]) => `<option value="${esc(v)}"${v === current ? " selected" : ""}>${esc(label)}</option>`).join("");
}

function checkItem(setting: string, label: string, on: boolean, esc: BubbleEscHelpers["esc"]): string {
  return `<label class="t3-comp-check"><input type="checkbox" data-bubble-setting="${esc(setting)}"${on ? " checked" : ""}><span>${esc(label)}</span></label>`;
}

export function renderBubbleDynamicMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const skinLabel = vm.skinLabel ?? tr("换 Claude 小橘人", "Switch to Claude");
  const refs = vm.refs.length
    ? `<div class="t3-comp-bubble-refs">${vm.refs.map((r) => `<button type="button" class="t3-comp-bubble-ref" data-bubble-action="evidence" data-ref-id="${esc(r)}">${esc(tr("看原话", "Evidence"))}</button>`).join("")}</div>`
    : "";
  let draft = "";
  if (vm.draftPrompt && (vm.showDraftPreview || !vm.bodyInTurns)) {
    const { plain, tech } = splitDualDraft(vm.draftPrompt);
    if (plain) draft += `<pre class="t3-comp-bubble-draft">${esc(plain)}</pre>`;
    if (tech) {
      draft += `<details class="t3-comp-details"><summary>${esc(tr("展开给执行 AI 看的技术明细（老板可不看）", "Expand technical details for execution AI (optional)"))}</summary><pre class="t3-comp-bubble-draft">${esc(tech)}</pre></details>`;
    }
  }
  const evidence = vm.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>` : "";
  const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
  const error = vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "";
  const loading = vm.loadingText
    ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>`
    : "";
  const turnList = vm.turns ?? [];
  const historyHtml = vm.chatHistoryHtml ?? "";
  const turns = !historyHtml && turnList.length
    ? `<div class="t3-comp-ask-history">${turnList.map((t) => `<div class="t3-comp-ask-turn is-${esc(t.role)}">${esc(t.role === "user" ? tr("我", "Me") : tr("技术总监", "Director"))}：${esc(t.text)}</div>`).join("")}</div>`
    : "";
  const advice = vm.advice
    ? `<div class="t3-comp-advice-card"><p class="t3-comp-bubble-body">${esc(vm.advice.summary)}</p>` +
      (vm.advice.driftDetected ? `<p class="t3-comp-bubble-status">${esc(tr("检测到进度偏离主线", "Drift detected"))}</p>` : "") +
      (vm.advice.memoryHygieneNeeded ? `<p class="t3-comp-bubble-status">${esc(tr("交接本该整理了", "Handoff brief needs tidying"))}</p>` : "") +
      (vm.advice.nextSuggestion ? `<p class="t3-comp-bubble-body">${esc(vm.advice.nextSuggestion)}</p>` : "") + `</div>`
    : "";
  const isBusy = Boolean(vm.loadingText || vm.busy);
  const busyDisabledAttr = isBusy ? " disabled" : "";
  const quickSettings = vm.quickSettingsOpen
    ? `<div class="t3-comp-quick-settings">` +
      `<button type="button" class="t3-comp-bubble-skin-toggle" data-bubble-action="toggle-skin">${esc(skinLabel)}</button>` +
      checkItem("livelyMotion", tr("活泼动效", "Lively motion"), vm.livelyMotion === true, esc) +
      checkItem("supervising", tr("自动盯进度", "Auto supervision"), vm.supervising === true, esc) +
      checkItem("advisorAuto", tr("每20轮自动复盘项目", "Auto advisor"), vm.advisorAuto === true, esc) +
      checkItem("muted", tr("静音本会话", "Mute thread"), vm.muted === true, esc) +
      (vm.advisorCountsText ? `<p class="t3-comp-bubble-status">${esc(vm.advisorCountsText)}</p>` : "") +
      `<label class="t3-comp-field"><span>${esc(tr("智能大脑", "Backend"))}</span><select class="t3-comp-select" data-bubble-setting="backend"${busyDisabledAttr}>${optionsHtml(vm.backendOptions, vm.backendValue, esc)}</select></label>` +
      `<label class="t3-comp-field"><span>${esc(tr("模型版本", "Model preset"))}</span><select class="t3-comp-select" data-bubble-setting="model"${busyDisabledAttr}>${optionsHtml(vm.modelOptions, vm.modelValue, esc)}</select></label>` +
      `<label class="t3-comp-field"><span>${esc(tr("思考深度", "Effort"))}</span><select class="t3-comp-select" data-bubble-setting="effort"${busyDisabledAttr}>${optionsHtml(vm.effortOptions, vm.effortValue, esc)}</select></label>` +
      `<button type="button" class="t3-comp-bubble-link" data-bubble-action="open-settings">${esc(tr("更多安全与规则设置 →", "Advanced redaction & advisor thresholds →"))}</button></div>`
    : "";
  const primaryRow = vm.primaryLabel
    ? `<div class="t3-comp-bubble-actions"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="dismiss">${esc(vm.secondaryLabel)}</button>` +
      `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="primary">${esc(vm.primaryLabel)}</button></div>`
    : "";
  const advisorDisabledAttr = isBusy || vm.advisorDisabled ? " disabled" : "";
  const controlBar = `<div class="t3-comp-control-bar">` +
    `<button type="button" class="t3-comp-sup-toggle${vm.autopilotEnabled ? " is-on" : ""}" data-bubble-action="toggle-autopilot"${busyDisabledAttr}>${esc(vm.autopilotEnabled ? tr("⚡ 托管中", "⚡ Autopilot on") : tr("○ 托管模式", "○ Autopilot"))}</button>` +
    `<span class="t3-comp-sup-rounds">${esc(`${vm.rounds ?? 0}/${vm.maxRounds ?? 5}轮`)}</span>` +
    (vm.remoteMode ? "" : `<div class="t3-comp-mode-seg"><button type="button" class="t3-comp-mode-btn${vm.ctoMode !== "explore" ? " is-active" : ""}" data-bubble-action="cto-mode-milestone"${busyDisabledAttr}>稳健·成熟</button><button type="button" class="t3-comp-mode-btn${vm.ctoMode === "explore" ? " is-active" : ""}" data-bubble-action="cto-mode-explore"${busyDisabledAttr}>高频·探索</button></div>`) +
    `</div>`;
  const autopilotBar = (vm.autopilotSecs ?? 0) > 0
    ? `<div class="t3-comp-autopilot-bar" role="status"><span>${esc(tr(`⚡ ${vm.autopilotSecs}s 后自动发送给主 AI（第 ${vm.autopilotRound ?? 1}/${vm.autopilotMaxRounds ?? vm.maxRounds ?? 5} 轮）`, `⚡ Auto-sending in ${vm.autopilotSecs}s (round ${vm.autopilotRound ?? 1}/${vm.autopilotMaxRounds ?? vm.maxRounds ?? 5})`))}</span>` +
      `<button type="button" class="t3-comp-autopilot-stop" data-bubble-action="autopilot-stop">${esc(tr("■ 立即暂停托管", "■ Stop autopilot"))}</button></div>`
    : "";
  const isWelcome = turnList.length === 0 && !vm.chatHistoryHtml && !vm.body && !vm.advice && !vm.loadingText && !vm.errorText && !vm.memoryBookOpen && !vm.quickSettingsOpen && !vm.draftPrompt && !vm.primaryLabel && !vm.evidenceText && !vm.statusText && vm.refs.length === 0;
  const welcome = isWelcome
    ? `<div class="t3-comp-chat-welcome"><div class="t3-comp-welcome-mark">✦</div>` +
      `<div class="t3-comp-welcome-title">${esc(tr("老板好，今天先看哪块？", "Welcome back — what should we look at first?"))}</div>` +
      `<div class="t3-comp-welcome-sub">${esc(tr("我是你的技术总裁。随时问我团队在忙啥、有没有跑偏，或直接说说你的新想法", "I'm your Tech Director. Ask what the team is working on, whether anything drifted, or share a new idea."))}</div>` +
      `<div class="t3-comp-starter-pills">${STARTER_PILLS.map(([action, label]) => `<button type="button" class="t3-comp-starter-pill" data-bubble-action="${esc(action)}"${busyDisabledAttr}>${esc(label)}</button>`).join("")}</div></div>`
    : "";
  const bodyHtml = vm.body && !vm.bodyInTurns
    ? `<p class="t3-comp-bubble-body">${esc(vm.body)}</p>`
    : "";
  const anchoredCount = vm.anchoredCount ?? 0;
  const viewTabs = `<div class="t3-comp-view-tabs">` +
    `<button type="button" class="t3-comp-view-tab${!vm.memoryBookOpen ? " is-active" : ""}" data-bubble-action="view-chat">${esc(tr("💬 当前会话", "💬 Current chat"))}</button>` +
    `<span class="t3-comp-view-tab-wrap"><button type="button" class="t3-comp-view-tab${vm.memoryBookOpen ? " is-active" : ""}" data-bubble-action="view-steward">${esc(tr("🧭 项目总管", "🧭 Project steward"))}</button>${anchoredCount > 0 ? `<span class="t3-comp-view-badge">${esc(anchoredCount)}</span>` : ""}</span>` +
    `</div>`;
  const inlineMemory = turnList.length > 0 || Boolean(historyHtml) || vm.body ? (vm.inlineMemoryHtml ?? "") : "";
  const scrollBody = vm.memoryBookOpen && vm.memoryBookHtml
    ? error + evidence + vm.memoryBookHtml
    : welcome +
      (vm.advisorDisabledText ? `<p class="t3-comp-bubble-status">${esc(vm.advisorDisabledText)}</p>` : "") +
      loading + error + (historyHtml || turns) + bodyHtml + advice + refs + draft + evidence + status + primaryRow + inlineMemory;
  return `<div class="t3-comp-bubble-head"><span class="t3-comp-bubble-tag${tagSuffix(vm)}">${esc(vm.title)}</span>` +
    `<div class="t3-comp-bubble-head-right">` +
    `<button type="button" class="t3-comp-bubble-icon-btn${vm.advisorBusy ? " is-busy" : ""}" data-bubble-action="quick-advisor"${advisorDisabledAttr} aria-label="${esc(tr("借脑", "Advisor"))}">🧠</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn${vm.memoryBookOpen ? " is-active" : ""}" data-bubble-action="toggle-memory-book" aria-label="${esc(tr("记忆本", "Memory book"))}">📒</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="toggle-quick-settings" aria-label="${esc(tr("快捷设置", "Quick settings"))}">⚙</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="toggle-dock" aria-label="${esc(tr("切换侧边栏 / 悬浮窗", "Toggle side panel / floating window"))}">◫</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="close" aria-label="${esc(tr("收起", "Close"))}">×</button></div></div>` +
    viewTabs + controlBar + autopilotBar + `<div class="t3-comp-bubble-scroll">` + scrollBody + quickSettings + `</div>`;
}

export function renderBubbleBottomMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busyDisabledAttr = Boolean(vm.loadingText || vm.busy) ? " disabled" : "";
  return `<div class="t3-comp-ask-form"><input class="t3-comp-bubble-input" type="text" data-bubble-input="true" value="${esc(vm.askDraft ?? "")}" placeholder="${esc(tr("输入你的目标，或随时问现在在干嘛…", "Type a goal, or ask what is happening…"))}">` +
    `<div class="t3-comp-ask-actions">` +
    `<div class="t3-comp-composer-pickers">` +
    `<select class="t3-comp-composer-select" data-bubble-setting="backend"${busyDisabledAttr} aria-label="${esc(tr("模型底座", "Model backend"))}">${optionsHtml(vm.backendOptions, vm.backendValue, esc)}</select>` +
    `<select class="t3-comp-composer-select" data-bubble-setting="effort"${busyDisabledAttr} aria-label="${esc(tr("思考档位", "Effort"))}">${optionsHtml(vm.effortOptions, vm.effortValue, esc)}</select>` +
    `</div>` +
    `<button type="button" class="t3-comp-bubble-ask" data-bubble-action="bubble-ask"${busyDisabledAttr}>${esc(tr("发送", "Send"))}</button>` +
    `</div></div>` +
    `<div class="t3-comp-bubble-foot"><button type="button" class="t3-comp-bubble-link" data-bubble-action="bubble-handoff"${busyDisabledAttr}>📋 ${esc(tr("交接进度给新对话", "Hand off to a new chat"))}</button>` +
    `<button type="button" class="t3-comp-bubble-link" data-bubble-action="open-drawer">${esc(tr("工作台", "Workspace"))}</button></div>`;
}

export function renderBubbleMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { esc } = helpers;
  return `<div class="t3-comp-bubble ${vm.docked === true ? "is-sidechat" : "is-floating"}" role="dialog" aria-label="${esc(vm.title)}">` +
    `<div class="t3-comp-bubble-dynamic">${renderBubbleDynamicMarkup(vm, helpers)}</div>` +
    renderBubbleBottomMarkup(vm, helpers) + `</div>`;
}

export function bubbleMenuToViewModel(model: BubbleMenuModel, tr: BubbleEscHelpers["tr"]): BubbleViewModel {
  return {
    tone: "ok", title: tr("技术总监 · 随时汇报", "Director · ask me anything"), body: "", routeLabel: model.routeLabel,
    draftPrompt: null, refs: [], primaryLabel: "", secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"),
    statusText: null, evidenceText: null, showDraftPreview: false, skinLabel: model.skinLabel,
    turns: model.turns, chatHistoryHtml: model.chatHistoryHtml, askDraft: model.askDraft, quickSettingsOpen: model.quickSettingsOpen, livelyMotion: model.livelyMotion,
    muted: model.muted, supervising: model.supervising, advisorEnabled: model.advisorEnabled, advisorAuto: model.advisorAuto,
    autopilotEnabled: model.autopilotEnabled, autopilotSecs: model.autopilotSecs, autopilotRound: model.autopilotRound,
    autopilotMaxRounds: model.autopilotMaxRounds, rounds: model.rounds, maxRounds: model.maxRounds,
    advisorCountsText: model.advisorCountsText, advisorDisabled: model.advisorDisabled, advisorDisabledText: model.advisorDisabledText,
    backendOptions: model.backendOptions, backendValue: model.backendValue, modelOptions: model.modelOptions, modelValue: model.modelValue,
    effortOptions: model.effortOptions, effortValue: model.effortValue,
    advice: model.advice, errorText: model.errorText, loadingText: model.loadingText, busy: model.busy,
    memoryBookOpen: model.memoryBookOpen, memoryBookHtml: model.memoryBookHtml,
    anchoredCount: model.anchoredCount, inlineMemoryHtml: model.inlineMemoryHtml,
    ctoMode: model.ctoMode, advisorBusy: model.advisorBusy, remoteMode: model.remoteMode,
  };
}

export function renderBubbleMenuMarkup(model: BubbleMenuModel, helpers: BubbleEscHelpers): string {
  return renderBubbleMarkup(bubbleMenuToViewModel(model, helpers.tr), helpers);
}
