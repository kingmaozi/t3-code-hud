// Companion drawer tab: session overview, supervision, ledger, evidence.
// All dynamic text is escaped by the caller-provided esc().

import type {
  CompanionClaim,
  CompanionFinal,
  CompanionMessage,
  CompanionRoute,
  CompanionSettings,
  CompanionThreadState,
} from "./types";
import type { CompanionAdvisorAdvice, CompanionAdvisorStatus, CompanionBrief } from "./handoff-types";
import { plainDraftText } from "./chat-history";

export interface DrawerHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly button: (action: string, label: string, options?: { primary?: boolean; small?: boolean; disabled?: boolean; danger?: boolean; attrs?: string }) => string;
}

export interface CompanionDrawerViewState {
  readonly settings: CompanionSettings | null;
  readonly route: CompanionRoute | null;
  readonly refreshingRoute: boolean;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly claims: readonly CompanionClaim[];
  readonly ledgerRevision: number;
  readonly redactionStats: { readonly messages: number; readonly blocked: number } | null;
  readonly evidencePreview: { readonly refId: string; readonly messages: readonly CompanionMessage[]; readonly truncated: boolean } | null;
  readonly rewriteText: string;
  readonly forgetTerm: string;
  readonly busyOp: string | null;
  readonly errorText: string;
  readonly scopeReady: boolean;
  readonly brief?: CompanionBrief | null;
  readonly briefMarkdown?: string;
  readonly lastAdvice?: CompanionAdvisorAdvice | null;
  readonly advisorStatus?: CompanionAdvisorStatus | null;
  readonly briefRuleText?: string;
  readonly localOnly?: boolean;
}

export function verdictLabel(verdict: CompanionFinal["verdict"], tr: DrawerHelpers["tr"]): string {
  switch (verdict) {
    case "complete":
      return tr("达标", "Complete");
    case "missing_items":
      return tr("还差漏项", "Missing items");
    case "waiting_user":
      return tr("等你回答", "Waiting for you");
    case "insufficient_evidence":
      return tr("证据不足", "Insufficient evidence");
  }
}

export function isProhibitionClaim(claim: CompanionClaim): boolean {
  return claim.kind === "prohibition" || claim.polarity === "forbid";
}

/** Confirm is user-only and only from the anchored state (Rust ClaimStatus). */
export function canConfirmClaim(claim: CompanionClaim): boolean {
  return claim.actor === "human" && claim.status === "anchored";
}

export function claimStatusLabel(status: string, tr: DrawerHelpers["tr"]): string {
  switch (status) {
    case "anchored": return tr("待确认", "Awaiting confirmation");
    case "confirmed": return tr("已确认", "Confirmed");
    case "inferred": return tr("推断", "Inferred");
    case "revoked": return tr("已撤销", "Revoked");
    default: return status;
  }
}

/** Prohibition claims first (stable), then the rest in ledger order. */
export function sortClaimsForDisplay(claims: readonly CompanionClaim[]): CompanionClaim[] {
  const pinned = claims.filter(isProhibitionClaim);
  const rest = claims.filter((c) => !isProhibitionClaim(c));
  return [...pinned, ...rest];
}

function num(v: number | null | undefined): string {
  return v === null || v === undefined ? "–" : String(v);
}

function renderWorkspaceAwareness(ts: CompanionThreadState | null, { tr, esc }: DrawerHelpers): string {
  if (!ts) return "";
  const label = esc(tr("项目感知", "Project awareness"));
  const ws = ts.workspaceSummary;
  if (!ws) {
    return `<div class="t3-comp-row"><span class="t3-comp-meta">${label}：${esc(tr("仅聊天级隔离（远端不读本机文件）", "Chat-only isolation (remote does not read local files)"))}</span></div>`;
  }
  const branch = ws.branch?.trim() || "";
  const head = ws.headShort?.trim() || "";
  const gitText = branch && head ? `${branch} (${head})` : branch || head || tr("非 Git 目录", "Not a Git repo");
  const dirtyText = ws.dirtyFiles > 0
    ? tr(`改动 ${ws.dirtyFiles} 个文件`, `${ws.dirtyFiles} dirty files`)
    : tr("工作区干净", "Working tree clean");
  const planTitle = ws.planTitle?.trim() || "";
  const planBase = tr(`计划 ${ws.planCompleted}/${ws.planTotal}`, `Plan ${ws.planCompleted}/${ws.planTotal}`);
  const planText = planTitle ? `${planBase} · ${planTitle}` : planBase;
  const siblingText = tr(`同项目会话 ${ws.siblingThreads} 个`, `${ws.siblingThreads} sibling threads`);
  return `<div class="t3-comp-row"><span class="t3-comp-meta">${label}：${esc(gitText)}</span>` +
    `<span class="t3-comp-meta">${esc(dirtyText)}</span>` +
    `<span class="t3-comp-meta">${esc(planText)}</span>` +
    `<span class="t3-comp-meta">${esc(siblingText)}</span></div>`;
}

function renderProjectBrief(vm: CompanionDrawerViewState, h: DrawerHelpers): string {
  const { tr, esc, button } = h;
  const busy = vm.busyOp !== null;
  const local = vm.localOnly === true;
  if (!local) {
    return `<section class="t3-comp-card"><h4>${esc(tr("项目进度交接本", "Project handoff brief"))}</h4>` +
      `<p class="t3-comp-meta">${esc(tr("交接本仅本机项目可用，远端会话只保留聊天级隔离。", "Handoff brief is local-only; remote chats stay chat-isolated."))}</p></section>`;
  }
  const brief = vm.brief;
  const snap = brief?.workspaceSnapshot ?? null;
  const snapText = snap
    ? [snap.branch && snap.headShort ? `${snap.branch} (${snap.headShort})` : snap.branch || snap.headShort || "",
       snap.dirtyFiles > 0 ? tr(`改动 ${snap.dirtyFiles} 个文件`, `${snap.dirtyFiles} dirty files`) : tr("工作区干净", "Clean tree"),
       tr(`计划 ${snap.planCompleted}/${snap.planTotal}`, `Plan ${snap.planCompleted}/${snap.planTotal}`)].filter(Boolean).join(" · ")
    : "";
  const ruleRow = (id: string, text: string, label: string): string =>
    `<div class="t3-comp-row"><span class="t3-comp-claim-text" style="margin:0">${esc(text)}</span>` +
    button("companion-brief-dismiss", label, { small: true, attrs: `data-id="${esc(id)}"` }) + `</div>`;
  const rules = (brief?.confirmedRules ?? []).map((r) => ruleRow(r.id, r.text, tr("移出", "Remove"))).join("");
  const gaps = (brief?.openGaps ?? []).map((g) => ruleRow(g.id, g.text, tr("移出", "Remove"))).join("");
  const notes = (brief?.advisorNotes ?? []).map((note) => `<p class="t3-comp-claim-text">${esc(note.summary)}</p>`).join("");
  const advice = vm.lastAdvice
    ? `<p class="t3-comp-claim-text">${esc(vm.lastAdvice.summary)}</p>` +
      (vm.lastAdvice.nextSuggestion ? `<p class="t3-comp-claim-text">${esc(vm.lastAdvice.nextSuggestion)}</p>` : "")
    : "";
  return `<section class="t3-comp-card"><h4>${esc(tr("项目进度交接本", "Project handoff brief"))}</h4>` +
    (snapText ? `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(snapText)}</span></div>` : "") +
    (rules ? `<div class="t3-comp-row"><strong>${esc(tr("长期红线与规则", "Long-term rules"))}</strong></div>${rules}` : "") +
    (gaps ? `<div class="t3-comp-row"><strong>${esc(tr("还没闭环的漏项", "Open gaps"))}</strong></div>${gaps}` : "") +
    (notes ? `<div class="t3-comp-row"><strong>${esc(tr("最近外援诊断", "Latest advisor notes"))}</strong></div>${notes}` : "") +
    advice +
    `<div class="t3-comp-row">` +
    button("companion-brief-refresh", tr("刷新交接本", "Refresh brief"), { small: true, disabled: busy }) +
    button("companion-brief-copy", tr("一键复制交接单", "Copy handoff brief"), { small: true, disabled: busy || !vm.briefMarkdown }) +
    button("companion-advisor-run", tr("请外援梳理", "Ask advisor"), { small: true, primary: true, disabled: busy }) +
    `</div>` +
    `<div class="t3-comp-row"><input class="t3-comp-input" type="text" name="companionBriefRule" value="${esc(vm.briefRuleText ?? "")}" placeholder="${esc(tr("写一条长期规矩，以后都照着来…", "Add a long-term rule…"))}">` +
    button("companion-brief-promote-text", tr("新增长期规矩", "Add rule"), { small: true, disabled: busy }) +
    `</div>` +
    (vm.briefMarkdown ? `<pre class="t3-comp-bubble-draft">${esc(vm.briefMarkdown)}</pre>` : "") +
    `</section>`;
}

export function renderCompanionDrawer(vm: CompanionDrawerViewState, h: DrawerHelpers): string {
  const { tr, esc, button } = h;
  const busy = vm.busyOp !== null;
  const ts = vm.threadState;
  const routeNote = vm.route
    ? `${vm.route.routeKind}${vm.route.baseUrl ? ` · ${vm.route.baseUrl}` : ""}${vm.route.billingNote ? ` · ${vm.route.billingNote}` : ""}`
    : vm.refreshingRoute ? tr("正在刷新底座路由状态…", "Refreshing backend route…") : tr("路由未知", "Route unknown");
  const modelNote = vm.settings
    ? `${vm.settings.backend} · ${vm.settings.modelId} · ${vm.settings.effort}`
    : tr("模型未加载", "Model not loaded");

  const overview =
    `<section class="t3-comp-card"><h4>${esc(tr("当前会话", "Current thread"))}</h4>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(tr("底座/模型", "Backend/model"))}：${esc(modelNote)}</span></div>` +
    `<details class="t3-comp-details"><summary>${esc(tr("高级状态与技术参数", "Advanced status & parameters"))}</summary>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(tr("计费路由", "Billing route"))}：${esc(routeNote)}</span></div>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(tr("同步水位", "Sync watermark"))}：${esc(num(ts?.sync?.sequence))}</span>` +
    `<span class="t3-comp-meta">${esc(tr("已核对至", "Analyzed through"))}：${esc(num(ts?.analyzedThrough ?? null))}</span>` +
    `<span class="t3-comp-meta">${esc(tr("账本版本", "Ledger revision"))}：${esc(num(vm.ledgerRevision))}</span></div>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(tr("已脱敏消息", "Redacted messages"))}：${esc(num(vm.redactionStats?.messages ?? null))}</span>` +
    `<span class="t3-comp-meta">${esc(tr("已拦截", "Blocked"))}：${esc(num(vm.redactionStats?.blocked ?? null))}</span>` +
    `<span class="t3-comp-meta">${esc(tr("监工轮次", "Supervision rounds"))}：${esc(num(ts?.rounds ?? null))}</span></div></details>` +
    renderWorkspaceAwareness(ts, h) +
    `<div class="t3-comp-row">` +
    (ts?.supervising
      ? button("companion-supervise-stop", tr("停止连续监工", "Stop supervision"), { small: true, disabled: busy || !vm.scopeReady })
      : button("companion-supervise-start", tr("开启连续监工", "Start supervision"), { small: true, primary: true, disabled: busy || !vm.scopeReady })) +
    button("companion-mute-toggle", ts?.muted ? tr("取消静音", "Unmute") : tr("静音本会话", "Mute thread"), { small: true, disabled: busy || !vm.scopeReady }) +
    button("companion-refresh", tr("刷新", "Refresh"), { small: true, disabled: busy }) +
    `</div>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${ts?.supervising ? esc(tr("L1 连续监工进行中（只给草稿，不自动发送）", "L1 supervision on (drafts only, never auto-sends)")) : esc(tr("连续监工未开启", "Supervision off"))}</span></div></section>`;

  const draft = vm.lastFinal?.primary_action?.draft_prompt ? plainDraftText(vm.lastFinal.primary_action.draft_prompt) : "";
  const refs = vm.lastFinal && vm.lastFinal.refs.length
    ? `<div class="t3-comp-row">${vm.lastFinal.refs
        .map((r) => `<button type="button" class="hub-btn hub-small" data-action="companion-evidence" data-id="${esc(r)}">${esc(tr("看原话", "Evidence"))}</button>`)
        .join("")}</div>`
    : "";
  const analysis = vm.lastFinal
    ? `<section class="t3-comp-card"><h4>${esc(tr("最近一次核对", "Latest check"))} · ${esc(verdictLabel(vm.lastFinal.verdict, tr))}</h4>` +
      `<p class="t3-comp-claim-text">${esc(vm.lastFinal.text)}</p>` +
      (draft ? `<pre class="t3-comp-bubble-draft">${esc(draft)}</pre>` : "") +
      `<div class="t3-comp-row">` +
      (draft ? button("companion-fill-draft", tr("一键填入（不自动发送）", "Fill in (not sent)"), { small: true, primary: true }) : "") +
      `</div>${refs}</section>`
    : "";

  const actions =
    `<section class="t3-comp-card"><h4>${esc(tr("快捷动作", "Quick actions"))}</h4>` +
    `<div class="t3-comp-row">` +
    button("companion-analyze", tr("核对这一轮", "Check this turn"), { small: true, primary: true, disabled: busy || !vm.scopeReady }) +
    button("companion-translate-question", tr("翻译 AI 提问", "Translate AI question"), { small: true, disabled: busy || !vm.scopeReady }) +
    `</div>` +
    `<div class="t3-comp-row"><input class="t3-comp-input" type="text" name="companionRewriteText" value="${esc(vm.rewriteText)}" placeholder="${esc(tr("输入大白话，我帮你说清楚…", "Type plainly — I'll phrase it clearly…"))}">` +
    button("companion-rewrite-submit", tr("帮我说清楚", "Say it clearly"), { small: true, disabled: busy || !vm.scopeReady }) +
    `</div></section>`;

  const claimCard = (c: CompanionClaim): string => {
    const prohib = isProhibitionClaim(c);
    return `<div class="t3-comp-card${prohib ? " is-prohibition" : ""}">` +
      `<div class="t3-comp-row"><strong>${esc(prohib ? tr("红线禁令", "Red line") : c.kind)}</strong>` +
      `<span class="t3-comp-meta">${esc(c.polarity)} · ${esc(claimStatusLabel(c.status, tr))} · rev ${esc(num(c.revision))}</span></div>` +
      `<p class="t3-comp-claim-text">${esc(c.text)}</p>` +
      `<div class="t3-comp-row">` +
      (canConfirmClaim(c) ? button("companion-ledger-confirm", tr("确认", "Confirm"), { small: true, primary: true, attrs: `data-id="${esc(c.id)}"` }) : "") +
      (c.sourceMessageId
        ? `<button type="button" class="hub-btn hub-small" data-action="companion-evidence-read" data-id="${esc(c.id)}">${esc(tr("看原话证据", "Evidence"))}</button>`
        : "") +
      `<button type="button" class="hub-btn hub-small" data-action="companion-ledger-forget" data-term="${esc(c.text)}">${esc(tr("忘了这条", "Forget this"))}</button>` +
      (vm.localOnly ? button("companion-brief-promote-claim", tr("升进项目交接本", "Promote to brief"), { small: true, attrs: `data-id="${esc(c.id)}"` }) : "") +
      `</div></div>`;
  };
  const sorted = sortClaimsForDisplay(vm.claims);
  const ledgerCards = sorted.map(claimCard);
  const ledger =
    `<section><div class="t3-comp-row"><h4 style="margin:0">${esc(tr("随身账本", "Ledger"))}</h4>` +
    `<span class="t3-comp-meta">rev ${esc(num(vm.ledgerRevision))}</span></div>` +
    (ledgerCards.length ? ledgerCards.join("") : `<p class="t3-comp-meta">${esc(tr("账本还是空的，确认过的约定会出现在这里。", "Ledger is empty — confirmed agreements appear here."))}</p>`) +
    `<div class="t3-comp-row"><input class="t3-comp-input" type="text" name="companionForgetTerm" value="${esc(vm.forgetTerm)}" placeholder="${esc(tr("输入要忘掉的词…", "Term to forget…"))}">` +
    button("companion-ledger-forget-term", tr("忘了这个词", "Forget term"), { small: true }) +
    `</div></section>`;

  const evidence = vm.evidencePreview
    ? `<section class="t3-comp-card"><h4>${esc(tr("证据原话", "Evidence"))} · ${esc(vm.evidencePreview.refId)}</h4>` +
      vm.evidencePreview.messages
        .map((m) => `<div class="t3-comp-evidence-msg">${esc(m.redactedText)}</div>`)
        .join("") +
      (vm.evidencePreview.truncated ? `<p class="t3-comp-meta">${esc(tr("已截断，只显示附近片段。", "Truncated — showing nearby excerpt only."))}</p>` : "") +
      `</section>`
    : "";

  const error = vm.errorText
    ? `<div class="t3-comp-card" role="alert"><strong>${esc(tr("出了点问题", "Something went wrong"))}</strong><p class="t3-comp-claim-text">${esc(vm.errorText)}</p></div>`
    : "";

  return `<div class="t3-comp-panel">${error}${renderProjectBrief(vm, h)}${overview}${actions}${analysis}${evidence}${ledger}</div>`;
}
