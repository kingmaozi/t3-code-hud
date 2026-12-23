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

export type StudioPage = "chat" | "arch" | "reqs" | "rules" | "changes" | "memory" | "settings";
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

function extractMdSection(md: string, headingRe: RegExp): string {
  const out: string[] = [];
  let inside = false;
  for (const raw of md.split(/\r?\n/)) {
    const t = raw.trim();
    if (!inside) { if (headingRe.test(t)) inside = true; continue; }
    if (/^#{2,3}\s+/.test(t)) break;
    if (!t || /^#{1,6}\s+/.test(t)) continue;
    const cleaned = cleanBossText(t.replace(/^[-*•]\s*/, ""));
    if (cleaned) out.push(cleaned);
    if (out.length >= 4) break;
  }
  return out.join("；");
}

export function renderStudioPageHtml(page: StudioPage, data: StudioViewData, h: BubbleEscHelpers): string {
  const { tr, esc } = h;
  if (page === "settings") return renderInlineStudioSettings(data.settingsVm, h);
  const w = data.wiki, remote = !data.localProject;
  const errBanner = data.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(data.errorText)}</p>` : "";
  const boards = parseWikiBoards({ wikiData: w.data, threadState: data.threadState, strategyCard: data.strategyCard, brief: data.brief, localProject: data.localProject });
  const scan = deriveProjectScan(data);
  if (page === "arch") {
    const compDis = w.compiling || w.loading || remote ? " disabled" : "";
    const selIdx = Math.min(Math.max(0, w.selectedArchIdx), Math.max(0, scan.modules.length - 1));
    const sel = scan.modules[selIdx]!;
    const cards = scan.modules.slice(0, 4).map((m, i) => {
      const tone = m.completionPct >= 90 ? "green" : m.completionPct >= 60 ? "blue" : "amber";
      return `<div class="t3-comp-arch-card${i === selIdx ? " on" : ""}">` +
        `<div class="t3-comp-arch-top"><span class="t3-comp-arch-step">${esc(m.step)}</span><span class="t3-comp-tag ${tone}">${esc(`${m.completionPct}%`)}</span></div>` +
        `<button type="button" class="t3-comp-arch-btn" data-bubble-action="studio-arch-select" data-arch-idx="${esc(i)}">${esc(cleanBossText(m.name))}</button>` +
        `<span class="t3-comp-arch-desc">${esc(cleanBossText(m.summary))}</span>` +
        `<div class="t3-comp-mini-bar${m.completionPct < 90 ? " wip" : ""}"><i style="width:${esc(m.completionPct)}%"></i></div></div>`;
    }).join("");
    return `<div class="t3-comp-page">${errBanner}<div class="t3-comp-phead"><div><h3>${esc(tr("项目架构与完成度", "Architecture & completion"))}</h3>` +
      `<p>${esc(tr("先通读整个项目再提炼的业务模块，点击任意卡片看大白话说明", "Plain-language modules scanned across the repo; click any card for details"))}</p></div>` +
      `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-compile-now"${compDis}>${esc(w.compiling ? tr("扫描全仓中…", "Scanning…") : tr("↻ 重新全仓扫描", "↻ Rescan repo"))}</button></div>` +
      `<div class="t3-comp-scan-banner"><div class="t3-comp-ring-box">` +
      `<div class="t3-comp-ring" style="background:conic-gradient(#16a34a 0 ${esc(scan.overallCompletionPct)}%,var(--v-surface-2,#eef0f4) ${esc(scan.overallCompletionPct)}% 100%)"><div class="t3-comp-ring-in">${esc(`${scan.overallCompletionPct}%`)}</div></div>` +
      `<div class="t3-comp-scan-meta"><strong>${esc(tr(`整体开发完成度 ${scan.overallCompletionPct}% · 全仓已通读`, `Overall completion ${scan.overallCompletionPct}% · repo scanned`))}</strong>` +
      `<span>${esc(scan.scannedFilesCount > 0 ? tr(`已覆盖 ${scan.scannedModulesCount} 个模块、${scan.scannedFilesCount} 个文件`, `Covered ${scan.scannedModulesCount} modules, ${scan.scannedFilesCount} files`) : tr("覆盖全仓骨架、业务模块与历史决策", "Covers repo structure, modules, and key decisions"))}</span></div></div>` +
      `<span class="t3-comp-tag green">${esc(scan.statusSummary || tr("核心主流程已上线", "Core flow ready"))}</span></div>` +
      `<div class="t3-comp-arch-grid">${cards}</div>` +
      `<div class="t3-comp-detail-3"><div><small>${esc(tr("这一块负责什么", "What it owns"))}</small><p>${esc(cleanBossText(sel.role))}</p></div>` +
      `<div><small>${esc(tr("怎么和前后模块配合", "How it connects"))}</small><p>${esc(cleanBossText(sel.cooperation))}</p></div>` +
      `<div><small>${esc(tr("当前完成度与下一步", "Status & next step"))}</small><p>${esc(cleanBossText(sel.nextStep))}</p></div></div></div>`;
  }
  if (page === "reqs") {
    const counts = { done: 0, wip: 0, open: 0, sup: 0 };
    for (const r of boards.reqs) counts[r.status]++;
    const tot = Math.max(1, boards.reqs.length);
    const bar = `<div class="t3-comp-prog-bar"><span style="width:${esc(((counts.done / tot) * 100).toFixed(1))}%;background:#16a34a"></span>` +
      `<span style="width:${esc(((counts.wip / tot) * 100).toFixed(1))}%;background:#2563eb"></span>` +
      `<span style="width:${esc(((counts.open / tot) * 100).toFixed(1))}%;background:#d97706"></span></div>`;
    const cards = boards.reqs.length ? boards.reqs.map((r) => {
      const cls = r.status === "done" ? "green" : r.status === "wip" ? "blue" : r.status === "open" ? "amber" : "gray";
      const lbl = r.status === "done" ? tr("已完成", "Done") : r.status === "wip" ? tr("开发中", "In progress") : r.status === "open" ? tr("待拍板", "Needs decision") : tr("已推翻", "Superseded");
      const act = r.status === "wip" ? `<button type="button" class="t3-comp-mbtn" data-bubble-action="wiki-panorama-fill" data-fill-kind="req-next" data-req-id="${esc(r.id)}">${esc(tr("让主 AI 接着做", "Continue in main AI"))}</button>`
        : r.status === "open" ? `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-panorama-fill" data-fill-kind="decide" data-req-id="${esc(r.id)}">${esc(tr("去侧聊 3 选 1 拍板", "Decide 1-of-3"))}</button>` : "";
      return `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(cleanBossText(r.text))}</strong><span class="t3-comp-tag ${cls}">${esc(lbl)}</span></div>${act}</div>`;
    }).join("") : `<div class="t3-comp-fcard"><p>${esc(tr("暂无功能清单，点击「架构 → 重新全仓扫描」自动整理。", "No features yet — rescan from Architecture."))}</p></div>`;
    return `<div class="t3-comp-page"><div class="t3-comp-phead"><div><h3>${esc(tr("项目功能与开发进度", "Features & progress"))}</h3>` +
      `<p>${esc(tr("每张卡片用大白话写清功能效果与当前完成度", "Plain-language feature status cards"))}</p></div>` +
      `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-panorama-fill" data-fill-kind="reqs-open">${esc(tr("整理未完成项", "List open items"))}</button></div>` +
      `${bar}<div class="t3-comp-prog-leg"><span>${esc(tr(`已上线 ${counts.done}`, `Done ${counts.done}`))}</span><span>${esc(tr(`开发中 ${counts.wip}`, `In progress ${counts.wip}`))}</span><span>${esc(tr(`待你拍板 ${counts.open}`, `Pending ${counts.open}`))}</span></div>` +
      `<div class="t3-comp-grid-2">${cards}</div></div>`;
  }
  if (page === "rules") {
    const all = deriveBoundaries(data);
    const active = all.filter((b) => b.status !== "obsolete");
    const confirmed = active.filter((b) => b.status === "confirmed").length;
    const filtered = w.ruleFilter === "all" ? all : all.filter((b) => b.level === w.ruleFilter);
    const expanded = new Set(w.expandedRawIds);
    const hydrated = Array.isArray(w.data?.boundaries);
    const rDis = remote ? " disabled" : "";
    const itemDis = remote || !hydrated || w.loading ? " disabled" : "";
    const segs = ([["all", "全部"], ["red", "不能碰"], ["amber", "先拍板"]] as const).map(([k, lbl]) =>
      `<button type="button"${w.ruleFilter === k ? ' class="on"' : ""} data-bubble-action="studio-rule-filter" data-rule-filter="${esc(k)}">${esc(lbl)}</button>`).join("");
    const cards = filtered.length ? filtered.map((b) => {
      const open = expanded.has(b.boundaryId);
      const stCls = b.status === "confirmed" ? "green" : b.status === "obsolete" ? "gray" : "amber";
      const stTxt = b.status === "confirmed" ? tr("已确认有效", "Confirmed") : b.status === "obsolete" ? tr("已作废", "Obsolete") : tr("待你确认", "Needs review");
      return `<div class="t3-comp-bcard${b.status === "confirmed" ? " confirmed" : b.status === "obsolete" ? " obsolete" : ""}" data-lvl="${esc(b.level)}">` +
        `<div class="t3-comp-b-top"><div class="t3-comp-b-left"><span class="t3-comp-b-dot ${esc(b.level)}"></span><span class="t3-comp-b-plain">${esc(b.plainText)}</span></div><span class="t3-comp-tag ${stCls}">${esc(stTxt)}</span></div>` +
        `<div class="t3-comp-b-foot"><div class="t3-comp-b-sub">${esc(b.triggerText || (b.sourceKind === "custom" ? tr("老板亲手新增的大白话硬边界", "Custom owner rule") : tr("系统提炼的项目边界", "Derived boundary")))}</div>` +
        `<div class="t3-comp-b-acts"><button type="button" class="t3-comp-mbtn ${b.status === "confirmed" ? "ok" : "soft"}" data-bubble-action="wiki-boundary-set" data-boundary-op="confirm" data-boundary-id="${esc(b.boundaryId)}"${itemDis}>${esc(tr("✓ 确认有效", "✓ Confirm"))}</button>` +
        `<button type="button" class="t3-comp-mbtn" data-bubble-action="wiki-boundary-set" data-boundary-op="obsolete" data-boundary-id="${esc(b.boundaryId)}"${itemDis}>${esc(tr("已过时", "Obsolete"))}</button>` +
        `<button type="button" class="t3-comp-mbtn" data-bubble-action="studio-boundary-raw" data-boundary-id="${esc(b.boundaryId)}">${esc(open ? tr("收起原文 ▴", "Hide source ▴") : tr("对照原文 ▾", "Source ▾"))}</button></div></div>` +
        `<div class="t3-comp-b-raw${open ? " on" : ""}">${esc(b.techText || tr("暂无原始技术记录", "No raw technical record"))}</div></div>`;
    }).join("") : `<div class="t3-comp-fcard"><p>${esc(tr("当前筛选下暂无边界规则。", "No boundaries match this filter."))}</p></div>`;
    return `<div class="t3-comp-page">${errBanner}<div class="t3-comp-phead"><div><h3>${esc(tr("项目边界与规矩（可逐条确认对照）", "Boundaries & rules"))}</h3>` +
      `<p>${esc(remote ? tr("远端会话只读：仅本机项目会话可确认、作废或新增规则", "Remote session is read-only for boundaries") : tr("技术黑话已翻成大白话，可逐条点「确认有效 / 已过时」，或展开「对照原文」核对", "Plain-language rules with optional collapsible source records"))}</p></div>` +
      `<div class="t3-comp-b-acts"><span class="t3-comp-tag green">${esc(tr(`已确认 ${confirmed} / ${active.length}`, `Confirmed ${confirmed} / ${active.length}`))}</span><div class="t3-comp-seg">${segs}</div></div></div>` +
      `<div class="t3-comp-add-rule"><input type="text" data-studio-rule-input="true" value="${esc(w.ruleDraft)}" placeholder="${esc(remote ? tr("远端会话只读，仅本机可新增规则", "Remote read-only") : tr("用大白话直接补一条你的规矩，例如：晚上 10 点后不要自动发优惠券…", "Add a plain-language rule…"))}"${rDis}>` +
      `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-boundary-add"${rDis}>${esc(tr("+ 锁定规则", "+ Lock rule"))}</button></div>` +
      `<div class="t3-comp-b-list">${cards}</div></div>`;
  }
  if (page === "changes") {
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
    return `<div class="t3-comp-page"><div class="t3-comp-phead"><div><h3>${esc(tr("最近改动与验收打勾", "Changes & acceptance"))}</h3>` +
      `<p>${esc(tr("用大白话看清刚改了什么，不对点纠偏，满意就亲手打勾", "Review recent work and sign off manually"))}</p></div>` +
      `<div class="t3-comp-seg"><button type="button"${isRadar ? ' class="on"' : ""} data-bubble-action="studio-changes-tab" data-changes-tab="radar">${esc(tr("改动记录", "Changes"))}</button>` +
      `<button type="button"${!isRadar ? ' class="on"' : ""} data-bubble-action="studio-changes-tab" data-changes-tab="accept">${esc(tr(`验收打勾 (${doneCnt}/${boards.accept.manual.length})`, `Checklist (${doneCnt}/${boards.accept.manual.length})`))}</button></div></div>` +
      (isRadar ? `${kpi}${chgCards}` : `${chkList}<div class="t3-comp-row-end"><button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-panorama-fill" data-fill-kind="accept-unchecked">${esc(tr("核实未勾项", "Verify unchecked"))}</button></div>`) + `</div>`;
  }
  const items = data.strategyCard?.items ?? [];
  const compDis = w.compiling || w.loading || remote ? " disabled" : "";
  const reqDoc = w.data?.docs.find((d) => d.slug === "requirements")?.bodyMd ?? "";
  const ovLines = reqDoc.trim() ? (w.data?.docs.find((d) => d.slug === "overview")?.bodyMd ?? "")
    .split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !/^#{1,6}\s+/.test(l))
    .map((l) => cleanBossText(l.replace(/^[-*•]\s*/, ""))).filter(Boolean) : [];
  const ws = data.threadState?.workingState;
  const supReqs = boards.reqs.filter((r) => r.status === "sup");
  const activeReqs = boards.reqs.filter((r) => r.status !== "sup");
  const pendingReqs = boards.reqs.filter((r) => r.status === "wip" || r.status === "open");
  const emptyHint = tr("待点击「↻ 整理项目记忆」自动提炼", "Click Refresh memory to extract");
  const bossCards: readonly (readonly [string, string, string, string])[] = [
    [tr("🎯 老板要实现什么", "🎯 Core goal"), tr("项目目标", "Goal"), "blue",
      extractMdSection(reqDoc, /^###\s*核心目标(?:\s|$|[:：·])/) || cleanBossText(ws?.goal ?? "") || ovLines[0] || emptyHint],
    [tr("🧩 做什么 / 有什么用", "🧩 What it does & value"), tr("业务价值", "Value"), "green",
      extractMdSection(reqDoc, /^###\s*做什么与有什么用(?:\s|$|[:：·])/) || activeReqs.slice(0, 3).map((r) => cleanBossText(r.text)).join("；") || ovLines.slice(0, 2).join("；") || emptyHint],
    [tr("⚡ 替代什么 / 提效什么", "⚡ Replaces & speeds up"), tr("降本提效", "Efficiency"), "amber",
      extractMdSection(reqDoc, /^###\s*替代什么与提效什么(?:\s|$|[:：·])/) || (supReqs.length ? tr("替代老做法：", "Replaced: ") + supReqs.slice(0, 2).map((r) => cleanBossText(r.text)).join("；") : "") || cleanBossText(ws?.decisions ?? "") || emptyHint],
    [tr("🚀 怎么深度开发", "🚀 Deep development"), tr("深度演进", "Roadmap"), "blue",
      extractMdSection(reqDoc, /^###\s*怎么深度开发(?:\s|$|[:：·])/) || extractMdSection(reqDoc, /^###\s*待拍板与隐含缺口(?:\s|$|[:：·])/) || cleanBossText(ws?.nextStep ?? "") || pendingReqs.slice(0, 3).map((r) => cleanBossText(r.text)).join("；") || emptyHint],
  ];
  const bossCardsHtml = bossCards.map(([title, badge, tone, body]) =>
    `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(title)}</strong><span class="t3-comp-tag ${tone}">${esc(badge)}</span></div><p>${esc(body)}</p></div>`).join("");
  const activeTag = items.length ? `<span class="t3-comp-tag green">${esc(tr(`✓ 已生效 ${items.length} 条`, `✓ ${items.length} active`))}</span>` : "";
  const logDoc = w.data?.docs.find((d) => d.slug === "log")?.bodyMd?.trim() ?? "";
  const note = data.brief?.advisorNotes[0]?.summary?.trim() ?? "";
  const logText = note || cleanBossText(logDoc.split(/\r?\n/).find((l) => l.trim() && !l.trim().startsWith("#")) ?? "") || tr("暂无自动梳理日志，点击「↻ 整理项目记忆」生成。", "No summary log yet — click Refresh memory.");
  const supCard = supReqs.length
    ? `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(tr("已推翻老方案", "Superseded plan"))}</strong><span class="t3-comp-tag amber">${esc(tr("防回头路", "Avoid"))}</span></div><p style="text-decoration:line-through">${esc(supReqs.map((r) => cleanBossText(r.text)).join("；"))}</p></div>` : "";
  const logCard = `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(tr("最近自动梳理日志", "Latest summary log"))}</strong><span class="t3-comp-tag gray">${esc(tr("自动整理", "Auto log"))}</span></div><p>${esc(logText)}</p></div>`;
  const memBanner = errBanner +
    (data.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(data.evidenceText)}</pre>` : "") +
    (data.statusText ? `<p class="t3-comp-bubble-status">${esc(data.statusText)}</p>` : "") +
    (data.draftText ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(data.draftText)}</pre></div>` : "");
  const bookExpanded = !w.rawMemoryOpen;
  const fallbackCards = !data.memoryBookHtml && items.length
    ? `<div class="t3-comp-grid-2">${items.map((it) => `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(cleanBossText(it.text))}</strong><span class="t3-comp-tag ${it.kind === "redline" ? "green" : "blue"}">${esc(it.kind === "redline" ? tr("✓ 已生效 · 长期约束", "✓ Active · constraint") : tr("✓ 已生效 · 老板习惯", "✓ Active · preference"))}</span></div>${data.localProject ? `<div class="t3-comp-b-acts"><button type="button" class="t3-comp-mbtn" data-bubble-action="steward-dismiss-rule" data-rule-id="${esc(it.id)}">${esc(tr("忘掉", "Forget"))}</button></div>` : ""}</div>`).join("")}</div>` : "";
  const rawToggle = `<div class="t3-comp-row-end"><button type="button" class="t3-comp-mbtn" data-bubble-action="studio-raw-memory-toggle">${esc(bookExpanded ? tr("收起详细记忆与 Wiki 原文 ▴", "Hide full memory & Wiki ▴") : tr("展开详细记忆与 Wiki 原文 ▾", "Manage memory & Wiki ▾"))}</button></div>`;
  return `<div class="t3-comp-page">${memBanner}<div class="t3-comp-phead"><div><h3>${esc(tr("小人私有记忆", "Companion private memory"))}</h3>` +
    `<p>${esc(tr("老板项目全景与全部独立记忆卡片直出，默认仅小人可见、绝不污染主会话", "Project overview and full private memory cards isolated from main chat"))}</p></div>` +
    `<div class="t3-comp-b-acts">${activeTag}<span class="t3-comp-tag gray">${esc(tr("🔒 私有隔离", "🔒 Isolated"))}</span>` +
    `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-compile-now"${compDis}>${esc(w.compiling ? tr("整理记忆中…", "Compiling…") : tr("↻ 整理项目记忆", "↻ Refresh memory"))}</button></div></div>` +
    `<div class="t3-comp-grid-2">${bossCardsHtml}</div>` +
    `<div class="t3-comp-grid-2">${supCard}${logCard}</div>` +
    `${rawToggle}${bookExpanded ? (data.memoryBookHtml || fallbackCards) : ""}</div>`;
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
