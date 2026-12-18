// Pure markup for the companion memory book view inside the bubble.
// Every dynamic string passes through input.esc; buttons contain no nested tags.

import {
  humanizeAdvisorTrigger,
  type CompanionAdvisorAdvice,
  type CompanionAdvisorHint,
  type CompanionBrief,
} from "./handoff-types";
import type { CompanionStrategyCard } from "./protocol-v3";
import type { CompanionClaim, CompanionFinal, CompanionThreadState } from "./types";
import { renderProjectHistoryHtml, type CompanionChatTurn } from "./chat-history";

export interface MemoryBookInput {
  readonly brief: CompanionBrief | null;
  readonly strategyCard: CompanionStrategyCard | null;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly advice: CompanionAdvisorAdvice | null;
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly claims?: readonly CompanionClaim[];
  readonly advisorHint?: CompanionAdvisorHint | null;
  readonly advisorDisabled?: boolean;
  readonly busy?: boolean;
  readonly localProject?: boolean;
  readonly ruleDraft?: string;
  readonly projectChatTurns?: readonly CompanionChatTurn[];
  readonly projectChatLoaded?: boolean;
}

export function claimBadge(kind: string, polarity: string, tr: (zh: string, en: string) => string): string {
  if (kind === "prohibition" || polarity === "forbid") return tr("🔴 红线", "🔴 Red line");
  if (kind === "goal") return tr("🎯 目标", "🎯 Goal");
  if (kind === "correction") return tr("🔄 改要求", "🔄 Change");
  if (kind === "done_when") return tr("✅ 验收", "✅ Done when");
  if (kind === "gap" || kind === "open_question") return tr("⚠️ 待确认", "⚠️ To confirm");
  return tr("📌 要求", "📌 Rule");
}

function badgeClass(kind: string, polarity: string): string {
  if (kind === "prohibition" || polarity === "forbid") return "is-forbid";
  if (kind === "goal") return "is-goal";
  if (kind === "correction") return "is-correction";
  if (kind === "done_when") return "is-done";
  if (kind === "gap" || kind === "open_question") return "is-gap";
  return "is-req";
}

export function renderInlineMemoryStrip(
  claims: readonly CompanionClaim[],
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  const recent = claims.filter((c) => c.status === "anchored" && c.actor === "human").slice(-2);
  if (recent.length === 0) return "";
  const rows = recent.map((c) => {
    const raw = c.text.trim();
    const points = Array.from(raw);
    const short = points.length > 36 ? points.slice(0, 36).join("") + "…" : raw;
    const sup = c.supersedesId ? `<span class="t3-comp-mem-sup">🔄 ${esc(tr("替代旧要求", "Replaces earlier"))}</span>` : "";
    return `<div class="t3-comp-mem-strip-row">` +
      `<span class="t3-comp-mem-strip-text">🧠 ${esc(tr("已自动记下", "Auto-saved"))}：「${esc(short)}」</span>` +
      sup +
      `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-pin-claim" data-claim-id="${esc(c.id)}">📌 ${esc(tr("钉进项目", "Pin to project"))}</button>` +
      `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-forget-claim" data-claim-id="${esc(c.id)}">× ${esc(tr("别记", "Forget"))}</button>` +
      `</div>`;
  }).join("");
  return `<div class="t3-comp-mem-strip">${rows}</div>`;
}

function renderStewardBanner(
  hint: CompanionAdvisorHint | null,
  advisorDisabled: boolean,
  busy: boolean,
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  const text = hint?.advisorRunning
    ? tr("🧭 项目总管正在后台全面盘点进度与文档，不影响我们聊天", "🧭 Project steward is reviewing the project (Wiki / Git / memory) in the background — chat is unaffected")
    : typeof hint?.nextAdvisorTurnsRemaining === "number"
      ? tr(
          `🧭 项目总管待命中 · 再聊 ${hint.nextAdvisorTurnsRemaining} 轮自动全面盘点一次`,
          `🧭 Project steward standing by · ${hint.nextAdvisorTurnsRemaining} turns until next auto-review (every 20 turns)`,
        )
      : tr("🧭 项目总管待命中 · 聊满 20 轮自动全面盘点一次", "🧭 Project steward (initial baseline + auto-review every 20 turns)");
  const dis = advisorDisabled || busy ? " disabled" : "";
  return `<div class="t3-comp-steward-banner"><span>${esc(text)}</span>` +
    `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="quick-advisor"${dis}>🧠 ${esc(tr("立即梳理", "Review now"))}</button></div>`;
}

function renderAnchoredSection(
  claims: readonly CompanionClaim[],
  busy: boolean,
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  const anchored = claims.filter((c) => c.status === "anchored");
  if (anchored.length === 0) return "";
  const dis = busy ? " disabled" : "";
  const pinAll = `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="steward-pin-all"${dis}>📌 ${esc(tr(`一键全部钉进项目 (${anchored.length})`, `Pin all to project (${anchored.length})`))}</button>`;
  const cards = anchored.slice(0, 8).map((c) => {
    const sup = c.supersedesId ? `<span class="t3-comp-mem-sup">${esc(tr("替代旧要求", "Replaces earlier"))}</span>` : "";
    const evidence = c.sourceMessageId
      ? `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="evidence" data-ref-id="${esc(c.sourceMessageId)}">${esc(tr("看原话", "View source"))}</button>`
      : "";
    return `<div class="t3-comp-mem-card">` +
      `<span class="t3-comp-mem-badge ${badgeClass(c.kind, c.polarity)}">${esc(claimBadge(c.kind, c.polarity, tr))}</span>` +
      sup +
      `<div class="t3-comp-mem-text">${esc(c.text)}</div>` +
      `<div class="t3-comp-mem-actions">` +
      `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-pin-claim" data-claim-id="${esc(c.id)}"${dis}>📌 ${esc(tr("钉进项目", "Pin to project"))}</button>` +
      evidence +
      `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-forget-claim" data-claim-id="${esc(c.id)}"${dis}>× ${esc(tr("别记", "Forget"))}</button>` +
      `</div></div>`;
  }).join("");
  return `<section class="t3-comp-memory-sec"><h4><span>🧠 ${esc(tr("本会话已自动记下", "Auto-saved in this chat"))}</span>${pinAll}</h4>${cards}</section>`;
}

function renderRulesSection(
  card: CompanionStrategyCard | null,
  localProject: boolean,
  ruleDraft: string,
  busy: boolean,
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  const dis = busy ? " disabled" : "";
  const quickAdd = localProject
    ? `<div class="t3-comp-rule-quick-add">` +
      `<input class="t3-comp-rule-input" type="text" data-steward-rule-input="true" value="${esc(ruleDraft)}" placeholder="${esc(tr("随手补一条跨会话红线或目标…", "Add a cross-chat rule or goal…"))}">` +
      `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="steward-add-rule"${dis}>${esc(tr("记住", "Save"))}</button>` +
      `</div>`
    : "";
  const rules = (card?.items ?? [])
    .filter((r) => Boolean(r.text))
    .slice(0, 8);
  const body = rules.length === 0
    ? `<p>${esc(tr("暂无记录", "No records yet"))}</p>`
    : rules.map((r) => {
        const isForbid = r.kind === "redline";
        const badge = isForbid ? tr("🔴 红线", "🔴 Red line") : tr("📌 要求", "📌 Rule");
        return `<div class="t3-comp-mem-card t3-comp-rule-card">` +
          `<span class="t3-comp-mem-badge ${isForbid ? "is-forbid" : "is-req"}">${esc(badge)}</span>` +
          `<span class="t3-comp-mem-text">${esc(r.text)}</span>` +
          `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-dismiss-rule" data-rule-id="${esc(r.id)}"${dis}>×</button>` +
          `</div>`;
      }).join("");
  return `<section class="t3-comp-memory-sec"><h4>${esc("📌 我的要求与红线")}</h4>${quickAdd}${body}</section>`;
}

function renderSection(
  heading: string,
  items: readonly string[],
  esc: (value: unknown) => string,
): string {
  const list = items.length > 0
    ? items.map((item) => `<li>${esc(item)}</li>`).join("")
    : `<li>暂无记录</li>`;
  return `<section class="t3-comp-memory-sec"><h4>${esc(heading)}</h4><ul>${list}</ul></section>`;
}

export function renderMemoryBookHtml(input: MemoryBookInput): string {
  const { brief, threadState, lastFinal, advice, tr, esc } = input;
  const hint = input.advisorHint !== undefined ? input.advisorHint : (threadState?.advisorHint ?? null);
  const busy = input.busy === true;
  const advisorDisabled = input.advisorDisabled === true;

  const banner = input.localProject !== false
    ? renderStewardBanner(hint, advisorDisabled, busy, tr, esc)
    : "";
  const anchoredSec = renderAnchoredSection(input.claims ?? [], busy, tr, esc);
  const rulesSec = renderRulesSection(input.strategyCard, input.localProject === true, input.ruleDraft ?? "", busy, tr, esc);

  const current: string[] = [];
  const snap = brief?.workspaceSnapshot ?? threadState?.workspaceSummary ?? null;
  if (snap) {
    if (Number.isFinite(snap.dirtyFiles)) {
      current.push(
        snap.dirtyFiles > 0
          ? tr(`当前有 ${snap.dirtyFiles} 处改动待验收`, `${snap.dirtyFiles} pending changes to review`)
          : tr("当前没有待验收的改动", "No pending changes to review"),
      );
    }
    const planTitle = snap.planTitle?.trim() ?? "";
    if (planTitle || snap.planTotal > 0) {
      const progress = `计划推进：已完成 ${snap.planCompleted}/${snap.planTotal} 步`;
      current.push(planTitle ? `${planTitle} · ${progress}` : progress);
    }
  }
  if (threadState) {
    current.push(tr(`已自动核对 ${threadState.rounds} 轮`, `Auto-checked ${threadState.rounds} rounds`));
  }
  const finalText = lastFinal?.text.trim() ?? "";
  if (finalText) current.push(finalText);

  const gaps = (brief?.openGaps ?? [])
    .map((g) => g.text.trim())
    .filter(Boolean)
    .slice(0, 6);
  if (lastFinal?.verdict === "missing_items" && finalText && !gaps.includes(finalText)) {
    gaps.push(finalText);
  }

  const advisorItems: string[] = [];
  const latestNote = brief?.advisorNotes?.[0] ?? null;
  if (latestNote && latestNote.summary.trim()) {
    advisorItems.push(latestNote.summary.trim());
    if (latestNote.trigger) {
      const triggerLine = humanizeAdvisorTrigger(latestNote.trigger, tr);
      if (triggerLine) advisorItems.push(triggerLine);
    }
  } else if (advice) {
    const summary = advice.summary.trim();
    if (summary) advisorItems.push(summary);
    const next = advice.nextSuggestion?.trim() ?? "";
    if (next) advisorItems.push(next);
  }

  const projectHistory = renderProjectHistoryHtml(input.projectChatTurns ?? [], input.projectChatLoaded === true, input.localProject === true, busy, tr, esc);
  const handoffBtn = `<button type="button" class="t3-comp-bubble-link" data-bubble-action="bubble-handoff">📋 ${esc(tr("交接进度给新对话", "Hand off to a new chat"))}</button>`;
  return `<div class="t3-comp-memory-book">` +
    banner +
    anchoredSec +
    rulesSec +
    projectHistory +
    renderSection("📊 当前实况与进度", current, esc) +
    renderSection("⚠️ 遗漏与风险", gaps, esc) +
    renderSection("🧠 最新借脑梳理", advisorItems, esc) +
    handoffBtn +
    `</div>`;
}
