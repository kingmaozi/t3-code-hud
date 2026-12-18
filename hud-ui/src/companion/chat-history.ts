// Persisted chat-history types, runtime narrowing, dual-draft splitting, and pure HTML renderers.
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

const PLAIN_PREFIX = "【大白话目标（可直接改）】";
const TECH_SEPARATORS = ["【给主 AI 的工程细节】", "【给执行 AI 的技术明细】"] as const;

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

function formatTurnTime(createdAtMs: number | undefined, esc: (value: unknown) => string): string {
  if (typeof createdAtMs !== "number" || !Number.isFinite(createdAtMs) || createdAtMs <= 0) return "";
  const d = new Date(createdAtMs);
  if (Number.isNaN(d.getTime())) return "";
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `<span class="t3-comp-chat-time">${esc(`${hh}:${mm}`)}</span>`;
}

function fillDraftLabel(
  plain: string,
  tech: string,
  draft: string,
  tr: (zh: string, en: string) => string,
): string {
  const base = (plain || tech || draft).trim();
  const short = base.length > 24 ? `${base.slice(0, 24)}…` : base;
  return `${tr("一键填入：", "Fill: ")}${short}`;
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
  const rows = turns.map((turn, index) => {
    const isUser = turn.role === "user";
    const cls = isUser ? "is-user" : "is-assistant";
    const who = isUser ? tr("我", "Me") : tr("技术总监", "Tech Director");
    const time = formatTurnTime(turn.createdAtMs, esc);
    let extra = "";
    const draft = !isUser && typeof turn.draftPrompt === "string" ? turn.draftPrompt.trim() : "";
    if (draft) {
      const { plain, tech } = splitDualDraft(draft);
      if (plain) extra += `<pre class="t3-comp-bubble-draft">${esc(plain)}</pre>`;
      if (tech) {
        extra += `<details class="t3-comp-details"><summary>${esc(tr("展开给执行 AI 看的技术明细（老板可不看）", "Expand technical details for execution AI (optional)"))}</summary><pre class="t3-comp-bubble-draft">${esc(tech)}</pre></details>`;
      }
      const label = fillDraftLabel(plain, tech, draft, tr);
      const idAttr = turn.id !== undefined ? ` data-turn-id="${esc(turn.id)}"` : "";
      extra += `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="history-fill-draft" data-history-gen="${genAttr}"${idAttr} data-turn-index="${esc(index)}">${esc(label)}</button>`;
    }
    return `<div class="t3-comp-ask-turn ${cls}"><span class="t3-comp-chat-who">${esc(who)}</span><span class="t3-comp-chat-text">${esc(turn.text)}</span>${time}${extra}</div>`;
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
