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
const RECOMMEND_RE = /推荐[:：，,\s]*(?:(?:优先|先)\s*)?(?:(?:选择|选|用)\s*)?(?:(?:选项|方案)\s*)?([一二三四A-Da-d1-4])(?![0-9A-Za-z])/;
const OPTION_SECTION_RE = /[\r\n][^\S\r\n]*(?:(?:风险|注意|建议)[:：]|推荐)/;

function isRec(v: unknown): v is Record<string, unknown> {
  return Boolean(v) && typeof v === "object" && !Array.isArray(v);
}

function nonEmptyStr(v: unknown): string | null {
  return typeof v === "string" && v.length > 0 ? v : null;
}

function finiteNum(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

export function narrowChatHistory(value: unknown): CompanionChatTurn[] {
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

function inlineStrong(escaped: string): string {
  return escaped.replace(/\*\*([^*]+?)\*\*/g, (_match, inner: string) => `<strong>${inner}</strong>`);
}

export function formatCompanionBodyHtml(rawText: string, esc: (value: unknown) => string): string {
  const src = typeof rawText === "string" ? rawText : "";
  if (!src.trim()) return "";
  const lines = splitBodyLines(src).map((line) => line.trim()).filter(Boolean);
  const out: string[] = [];
  let listItems: string[] | null = null;
  const flushList = (): void => {
    if (listItems && listItems.length) {
      out.push(`<ul class="t3-comp-fmt-list">${listItems.map((item) => `<li>${item}</li>`).join("")}</ul>`);
    }
    listItems = null;
  };
  for (const line of lines) {
    const lead = LEAD_LINE_RE.exec(line);
    if (lead) {
      flushList();
      const content = inlineStrong(esc(line.slice(lead[0].length)));
      out.push(`<div class="t3-comp-fmt-lead"><span class="t3-comp-fmt-tag">结论</span><span class="t3-comp-fmt-lead-text">${content}</span></div>`);
      continue;
    }
    if (NOTE_LINE_RE.test(line)) {
      flushList();
      out.push(`<div class="t3-comp-fmt-note">${inlineStrong(esc(line))}</div>`);
      continue;
    }
    const bullet = BULLET_LINE_RE.exec(line);
    if (bullet) {
      if (!listItems) listItems = [];
      listItems.push(inlineStrong(esc(line.slice(bullet[0].length))));
      continue;
    }
    flushList();
    out.push(`<div class="t3-comp-fmt-p">${inlineStrong(esc(line))}</div>`);
  }
  flushList();
  return out.join("");
}

export function extractProseOptions(rawText: string): ProseOption[] {
  if (typeof rawText !== "string" || !rawText) return [];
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
      .replace(/^[：:，,、.)）\s]+/, "").replace(/\s+/g, " ").replace(/[；;。.\s]+$/, "");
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

function renderOptionCardsHtml(rawText: string, esc: (value: unknown) => string): string {
  const options = extractProseOptions(rawText);
  if (options.length < 2) return "";
  const cards = options.map((o) => {
    const prompt = optionPromptFor(o.label);
    const rec = o.recommended ? " is-rec" : "";
    const text = o.detail ? `${o.label}：${o.detail}` : o.label;
    const badge = o.recommended ? `<span class="t3-comp-opt-badge" aria-hidden="true">推荐</span>` : "";
    return `<div class="t3-comp-opt-item${rec}">` +
      `<button type="button" class="t3-comp-opt-card${rec}" data-bubble-action="history-pick-option" data-option-label="${esc(o.label)}" data-option-prompt="${esc(prompt)}" aria-label="${esc(o.recommended ? `${text}（推荐）` : text)}">${esc(text)}</button>${badge}</div>`;
  }).join("");
  return `<div class="t3-comp-opt-cards" role="group" aria-label="拍板选项">${cards}</div>`;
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
  const genAttr = esc(opts.gen ?? 0);
  const busyAttr = opts.busy ? " disabled" : "";
  let lastAssistantIndex = -1;
  for (let i = turns.length - 1; i >= 0; i--) {
    if (turns[i]?.role === "assistant") { lastAssistantIndex = i; break; }
  }
  const rows = turns.map((turn, index) => {
    const isUser = turn.role === "user";
    const cls = isUser ? "is-user" : "is-assistant";
    const who = isUser ? tr("我", "Me") : tr("技术总监", "Tech Director");
    const time = formatTurnTime(turn.createdAtMs, esc);
    const idxAttr = ` data-turn-index="${esc(index)}"`;
    const idAttr = ` data-turn-id="${esc(turn.id ?? "")}"`;
    const genAttrs = ` data-history-gen="${genAttr}" data-chat-gen="${genAttr}"`;
    const fillText = isUser ? "" : historyTurnFillText(turn);
    const fillLabel = tr("一键填入主输入框", "Fill main composer");
    const arrowBtn = fillText
      ? `<button type="button" class="t3-comp-turn-fill-arrow" data-bubble-action="history-fill-draft"${genAttrs}${idxAttr}${idAttr} title="${esc(fillLabel)}" aria-label="${esc(fillLabel)}">↗</button>`
      : "";
    const head = `<div class="t3-comp-chat-head"><span class="t3-comp-chat-who">${esc(who)}</span><div class="t3-comp-chat-head-right">${time}${arrowBtn}</div></div>`;
    let bodyHtml = "";
    let extra = "";
    if (isUser) {
      bodyHtml = `<div class="t3-comp-chat-body"><span class="t3-comp-chat-text">${esc(turn.text)}</span></div>`;
    } else {
      bodyHtml = `<div class="t3-comp-chat-body is-formatted">${formatCompanionBodyHtml(turn.text, esc)}</div>`;
      const optionCards = renderOptionCardsHtml(turn.text, esc);
      if (optionCards) extra += optionCards;
      const draft = typeof turn.draftPrompt === "string" ? plainDraftText(turn.draftPrompt) : "";
      if (draft) {
        const fillAttrs = ` data-bubble-action="history-fill-draft"${genAttrs}${idxAttr}${idAttr}`;
        const cardAttrs = ` data-history-gen="${genAttr}" data-chat-gen="${genAttr}"${idxAttr}${idAttr}`;
        extra += `<div class="t3-comp-draft-card">` +
          `<div class="t3-comp-draft-card-head"><span class="t3-comp-draft-card-label">${esc(tr("发给主 AI", "For main AI"))}</span><div class="t3-comp-draft-card-actions">` +
          `<button type="button" class="t3-comp-draft-card-btn is-primary"${fillAttrs}>${esc(tr("一键填入", "Fill"))}</button>` +
          `<button type="button" class="t3-comp-draft-card-btn" data-bubble-action="history-copy-draft"${cardAttrs}>${esc(tr("复制", "Copy"))}</button>` +
          `<button type="button" class="t3-comp-draft-card-btn" data-bubble-action="history-rephrase-draft"${cardAttrs}>${esc(tr("换个说法", "Rephrase"))}</button>` +
          `</div></div><pre class="t3-comp-bubble-draft">${esc(draft)}</pre></div>`;
      }
      if (index === lastAssistantIndex) {
        const rec = extractProseOptions(turn.text).find((o) => o.recommended);
        const chips: string[] = [];
        const addChip = (label: string, prompt: string): void => {
          chips.push(`<button type="button" class="t3-comp-followup-chip" data-bubble-action="followup-ask" data-followup-prompt="${esc(prompt)}"${busyAttr}>${esc(label)}</button>`);
        };
        addChip(tr("展开细说", "Elaborate"), tr("展开细说刚才的建议，把关键步骤讲得更具体一点。", "Elaborate on the previous advice with more concrete steps."));
        addChip(tr("帮我写给主 AI", "Draft for main AI"), tr("帮我写给主 AI：把刚才的结论整理成可直接发给主 AI 的指令。", "Write it for the main AI: turn the conclusion into a ready-to-send instruction."));
        if (rec) addChip(tr("按推荐推进", "Use recommended"), optionPromptFor(rec.label));
        extra += `<div class="t3-comp-followups">${chips.join("")}</div>`;
      }
    }
    return `<div class="t3-comp-ask-turn ${cls}"${idxAttr}>${head}${bodyHtml}${extra}</div>`;
  }).join("");
  const dis = opts.busy ? " disabled" : "";
  const clearRow = `<div class="t3-comp-chat-clear-row"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="chat-clear"${dis}>${esc(tr("🗑 新开一聊", "🗑 New chat"))}</button></div>`;
  return `<div class="t3-comp-ask-history t3-comp-chat-history">${rows}${clearRow}</div>`;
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
