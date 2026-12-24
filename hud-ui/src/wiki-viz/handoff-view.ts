// Quick Handoff (human/AI views) + Rules/Boundaries governance + collapsed private memory.
import type { WikiArchitectureGraph, WikiHandoffBrief, WikiVizSnapshot } from "./types";

type Tr = (zh: string, en: string) => string;
type Esc = (value: unknown) => string;

export interface BoundaryItemLike {
  readonly boundaryId: string;
  readonly level: "red" | "amber" | "green";
  readonly plainText: string;
  readonly triggerText: string;
  readonly techText: string;
  readonly sourceKind: "locked" | "hub" | "custom";
  readonly status: "pending" | "confirmed" | "obsolete";
}

export interface StrategyCardItemLike {
  readonly id: string;
  readonly kind: string;
  readonly text: string;
}

export interface HandoffPageInput {
  readonly handoff: WikiHandoffBrief;
  readonly graph: WikiArchitectureGraph;
  readonly viz: WikiVizSnapshot;
  readonly boundaries: readonly BoundaryItemLike[];
  readonly boundariesHydrated: boolean;
  readonly ruleFilter: "all" | "red" | "amber";
  readonly expandedRawIds: readonly string[];
  readonly ruleDraft: string;
  readonly rawMemoryOpen: boolean;
  readonly memoryBookHtml?: string;
  readonly strategyItems: readonly StrategyCardItemLike[];
  readonly compiling: boolean;
  readonly loading: boolean;
  readonly remote: boolean;
  readonly errorText: string;
  readonly statusText?: string | null;
  readonly evidenceText?: string | null;
  readonly draftText?: string | null;
}

export function renderHandoffAndRulesPageHtml(input: HandoffPageInput, tr: Tr, esc: Esc): string {
  const { handoff, graph, viz, remote, compiling, loading } = input;
  const compDis = compiling || loading || remote ? " disabled" : "";
  const isHuman = viz.handoffAudience === "human";

  const memBanner = (input.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(input.errorText)}</p>` : "") +
    (input.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(input.evidenceText)}</pre>` : "") +
    (input.statusText ? `<p class="t3-comp-bubble-status">${esc(input.statusText)}</p>` : "") +
    (input.draftText ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(input.draftText)}</pre></div>` : "");

  const toastHtml = viz.toastText
    ? `<div class="t3-wv-toast" role="status"><span>${esc(viz.toastText)}</span><button type="button" class="t3-wv-link" data-bubble-action="wv-toast-dismiss">${esc(tr("关闭", "Dismiss"))}</button></div>`
    : "";

  const handoffHead = `<div class="t3-wv-phead"><div><h3>${esc(tr("快速接手与交接包", "Quick handoff"))}</h3>` +
    `<p>${esc(tr(`当前分支：${handoff.branch} · 整体完成度 ${handoff.overallCompletionPct}%`, `Branch: ${handoff.branch} · ${handoff.overallCompletionPct}% complete`))}</p></div>` +
    `<div class="t3-wv-head-acts">` +
    `<div class="t3-wv-seg" role="group" aria-label="${esc(tr("交接视角", "Audience"))}">` +
    `<button type="button" class="t3-wv-seg-btn${isHuman ? " is-active" : ""}" data-bubble-action="wv-handoff-audience" data-audience="human" aria-pressed="${esc(String(isHuman))}">${esc(tr("给新接手人 / 老板", "For humans"))}</button>` +
    `<button type="button" class="t3-wv-seg-btn${!isHuman ? " is-active" : ""}" data-bubble-action="wv-handoff-audience" data-audience="ai" aria-pressed="${esc(String(!isHuman))}">${esc(tr("给新 AI 会话", "For new AI"))}</button></div>` +
    `<button type="button" class="t3-wv-btn" data-bubble-action="wv-handoff-copy">${esc(tr("📋 复制交接包", "📋 Copy"))}</button>` +
    `<button type="button" class="t3-wv-btn is-soft" data-bubble-action="wiki-compile-now"${compDis}>${esc(compiling ? tr("整理中…", "Refreshing…") : tr("↻ 整理项目记忆", "↻ Refresh memory"))}</button></div></div>`;

  let handoffBody: string;
  if (isHuman) {
    const flowsHtml = handoff.mainFlows.length
      ? `<ul class="t3-wv-flow-list">${handoff.mainFlows.map((text, idx) => {
          const fid = graph.flows[idx]?.id ?? graph.flows[0]?.id ?? "all";
          return `<li><span>${esc(text)}</span><button type="button" class="t3-wv-link" data-bubble-action="wv-jump-flow" data-flow-id="${esc(fid)}">${esc(tr("去架构图看动线 →", "View flow →"))}</button></li>`;
        }).join("")}</ul>`
      : `<p class="t3-wv-card-text is-muted">${esc(tr("暂无主干动线，点击「整理项目记忆」自动提取。", "No flows yet — refresh memory to extract."))}</p>`;

    const doneHtml = handoff.doneSummary.length
      ? `<ul class="t3-wv-bullet-list">${handoff.doneSummary.map((x) => `<li>${esc(x)}</li>`).join("")}</ul>`
      : `<p class="t3-wv-card-text is-muted">${esc(tr("待整理已完成摘要。", "No completed summary yet."))}</p>`;
    const nextHtml = handoff.nextSteps.length
      ? `<ul class="t3-wv-bullet-list">${handoff.nextSteps.map((x) => `<li>${esc(x)}</li>`).join("")}</ul>`
      : `<p class="t3-wv-card-text is-muted">${esc(tr("待补充下一步动作。", "No next steps yet."))}</p>`;

    const ackCount = handoff.redlines.filter((_, i) => viz.ackRedlines.has(`rl-${i}`)).length;
    const ackHtml = handoff.redlines.length
      ? `<div class="t3-wv-ack-list">${handoff.redlines.map((r, i) => {
          const key = `rl-${i}`;
          const acked = viz.ackRedlines.has(key);
          return `<div class="t3-wv-ack-row${acked ? " is-ack" : ""}"><span>${esc(r)}</span>` +
            `<button type="button" class="t3-wv-ack-btn" data-bubble-action="wv-redline-ack" data-redline-key="${esc(key)}" aria-pressed="${esc(String(acked))}">${esc(acked ? tr("✓ 已了解", "✓ Got it") : tr("✓ 我已了解", "Acknowledge"))}</button></div>`;
        }).join("")}</div>`
      : `<p class="t3-wv-card-text is-muted">${esc(tr("暂无必看红线。", "No redlines listed."))}</p>`;

    handoffBody = `<div class="t3-wv-grid-2">` +
      `<div class="t3-wv-subbox"><h5>${esc(tr("一句话定位", "One-liner"))}</h5><p class="t3-wv-card-text is-lead">${esc(handoff.oneLiner)}</p>` +
      `<div class="t3-wv-prog"><div class="t3-wv-prog-fill" style="width:${esc(handoff.overallCompletionPct)}%"></div></div></div>` +
      `<div class="t3-wv-subbox"><h5>${esc(tr("主干动线", "Main flows"))}</h5>${flowsHtml}</div>` +
      `<div class="t3-wv-subbox"><h5>${esc(tr("当前进度与下一步", "Progress & next steps"))}</h5><div class="t3-wv-split-mini"><div><small>${esc(tr("已完成", "Done"))}</small>${doneHtml}</div><div><small>${esc(tr("下一步", "Next"))}</small>${nextHtml}</div></div></div>` +
      `<div class="t3-wv-subbox"><div class="t3-wv-subbox-head"><h5>${esc(tr("接手必看红线", "Must-read redlines"))}</h5>` +
      `<span class="t3-wv-badge ${ackCount === handoff.redlines.length && handoff.redlines.length > 0 ? "is-green" : "is-amber"}">${esc(tr(`${ackCount} / ${handoff.redlines.length} 已确认`, `${ackCount} / ${handoff.redlines.length} acked`))}</span></div>${ackHtml}</div>` +
      `</div>`;
  } else {
    const mdLen = handoff.aiHandoffMd.length;
    handoffBody = `<div class="t3-wv-ai-bar"><span class="t3-wv-badge is-muted">${esc(tr(`${mdLen} 字符 · 已脱敏`, `${mdLen} chars · sanitized`))}</span>` +
      `<div class="t3-wv-boss-acts">` +
      `<button type="button" class="t3-wv-btn is-primary" data-bubble-action="wv-handoff-fill"${mdLen ? "" : " disabled"}>${esc(tr("↗ 一键填入主框（只填不发）", "↗ Fill composer (don't send)"))}</button>` +
      `<button type="button" class="t3-wv-btn" data-bubble-action="wv-handoff-copy"${mdLen ? "" : " disabled"}>${esc(tr("复制 Markdown", "Copy Markdown"))}</button></div></div>` +
      `<pre class="t3-wv-handoff-pre">${esc(handoff.aiHandoffMd || tr("暂无交接包内容。", "No handoff bundle yet."))}</pre>`;
  }

  // Middle section: Boundary & rule governance (reuses exact existing boundary RPC actions).
  const activeBounds = input.boundaries.filter((b) => b.status !== "obsolete");
  const confirmedCount = activeBounds.filter((b) => b.status === "confirmed").length;
  const filtered = input.ruleFilter === "all" ? input.boundaries : input.boundaries.filter((b) => b.level === input.ruleFilter);
  const expanded = new Set(input.expandedRawIds);
  const rDis = remote ? " disabled" : "";
  const itemDis = remote || !input.boundariesHydrated || loading ? " disabled" : "";
  const segs = ([["all", "全部", "All"], ["red", "不能碰", "Never"], ["amber", "先拍板", "Ask first"]] as const).map(([k, zh, en]) =>
    `<button type="button"${input.ruleFilter === k ? ' class="on"' : ""} data-bubble-action="studio-rule-filter" data-rule-filter="${esc(k)}">${esc(tr(zh, en))}</button>`).join("");

  const ruleCards = filtered.length ? filtered.map((b) => {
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

  const rulesSection = `<section class="t3-wv-card"><div class="t3-wv-phead"><div><h3>${esc(tr("项目规矩与红线管理", "Project rules & boundaries"))}</h3>` +
    `<p>${esc(remote ? tr("远端会话只读：仅本机项目会话可确认、作废或新增规则", "Remote session is read-only for boundaries") : tr("可逐条确认有效/已过时、对照技术原文，或新增大白话硬边界", "Confirm, retire, inspect raw records, or lock new rules"))}</p></div>` +
    `<div class="t3-comp-b-acts"><span class="t3-comp-tag green">${esc(tr(`已确认 ${confirmedCount} / ${activeBounds.length}`, `Confirmed ${confirmedCount} / ${activeBounds.length}`))}</span><div class="t3-comp-seg">${segs}</div></div></div>` +
    `<div class="t3-comp-add-rule"><input type="text" data-studio-rule-input="true" value="${esc(input.ruleDraft)}" placeholder="${esc(remote ? tr("远端会话只读，仅本机可新增规则", "Remote read-only") : tr("用大白话直接补一条你的规矩…", "Add a plain-language rule…"))}"${rDis}>` +
    `<button type="button" class="t3-comp-mbtn soft" data-bubble-action="wiki-boundary-add"${rDis}>${esc(tr("+ 锁定规则", "+ Lock rule"))}</button></div>` +
    `<div class="t3-comp-b-list">${ruleCards}</div></section>`;

  // Bottom section: Collapsible private memory (collapsed by default).
  const bookExpanded = input.rawMemoryOpen === true;
  const fallbackCards = !input.memoryBookHtml && input.strategyItems.length
    ? `<div class="t3-comp-grid-2">${input.strategyItems.map((it) => `<div class="t3-comp-fcard"><div class="t3-comp-fcard-top"><strong>${esc(it.text)}</strong><span class="t3-comp-tag ${it.kind === "redline" ? "green" : "blue"}">${esc(it.kind === "redline" ? tr("✓ 已生效 · 长期约束", "✓ Active · constraint") : tr("✓ 已生效 · 老板习惯", "✓ Active · preference"))}</span></div>${!remote ? `<div class="t3-comp-b-acts"><button type="button" class="t3-comp-mbtn" data-bubble-action="steward-dismiss-rule" data-rule-id="${esc(it.id)}">${esc(tr("忘掉", "Forget"))}</button></div>` : ""}</div>`).join("")}</div>`
    : "";
  const privateMemSection = `<section class="t3-wv-card t3-wv-mem-fold"><div class="t3-wv-phead"><div><h3>${esc(tr("🔒 小人私有记忆（主会话默认 0 感知）", "🔒 Private companion memory"))}</h3>` +
    `<p>${esc(tr(`已生效 ${input.strategyItems.length} 条战略记忆；默认折叠以保持界面清爽`, `${input.strategyItems.length} active memory items; folded by default`))}</p></div>` +
    `<button type="button" class="t3-wv-btn" data-bubble-action="studio-raw-memory-toggle" aria-expanded="${esc(String(bookExpanded))}">${esc(bookExpanded ? tr("收起详细记忆与 Wiki 原文 ▴", "Hide memory & Wiki ▴") : tr("展开详细记忆与 Wiki 原文 ▾", "Expand memory & Wiki ▾"))}</button></div>` +
    `${bookExpanded ? `<div class="t3-wv-mem-body">${input.memoryBookHtml || fallbackCards || `<p class="t3-wv-card-text is-muted">${esc(tr("暂无私有记忆卡片。", "No private memory cards yet."))}</p>`}</div>` : ""}</section>`;

  return `<div class="t3-comp-page t3-wv-page">${memBanner}<section class="t3-wv-card">${handoffHead}${handoffBody}${toastHtml}</section>${rulesSection}${privateMemSection}</div>`;
}
