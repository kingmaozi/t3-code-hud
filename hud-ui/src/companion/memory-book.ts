// Pure markup for the companion memory book view inside the bubble.
// Every dynamic string passes through input.esc; buttons contain no nested tags.

import {
  humanizeAdvisorTrigger,
  type CompanionAdvisorAdvice,
  type CompanionBrief,
} from "./handoff-types";
import type { CompanionFinal, CompanionThreadState } from "./types";

export interface MemoryBookInput {
  readonly brief: CompanionBrief | null;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly advice: CompanionAdvisorAdvice | null;
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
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

  const rules = (brief?.confirmedRules ?? [])
    .map((r) => r.text.trim())
    .filter(Boolean)
    .slice(0, 8);

  const current: string[] = [];
  const snap = brief?.workspaceSnapshot ?? threadState?.workspaceSummary ?? null;
  if (snap) {
    const gitParts: string[] = [];
    const branch = snap.branch?.trim() ?? "";
    const head = snap.headShort?.trim() ?? "";
    if (branch) gitParts.push(`分支：${branch}`);
    if (head) gitParts.push(`提交：${head}`);
    if (Number.isFinite(snap.dirtyFiles)) gitParts.push(`未提交文件：${snap.dirtyFiles}`);
    if (gitParts.length > 0) current.push(gitParts.join(" · "));
    const planTitle = snap.planTitle?.trim() ?? "";
    if (planTitle || snap.planTotal > 0) {
      const progress = `计划已完成 ${snap.planCompleted}/${snap.planTotal}`;
      current.push(planTitle ? `${planTitle} · ${progress}` : progress);
    }
  }
  if (threadState) {
    current.push(tr(`监工轮次：${threadState.rounds} 轮`, `Supervision rounds: ${threadState.rounds}`));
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

  const handoffBtn = `<button type="button" class="t3-comp-bubble-link" data-bubble-action="bubble-handoff">📋 ${esc(tr("交接进度给新对话", "Hand off to a new chat"))}</button>`;
  return `<div class="t3-comp-memory-book">` +
    renderSection("📌 我的要求与红线", rules, esc) +
    renderSection("📊 当前实况与进度", current, esc) +
    renderSection("⚠️ 遗漏与风险", gaps, esc) +
    renderSection("🧠 最新借脑梳理", advisorItems, esc) +
    handoffBtn +
    `</div>`;
}
