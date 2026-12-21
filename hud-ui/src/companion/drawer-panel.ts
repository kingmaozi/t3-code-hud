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
import type { CompanionAdvisorAdvice, CompanionAdvisorStatus, CompanionBrief } from "./types";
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

  const risk = ts?.riskAlert;
  const wiki = `<section class="t3-comp-card"><h4>${esc(tr("🔒 小人私有自动 Wiki", "🔒 Private companion Wiki"))}</h4>` +
    `<p class="t3-comp-meta">${esc(tr("独立保存，主会话默认 0 感知。可在小人「记忆」中查看规范与日志。", "Stored separately and hidden from main chat. See Memory for rules and logs."))}</p>` +
    (risk ? `<p class="t3-comp-claim-text"><strong>${esc(tr("高风险边界待拍板", "High-risk decision pending"))}</strong> · ${esc(risk.boundarySummary)}</p>`
      : `<span class="t3-comp-meta">${esc(ts ? tr("暂无待拍板的高风险边界", "No pending high-risk decisions") : tr("等待会话同步", "Waiting for thread sync"))}</span>`) +
    "</section>";

  const draftSource = vm.lastFinal?.suggested_reply?.trim()
    ? plainDraftText(vm.lastFinal.suggested_reply)
    : (vm.lastFinal?.primary_action?.draft_prompt ? plainDraftText(vm.lastFinal.primary_action.draft_prompt) : "");
  const draft = draftSource;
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

  return `<div class="t3-comp-panel">${error}${overview}${wiki}${actions}${analysis}${evidence}${ledger}</div>`;
}

// ---- 760px+ Visual Panorama: pure parser + 5 boards -----------------------
export type PanoramaTab = "arch" | "radar" | "rules" | "reqs" | "accept";
export type PanoramaRuleLevel = "red" | "yellow" | "green";
export interface PanoramaRenderState {
  readonly tab: PanoramaTab; readonly archMode: "boss" | "ai"; readonly selectedNodeId: string;
  readonly ruleFilter: "all" | PanoramaRuleLevel; readonly openRuleIds: readonly string[];
  readonly openCorrectIds: readonly string[]; readonly checkedIds: readonly string[];
}
export interface PanoramaWikiInput {
  readonly wikiData: {
    readonly projectKey: string; readonly isolated: boolean;
    readonly docs: readonly { readonly slug: string; readonly bodyMd: string }[];
    readonly hubMemory: { readonly available: boolean; readonly readonly: boolean; readonly boundaryCount: number; readonly boundaries: readonly { readonly id: string; readonly category: string; readonly summary: string }[] };
  } | null;
  readonly threadState: CompanionThreadState | null;
  readonly strategyCard: { readonly items: readonly { readonly id: string; readonly kind: string; readonly text: string; readonly source?: string }[] } | null;
  readonly brief: CompanionBrief | null; readonly localProject: boolean;
}
export interface PanoArchNode { readonly id: string; readonly title: string; readonly desc: string; }
export interface PanoChangeItem { readonly id: string; readonly status: string; readonly text: string; }
export interface PanoRuleItem { readonly id: string; readonly level: PanoramaRuleLevel; readonly trigger: string; readonly action: string; readonly source: string; readonly text: string; }
export interface PanoReqItem { readonly id: string; readonly status: "done" | "wip" | "open" | "sup"; readonly badge: string; readonly text: string; }
export interface PanoCheckItem { readonly id: string; readonly text: string; }
export interface ParsedWikiBoards {
  readonly arch: { readonly nodes: readonly PanoArchNode[]; readonly edges: readonly { readonly from: string; readonly to: string }[] };
  readonly radar: { readonly dirtyFiles: number; readonly planCompleted: number; readonly planTotal: number; readonly siblingThreads: number; readonly observationCount: number; readonly changes: readonly PanoChangeItem[] };
  readonly rules: readonly PanoRuleItem[]; readonly reqs: readonly PanoReqItem[];
  readonly accept: { readonly verified: readonly string[]; readonly manual: readonly PanoCheckItem[] };
}

const stripBullet = (s: string): string => s.trim().replace(/^[-*•]\s*/, "").replace(/^#+\s*/, "").trim();
export function cleanBossText(raw: string): string {
  return raw.replace(/\*\*([^*]+)\*\*/g, "$1").replace(/`([^`]+)`/g, "$1").replace(/\[(?:小人锁定|T3 Memory 只读|已实现|进行中|待拍板|已推翻|superseded)\]/g, "").replace(/^(?:R\d+[a-z]?|#\d+)\s*[:：·.-]?\s+/i, "").replace(/\s+/g, " ").trim();
}
const ruleNormKey = (s: string): string => s.replace(/\[(?:小人锁定|T3 Memory 只读)\]/g, "").replace(/\s+/g, "").trim();
const docBody = (input: PanoramaWikiInput, slug: string): string => input.wikiData?.docs?.find((d) => d.slug === slug)?.bodyMd ?? "";

export function parseWikiBoards(input: PanoramaWikiInput): ParsedWikiBoards {
  const ws = input.threadState?.workspaceSummary ?? null, snap = input.brief?.workspaceSnapshot ?? null;
  const dirtyFiles = ws?.dirtyFiles ?? snap?.dirtyFiles ?? 0, planCompleted = ws?.planCompleted ?? snap?.planCompleted ?? 0;
  const planTotal = ws?.planTotal ?? snap?.planTotal ?? 0, siblingThreads = ws?.siblingThreads ?? snap?.siblingThreads ?? 0;
  const observations = input.threadState?.observations ?? [];

  const nodes: PanoArchNode[] = [], seenTitle = new Set<string>();
  const addNode = (title: string, desc: string): void => {
    const t = title.trim(); if (!t || seenTitle.has(t)) return;
    seenTitle.add(t); nodes.push({ id: `n${nodes.length}`, title: t, desc: desc.trim().slice(0, 120) || "模块说明待补充" });
  };
  const ovLines = docBody(input, "overview").split(/\r?\n/);
  const collectHeadings = (re: RegExp): void => {
    for (let i = 0; i < ovLines.length; i++) {
      const m = ovLines[i]?.trim().match(re); if (!m?.[1]) continue;
      let desc = "";
      for (let j = i + 1; j < ovLines.length; j++) {
        const next = ovLines[j]?.trim() ?? ""; if (!next) continue;
        if (/^#{1,6}\s+/.test(next)) break;
        desc = stripBullet(next); break;
      }
      addNode(m[1], desc);
    }
  };
  collectHeadings(/^##\s+(.+)$/);
  if (!nodes.length) collectHeadings(/^#{1,6}\s+(.+)$/);
  if (!nodes.length) {
    let treeAdded = 0;
    for (const raw of snap?.tree ?? []) {
      if (treeAdded >= 4) break;
      const entry = raw.trim().replace(/\/+$/, ""); if (!entry || seenTitle.has(entry)) continue;
      addNode(entry, "工作区顶层目录与代码入口"); treeAdded++;
    }
    const branch = ws?.branch ?? snap?.branch ?? "", bCount = input.wikiData?.hubMemory?.boundaryCount ?? 0;
    if (branch || bCount > 0 || (input.wikiData?.docs?.length ?? 0) > 0) {
      addNode("分支 / 边界 / 隔离", `分支 ${branch || "未检出"} · Hub 边界 ${bCount} 条 · ${input.wikiData?.isolated === false ? "隔离未确认" : "小人私有隔离"}`);
    }
  }
  const edges = nodes.slice(0, -1).map((n, i) => ({ from: n.id, to: nodes[i + 1]!.id }));

  const changes: PanoChangeItem[] = [], seenChg = new Set<string>();
  const addChg = (status: string, text: string): void => {
    const t = text.trim(); if (!t || seenChg.has(t)) return;
    seenChg.add(t); changes.push({ id: `chg-${changes.length}`, status, text: t });
  };
  const progLines = docBody(input, "progress").split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !/^#{1,6}\s+/.test(l));
  for (const line of progLines.slice(0, 6)) { const clean = stripBullet(line); addChg(/已完成|已实现/.test(clean) ? "已完成" : "进行中", clean); }
  for (const c of (snap?.recentCommits ?? []).slice(0, 3)) addChg("已提交", c);
  if (input.threadState?.workingState?.nextStep?.trim()) addChg("待跟进", input.threadState.workingState.nextStep);
  for (const obs of observations.slice(0, 4)) if (obs.kind) addChg("监听观察", `${obs.kind} · 命中 ${obs.hitCount} 次`);

  const rules: PanoRuleItem[] = [], seenRule = new Set<string>();
  const addRule = (level: PanoramaRuleLevel, raw: string, source: string): void => {
    const cleaned = stripBullet(raw).replace(/\[(?:小人锁定|T3 Memory 只读)\]/g, "").trim(), key = ruleNormKey(cleaned);
    if (!key || seenRule.has(key)) return;
    seenRule.add(key);
    const arrow = cleaned.indexOf("→"), trigger = arrow >= 0 ? cleaned.slice(0, arrow).trim() : cleaned;
    const defAct = level === "red" ? "严格遵守，不得违反" : level === "yellow" ? "改动前先请老板拍板" : "按约定自动放行执行";
    rules.push({ id: `rule-${rules.length}`, level, trigger, action: arrow >= 0 ? (cleaned.slice(arrow + 1).trim() || defAct) : defAct, source, text: cleaned });
  };
  const boundRawLines = docBody(input, "boundaries").split(/\r?\n/);
  const bossIdx = boundRawLines.findIndex((l) => /^#{2,4}\s*老板大白话规则(?:\s|$|[（(：:])/.test(l.trim()));
  if (bossIdx >= 0) {
    for (let i = bossIdx + 1; i < boundRawLines.length; i++) {
      const line = boundRawLines[i]?.trim() ?? "";
      if (!line) continue;
      if (/^#{1,4}\s+/.test(line)) break;
      const level: PanoramaRuleLevel = /禁止|不要|绝对/.test(line) ? "red" : /拍板|确认|先问/.test(line) ? "yellow" : "green";
      addRule(level, line, "老板大白话");
    }
  }
  if (!rules.length) {
    const boundLines = boundRawLines.map((l) => l.trim()).filter((l) => l && !/^#{1,6}\s+/.test(l));
    for (const line of boundLines.slice(0, 12)) {
      const level: PanoramaRuleLevel = /\[小人锁定\]|禁止|不要/.test(line) ? "red" : /待拍板|需确认/.test(line) ? "yellow" : "green";
      addRule(level, line, line.includes("[T3 Memory 只读]") ? "T3 Memory 只读" : "小人锁定");
    }
    for (const lc of input.threadState?.lockedConstraints ?? []) addRule("red", lc, "小人锁定");
    for (const part of (input.threadState?.workingState?.constraints ?? "").split(/[;；]/).map((s) => s.trim()).filter(Boolean).slice(0, 2)) addRule("yellow", part, "工作态");
    for (const item of input.strategyCard?.items ?? []) addRule(item.kind === "redline" ? "red" : item.kind === "goal" ? "green" : "yellow", item.text, "战略卡");
    for (const b of input.wikiData?.hubMemory?.boundaries ?? []) addRule("yellow", b.category ? `${b.category}：${b.summary}` : b.summary, "Hub 记忆");
  }

  const reqs: PanoReqItem[] = [];
  for (const raw of docBody(input, "requirements").split(/\r?\n/)) {
    const line = raw.trim(), tagMatch = line.match(/\[(已实现|进行中|待拍板|已推翻|superseded)\]/);
    if (!tagMatch?.[1]) continue;
    const tag = tagMatch[1], status: PanoReqItem["status"] = tag === "已实现" ? "done" : tag === "进行中" ? "wip" : tag === "待拍板" ? "open" : "sup";
    const badge = status === "done" ? "已实现" : status === "wip" ? "进行中" : status === "open" ? "待拍板" : "已推翻";
    const text = stripBullet(line.replace(/\[(已实现|进行中|待拍板|已推翻|superseded)\]/g, ""));
    if (text) reqs.push({ id: `req-${reqs.length}`, status, badge, text });
  }

  const verified: string[] = [], manual: PanoCheckItem[] = [], seenAcc = new Set<string>();
  const addVer = (t: string): void => { const s = t.trim(); if (s && !seenAcc.has(s)) { seenAcc.add(s); verified.push(s); } };
  const hash32 = (s: string): string => { let hh = 0x811c9dc5; for (let i = 0; i < s.length; i++) { hh ^= s.charCodeAt(i); hh = Math.imul(hh, 0x01000193); } return (hh >>> 0).toString(16).padStart(8, "0"); };
  const addMan = (t: string): void => { const s = t.trim(); if (s && !seenAcc.has(s)) { seenAcc.add(s); manual.push({ id: `acc-${hash32(s)}`, text: s }); } };
  for (const r of reqs) if (r.status === "done") addVer(r.text);
  if (planTotal > 0 && planCompleted >= planTotal) addVer(`计划进度 ${planCompleted}/${planTotal} 已全部完成`);
  let doneProg = 0;
  for (const line of progLines) { if (doneProg >= 4) break; const clean = stripBullet(line); if (/已完成|已实现/.test(clean)) { addVer(clean); doneProg++; } }
  for (const r of reqs) if (r.status === "wip" || r.status === "open") addMan(r.text);
  if (planTotal > 0 && planCompleted < planTotal) addMan(`亲手核对计划进度 ${planCompleted}/${planTotal}`);
  if (input.threadState?.workingState?.openQuestion?.trim()) addMan(input.threadState.workingState.openQuestion);
  if (dirtyFiles > 0) addMan(`亲手点验 ${dirtyFiles} 个未提交改动`);

  return { arch: { nodes, edges }, radar: { dirtyFiles, planCompleted, planTotal, siblingThreads, observationCount: observations.length, changes }, rules, reqs, accept: { verified, manual } };
}

export function renderPanoramaBodyHtml(
  state: PanoramaRenderState,
  input: PanoramaWikiInput,
  tr: DrawerHelpers["tr"],
  esc: DrawerHelpers["esc"],
): string {
  const b = parseWikiBoards(input);
  if (state.tab === "arch") {
    const modeLabel = state.archMode === "boss" ? tr("🤖 AI 读同源格式", "🤖 AI source format") : tr("👁 老板看流程图", "👁 Boss flow view");
    const head = `<div class="t3-comp-pano-bhead"><h3>${esc(tr("🏗️ 架构流程图", "🏗️ Architecture flow"))}</h3><button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-arch-mode">${esc(modeLabel)}</button></div>` +
      `<p class="t3-comp-pano-lead">${esc(tr("用大白话看懂项目分几块、怎么配合", "Plain-language map of modules and how they fit together"))}</p>`;
    if (!b.arch.nodes.length) return head + `<p class="t3-comp-pano-empty">${esc(tr("暂无架构节点，随着项目梳理和编译会自动生成流程图。", "No architecture nodes yet — they will appear as the project compiles."))}</p>`;
    if (state.archMode === "ai") {
      const mLines = ["flowchart LR", ...b.arch.nodes.map((n) => `  ${n.id}["${n.title.replace(/"/g, "'")}"]`), ...b.arch.edges.map((e) => `  ${e.from} --> ${e.to}`)];
      const json = JSON.stringify({ nodes: b.arch.nodes, edges: b.arch.edges }, null, 2);
      return head + `<pre class="t3-comp-pano-pre">${esc("```mermaid\n" + mLines.join("\n") + "\n```\n\n" + json)}</pre>`;
    }
    const sel = b.arch.nodes.find((n) => n.id === state.selectedNodeId) ?? b.arch.nodes[0]!;
    const pos = (i: number) => ({ x: 16 + (i % 3) * 224, y: 24 + Math.floor(i / 3) * 92 });
    const edgeSvg = b.arch.edges.map((e) => {
      const i1 = b.arch.nodes.findIndex((n) => n.id === e.from), i2 = b.arch.nodes.findIndex((n) => n.id === e.to);
      if (i1 < 0 || i2 < 0) return "";
      const p1 = pos(i1), p2 = pos(i2);
      const x1 = Math.floor(i1 / 3) === Math.floor(i2 / 3) ? p1.x + 200 : p1.x + 100;
      const y1 = Math.floor(i1 / 3) === Math.floor(i2 / 3) ? p1.y + 27 : p1.y + 54;
      const x2 = Math.floor(i1 / 3) === Math.floor(i2 / 3) ? p2.x : p2.x + 100;
      const y2 = Math.floor(i1 / 3) === Math.floor(i2 / 3) ? p2.y + 27 : p2.y;
      return `<line x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}" stroke="#64748b" stroke-width="1.6" marker-end="url(#t3-comp-pano-arrow)"/>`;
    }).join("");
    const nodeSvg = b.arch.nodes.map((n, i) => {
      const p = pos(i), act = n.id === sel.id ? " is-active" : "", label = cleanBossText(n.title);
      const short = label.length > 16 ? label.slice(0, 16) + "…" : label;
      return `<g class="t3-comp-pano-node${act}" data-bubble-action="wiki-panorama-node" data-node-id="${esc(n.id)}"><rect x="${p.x}" y="${p.y}" width="200" height="54" rx="14"/><text x="${p.x + 100}" y="${p.y + 32}" text-anchor="middle">${esc(short)}</text></g>`;
    }).join("");
    const btns = b.arch.nodes.map((n) => `<button type="button" class="t3-comp-pano-node-btn${n.id === sel.id ? " is-active" : ""}" data-bubble-action="wiki-panorama-node" data-node-id="${esc(n.id)}">${esc(cleanBossText(n.title))}</button>`).join("");
    return head + `<svg class="t3-comp-pano-svg" viewBox="0 0 680 260" role="img" aria-label="${esc(tr("架构流程图", "Architecture flow"))}"><defs><marker id="t3-comp-pano-arrow" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto"><path d="M0,0 L8,4 L0,8 z" fill="#64748b"/></marker></defs>${edgeSvg}${nodeSvg}</svg>` +
      `<div class="t3-comp-pano-node-strip">${btns}</div><div class="t3-comp-pano-detail"><strong>${esc(cleanBossText(sel.title))}</strong><p>${esc(cleanBossText(sel.desc))}</p></div>`;
  }
  if (state.tab === "radar") {
    const r = b.radar;
    const head = `<div class="t3-comp-pano-bhead"><h3>${esc(tr("🔍 改动纠偏", "🔍 Change radar"))}</h3></div>` +
      `<p class="t3-comp-pano-lead">${esc(tr("最近改了哪里，不对点纠偏", "See what changed recently and steer back anytime"))}</p>`;
    const kpi = `<div class="t3-comp-pano-kpi">` +
      `<div class="t3-comp-pano-kcard"><span>${esc(tr("待验收改动", "Pending changes"))}</span><strong>${esc(String(r.dirtyFiles))}</strong></div>` +
      `<div class="t3-comp-pano-kcard"><span>${esc(tr("计划进度", "Plan progress"))}</span><strong>${esc(`${r.planCompleted}/${r.planTotal}`)}</strong></div>` +
      `<div class="t3-comp-pano-kcard"><span>${esc(tr("并行窗口", "Parallel chats"))}</span><strong>${esc(String(r.siblingThreads))}</strong></div>` +
      `<div class="t3-comp-pano-kcard"><span>${esc(tr("自动巡检", "Auto checks"))}</span><strong>${esc(String(r.observationCount))}</strong></div></div>`;
    if (!r.changes.length) return head + kpi + `<p class="t3-comp-pano-empty">${esc(tr("暂无近期改动与观察记录，主会话运转平稳。", "No recent changes or observations yet."))}</p>`;
    const reasons = ["改多范围了", "方向不对", "先别动这块"];
    const cards = r.changes.map((c) => {
      const open = state.openCorrectIds.includes(c.id);
      const panel = open
        ? `<div class="t3-comp-pano-reasons">${reasons.map((rs) => `<button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-fill" data-fill-kind="correct" data-change-id="${esc(c.id)}" data-reason="${esc(rs)}">${esc(rs)}</button>`).join("")}` +
          `<button type="button" class="t3-comp-pano-btn is-link" data-bubble-action="wiki-panorama-fill" data-fill-kind="change-sidechat" data-change-id="${esc(c.id)}">${esc(tr("去侧聊细问", "Ask in side-chat"))}</button></div>` : "";
      return `<div class="t3-comp-pano-card"><div class="t3-comp-pano-crow"><span class="t3-comp-pano-tag">${esc(c.status)}</span><span class="t3-comp-pano-text">${esc(cleanBossText(c.text))}</span>` +
        `<button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-correct-toggle" data-change-id="${esc(c.id)}">${esc(tr("👎 不是我要的 / 纠偏", "👎 Not what I want"))}</button></div>${panel}</div>`;
    }).join("");
    return head + kpi + `<div class="t3-comp-pano-list">${cards}</div>`;
  }
  if (state.tab === "rules") {
    const filters: readonly (readonly ["all" | PanoramaRuleLevel, string])[] = [["all", "全部"], ["red", "🔴 硬禁区"], ["yellow", "🟡 先拍板"], ["green", "🟢 自动放行"]];
    const chips = filters.map(([k, lbl]) => `<button type="button" class="t3-comp-pano-chip${state.ruleFilter === k ? " is-active" : ""}" data-bubble-action="wiki-panorama-rule-filter" data-rule-filter="${esc(k)}" aria-pressed="${esc(String(state.ruleFilter === k))}">${esc(lbl)}</button>`).join("");
    const head = `<div class="t3-comp-pano-bhead"><h3>${esc(tr("🚦 红绿灯规则墙", "🚦 Rules wall"))}</h3><div class="t3-comp-pano-chips">${chips}</div></div>` +
      `<p class="t3-comp-pano-lead">${esc(tr("什么绝对不能碰、什么要先问你", "What is strictly off-limits and what needs your approval"))}</p>`;
    const list = state.ruleFilter === "all" ? b.rules : b.rules.filter((x) => x.level === state.ruleFilter);
    if (!list.length) return head + `<p class="t3-comp-pano-empty">${esc(tr("当前筛选下暂无规则，可在边界文档或记忆卡中添加。", "No rules match this filter yet."))}</p>`;
    const cards = list.map((r) => {
      const openAi = state.openRuleIds.includes(r.id);
      return `<div class="t3-comp-pano-rule is-${esc(r.level)}"><div class="t3-comp-pano-rcols"><div><span>${esc(tr("触发条件", "Trigger"))}</span><p>${esc(cleanBossText(r.trigger))}</p></div><div><span>${esc(tr("必须动作", "Required action"))}</span><p>${esc(cleanBossText(r.action))}</p></div></div>` +
        `<div class="t3-comp-pano-rfoot"><span class="t3-comp-pano-tag">${esc(r.source)}</span>` +
        `<button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-rule-ai" data-rule-id="${esc(r.id)}">${esc(tr("🤖 看 AI 格式", "🤖 AI JSON"))}</button>` +
        `<button type="button" class="t3-comp-pano-btn is-compact-fill" data-bubble-action="wiki-panorama-fill" data-fill-kind="rule" data-rule-id="${esc(r.id)}">${esc(tr("↗ 填入提醒主 AI", "↗ Remind main AI"))}</button></div>` +
        (openAi ? `<pre class="t3-comp-pano-pre">${esc(JSON.stringify(r, null, 2))}</pre>` : "") + `</div>`;
    }).join("");
    return head + `<div class="t3-comp-pano-list">${cards}</div>`;
  }
  if (state.tab === "reqs") {
    const head = `<div class="t3-comp-pano-bhead"><h3>${esc(tr("📋 需求看板", "📋 Requirements board"))}</h3><button type="button" class="t3-comp-pano-btn is-compact-fill" data-bubble-action="wiki-panorama-fill" data-fill-kind="reqs-open">${esc(tr("🚀 一键生成未完成开工单", "🚀 Build open work order"))}</button></div>` +
      `<p class="t3-comp-pano-lead">${esc(tr("看清实现了哪些功能、还差什么", "See what features are done and what still remains"))}</p>`;
    if (!b.reqs.length) return head + `<p class="t3-comp-pano-empty">${esc(tr("暂无带状态标记的需求条目，编译项目 Wiki 后会在此展示。", "No status-tagged requirements yet."))}</p>`;
    const counts = { done: 0, wip: 0, open: 0, sup: 0 };
    for (const r of b.reqs) counts[r.status]++;
    const tot = b.reqs.length;
    const segs = (["done", "wip", "open", "sup"] as const).map((k) => {
      const pct = ((counts[k] / tot) * 100).toFixed(1);
      return counts[k] ? `<span class="t3-comp-pano-seg is-${k}" style="width:${pct}%"></span>` : "";
    }).join("");
    const legend = `<div class="t3-comp-pano-legend"><span>${esc(`已实现 ${counts.done}`)}</span><span>${esc(`进行中 ${counts.wip}`)}</span><span>${esc(`待拍板 ${counts.open}`)}</span><span>${esc(`已推翻 ${counts.sup}`)}</span></div>`;
    const cards = b.reqs.map((r) => {
      const acts = (r.status === "wip" || r.status === "open" ? `<button type="button" class="t3-comp-pano-btn is-compact-fill" data-bubble-action="wiki-panorama-fill" data-fill-kind="req-next" data-req-id="${esc(r.id)}">${esc(tr("↗ 让主 AI 接着做", "↗ Continue in main AI"))}</button>` : "") +
        (r.status === "open" ? `<button type="button" class="t3-comp-pano-btn is-link" data-bubble-action="wiki-panorama-fill" data-fill-kind="decide" data-req-id="${esc(r.id)}">${esc(tr("⚖️ 去侧聊 3 选 1 拍板", "⚖️ Decide 1-of-3 in side-chat"))}</button>` : "");
      return `<div class="t3-comp-pano-rcard"><span class="t3-comp-wiki-st t3-comp-wiki-st-${esc(r.status)}">${esc(r.badge)}</span><p>${esc(cleanBossText(r.text))}</p>${acts ? `<div class="t3-comp-pano-rfoot">${acts}</div>` : ""}</div>`;
    }).join("");
    return head + `<div class="t3-comp-pano-bar">${segs}</div>${legend}<div class="t3-comp-pano-grid">${cards}</div>`;
  }
  const checkedSet = new Set(state.checkedIds);
  const doneCnt = b.accept.manual.filter((m) => checkedSet.has(m.id)).length;
  const head = `<div class="t3-comp-pano-bhead"><h3>${esc(tr("✅ 验收打勾", "✅ Acceptance checklist"))}</h3><span class="t3-comp-pano-prog">${esc(`已亲手点验 ${doneCnt} / ${b.accept.manual.length} 项`)}</span></div>` +
    `<p class="t3-comp-pano-lead">${esc(tr("最后亲手打勾确认", "Final hands-on check before shipping"))}</p>`;
  if (!b.accept.verified.length && !b.accept.manual.length) {
    return head + `<p class="t3-comp-pano-empty">${esc(tr("当前没有待验收或已核实条目，项目保持干净。", "Nothing pending verification right now."))}</p>`;
  }
  const verHtml = b.accept.verified.length
    ? `<div class="t3-comp-pano-sec"><h4>${esc(tr("自动已核实", "Auto-verified"))}</h4>${b.accept.verified.map((v) => `<div class="t3-comp-pano-ver">${esc("✓ " + cleanBossText(v))}</div>`).join("")}</div>` : "";
  const manHtml = b.accept.manual.length
    ? `<div class="t3-comp-pano-sec"><h4>${esc(tr("待老板亲手点验", "Manual boss check"))}</h4>${b.accept.manual.map((m) => {
        const on = checkedSet.has(m.id);
        return `<button type="button" class="t3-comp-pano-check${on ? " is-checked" : ""}" role="checkbox" aria-checked="${esc(String(on))}" data-bubble-action="wiki-panorama-check" data-check-id="${esc(m.id)}">${esc((on ? "☑ " : "☐ ") + cleanBossText(m.text))}</button>`;
      }).join("")}</div>` : "";
  const foot = `<div class="t3-comp-pano-foot"><button type="button" class="t3-comp-pano-btn is-compact-fill" data-bubble-action="wiki-panorama-fill" data-fill-kind="accept-unchecked">${esc(tr("↗ 把未勾选项发给主 AI 核实", "↗ Ask main AI to verify unchecked"))}</button></div>`;
  return head + verHtml + manHtml + foot;
}
