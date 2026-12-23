// Persisted chat-history types, runtime narrowing, dual-draft splitting, structured formatting,
// clickable decision options, and pure HTML renderers.
// Every dynamic string passes through esc; buttons contain only plain text (no nested tags).

export interface CompanionChatTurn {
  id?: number;
  threadId?: string;
  role: "user" | "assistant";
  text: string;
  draftPrompt?: string | null;
  verdict?: string | null;
  decisionKind?: string | null;
  refs?: readonly string[];
  createdAtMs?: number;
}

export interface ProseOption {
  readonly label: string;
  readonly detail: string;
  readonly recommended: boolean;
}

export interface HistoryAttributeTarget {
  readonly getAttribute?: (name: string) => string | null;
  readonly dataset?: Readonly<Record<string, string | undefined>>;
}

const PLAIN_PREFIX = "【大白话目标（可直接改）】";
const TECH_SEPARATORS = ["【给主 AI 的工程细节】", "【给执行 AI 的技术明细】"] as const;

const LEAD_LINE_RE = /^(结论|总结)[:：]\s*/;
const NOTE_LINE_RE = /^(?:风险|注意|建议)[:：]/;
const BULLET_LINE_RE = /^(?:[-•]\s+|\d+[.)]\s+|[①②③④]\s*|(?:一|二|三|四)是\s*)/;
const INLINE_ANCHOR_RE = /(?=(?:结论|总结|风险|注意|建议)[:：]|拍板选项|[①②③④]|(?<=^|[。！？；，、\s])(?:[一二三四]是|(?:选项|方案)[一二三四A-Da-d1-4](?=[：:，,、.)）\s])))/g;
const OPTION_MARK_SCAN_RE = /(?:选项|方案)\s*([一二三四A-Da-d1-4])(?![0-9A-Za-z])(?=[：:，,、.)）\s])/g;
const RECOMMEND_RE = /(?:推荐|(?:我)?建议(?![:：]))[:：，,\s]*(?:(?:优先|先)\s*)?(?:(?:选择|选|用)\s*)?(?:(?:选项|方案)\s*)?([一二三四A-Da-d1-4])(?![0-9A-Za-z])/;
const OPTION_SECTION_RE = /[\r\n][^\S\r\n]*(?:(?:风险|注意|建议)[:：]|推荐|我建议)/;

function isRec(v: unknown): v is Record<string, unknown> {
  return Boolean(v) && typeof v === "object" && !Array.isArray(v);
}

function nonEmptyStr(v: unknown): string | null {
  return typeof v === "string" && v.length > 0 ? v : null;
}

function finiteNum(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function sameTurn(a: CompanionChatTurn, b: CompanionChatTurn): boolean {
  return a.id === b.id && a.threadId === b.threadId && a.role === b.role && a.text === b.text &&
    a.draftPrompt === b.draftPrompt && a.verdict === b.verdict && a.decisionKind === b.decisionKind &&
    a.createdAtMs === b.createdAtMs && a.refs?.length === b.refs?.length &&
    (a.refs?.every((ref, i) => ref === b.refs?.[i]) ?? true);
}

export function narrowChatHistory(value: unknown, previous?: CompanionChatTurn[]): CompanionChatTurn[] {
  const list = Array.isArray(value)
    ? value
    : isRec(value) && Array.isArray(value["turns"])
      ? value["turns"]
      : [];
  const out: CompanionChatTurn[] = [];
  for (const item of list) {
    if (!isRec(item)) continue;
    const role = item["role"];
    if (role !== "user" && role !== "assistant") continue;
    const text = item["text"];
    if (typeof text !== "string" || !text.trim()) continue;
    const id = finiteNum(item["id"]);
    const createdAtMs = finiteNum(item["createdAtMs"]);
    const threadId = nonEmptyStr(item["threadId"]) ?? undefined;
    const refs = Array.isArray(item["refs"])
      ? item["refs"].filter((x): x is string => typeof x === "string")
      : [];
    out.push({
      ...(id !== undefined ? { id } : {}),
      ...(threadId !== undefined ? { threadId } : {}),
      role,
      text,
      draftPrompt: nonEmptyStr(item["draftPrompt"]),
      verdict: nonEmptyStr(item["verdict"]),
      decisionKind: nonEmptyStr(item["decisionKind"]),
      refs,
      ...(createdAtMs !== undefined ? { createdAtMs } : {}),
    });
  }
  // An open chat re-reads history on every refresh. Preserve its render generation for identical replies.
  if (previous && previous.length === out.length && out.every((turn, i) => sameTurn(turn, previous[i]!))) return previous;
  return out;
}

function stripPlainPrefix(text: string): string {
  const lead = text.trimStart();
  const stripped = lead.startsWith(PLAIN_PREFIX) ? lead.slice(PLAIN_PREFIX.length) : lead;
  return stripped.trim();
}

export function splitDualDraft(draft: string): { plain: string; tech: string } {
  const src = typeof draft === "string" ? draft : "";
  let bestIdx = -1;
  let bestSep = "";
  for (const sep of TECH_SEPARATORS) {
    const idx = src.indexOf(sep);
    if (idx !== -1 && (bestIdx === -1 || idx < bestIdx)) {
      bestIdx = idx;
      bestSep = sep;
    }
  }
  if (bestIdx === -1) {
    return { plain: stripPlainPrefix(src), tech: "" };
  }
  const plain = stripPlainPrefix(src.slice(0, bestIdx).trim());
  const tech = src.slice(bestIdx + bestSep.length).trim();
  return { plain, tech };
}

export function plainDraftText(draft: string): string {
  return splitDualDraft(draft).plain;
}

// ---- Structured assistant prose rendering (escaped first, structured second) ----

function splitBodyLines(raw: string): string[] {
  const src = raw.replace(/\r\n?/g, "\n");
  if (src.includes("\n") || src.length <= 60) return src.split("\n");
  return src.replace(INLINE_ANCHOR_RE, "\n").split("\n");
}

function inlineMarkup(escaped: string): string {
  return escaped.replace(/`([^`\n]+)`|\*\*([^*\n]+)\*\*/g, (_match, chip: string | undefined, bold: string) =>
    chip ? `<span class="t3-comp-md-chip">${chip}</span>` : `<strong>${bold}</strong>`);
}

const FOLD_RISK_HEADING_RE = /(?:风险与边界|边界与风险|风险提示|注意事项|风险与注意)/;
const PROGRESS_HEADING_RE = /(?:进展|完成|进度|已上线|已做好|结果|成果|收尾)/;
const RISK_HEADING_RE = /(?:风险|边界|注意|问题|遗漏|隐患|卡点|坑)/;
const DECIDE_HEADING_RE = /(?:拍板|决策|建议|方案|下一步|待确认|选项)/;
function headingToneClass(raw: string): string {
  const plain = raw.replace(/[*`]/g, "").trim();
  if (RISK_HEADING_RE.test(plain)) return " is-risk";
  if (DECIDE_HEADING_RE.test(plain)) return " is-decide";
  if (PROGRESS_HEADING_RE.test(plain)) return " is-progress";
  return "";
}

export function formatCompanionBodyHtml(rawText: string, esc: (value: unknown) => string): string {
  const src = typeof rawText === "string" ? rawText : "";
  if (!src.trim()) return "";
  const lines = splitBodyLines(src).map((line) => line.trim()).filter(Boolean);
  const out: string[] = [];
  let listItems: string[] | null = null;
  let fold: { summary: string; parts: string[] } | null = null;
  const target = (): string[] => (fold ? fold.parts : out);
  const flushList = (): void => {
    if (listItems && listItems.length) {
      target().push(`<ul class="t3-comp-md-ul">${listItems.map((item) => `<li>${item}</li>`).join("")}</ul>`);
    }
    listItems = null;
  };
  const flushFold = (): void => {
    if (!fold) return;
    out.push(`<details class="t3-comp-fmt-fold"><summary class="t3-comp-fmt-fold-sum">${fold.summary}</summary><div class="t3-comp-fmt-fold-body">${fold.parts.join("")}</div></details>`);
    fold = null;
  };
  for (const line of lines) {
    const heading = /^#{2,3}\s+(.+)$/.exec(line);
    const sub = /^(\d+\.)\s+(.{1,64})$/.exec(line);
    if (heading) {
      flushList();
      const rawTitle = heading[1]!, plainTitle = rawTitle.replace(/[*`]/g, "").trim();
      const isRiskFold = FOLD_RISK_HEADING_RE.test(plainTitle);
      if (fold && (!/^###\s/.test(line) || isRiskFold)) flushFold();
      const hHtml = `<h4 class="t3-comp-md-h${headingToneClass(rawTitle)}">${inlineMarkup(esc(rawTitle))}</h4>`;
      if (!fold && out.length > 0 && isRiskFold) {
        fold = { summary: esc(plainTitle), parts: [hHtml] };
      } else {
        target().push(hHtml);
      }
      continue;
    }
    if (sub && !/[。！？!?]$/.test(line)) {
      flushList();
      target().push(`<div class="t3-comp-md-sub"><span class="t3-comp-md-num">${esc(sub[1])}</span>${inlineMarkup(esc(sub[2]))}</div>`);
      continue;
    }
    const lead = LEAD_LINE_RE.exec(line);
    if (lead) {
      flushList();
      const content = inlineMarkup(esc(line.slice(lead[0].length)));
      target().push(`<div class="t3-comp-fmt-lead"><span class="t3-comp-fmt-tag">结论</span><span class="t3-comp-fmt-lead-text">${content}</span></div>`);
      continue;
    }
    if (NOTE_LINE_RE.test(line)) {
      flushList();
      target().push(`<div class="t3-comp-fmt-note">${inlineMarkup(esc(line))}</div>`);
      continue;
    }
    const bullet = BULLET_LINE_RE.exec(line);
    if (bullet) {
      if (!listItems) listItems = [];
      listItems.push(inlineMarkup(esc(line.slice(bullet[0].length))));
      continue;
    }
    flushList();
    target().push(`<div class="${out.length || fold ? "t3-comp-fmt-p" : "t3-comp-md-intro"}">${inlineMarkup(esc(line))}</div>`);
  }
  flushList();
  flushFold();
  return out.join("");
}

export function extractProseOptions(rawText: string): ProseOption[] {
  if (typeof rawText !== "string" || !rawText) return [];
  // Emphasis may span both the option marker and its title. Unwrap it before slicing.
  rawText = rawText.replace(/\*\*([^*\r\n]+)\*\*|__([^_\r\n]+)__|`([^`\r\n]+)`/g, "$1$2$3");
  const marks: Array<{ index: number; end: number; label: string; key: string }> = [];
  for (const match of rawText.matchAll(OPTION_MARK_SCAN_RE)) {
    const key = match[1]!.toUpperCase();
    if (marks.some(mark => mark.key === key)) continue;
    marks.push({ index: match.index, end: match.index + match[0].length, label: match[0].replace(/\s+/g, ""), key });
    if (marks.length === 4) break;
  }
  if (marks.length < 2) return [];
  const recommendation = RECOMMEND_RE.exec(rawText);
  const recommendedKey = recommendation?.[1]?.toUpperCase();
  const options: ProseOption[] = [];
  for (const [i, mark] of marks.entries()) {
    let end = marks[i + 1]?.index ?? rawText.length;
    if (recommendation && recommendation.index >= mark.end) end = Math.min(end, recommendation.index);
    const tail = rawText.slice(mark.end, end);
    const section = tail.search(OPTION_SECTION_RE);
    const detailRaw = (section < 0 ? tail : tail.slice(0, section))
      .replace(/\s+/g, " ").replace(/ (?:\d+[.)、]|[-*]) *(?:\*\*)? *$/, "")
      .replace(/^[：:，,、.)）*\s]+/, "").replace(/[；;。.*\s]+$/, "");
    const content = detailRaw.replace(/[\s\p{P}]/gu, "");
    if (Array.from(content).length < 4 || /^[和或与]+$/.test(content)) continue;
    const chars = Array.from(detailRaw);
    const detail = chars.length > 100 ? `${chars.slice(0, 100).join("")}…` : detailRaw;
    options.push({ label: mark.label, detail, recommended: mark.key === recommendedKey });
  }
  return options.length >= 2 ? options : [];
}

export function optionPromptFor(label: string): string {
  return `按「${label}」推进，请把下一步发给主 AI 的可执行指令整理好`;
}

// ---- History turn targeting / fill text helpers ----

export function historyTurnFillText(turn: CompanionChatTurn): string {
  const draft = typeof turn.draftPrompt === "string" ? plainDraftText(turn.draftPrompt) : "";
  return draft || plainDraftText(turn.text);
}

function attrValue(target: HistoryAttributeTarget | null | undefined, name: string): string | null {
  if (!target) return null;
  try {
    const direct = typeof target.getAttribute === "function" ? target.getAttribute(name) : null;
    if (typeof direct === "string") return direct;
  } catch { /* ignore */ }
  const camel = name.startsWith("data-") ? name.slice(5).replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase()) : "";
  const value = camel ? target.dataset?.[camel] : undefined;
  return typeof value === "string" ? value : null;
}

export function historyTurnFromTarget(
  turns: readonly CompanionChatTurn[],
  currentGen: number,
  target: HistoryAttributeTarget | null | undefined,
): CompanionChatTurn | null {
  const gen = attrValue(target, "data-history-gen") ?? attrValue(target, "data-chat-gen");
  const idRaw = attrValue(target, "data-turn-id") ?? "";
  const idxRaw = attrValue(target, "data-turn-index") ?? "";
  const index = idxRaw !== "" ? Number(idxRaw) : -1;
  if (gen === null) {
    return Number.isInteger(index) && index >= 0 && index < turns.length ? (turns[index] ?? null) : null;
  }
  return pickHistoryTurn(turns, { gen, currentGen, ...(idRaw ? { id: Number(idRaw) } : {}), index });
}

export function historyFillTextFromTarget(
  turns: readonly CompanionChatTurn[],
  currentGen: number,
  target: HistoryAttributeTarget | null | undefined,
): string {
  const turn = historyTurnFromTarget(turns, currentGen, target);
  return turn ? historyTurnFillText(turn) : "";
}

export function optionPromptFromTarget(target: HistoryAttributeTarget | null | undefined): string {
  const prompt = (attrValue(target, "data-option-prompt") ?? "").trim();
  if (prompt) return prompt;
  const label = (attrValue(target, "data-option-label") ?? "").trim();
  return label ? optionPromptFor(label) : "";
}

export function followupPromptFromTarget(target: HistoryAttributeTarget | null | undefined): string {
  return (attrValue(target, "data-followup-prompt") ?? "").trim();
}

function formatTurnTime(createdAtMs: number | undefined, esc: (value: unknown) => string): string {
  if (typeof createdAtMs !== "number" || !Number.isFinite(createdAtMs) || createdAtMs <= 0) return "";
  const d = new Date(createdAtMs);
  if (Number.isNaN(d.getTime())) return "";
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `<span class="t3-comp-chat-time">${esc(`${hh}:${mm}`)}</span>`;
}

export function pickHistoryTurn(
  turns: readonly CompanionChatTurn[],
  q: {
    readonly gen: string;
    readonly currentGen: number;
    readonly id?: number;
    readonly index: number;
  },
): CompanionChatTurn | null {
  if (!q.gen || !q.gen.trim() || Number(q.gen) !== q.currentGen) return null;
  const inRange = Number.isInteger(q.index) && q.index >= 0 && q.index < turns.length;
  if (q.id !== undefined && Number.isFinite(q.id)) {
    const found = turns.find((t) => t.id === q.id);
    if (!found) return null;
    if (inRange && turns[q.index]?.id !== q.id) return null;
    return found;
  }
  return inRange ? (turns[q.index] ?? null) : null;
}

export function appendFinalChatTurns(
  turns: readonly CompanionChatTurn[],
  userText: string | undefined,
  assistant: CompanionChatTurn,
): CompanionChatTurn[] {
  const next = turns.slice();
  const tail = next[next.length - 1];
  const hasUser = Boolean(userText && userText.trim());
  const prev = next[next.length - 2];
  if (
    tail?.role === "assistant" &&
    tail.id !== undefined &&
    Number.isFinite(tail.id) &&
    tail.text === assistant.text &&
    (!hasUser || (prev?.role === "user" && prev.text === userText))
  ) {
    return next.slice(-40);
  }
  if (userText && userText.trim()) {
    next.push({ role: "user", text: userText, createdAtMs: assistant.createdAtMs });
  }
  next.push(assistant);
  return next.slice(-40);
}

// ---- History markup renderers ----

export function renderOptionCardsHtml(rawText: string, esc: (value: unknown) => string, busy = false): string {
  const options = extractProseOptions(rawText);
  if (options.length < 2) return "";
  const cards = options.map((o) => {
    const prompt = optionPromptFor(o.label);
    const rec = o.recommended ? " is-rec" : "";
    const text = o.detail ? `${o.label}：${o.detail}` : o.label;
    const badge = o.recommended ? `<span class="t3-comp-opt-badge" aria-hidden="true">推荐</span>` : "";
    return `<div class="t3-comp-opt-item${rec}">` +
      `<button type="button" class="t3-comp-opt-card${rec}" data-bubble-action="history-pick-option" data-option-label="${esc(o.label)}" data-option-prompt="${esc(prompt)}" aria-label="${esc(o.recommended ? `${text}（推荐）` : text)}"${busy ? " disabled" : ""}>${esc(text)}</button>${badge}</div>`;
  }).join("");
  return `<div class="t3-comp-opt-cards" role="group" aria-label="拍板选项">${cards}</div>`;
}

export function turnGrid(bodyHtml: string, arrowHtml: string): string {
  return `<div class="t3-comp-turn-grid"><div>${bodyHtml}</div><div class="t3-comp-right-rail">${arrowHtml}</div></div>`;
}

interface TurnRef { gen: number; index: number; id: number | undefined }
function turnAttrs(ref: TurnRef, esc: (value: unknown) => string): string {
  const gen = esc(ref.gen);
  return ` data-history-gen="${gen}" data-chat-gen="${gen}" data-turn-index="${esc(ref.index)}" data-turn-id="${esc(ref.id ?? "")}"`;
}

export function renderDraftStrip(
  draft: string, tr: (zh: string, en: string) => string, esc: (value: unknown) => string, ref?: TurnRef,
): string {
  const historyAttrs = ref ? turnAttrs(ref, esc) : "";
  const fill = historyAttrs ? "history-fill-draft" : "primary";
  const source = historyAttrs ? "history" : "current";
  return `<div class="t3-comp-draft-strip">` +
    `<div class="t3-comp-draft-card-head"><span class="t3-comp-draft-card-label">${esc(tr("给主 AI 的草稿", "Draft for main AI"))}</span><div class="t3-comp-draft-card-actions">` +
    `<button type="button" class="t3-comp-draft-card-btn is-primary" data-bubble-action="${esc(fill)}"${historyAttrs}>${esc(tr("填入主框", "Fill"))}</button>` +
    `<button type="button" class="t3-comp-draft-card-btn" data-bubble-action="${esc(source)}-copy-draft"${historyAttrs}>${esc(tr("复制", "Copy"))}</button>` +
    `<button type="button" class="t3-comp-draft-card-btn" data-bubble-action="${esc(source)}-rephrase-draft"${historyAttrs}>${esc(tr("换个说法", "Rephrase"))}</button>` +
    `</div></div><pre class="t3-comp-bubble-draft">${esc(draft)}</pre></div>`;
}

export function renderHistoryDraftTrayHtml(
  turns: readonly CompanionChatTurn[],
  opts: {
    readonly gen?: number;
    readonly tr: (zh: string, en: string) => string;
    readonly esc: (value: unknown) => string;
  },
): string {
  const { tr, esc } = opts;
  const cards: string[] = [];
  for (let index = 0; index < turns.length; index++) {
    const turn = turns[index];
    if (!turn || turn.role !== "assistant") continue;
    const draft = typeof turn.draftPrompt === "string" ? plainDraftText(turn.draftPrompt) : "";
    if (!draft) continue;
    cards.push(renderDraftStrip(draft, tr, esc, { gen: opts.gen ?? 0, index, id: turn.id }));
  }
  return cards.join("");
}

export function renderChatHistoryHtml(
  turns: readonly CompanionChatTurn[],
  opts: {
    readonly busy?: boolean;
    readonly gen?: number;
    readonly tr: (zh: string, en: string) => string;
    readonly esc: (value: unknown) => string;
  },
): string {
  if (turns.length === 0) return "";
  const { tr, esc } = opts;
  const busyAttr = opts.busy ? " disabled" : "";
  let lastAssistantIndex = -1;
  for (let i = turns.length - 1; i >= 0; i--) {
    if (turns[i]?.role === "assistant") { lastAssistantIndex = i; break; }
  }
  const rows = turns.map((turn, index) => {
    const isUser = turn.role === "user";
    const cls = isUser ? "is-user" : "is-assistant";
    const who = isUser ? tr("我", "Me") : tr("小人 · Muse 旁听反馈", "Buddy · Muse live");
    const time = formatTurnTime(turn.createdAtMs, esc);
    const idxAttr = ` data-turn-index="${esc(index)}"`;
    const head = `<div class="t3-comp-chat-head"><span class="t3-comp-chat-who">${esc(who)}</span><div class="t3-comp-chat-head-right">${time}</div></div>`;
    let bodyHtml = "";
    let extra = "";
    if (isUser) {
      bodyHtml = `<div class="t3-comp-chat-body"><span class="t3-comp-chat-text">${esc(turn.text)}</span></div>`;
    } else {
      bodyHtml = `<div class="t3-comp-chat-body is-formatted">${formatCompanionBodyHtml(turn.text, esc)}</div>`;
      const optionCards = renderOptionCardsHtml(turn.text, esc, opts.busy);
      if (optionCards) extra += optionCards;
      if (index === lastAssistantIndex) {
        const rec = extractProseOptions(turn.text).find((o) => o.recommended);
        const chips: string[] = [];
        const addChip = (label: string, prompt: string): void => {
          chips.push(`<button type="button" class="t3-comp-followup-chip" data-bubble-action="followup-ask" data-followup-prompt="${esc(prompt)}"${busyAttr}>${esc(label)}</button>`);
        };
        addChip(tr("展开细说", "Elaborate"), tr("展开细说刚才的建议，把关键步骤讲得更具体一点。", "Elaborate on the previous advice with more concrete steps."));
        addChip(tr("帮我写给主 AI", "Draft for main AI"), tr("帮我写给主 AI：把刚才的结论整理成可直接交给主 AI 的指令。", "Write it for the main AI: turn the conclusion into a ready-to-send instruction."));
        if (rec) addChip(tr("按推荐推进", "Use recommended"), optionPromptFor(rec.label));
        extra += `<div class="t3-comp-followups">${chips.join("")}</div>`;
      }
    }
    return `<div class="t3-comp-ask-turn ${cls}"${idxAttr}>${head + bodyHtml + extra}</div>`;
  }).join("");
  return `<div class="t3-comp-ask-history t3-comp-chat-history">${rows}</div>`;
}

export function renderProjectHistoryHtml(
  turns: readonly CompanionChatTurn[],
  loaded: boolean,
  localProject: boolean,
  busy: boolean,
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  if (!localProject) return "";
  const heading = `<h4>${esc(tr("📜 项目近期沟通记录", "📜 Recent project chat history"))}</h4>`;
  const dis = busy ? " disabled" : "";
  if (!loaded) {
    return `<section class="t3-comp-memory-sec">${heading}<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="steward-load-project-chat"${dis}>${esc(tr("查看历史沟通记录", "View chat history"))}</button></section>`;
  }
  const refreshBtn = `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="steward-load-project-chat"${dis}>${esc(tr("刷新记录", "Refresh"))}</button>`;
  if (turns.length === 0) {
    return `<section class="t3-comp-memory-sec">${heading}<p>${esc(tr("暂无项目沟通记录", "No project chat history yet"))}</p>${refreshBtn}</section>`;
  }
  let prevThread: string | null = null;
  const parts: string[] = [];
  for (const turn of turns) {
    const curThread = turn.threadId ?? "";
    if (curThread !== prevThread) {
      prevThread = curThread;
      parts.push(`<div class="t3-comp-project-chat-thread">${esc(turn.threadId || tr("当前会话", "Current thread"))}</div>`);
    }
    const who = turn.role === "user" ? tr("我", "Me") : tr("技术总监", "Tech Director");
    const time = formatTurnTime(turn.createdAtMs, esc);
    parts.push(`<div class="t3-comp-project-chat-row"><span class="t3-comp-chat-who">${esc(who)}</span><span class="t3-comp-chat-text">${esc(turn.text)}</span>${time}</div>`);
  }
  return `<section class="t3-comp-memory-sec">${heading}${parts.join("")}${refreshBtn}</section>`;
}
