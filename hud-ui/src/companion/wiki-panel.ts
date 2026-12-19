// Private Wiki reads and high-risk decisions share the bubble's checked scope.
import type { CompanionClient, LoadedScope } from "./companion-client";
import type { DiscussionCard } from "./chat-view";
import { formatCompanionBodyHtml } from "./chat-history";
import { isLiveTarget } from "./scope";
import { isRecord } from "./types";

export type CompanionWikiSlug = "index" | "overview" | "boundaries" | "progress" | "log";
type WikiTab = Exclude<CompanionWikiSlug, "index">;
type MemoryMode = "cards" | "wiki";
type Tr = (zh: string, en: string) => string;
type Esc = (value: unknown) => string;

export interface CompanionWikiDoc {
  readonly slug: CompanionWikiSlug;
  readonly title: string;
  readonly bodyMd: string;
  readonly revision: number;
  readonly updatedAtMs: number;
}

export interface CompanionHubBoundaryRef {
  readonly id: string;
  readonly category: string;
  readonly summary: string;
}

export interface CompanionRiskAlert {
  readonly sequence: number;
  readonly fingerprint: string;
  readonly boundarySummary: string;
  readonly question: string;
  readonly options: readonly {
    readonly id: string;
    readonly label: string;
    readonly summary?: string;
    readonly recommended?: boolean;
  }[];
  readonly createdAtMs: number;
}

export interface CompanionWikiPayload {
  readonly projectKey: string;
  readonly isolated: boolean;
  readonly wikiDir: string | null;
  readonly docs: readonly CompanionWikiDoc[];
  readonly hubMemory: {
    readonly available: boolean;
    readonly readonly: boolean;
    readonly boundaryCount: number;
    readonly boundaries: readonly CompanionHubBoundaryRef[];
  };
  readonly riskAlert: CompanionRiskAlert | null;
}

const tabs: readonly [WikiTab, string, string][] = [
  ["overview", "概览与目标", "Overview"],
  ["boundaries", "红线与边界", "Boundaries"],
  ["progress", "当前进度", "Progress"],
  ["log", "项目日志", "Project log"],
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
  const { projectKey, isolated, wikiDir, docs, hubMemory, riskAlert } = raw;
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
    riskAlert: normalizeRiskAlert(riskAlert) };
}

export function riskAlertToDiscussionCard(alert: CompanionRiskAlert): DiscussionCard {
  const selected = Math.max(0, alert.options.findIndex(item => item.recommended));
  return {
    verdict: "discussion", boundary: alert.boundarySummary, question: alert.question,
    options: alert.options.map(({ id, label }, index) => ({ id, label, recommended: index === selected })),
  };
}

export function sameRisk(a?: CompanionRiskAlert | null, b?: CompanionRiskAlert | null): boolean {
  return a?.sequence === b?.sequence && a?.fingerprint === b?.fingerprint;
}

// Unlike ordinary Companion requests, Wiki RPCs carry a nested scope.
export function wikiRpcPayload(action: "companion:wiki:get" | "companion:wiki:dismissAlert",
  fields: Record<string, string>, remote: boolean, extra: Record<string, unknown>): Record<string, unknown> {
  const scope: Record<string, string> = {};
  for (const key of ["environmentId", "projectId", "worktreeId", "threadId"]) {
    if (fields[key]) scope[key] = fields[key];
  }
  const { projectRoot } = fields;
  if (action === "companion:wiki:get") return { scope, ...(remote ? { remote } : projectRoot ? { projectRoot } : {}) };
  return { scope, sequence: extra["sequence"], fingerprint: extra["fingerprint"] };
}

export async function fetchCompanionWiki(client: CompanionClient, target: LoadedScope): Promise<CompanionWikiPayload | null> {
  const raw = await client.callRpc("companion:wiki:get", {}, { target });
  return normalizeWikiPayload(raw);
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
  readonly activeSlug: WikiTab;
  readonly wikiData: CompanionWikiPayload | null;
  readonly wikiLoading: boolean;
  readonly wikiError: string;
  readonly tr: Tr;
  readonly esc: Esc;
}

function renderPage({ activeSlug, wikiData, wikiLoading, wikiError, tr, esc }: WikiPanelInput): string {
  if (wikiLoading) return `<p class="t3-comp-wiki-note" role="status">${esc(tr("正在读取项目 Wiki…", "Loading project Wiki…"))}</p>`;
  if (wikiError) return `<p class="t3-comp-wiki-note" role="alert">${esc(wikiError)}</p>`;
  const doc = wikiData?.docs.find(page => page.slug === activeSlug);
  const hub = wikiData?.hubMemory;
  const body = doc?.bodyMd.trim() ? formatCompanionBodyHtml(doc.bodyMd, esc)
    .replaceAll("[小人锁定]", '<span class="t3-comp-wiki-src-lock">小人锁定</span>')
    .replaceAll("[T3 Memory 只读]", '<span class="t3-comp-wiki-src-hub">T3 Memory 只读</span>')
    : `<p class="t3-comp-wiki-note">${esc(tr("此页暂无内容，小人会随项目进展自动整理。", "This page will fill in as the project progresses."))}</p>`;
  const refs = activeSlug === "boundaries" && hub?.available && hub.readonly
    ? hub.boundaries.filter(ref => !doc?.bodyMd.includes(ref.summary)).map(ref =>
      `<li><span class="t3-comp-wiki-src-hub">${esc(tr("T3 Memory 只读", "T3 Memory read-only"))}</span> ${esc(ref.category)} · ${esc(ref.summary)}</li>`).join("") : "";
  return `<article class="t3-comp-wiki-body">${body}${refs ? `<ul class="t3-comp-md-ul">${refs}</ul>` : ""}</article>`;
}

export function renderWikiPanelHtml(input: WikiPanelInput): string {
  const { wikiData, activeSlug, wikiLoading, wikiError, tr, esc } = input;
  const hub = wikiData?.hubMemory;
  const linked = hub?.available && hub.readonly;
  const status = linked ? tr(`T3 Memory 只读 · ${hub.boundaryCount} 条边界`, `T3 Memory read-only · ${hub.boundaryCount} boundaries`)
    : wikiLoading ? tr("正在检查 T3 Memory…", "Checking T3 Memory…") : tr("未连接 T3 Memory", "T3 Memory disconnected");
  const isolation = wikiData?.isolated === false ? tr("未确认 Wiki 隔离状态", "Wiki isolation unconfirmed")
    : tr("🔒 小人私有自动 Wiki · 主会话默认 0 感知", "🔒 Private auto Wiki · hidden from main chat by default");
  const nav = tabs.map(([slug, zh, en]) =>
    `<button type="button" data-bubble-action="wiki-tab" data-wiki-slug="${esc(slug)}" aria-pressed="${esc(String(slug === activeSlug))}">${esc(tr(zh, en))}</button>`).join("");
  return `<section class="t3-comp-wiki-panel"><div class="t3-comp-wiki-isolation"><strong>${esc(isolation)}</strong>` +
    `<span class="${linked ? "t3-comp-wiki-src-hub" : "t3-comp-wiki-count"}">${esc(status)}</span>` +
    `<button type="button" data-bubble-action="wiki-refresh">${esc(wikiError ? tr("重试", "Retry") : tr("刷新", "Refresh"))}</button></div>` +
    `<nav class="t3-comp-wiki-tabs" aria-label="${esc(tr("规范章节", "Wiki sections"))}">${nav}</nav>${renderPage(input)}</section>`;
}

interface WikiDeps {
  readonly client: CompanionClient;
  readonly tr: Tr;
  readonly esc: Esc;
  readonly repaint: () => void;
  readonly isDisposed: () => boolean;
}

export function createWikiController({ client, tr, esc, repaint, isDisposed }: WikiDeps) {
  let mode: MemoryMode = "cards", activeSlug: WikiTab = "overview";
  let data: CompanionWikiPayload | null = null;
  let owner: LoadedScope | null = null;
  let loading = false, error = "", reqSeq = 0;

  function openCards(): void {
    mode = "cards";
    activeSlug = "overview";
  }

  function reset(): void {
    reqSeq++;
    openCards();
    owner = null; data = null; loading = false; error = "";
  }

  async function load(target: LoadedScope): Promise<void> {
    const request = ++reqSeq;
    owner = target;
    loading = true; error = ""; repaint();
    const result = await fetchCompanionWiki(client, target).catch(() => null);
    if (isDisposed() || request !== reqSeq || !isLiveTarget(client, target)) return;
    data = result;
    loading = false;
    if (!result) error = tr("项目 Wiki 读取失败，请重试。", "Could not load the project Wiki. Try again.");
    repaint();
  }

  function handle(action: string, button: HTMLElement): void {
    const target = client.loadedScope();
    if (!target || !isLiveTarget(client, target) || isDisposed()) return;
    if (action === "wiki-mode-cards") { mode = "cards"; repaint(); return; }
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
    const wikiSubNavHtml = renderMemorySubNavHtml(mode, activeSlug, data, tr, esc);
    const wikiPanelHtml = mode === "wiki"
      ? renderWikiPanelHtml({ activeSlug, wikiData: data, wikiLoading: loading, wikiError: error, tr, esc }) : undefined;
    return { wikiSubNavHtml, wikiPanelHtml };
  }

  return { handle, render, reset, openCards };
}
