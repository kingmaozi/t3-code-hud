// Pure markup for the Demo-style companion bubble. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { CompanionAdvisorAdvice, CompanionAskTurn, CompanionBotSkillsSettings, CompanionBrief, CompanionCtoMode, CompanionThreadState } from "./types";
import type { CompanionStrategyCard } from "./protocol-v3";
import { cleanBossText, parseWikiBoards } from "./drawer-panel";
import { formatCompanionBodyHtml, plainDraftText, renderChatHistoryHtml, renderDraftStrip, renderOptionCardsHtml } from "./chat-history";
import { renderChatComposerMarkup, renderChatPaneHead, renderChatTopBar, renderL2PauseBar, renderQuickChips } from "./chat-view";
import { renderEnrichEntryStrip, renderEnrichWorkspaceHtml, type EnrichResult } from "./prompt-enrich";
import { renderInlineStudioSettings, type CompanionSettingsViewState } from "./settings-tab";
import type { CompanionBoundaryRecord, CompanionProjectScan, CompanionProjectScanModule, StudioWikiSnapshot } from "./wiki-panel";
import { renderArchWikiPageHtml } from "../wiki-viz/arch-svg";
import { renderHandoffAndRulesPageHtml } from "../wiki-viz/handoff-view";
import { renderLoopControlPageHtml } from "../wiki-viz/loop-view";
import { resolveArchitectureGraph, resolveHandoffBrief, type FleetLoopViewState, type WikiVizSnapshot } from "../wiki-viz/types";

export type StudioPage = "chat" | "arch" | "reqs" | "rules" | "changes" | "memory" | "loop" | "settings";
export type BubbleTone = "ok" | "warn" | "info" | "ask" | "checking" | "advisor" | "rewrite";
export type CompanionLayoutForm = "suggest" | "single" | "dual";

export const LAYOUT_FORM_KEY = "t3-comp-layout-form-v1";
function layoutStorage(): Storage | null {
  try { return globalThis.window?.localStorage ?? globalThis.localStorage ?? null; } catch { return null; }
}
export function readSavedLayoutForm(): CompanionLayoutForm | null {
  try {
    const v = layoutStorage()?.getItem(LAYOUT_FORM_KEY);
    return v === "suggest" || v === "single" || v === "dual" ? v : null;
  } catch { return null; }
}
export function writeSavedLayoutForm(form: CompanionLayoutForm): void {
  try { layoutStorage()?.setItem(LAYOUT_FORM_KEY, form); } catch {}
}

export interface StudioViewData {
  readonly wiki: StudioWikiSnapshot;
  readonly settingsVm: CompanionSettingsViewState;
  readonly threadState: CompanionThreadState | null;
  readonly strategyCard: CompanionStrategyCard | null;
  readonly brief: CompanionBrief | null;
  readonly localProject: boolean;
  readonly busy: boolean;
  readonly memoryBookHtml?: string;
  readonly errorText?: string | null;
  readonly evidenceText?: string | null;
  readonly statusText?: string | null;
  readonly draftText?: string | null;
  readonly wikiViz?: WikiVizSnapshot;
  readonly fleetState?: FleetLoopViewState | null;
}

export interface BubbleViewModel {
  readonly tone: BubbleTone; readonly title: string; readonly body: string; readonly routeLabel: string;
  readonly draftPrompt: string | null; readonly isHandoff?: boolean; readonly refs: readonly string[];
  readonly primaryLabel: string; readonly secondaryLabel: string; readonly statusText: string | null;
  readonly evidenceText: string | null; readonly showDraftPreview: boolean; readonly tagTone?: string;
  readonly skinLabel?: string; readonly loadingText?: string | null; readonly busy?: boolean; readonly errorText?: string | null;
  readonly turns?: readonly CompanionAskTurn[]; readonly askDraft?: string; readonly quickSettingsOpen?: boolean;
  readonly livelyMotion?: boolean; readonly muted?: boolean; readonly supervising?: boolean;
  readonly autopilotEnabled?: boolean; readonly autopilotSecs?: number; readonly autopilotRound?: number; readonly autopilotMaxRounds?: number;
  readonly rounds?: number; readonly maxRounds?: number; readonly advisorEnabled?: boolean; readonly advisorCountsText?: string | null;
  readonly advisorDisabled?: boolean; readonly advisorDisabledText?: string | null;
  readonly backendOptions?: readonly (readonly [string, string])[]; readonly backendValue?: string;
  readonly modelOptions?: readonly (readonly [string, string])[]; readonly modelValue?: string;
  readonly effortOptions?: readonly (readonly [string, string])[]; readonly effortValue?: string;
  readonly advice?: CompanionAdvisorAdvice | null; readonly memoryBookOpen?: boolean; readonly memoryBookHtml?: string;
  readonly anchoredCount?: number; readonly inlineMemoryHtml?: string; readonly ctoMode?: CompanionCtoMode | null;
  readonly advisorBusy?: boolean; readonly remoteMode?: boolean; readonly docked?: boolean; readonly bodyInTurns?: boolean;
  readonly chatHistoryHtml?: string; readonly grillHtml?: string; readonly strategyCandidateHtml?: string;
  readonly strategyMode?: "stable" | "active"; readonly memoryAttention?: boolean; readonly botSkills?: CompanionBotSkillsSettings;
  readonly armoryHtml?: string; readonly discussionHtml?: string; readonly armoryNudgeHtml?: string;
  readonly adviceView?: boolean; readonly adviceCount?: number; readonly enrichView?: boolean; readonly enrichDraft?: string; readonly enrichResult?: EnrichResult | null;
  readonly compactLayout?: boolean; readonly historyDraftsHtml?: string; readonly activePage?: StudioPage;
  readonly studioPageHtml?: string; readonly layoutForm?: CompanionLayoutForm | null; readonly trayExpanded?: boolean; readonly trayCalm?: boolean;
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
  ["arch", "🏗️ 架构", "🏗️ Arch"],
  ["radar", "🔍 改动", "🔍 Changes"],
  ["rules", "🚦 规则", "🚦 Rules"],
  ["reqs", "📋 需求", "📋 Reqs"],
  ["accept", "✅ 验收", "✅ Accept"],
];

export function renderBubbleBoardBar(_helpers: BubbleEscHelpers): string {
  void PANO_BOARDS;
  return "";
}

export function renderBubbleTopMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  return renderChatTopBar(vm, helpers) + renderL2PauseBar(vm, helpers);
}

export function renderBubbleDynamicMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers, traySolo = false): string {
  const { tr, esc } = helpers;
  const error = !traySolo && vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "";
  if (vm.activePage === undefined && vm.memoryBookOpen && vm.memoryBookHtml) {
    const cleanDraft = vm.draftPrompt ? (vm.isHandoff ? vm.draftPrompt : plainDraftText(vm.draftPrompt)) : "";
    const draft = cleanDraft && (vm.showDraftPreview || !vm.bodyInTurns)
      ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(cleanDraft)}</pre></div>` : "";
    const evidence = vm.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>` : "";
    const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
    return `<div class="t3-comp-bubble-scroll">` + error + evidence + status + draft + vm.memoryBookHtml + `</div>`;
  }
  const loading = !traySolo && vm.loadingText
    ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>`
    : "";
  const turnList = vm.turns ?? [];
  const historyHtml = vm.chatHistoryHtml ?? "";
  const turns = !historyHtml ? renderChatHistoryHtml(turnList, { tr, esc, busy: vm.busy }) : "";
  const bodyHtml = vm.body && !vm.bodyInTurns
    ? `<div class="t3-comp-ask-turn is-assistant"><div class="t3-comp-bubble-body t3-comp-chat-body is-formatted">${formatCompanionBodyHtml(vm.body, esc)}</div>${renderOptionCardsHtml(vm.body, esc, vm.busy)}</div>`
    : "";
  const isWelcome = turnList.length === 0 && !historyHtml && !bodyHtml && !vm.loadingText && !vm.errorText && !vm.strategyCandidateHtml;
  const scrollBody = (isWelcome ? renderQuickChips(vm, helpers) : "") + (historyHtml || turns) + bodyHtml + loading + error + (vm.strategyCandidateHtml ?? "");
  return renderChatPaneHead(vm, helpers) + `<div class="t3-comp-bubble-scroll">` + scrollBody + `</div>`;
}

export function renderBubbleTrayMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers, traySolo = false): string {
  if (vm.memoryBookOpen) return "";
  if (vm.enrichView === true) return renderEnrichWorkspaceHtml(vm, helpers);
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
  const primaryRow = !compact && !(dupHistory && !vm.autopilotSecs) && (vm.primaryLabel || vm.autopilotSecs)
    ? `<div class="t3-comp-bubble-actions"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="dismiss">${esc(vm.secondaryLabel)}</button>` +
      (vm.primaryLabel ? `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="primary">${esc(vm.primaryLabel)}</button>` : "") + `</div>`
    : "";
  const blueBody = historyDrafts + currentDraftStrip + rawDraft + primaryRow;
  const hasPending = Boolean(amberBody || blueBody), trayCards = Number(Boolean(amberBody)) + Number(Boolean(blueBody)), trayCount = hasPending ? Math.max(vm.adviceCount ?? 0, trayCards) : 0;
  const badge = hasPending
    ? `<span class="t3-comp-tag amber">${esc(tr(`${trayCount} 项待看`, `${trayCount} pending`))}</span>`
    : `<span class="t3-comp-tag green">${esc(tr("平稳", "Calm"))}</span>`;
  const amberCard = amberBody
    ? `<section class="t3-comp-tray-card is-amber"><div class="t3-comp-tray-h"><strong>${esc(tr("⚖️ 探讨与待拍板", "⚖️ Decisions & alerts"))}</strong><span class="t3-comp-tag amber">${esc(tr("需确认", "Action"))}</span></div>${amberBody}</section>`
    : "";
  const blueCard = blueBody
    ? `<section class="t3-comp-tray-card is-blue"><div class="t3-comp-tray-h"><strong>${esc(tr("📋 给主 AI 的草稿", "📋 Drafts for main AI"))}</strong><span class="t3-comp-tag blue">${esc(tr("只填不发", "Fill only"))}</span></div>${blueBody}</section>`
    : "";
  const calmCard = !hasPending
    ? `<div class="t3-comp-tray-calm"><strong>${esc(tr("主会话运转平稳", "Main session running smoothly"))}</strong>${esc(tr("暂无待拍板项或行动草稿。左侧随时探讨，需要发给主 AI 的草稿会自动归集到这里。", "No pending decisions or drafts yet. Chat freely on the left."))}</div>`
    : "";
  const expandBtn = `<button type="button" class="t3-comp-mbtn soft t3-comp-suggest-expand" data-bubble-action="layout-form" data-form="single">${esc(tr("展开工作台", "Open workbench"))}</button>`;
  const calmInline = !hasPending
    ? `<span class="t3-comp-tray-calm-inline">${esc(tr("主会话运转平稳", "Main session running smoothly"))}</span>`
    : "";
  const toggleBtn = !hasPending
    ? `<button type="button" class="t3-comp-tray-toggle" data-bubble-action="tray-toggle" aria-expanded="${esc(String(vm.trayExpanded === true))}">${esc(vm.trayExpanded ? tr("收起 ▴", "Hide ▴") : tr("展开 ▾", "Expand ▾"))}</button>`
    : "";
  const trayFeedback = traySolo ? (vm.loadingText ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>` : "") + (vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "") : "";
  const enrichEntry = renderEnrichEntryStrip(tr, esc);
  const askBuddyRow = `<div class="t3-comp-tray-to-chat"><span>${esc(tr("对状态细节有疑问？", "Questions about details?"))}</span><button type="button" class="t3-comp-mbtn soft" data-bubble-action="single-pane-chat">${esc(tr("问问小人 →", "Ask buddy →"))}</button></div>`;
  return `<div class="t3-comp-subhead"><span class="t3-comp-eyebrow">${esc(tr("建议与草稿", "Advice & drafts"))}</span>${calmInline}${badge}${toggleBtn}</div>` +
    `<div class="t3-comp-tray-body">${trayFeedback}${amberCard}${blueCard}${calmCard}${enrichEntry}${askBuddyRow}${expandBtn}</div>`;
}

export function renderBubbleBottomMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  return `<div class="t3-comp-armory-slot"${vm.armoryHtml ? "" : " hidden"}>${vm.armoryHtml ?? ""}</div>` + renderChatComposerMarkup(vm, helpers);
}

export function renderBubbleMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
  const isChat = page === "chat", isEnrichOpen = isChat && vm.enrichView === true;
  const traySolo = isEnrichOpen || (isChat && vm.adviceView === true && vm.layoutForm === "single");
  const trayHtml = isChat ? renderBubbleTrayMarkup(vm, helpers, traySolo) : "";
  const trayCards = Number(trayHtml.includes('class="t3-comp-tray-card is-amber"')) + Number(trayHtml.includes('class="t3-comp-tray-card is-blue"'));
  const effAdvice = isEnrichOpen ? vm.adviceCount : isChat ? (trayCards > 0 ? Math.max(vm.adviceCount ?? 0, trayCards) : 0) : vm.adviceCount;
  const viewVm = effAdvice === vm.adviceCount ? vm : { ...vm, adviceCount: effAdvice };
  const formCls = vm.layoutForm ? ` is-form-${vm.layoutForm}` : "", calmNow = isChat && !isEnrichOpen && (vm.trayCalm ?? (trayHtml.includes('class="t3-comp-tray-calm"') && !trayHtml.includes('class="t3-comp-tray-card ')));
  const calmCls = calmNow && vm.trayExpanded !== true ? " is-tray-calm" : calmNow && vm.trayExpanded === true ? " is-tray-expanded" : "";
  const singleCls = isEnrichOpen ? " is-enrich-open" : vm.adviceView === true ? " is-single-advice" : " is-single-chat";
  const cls = `t3-comp-bubble ${vm.docked === true ? "is-sidechat" : "is-floating"} is-wide${isChat ? "" : " is-board-open"}${formCls}${calmCls}${singleCls}`;
  return `<div class="${cls}" role="dialog" aria-label="${esc(viewVm.title)}">` +
    `<div class="t3-comp-topbar-slot">${renderBubbleTopMarkup(viewVm, helpers)}</div>` +
    `<div class="t3-comp-split-body">` +
    `<div class="t3-comp-pane-chat" role="region" aria-label="${esc(tr("侧边私聊", "Side-chat"))}">` +
    `<div class="t3-comp-bubble-dynamic">${renderBubbleDynamicMarkup(viewVm, helpers, traySolo)}</div>` +
    renderBubbleBottomMarkup(viewVm, helpers) + `</div>` +
    `<div class="t3-comp-pane-tray" role="region" aria-label="${esc(tr("建议与草稿", "Advice and drafts"))}"${isChat ? "" : " hidden"}>${trayHtml}</div>` +
    `<div class="t3-comp-page-slot"${isChat ? " hidden" : ""}>${isChat ? "" : (vm.studioPageHtml ?? "")}</div></div></div>`;
}

export function deriveProjectScan(data: StudioViewData): CompanionProjectScan {
  const existing = data.wiki.data?.projectScan;
  if (existing && existing.modules.length > 0) return existing;
  const boards = parseWikiBoards({ wikiData: data.wiki.data, threadState: data.threadState, strategyCard: data.strategyCard, brief: data.brief, localProject: data.localProject });
  const doneReqs = boards.reqs.filter((r) => r.status === "done").length;
  const activeReqs = boards.reqs.filter((r) => r.status !== "sup").length;
  const pct = activeReqs > 0 ? Math.round((doneReqs / activeReqs) * 100) : boards.radar.planTotal > 0 ? Math.round((boards.radar.planCompleted / boards.radar.planTotal) * 100) : 0;
  const mods: CompanionProjectScanModule[] = boards.arch.nodes.slice(0, 4).map((n, i) => ({
    step: `0${i + 1} · 模块`, name: cleanBossText(n.title), summary: cleanBossText(n.desc), completionPct: pct,
    role: cleanBossText(n.desc) || "承担当前项目核心流程环节", cooperation: "与前后模块配合传递数据与状态", nextStep: pct >= 100 ? "已完成，保持日常巡检" : "持续推进并核对验收",
  }));
  if (!mods.length) mods.push({ step: "01 · 概览", name: "等待全仓扫描", summary: "点击右上角重新全仓扫描生成 4 大业务模块", completionPct: pct, role: "通读仓库骨架与模块边界", cooperation: "联动功能、边界与改动视图", nextStep: "点击「重新全仓扫描」" });
  return { overallCompletionPct: pct, scannedModulesCount: mods.length, scannedFilesCount: 0, scannedAtMs: 0, statusSummary: pct >= 80 ? "核心主流程已就绪" : "按模块持续推进中", modules: mods };
}

export function deriveBoundaries(data: StudioViewData): readonly CompanionBoundaryRecord[] {
  const existing = data.wiki.data?.boundaries;
  if (existing) return existing;
  const boards = parseWikiBoards({ wikiData: data.wiki.data, threadState: data.threadState, strategyCard: data.strategyCard, brief: data.brief, localProject: data.localProject });
  const rawDoc = data.wiki.data?.docs.find((d) => d.slug === "boundaries")?.bodyMd ?? "";
  return boards.rules.map((r) => ({
    boundaryId: r.id, level: r.level === "yellow" ? "amber" : r.level, plainText: cleanBossText(r.trigger || r.text),
    triggerText: cleanBossText(r.action) ? `触发：${cleanBossText(r.trigger)} → ${cleanBossText(r.action)}` : cleanBossText(r.source),
    techText: r.text || rawDoc.slice(0, 180), sourceKind: r.source.includes("Hub") ? "hub" : "locked", status: "pending", updatedAtMs: 0,
  }));
}

const DEFAULT_VIZ_SNAPSHOT: WikiVizSnapshot = {
  archView: "flow", activeFlow: "all", layerFilter: "all", selectedNodeId: null, mermaidOpen: false,
  handoffAudience: "human", ackRedlines: new Set<string>(), toastText: "",
};

export function renderStudioPageHtml(page: StudioPage, data: StudioViewData, h: BubbleEscHelpers): string {
  const { tr, esc } = h;
  if (page === "settings") return renderInlineStudioSettings(data.settingsVm, h);
  const w = data.wiki, remote = !data.localProject;
  const errBanner = data.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(data.errorText)}</p>` : "";
  const viz = data.wikiViz ?? DEFAULT_VIZ_SNAPSHOT;
  if (page === "loop") {
    return renderLoopControlPageHtml({
      supervising: data.threadState?.supervising === true, remote,
      fleetState: data.fleetState ?? null, errorText: data.errorText ?? "",
      busy: data.busy, toastText: viz.toastText, health: viz.health,
    }, tr, esc);
  }
  const scan = deriveProjectScan(data);
  const boundaries = deriveBoundaries(data);
  const graph = resolveArchitectureGraph(w.data, scan, boundaries);
  if (page === "arch") {
    return renderArchWikiPageHtml({
      graph, overallCompletionPct: scan.overallCompletionPct, scannedFilesCount: scan.scannedFilesCount,
      viz, compiling: w.compiling, loading: w.loading, remote, errorText: data.errorText ?? "",
      busy: data.busy, statusText: data.statusText ?? null,
      evidenceText: data.evidenceText ?? null, draftText: data.draftText ?? null,
    }, tr, esc);
  }
  if (page === "memory" || page === "rules" || page === "reqs") {
    const branch = data.threadState?.workspaceSummary?.branch ?? data.brief?.workspaceSnapshot?.branch ?? "";
    const handoff = resolveHandoffBrief(w.data, scan, boundaries, graph, branch);
    return renderHandoffAndRulesPageHtml({
      handoff, graph, viz, boundaries, boundariesHydrated: Array.isArray(w.data?.boundaries),
      ruleFilter: w.ruleFilter, expandedRawIds: w.expandedRawIds, ruleDraft: w.ruleDraft,
      rawMemoryOpen: w.rawMemoryOpen, memoryBookHtml: data.memoryBookHtml,
      strategyItems: data.strategyCard?.items ?? [], compiling: w.compiling, loading: w.loading,
      remote, errorText: data.errorText ?? "", statusText: data.statusText ?? null,
      evidenceText: data.evidenceText ?? null, draftText: data.draftText ?? null,
    }, tr, esc);
  }
  const boards = parseWikiBoards({ wikiData: w.data, threadState: data.threadState, strategyCard: data.strategyCard, brief: data.brief, localProject: data.localProject });
  const checkedSet = new Set(w.checkedIds);
  const doneCnt = boards.accept.manual.filter((m) => checkedSet.has(m.id)).length;
  const isRadar = w.changesSubTab === "radar";
  const kpi = `<div class="t3-comp-kpi-4"><div class="t3-comp-kpi"><span>${esc(tr("待验收改动", "Pending changes"))}</span><strong>${esc(`${boards.radar.dirtyFiles} 处`)}</strong></div>` +
    `<div class="t3-comp-kpi"><span>${esc(tr("开发完成度", "Completion"))}</span><strong>${esc(`${scan.overallCompletionPct}%`)}</strong></div>` +
    `<div class="t3-comp-kpi"><span>${esc(tr("并行窗口", "Parallel chats"))}</span><strong>${esc(`${boards.radar.siblingThreads} 个`)}</strong></div>` +
    `<div class="t3-comp-kpi"><span>${esc(tr("自动巡检", "Auto checks"))}</span><strong>${esc(`${boards.radar.observationCount} 项`)}</strong></div></div>`;
  const chgCards = boards.radar.changes.length ? boards.radar.changes.map((c) =>
    `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(cleanBossText(c.text))}</strong><span class="t3-comp-tag ${c.status === "已完成" ? "green" : "blue"}">${esc(c.status)}</span></div>` +
    `<div class="t3-comp-b-acts"><button type="button" class="t3-comp-mbtn" data-bubble-action="wiki-panorama-fill" data-fill-kind="correct" data-change-id="${esc(c.id)}" data-reason="需要调整">${esc(tr("觉得不对 · 纠偏", "Steer / correct"))}</button>` +
    `<button type="button" class="t3-comp-mbtn" data-bubble-action="wiki-panorama-fill" data-fill-kind="change-sidechat" data-change-id="${esc(c.id)}">${esc(tr("去侧聊问细节", "Ask in side-chat"))}</button></div></div>`).join("")
    : `<div class="t3-comp-fcard"><p>${esc(tr("暂无近期改动记录，主会话运转平稳。", "No recent changes yet."))}</p></div>`;
  const chkList = boards.accept.manual.length ? boards.accept.manual.map((m) => {
    const on = checkedSet.has(m.id);
    return `<button type="button" class="t3-comp-chk${on ? " done" : ""}" role="checkbox" aria-checked="${esc(String(on))}" data-bubble-action="wiki-panorama-check" data-check-id="${esc(m.id)}">${esc((on ? "☑ " : "☐ ") + cleanBossText(m.text))}</button>`;
  }).join("") : `<div class="t3-comp-fcard"><p>${esc(tr("当前没有待亲手打勾项。", "Nothing waiting for manual sign-off."))}</p></div>`;
  return `<div class="t3-comp-page">${errBanner}<div class="t3-comp-phead"><div><h3>${esc(tr("最近改动与验收打勾", "Changes & acceptance"))}</h3>` +
    `<p>${esc(tr("用大白话看清刚改了什么，不对点纠偏，满意就亲手打勾", "Review recent work and sign off manually"))}</p></div>` +
    `<div class="t3-comp-seg"><button type="button"${isRadar ? ' class="on"' : ""} data-bubble-action="studio-changes-tab" data-changes-tab="radar">${esc(tr("改动记录", "Changes"))}</button>` +
    `<button type="button"${!isRadar ? ' class="on"' : ""} data-bubble-action="studio-changes-tab" data-changes-tab="accept">${esc(tr(`验收打勾 (${doneCnt}/${boards.accept.manual.length})`, `Checklist (${doneCnt}/${boards.accept.manual.length})`))}</button></div></div>` +
    (isRadar ? `${kpi}${chgCards}` : `${chkList}<div class="t3-comp-row-end"><button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-panorama-fill" data-fill-kind="accept-unchecked">${esc(tr("核实未勾项", "Verify unchecked"))}</button></div>`) + `</div>`;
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
