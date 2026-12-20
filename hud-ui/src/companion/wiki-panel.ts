// Private Wiki reads and high-risk decisions share the bubble's checked scope.
import type { CompanionClient, LoadedScope } from "./companion-client";
import type { DiscussionCard } from "./chat-view";
import { formatCompanionBodyHtml } from "./chat-history";
import { parseWikiBoards, renderPanoramaBodyHtml, type PanoramaRuleLevel, type PanoramaTab, type PanoramaWikiInput } from "./drawer-panel";
import { isLiveTarget } from "./scope";
import { isRecord } from "./types";

export type CompanionWikiSlug = "index" | "requirements" | "overview" | "boundaries" | "progress" | "log";
type WikiTab = Exclude<CompanionWikiSlug, "index">;
type MemoryMode = "cards" | "wiki";
type Tr = (zh: string, en: string) => string;
type Esc = (value: unknown) => string;

export interface CompanionWikiDoc { readonly slug: CompanionWikiSlug; readonly title: string; readonly bodyMd: string; readonly revision: number; readonly updatedAtMs: number; }
export interface CompanionHubBoundaryRef { readonly id: string; readonly category: string; readonly summary: string; }
export interface CompanionRiskAlert {
  readonly sequence: number; readonly fingerprint: string; readonly boundarySummary: string; readonly question: string;
  readonly options: readonly { readonly id: string; readonly label: string; readonly summary?: string; readonly recommended?: boolean; }[];
  readonly createdAtMs: number;
}
export interface CompanionWikiPayload {
  readonly projectKey: string; readonly isolated: boolean; readonly wikiDir: string | null; readonly docs: readonly CompanionWikiDoc[];
  readonly hubMemory: { readonly available: boolean; readonly readonly: boolean; readonly boundaryCount: number; readonly boundaries: readonly CompanionHubBoundaryRef[]; };
  readonly riskAlert: CompanionRiskAlert | null; readonly compiledByLlm?: boolean; readonly lastMode?: string;
}
const tabs: readonly [WikiTab, string, string][] = [
  ["requirements", "需求规格", "Requirements"], ["overview", "概览架构", "Overview"], ["boundaries", "红线边界", "Boundaries"], ["progress", "当前进度", "Progress"], ["log", "项目日志", "Project log"],
];
const isTab = (value: unknown): value is WikiTab => tabs.some(([slug]) => slug === value);
const isCount = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const nonempty = (value: unknown): value is string => typeof value === "string" && value.trim().length > 0;

export function normalizeRiskAlert(raw: unknown): CompanionRiskAlert | null {
  if (!isRecord(raw)) return null;
  const { sequence, fingerprint, boundarySummary, question, options, createdAtMs } = raw;
  if (!isCount(sequence) || !isCount(createdAtMs) || !nonempty(fingerprint) || !nonempty(boundarySummary)
    || !nonempty(question) || !Array.isArray(options) || !options.length) return null;
  const ids = new Set<string>();
  const choices: CompanionRiskAlert["options"][number][] = [];
  for (const item of options) {
    if (!isRecord(item)) return null;
    const { id, label, summary, recommended } = item;
    if (!nonempty(id) || !nonempty(label) || ids.has(id)) return null;
    ids.add(id);
    choices.push({ id, label, ...(nonempty(summary) ? { summary } : {}), recommended: recommended === true });
  }
  return { sequence, fingerprint, boundarySummary, question, options: choices, createdAtMs };
}

export function normalizeWikiPayload(raw: unknown): CompanionWikiPayload | null {
  if (!isRecord(raw)) return null;
  const { projectKey, isolated, wikiDir, docs, hubMemory, riskAlert, compiledByLlm, lastMode } = raw;
  if (!nonempty(projectKey) || typeof isolated !== "boolean" || !(wikiDir === null || typeof wikiDir === "string")
    || !Array.isArray(docs) || !isRecord(hubMemory)) return null;
  const { available, readonly, boundaryCount, boundaries = [] } = hubMemory;
  if (typeof available !== "boolean" || typeof readonly !== "boolean" || !Array.isArray(boundaries)
    || (boundaryCount !== undefined && !isCount(boundaryCount))) return null;
  const pages: CompanionWikiDoc[] = [];
  for (const item of docs) {
    if (!isRecord(item)) continue;
    const { slug, title, bodyMd, revision = 1, updatedAtMs = 0 } = item;
    if ((slug === "index" || isTab(slug)) && typeof title === "string" && typeof bodyMd === "string"
      && isCount(revision) && isCount(updatedAtMs)) pages.push({ slug, title, bodyMd, revision, updatedAtMs });
  }
  const refs: CompanionHubBoundaryRef[] = [];
  for (const item of boundaries) {
    if (!isRecord(item)) continue;
    const { id, category, summary } = item;
    if (nonempty(id) && typeof category === "string" && nonempty(summary)) refs.push({ id, category, summary });
  }
  return { projectKey, isolated, wikiDir, docs: pages, hubMemory: { available, readonly, boundaryCount: boundaryCount ?? refs.length, boundaries: refs },
    riskAlert: normalizeRiskAlert(riskAlert),
    ...(typeof compiledByLlm === "boolean" ? { compiledByLlm } : {}),
    ...(typeof lastMode === "string" && lastMode.trim() ? { lastMode: lastMode.trim() } : {}) };
}

export function riskAlertToDiscussionCard(alert: CompanionRiskAlert): DiscussionCard {
  const selected = Math.max(0, alert.options.findIndex(item => item.recommended));
  return { verdict: "discussion", boundary: alert.boundarySummary, question: alert.question, options: alert.options.map(({ id, label }, index) => ({ id, label, recommended: index === selected })) };
}
export function sameRisk(a?: CompanionRiskAlert | null, b?: CompanionRiskAlert | null): boolean { return a?.sequence === b?.sequence && a?.fingerprint === b?.fingerprint; }
// Unlike ordinary Companion requests, Wiki RPCs carry a nested scope.
export function wikiRpcPayload(action: "companion:wiki:get" | "companion:wiki:dismissAlert" | "companion:wiki:compile", fields: Record<string, string>, remote: boolean, extra: Record<string, unknown>): Record<string, unknown> {
  const scope: Record<string, string> = {};
  for (const key of ["environmentId", "projectId", "worktreeId", "threadId"]) { if (fields[key]) scope[key] = fields[key]; }
  const { projectRoot } = fields;
  if (action === "companion:wiki:get") return { scope, ...(remote ? { remote } : projectRoot ? { projectRoot } : {}) };
  if (action === "companion:wiki:compile") return { scope, ...(remote ? { remote } : projectRoot ? { projectRoot } : {}), ...(typeof extra["mode"] === "string" && extra["mode"] ? { mode: extra["mode"] } : {}) };
  return { scope, sequence: extra["sequence"], fingerprint: extra["fingerprint"] };
}
export async function fetchCompanionWiki(client: CompanionClient, target: LoadedScope): Promise<CompanionWikiPayload | null> {
  return normalizeWikiPayload(await client.callRpc("companion:wiki:get", {}, { target }));
}
export async function compileCompanionWiki(client: CompanionClient, target: LoadedScope, mode = "compile"): Promise<CompanionWikiPayload | null> {
  return normalizeWikiPayload(await client.callRpc("companion:wiki:compile", { mode }, { target }));
}

export async function dismissCompanionWikiAlert(client: CompanionClient, alert?: CompanionRiskAlert): Promise<boolean> {
  const target = client.loadedScope();
  if (!alert || !target || target.remote || !isLiveTarget(client, target) || !sameRisk(client.state.threadState?.riskAlert, alert)) return false;
  try {
    const { sequence, fingerprint } = alert;
    const result = await client.callRpc("companion:wiki:dismissAlert", { sequence, fingerprint }, { target });
    const ts = client.state.threadState;
    if (result["dismissed"] !== true || !isLiveTarget(client, target) || !ts || !sameRisk(ts.riskAlert, alert)) return false;
    client.state.threadState = { ...ts, riskAlert: null };
    return true;
  } catch { return false; } // Best effort, never block private chat on persistence.
}

export function renderMemorySubNavHtml(mode: MemoryMode, activeTab: WikiTab, wikiData: CompanionWikiPayload | null,
  tr: Tr, esc: Esc): string {
  const hub = wikiData?.hubMemory;
  const badge = hub?.available && hub.readonly
    ? `<span class="t3-comp-wiki-count">${esc(tr(`只读 ${hub.boundaryCount}`, `${hub.boundaryCount} read-only`))}</span>` : "";
  return `<nav class="t3-comp-wiki-subnav" aria-label="${esc(tr("记忆视图", "Memory view"))}">` +
    `<div class="t3-comp-wiki-segment">` +
    `<button type="button" data-bubble-action="wiki-mode-cards" aria-pressed="${esc(String(mode === "cards"))}">${esc(tr("记忆卡片", "Cards"))}</button>` +
    `<button type="button" data-bubble-action="wiki-mode-wiki" aria-pressed="${esc(String(mode === "wiki"))}">${esc(tr("项目 Wiki 规范", "Project Wiki"))}</button></div>` +
    badge + `<button type="button" data-bubble-action="wiki-open-log" aria-pressed="${esc(String(mode === "wiki" && activeTab === "log"))}">${esc(tr("项目日志", "Project log"))}</button></nav>`;
}

interface WikiPanelInput {
  readonly activeSlug: WikiTab; readonly wikiData: CompanionWikiPayload | null; readonly wikiLoading: boolean;
  readonly wikiCompiling?: boolean; readonly wikiError: string; readonly isRemote?: boolean; readonly tr: Tr; readonly esc: Esc;
}

function renderPage({ activeSlug, wikiData, wikiLoading, wikiError, tr, esc }: WikiPanelInput): string {
  if (wikiLoading) return `<p class="t3-comp-wiki-note" role="status">${esc(tr("正在读取项目 Wiki…", "Loading project Wiki…"))}</p>`;
  if (wikiError) return `<p class="t3-comp-wiki-note" role="alert">${esc(wikiError)}</p>`;
  const doc = wikiData?.docs.find(page => page.slug === activeSlug);
  const hub = wikiData?.hubMemory;
  const body = doc?.bodyMd.trim() ? formatCompanionBodyHtml(doc.bodyMd, esc)
    .replaceAll("[小人锁定]", '<span class="t3-comp-wiki-src-lock">小人锁定</span>')
    .replaceAll("[T3 Memory 只读]", '<span class="t3-comp-wiki-src-hub">T3 Memory 只读</span>')
    .replaceAll("[已实现]", '<span class="t3-comp-wiki-st t3-comp-wiki-st-done">已实现</span>')
    .replaceAll("[进行中]", '<span class="t3-comp-wiki-st t3-comp-wiki-st-wip">进行中</span>')
    .replaceAll("[待拍板]", '<span class="t3-comp-wiki-st t3-comp-wiki-st-open">待拍板</span>')
    .replaceAll("[已推翻]", '<span class="t3-comp-wiki-st t3-comp-wiki-st-sup">已推翻</span>')
    .replaceAll("[superseded]", '<span class="t3-comp-wiki-st t3-comp-wiki-st-sup">已推翻</span>')
    : `<p class="t3-comp-wiki-note">${esc(tr("此页暂无内容，小人会随项目进展自动整理。", "This page will fill in as the project progresses."))}</p>`;
  const refs = activeSlug === "boundaries" && hub?.available && hub.readonly
    ? hub.boundaries.filter(ref => !doc?.bodyMd.includes(ref.summary)).map(ref =>
      `<li><span class="t3-comp-wiki-src-hub">${esc(tr("T3 Memory 只读", "T3 Memory read-only"))}</span> ${esc(ref.category)} · ${esc(ref.summary)}</li>`).join("") : "";
  return `<article class="t3-comp-wiki-body">${body}${refs ? `<ul class="t3-comp-md-ul">${refs}</ul>` : ""}</article>`;
}

export function renderWikiPanelHtml(input: WikiPanelInput): string {
  const { wikiData, activeSlug, wikiLoading, wikiCompiling = false, wikiError, isRemote = false, tr, esc } = input;
  const hub = wikiData?.hubMemory;
  const linked = hub?.available && hub.readonly;
  const status = linked ? tr(`T3 Memory 只读 · ${hub.boundaryCount} 条边界`, `T3 Memory read-only · ${hub.boundaryCount} boundaries`)
    : wikiLoading ? tr("正在检查 T3 Memory…", "Checking T3 Memory…") : tr("未连接 T3 Memory", "T3 Memory disconnected");
  const isolation = wikiData?.isolated === false ? tr("未确认 Wiki 隔离状态", "Wiki isolation unconfirmed")
    : tr("🔒 小人私有自动 Wiki · 主会话默认 0 感知", "🔒 Private auto Wiki · hidden from main chat by default");
  const isLlm = wikiData?.compiledByLlm === true;
  const srcBadge = `<span class="${isLlm ? "t3-comp-wiki-src-llm" : "t3-comp-wiki-count"}">${esc(isLlm ? tr("✨ LLM 深度编译", "✨ LLM compiled") : tr("本地快装", "Local quick"))}</span>`;
  const compileDis = wikiCompiling || wikiLoading || isRemote ? " disabled" : "";
  const compileTitle = isRemote ? ` title="${esc(tr("仅本机可用", "Local only"))}"` : "";
  const actionDis = wikiLoading ? " disabled" : "";
  const toolbar = `<div class="t3-comp-wiki-toolbar">${srcBadge}` +
    `<button type="button" data-bubble-action="wiki-panorama-open">${esc(tr("⛶ 宽屏看图", "⛶ Panorama"))}</button>` +
    `<button type="button" data-bubble-action="wiki-compile-now"${compileDis}${compileTitle}>${esc(wikiCompiling ? tr("编译中…", "Compiling…") : tr("立即编译", "Compile"))}</button>` +
    `<button type="button" data-bubble-action="wiki-fill-doc"${actionDis}>${esc(tr("一键填入主框", "Fill composer"))}</button>` +
    `<button type="button" data-bubble-action="wiki-copy-doc"${actionDis}>${esc(tr("复制 Markdown", "Copy Markdown"))}</button></div>`;
  const nav = tabs.map(([slug, zh, en]) =>
    `<button type="button" data-bubble-action="wiki-tab" data-wiki-slug="${esc(slug)}" aria-pressed="${esc(String(slug === activeSlug))}">${esc(tr(zh, en))}</button>`).join("");
  return `<section class="t3-comp-wiki-panel"><div class="t3-comp-wiki-isolation"><strong>${esc(isolation)}</strong>` +
    `<span class="${linked ? "t3-comp-wiki-src-hub" : "t3-comp-wiki-count"}">${esc(status)}</span>` +
    `<button type="button" data-bubble-action="wiki-refresh">${esc(wikiError ? tr("重试", "Retry") : tr("刷新", "Refresh"))}</button></div>` +
    toolbar + `<nav class="t3-comp-wiki-tabs" aria-label="${esc(tr("规范章节", "Wiki sections"))}">${nav}</nav>${renderPage(input)}</section>`;
}

interface WikiDeps {
  readonly client: CompanionClient; readonly tr: Tr; readonly esc: Esc; readonly repaint: () => void; readonly isDisposed: () => boolean;
  readonly fillDraft?: (draft: string, opts?: { readonly handoff?: boolean; readonly raw?: boolean; readonly fromHistory?: boolean; readonly target?: LoadedScope }) => Promise<void>;
  readonly copyText?: (text: string) => Promise<void>; readonly toast?: (msg: string) => void; readonly askSideChat?: (text: string) => void;
}
interface DocWithKeyEvents { addEventListener?(type: string, cb: (e: Event) => void, capture?: boolean): void; removeEventListener?(type: string, cb: (e: Event) => void, capture?: boolean): void; }
const PANO_TABS: readonly (readonly [PanoramaTab, string, string])[] = [
  ["arch", "🏗️ 架构", "🏗️ Arch"], ["radar", "🔍 纠偏", "🔍 Radar"], ["rules", "🚦 规则", "🚦 Rules"], ["reqs", "📋 需求", "📋 Reqs"], ["accept", "✅ 验收", "✅ Accept"],
];
const isPanoTab = (v: unknown): v is PanoramaTab => PANO_TABS.some(([k]) => k === v);
const isRuleFilter = (v: unknown): v is "all" | PanoramaRuleLevel => v === "all" || v === "red" || v === "yellow" || v === "green";

export function createWikiController({ client, tr, esc, repaint, isDisposed, fillDraft, copyText, toast, askSideChat }: WikiDeps) {
  let mode: MemoryMode = "cards", activeSlug: WikiTab = "requirements";
  let data: CompanionWikiPayload | null = null, owner: LoadedScope | null = null;
  let loading = false, compiling = false, error = "", reqSeq = 0;
  let panoHost: HTMLElement | null = null, panoDialog: HTMLElement | null = null, panoTrigger: HTMLElement | null = null;
  let panoDoc: Document | null = null;
  let panoDocCleanup: (() => void) | null = null;
  let panoTab: PanoramaTab = "arch", archMode: "boss" | "ai" = "boss", selectedNodeId = "", ruleFilter: "all" | PanoramaRuleLevel = "all", checkedKey = "";
  const openRuleIds = new Set<string>(), openCorrectIds = new Set<string>(), checkedIds = new Set<string>();

  const panoInput = (): PanoramaWikiInput => ({
    wikiData: data, threadState: client.state.threadState, strategyCard: client.state.strategyCard,
    brief: client.state.brief, localProject: !Boolean(owner?.remote ?? client.loadedScope()?.remote),
  });
  const panoStorage = (): Storage | null => { try { return globalThis.localStorage ?? globalThis.window?.localStorage ?? null; } catch { return null; } };
  function syncChecked(pk: string): void {
    if (pk === checkedKey) return;
    checkedIds.clear(); checkedKey = pk;
    if (!pk) return;
    try {
      const raw = panoStorage()?.getItem(`t3-comp-pano-accept:${pk}`);
      if (raw) { const arr = JSON.parse(raw); if (Array.isArray(arr)) for (const x of arr) if (typeof x === "string") checkedIds.add(x); }
    } catch {}
  }
  function saveChecked(): void {
    if (!checkedKey) return;
    try { panoStorage()?.setItem(`t3-comp-pano-accept:${checkedKey}`, JSON.stringify([...checkedIds])); } catch {}
  }
  function onPanoClick(ev: Event): void {
    if (isDisposed() || !panoHost) return;
    const el = ev.target as HTMLElement | null;
    if (el?.classList?.contains?.("t3-comp-pano-mask")) { ev.preventDefault?.(); ev.stopPropagation?.(); closePanorama(true); return; }
    const btn = el?.closest?.("[data-bubble-action]") as HTMLElement | null;
    const act = btn?.getAttribute?.("data-bubble-action") ?? "";
    if (btn && act) { ev.preventDefault?.(); ev.stopPropagation?.(); handle(act, btn); }
  }
  function onPanoKeydown(ev: Event): void {
    if (isDisposed() || !panoHost) return;
    if ((ev as KeyboardEvent).key !== "Escape") return;
    ev.preventDefault?.(); ev.stopPropagation?.(); closePanorama(true);
  }
  function closePanorama(restoreFocus = false): void {
    const doc = panoDoc;
    panoHost?.removeEventListener?.("click", onPanoClick);
    panoHost?.removeEventListener?.("keydown", onPanoKeydown);
    panoDocCleanup?.(); panoDocCleanup = null;
    panoHost?.remove?.(); panoHost = null; panoDialog = null;
    if (restoreFocus) {
      const alive = panoTrigger && panoTrigger.isConnected !== false && panoTrigger.parentElement !== null;
      const target = alive ? panoTrigger : ((doc?.querySelector?.('[data-bubble-action="wiki-panorama-open"]') ?? doc?.querySelector?.('[data-bubble-input="true"]')) as HTMLElement | null);
      try { target?.focus?.(); } catch {}
    }
    panoTrigger = null; panoDoc = null;
  }
  function renderPanorama(): void {
    const target = client.loadedScope();
    if (!panoDialog || isDisposed() || !target || !isLiveTarget(client, target)) { closePanorama(false); return; }
    syncChecked(data?.projectKey ?? "");
    const isRemote = Boolean(target.remote);
    const compDis = compiling || loading || isRemote ? " disabled" : "";
    const tabsHtml = PANO_TABS.map(([k, zh, en]) =>
      `<button type="button" class="t3-comp-pano-tab${panoTab === k ? " is-active" : ""}" data-bubble-action="wiki-panorama-tab" data-pano-tab="${esc(k)}" aria-pressed="${esc(String(panoTab === k))}">${esc(tr(zh, en))}</button>`).join("");
    const header = `<div class="t3-comp-pano-head"><div class="t3-comp-pano-tabs">${tabsHtml}</div><div class="t3-comp-pano-hacts">` +
      `<button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-compile"${compDis}>${esc(compiling ? tr("编译中…", "Compiling…") : tr("立即编译", "Compile"))}</button>` +
      `<button type="button" class="t3-comp-pano-btn" data-bubble-action="wiki-panorama-fill" data-fill-kind="handoff">${esc(tr("一键交接", "Handoff"))}</button>` +
      `<button type="button" class="t3-comp-pano-close" data-bubble-action="wiki-panorama-close" aria-label="${esc(tr("关闭全景台", "Close panorama"))}">×</button></div></div>`;
    const body = renderPanoramaBodyHtml({ tab: panoTab, archMode, selectedNodeId, ruleFilter, openRuleIds: [...openRuleIds], openCorrectIds: [...openCorrectIds], checkedIds: [...checkedIds] }, panoInput(), tr, esc);
    panoDialog.innerHTML = header + `<div class="t3-comp-pano-body">${body}</div>`;
  }
  function openPanorama(trigger: HTMLElement, target: LoadedScope): void {
    if (isDisposed() || !isLiveTarget(client, target)) return;
    const doc = trigger.ownerDocument ?? trigger.closest?.("body")?.ownerDocument ?? null;
    const body = doc?.body ?? null;
    if (!doc || !body) return;
    closePanorama(false);
    const reqTab = trigger.getAttribute?.("data-pano-tab");
    if (isPanoTab(reqTab)) panoTab = reqTab;
    panoTrigger = trigger;
    panoDoc = doc;
    const existing = doc.getElementById("t3-comp-panorama-host");
    if (existing) existing.remove?.();
    const host = doc.createElement("div"); host.id = "t3-comp-panorama-host";
    const mask = doc.createElement("div"); mask.className = "t3-comp-pano-mask";
    const dialog = doc.createElement("div"); dialog.className = "t3-comp-pano-dialog";
    dialog.setAttribute("tabindex", "-1"); dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-label", tr("项目可视化全景台", "Project visual panorama"));
    host.appendChild(mask); host.appendChild(dialog); body.appendChild(host);
    host.addEventListener("click", onPanoClick); host.addEventListener("keydown", onPanoKeydown);
    const evDoc: DocWithKeyEvents = doc;
    if (typeof evDoc.addEventListener === "function") {
      evDoc.addEventListener("keydown", onPanoKeydown, true);
      panoDocCleanup = () => evDoc.removeEventListener?.("keydown", onPanoKeydown, true);
    }
    panoHost = host; panoDialog = dialog;
    try { dialog.focus?.({ preventScroll: true }); } catch {}
    syncChecked(data?.projectKey ?? "");
    renderPanorama();
    if (!data && !loading) void load(target);
  }
  function handlePanoFill(button: HTMLElement, target: LoadedScope): void {
    const kind = button.getAttribute("data-fill-kind") ?? "";
    const boards = parseWikiBoards(panoInput());
    let text = "";
    if (kind === "correct") {
      const chg = boards.radar.changes.find((c) => c.id === button.getAttribute("data-change-id"));
      const reason = button.getAttribute("data-reason") ?? "需要调整";
      if (chg) text = `关于「${chg.text}」，我觉得${reason}，请先停一下并按这个方向修正。`;
    } else if (kind === "change-sidechat") {
      const chg = boards.radar.changes.find((c) => c.id === button.getAttribute("data-change-id"));
      if (chg) { closePanorama(false); askSideChat?.(`帮我细问一下这条改动的影响与风险：${chg.text}`); }
      return;
    } else if (kind === "rule") {
      const rule = boards.rules.find((r) => r.id === button.getAttribute("data-rule-id"));
      if (rule) text = `提醒你遵守这条项目规则（${rule.source}）：${rule.text}。`;
    } else if (kind === "req-next") {
      const req = boards.reqs.find((r) => r.id === button.getAttribute("data-req-id"));
      if (req) text = `请接着推进这条需求：${req.text}。先列出改动范围与核对点。`;
    } else if (kind === "reqs-open") {
      const open = boards.reqs.filter((r) => r.status === "wip" || r.status === "open");
      text = open.length ? `请按以下未完成需求继续开工：\n${open.map((r, i) => `${i + 1}. [${r.badge}] ${r.text}`).join("\n")}` : "请帮我核对当前所有需求是否已全部收尾。";
    } else if (kind === "decide") {
      const req = boards.reqs.find((r) => r.id === button.getAttribute("data-req-id"));
      if (req) { closePanorama(false); askSideChat?.(`针对待拍板需求「${req.text}」，请给我 3 个可选方案并标注推荐项，方便我 3 选 1 拍板。`); }
      return;
    } else if (kind === "accept-unchecked") {
      const un = boards.accept.manual.filter((m) => !checkedIds.has(m.id));
      text = un.length ? `请帮我逐项核实以下未勾选的验收项并说明结果：\n${un.map((m, i) => `${i + 1}. ${m.text}`).join("\n")}` : "全部验收项都已勾选，请给出最终收尾确认。";
    } else if (kind === "handoff") {
      const md = client.state.briefMarkdown?.trim();
      text = md || `# 项目交接摘要\n${boards.reqs.slice(0, 6).map((r) => `- [${r.badge}] ${r.text}`).join("\n")}\n${boards.rules.slice(0, 6).map((r) => `- [${r.source}] ${r.text}`).join("\n")}`.trim();
    }
    if (text) void fillDraft?.(text, { raw: true, fromHistory: true, target });
  }

  function openCards(): void { mode = "cards"; activeSlug = "requirements"; }
  function reset(): void { reqSeq++; closePanorama(false); openCards(); owner = null; data = null; loading = false; compiling = false; error = ""; checkedKey = ""; checkedIds.clear(); openRuleIds.clear(); openCorrectIds.clear(); }
  async function load(target: LoadedScope): Promise<void> {
    const request = ++reqSeq; owner = target; loading = true; compiling = false; error = ""; repaint();
    const result = await fetchCompanionWiki(client, target).catch(() => null);
    if (isDisposed() || request !== reqSeq || !isLiveTarget(client, target)) return;
    data = result; loading = false;
    if (!result) error = tr("项目 Wiki 读取失败，请重试。", "Could not load the project Wiki. Try again.");
    repaint(); if (panoHost) renderPanorama();
  }
  async function compileNow(target: LoadedScope): Promise<void> {
    if (target.remote) { toast?.(tr("远端会话仅只读，编译仅本机可用。", "Compile is local-only for remote sessions.")); return; }
    if (compiling || loading) return;
    const request = ++reqSeq; owner = target; compiling = true; error = ""; repaint(); if (panoHost) renderPanorama();
    const result = await compileCompanionWiki(client, target, "compile").catch(() => null);
    if (isDisposed() || request !== reqSeq || !isLiveTarget(client, target)) return;
    compiling = false;
    if (!result) { error = tr("项目 Wiki 编译失败，请重试。", "Could not compile the project Wiki. Try again."); toast?.(error); repaint(); if (panoHost) renderPanorama(); return; }
    data = result; const ts = client.state.threadState;
    if (result.riskAlert && ts) client.state.threadState = { ...ts, riskAlert: result.riskAlert };
    toast?.(tr("项目 Wiki 已完成编译整理。", "Project Wiki compiled."));
    repaint(); if (panoHost) renderPanorama();
  }
  function copyDoc(target: LoadedScope, text: string): void {
    if (!text.trim()) { toast?.(tr("当前章节暂无可复制内容。", "No content in this section to copy.")); return; }
    void (async (): Promise<void> => {
      try {
        if (!copyText) throw new Error("copy_unavailable");
        await copyText(text);
        if (!isDisposed() && isLiveTarget(client, target)) toast?.(tr("当前章节 Markdown 已复制。", "Section Markdown copied."));
      } catch { if (!isDisposed() && isLiveTarget(client, target)) toast?.(tr("复制失败，请手动复制。", "Copy failed. Please copy manually.")); }
    })();
  }

  function handle(action: string, button: HTMLElement): void {
    const target = client.loadedScope();
    if (!target || !isLiveTarget(client, target) || isDisposed()) return;
    if (action.startsWith("wiki-panorama-")) {
      if (action === "wiki-panorama-open") openPanorama(button, target);
      else if (action === "wiki-panorama-close") closePanorama(true);
      else if (action === "wiki-panorama-tab") { const t = button.getAttribute("data-pano-tab"); if (isPanoTab(t)) { panoTab = t; renderPanorama(); } }
      else if (action === "wiki-panorama-arch-mode") { archMode = archMode === "boss" ? "ai" : "boss"; renderPanorama(); }
      else if (action === "wiki-panorama-node") { const id = button.getAttribute("data-node-id"); if (id) { selectedNodeId = id; renderPanorama(); } }
      else if (action === "wiki-panorama-rule-filter") { const f = button.getAttribute("data-rule-filter"); if (isRuleFilter(f)) { ruleFilter = f; renderPanorama(); } }
      else if (action === "wiki-panorama-rule-ai") { const id = button.getAttribute("data-rule-id"); if (id) { if (openRuleIds.has(id)) openRuleIds.delete(id); else openRuleIds.add(id); renderPanorama(); } }
      else if (action === "wiki-panorama-correct-toggle") { const id = button.getAttribute("data-change-id"); if (id) { if (openCorrectIds.has(id)) openCorrectIds.delete(id); else openCorrectIds.add(id); renderPanorama(); } }
      else if (action === "wiki-panorama-check") { const id = button.getAttribute("data-check-id"); if (id && data?.projectKey) { syncChecked(data.projectKey); if (checkedIds.has(id)) checkedIds.delete(id); else checkedIds.add(id); saveChecked(); renderPanorama(); } }
      else if (action === "wiki-panorama-compile") void compileNow(target);
      else if (action === "wiki-panorama-fill") handlePanoFill(button, target);
      return;
    }
    if (action === "wiki-mode-cards") { mode = "cards"; repaint(); return; }
    if (action === "wiki-compile-now") { mode = "wiki"; void compileNow(target); return; }
    if (action === "wiki-fill-doc" || action === "wiki-copy-doc") {
      const text = data?.docs.find(page => page.slug === activeSlug)?.bodyMd ?? "";
      if (action === "wiki-copy-doc") { copyDoc(target, text); return; }
      if (!text.trim()) { toast?.(tr("当前章节暂无可填入内容。", "No content in this section to fill.")); return; }
      void fillDraft?.(text, { raw: true, fromHistory: true, target }); return;
    }
    if (action === "wiki-tab") {
      const slug = button.getAttribute("data-wiki-slug");
      if (!isTab(slug)) return;
      activeSlug = slug;
    } else if (action === "wiki-open-log") activeSlug = "log";
    else if (action !== "wiki-mode-wiki" && action !== "wiki-refresh") return;
    mode = "wiki";
    if (action === "wiki-refresh" || (!data && !loading && !error)) void load(target);
    else repaint();
  }

  function render() {
    if (owner && !isLiveTarget(client, owner)) reset();
    const isRemote = Boolean(owner?.remote ?? client.loadedScope()?.remote);
    const wikiSubNavHtml = renderMemorySubNavHtml(mode, activeSlug, data, tr, esc);
    const wikiPanelHtml = mode === "wiki"
      ? renderWikiPanelHtml({ activeSlug, wikiData: data, wikiLoading: loading, wikiCompiling: compiling, wikiError: error, isRemote, tr, esc }) : undefined;
    return { wikiSubNavHtml, wikiPanelHtml };
  }

  return { handle, render, reset, openCards, closePanorama };
}
