// Remote projection extraction for companion:thread:reportRemoteProjection.
// Bounded React-fiber traversal of #root; payloads carry text + attachment
// [name, mimeType] metadata only — never image/binary bytes or URLs.

import { buildCompanionScope, isRecord, sameEnvironment, type CompanionScopeInput, type CompanionScopeResult } from "./types";
import { type CompanionChatTurn } from "./chat-history";
import { narrowTabDirections, type TabDirection } from "./ghost-candidate";

export interface RemoteAttachmentMeta { readonly name: string; readonly mimeType: string; }

export interface RemoteProjectionMessage {
  readonly messageId: string; readonly role: string; readonly text: string;
  readonly createdAt: string | number; readonly version?: number; readonly streaming?: boolean;
  readonly createdBy?: string; readonly delegatedCompletion?: boolean;
  readonly deleted?: boolean; readonly clipped?: boolean;
  readonly attachments?: readonly RemoteAttachmentMeta[];
}

export interface RemoteProjectionPayload {
  readonly threadId: string; readonly sequence: number;
  readonly messages: readonly RemoteProjectionMessage[]; readonly full: boolean;
  readonly waitingUser: boolean; readonly interrupted: boolean;
  readonly running: boolean; readonly activeSubagent: boolean;
  readonly windowed?: true; readonly omittedStreaming?: boolean;
  readonly omittedMessageIds?: readonly string[]; readonly omittedMessageIdsComplete?: true;
}

type Rec = Record<string, unknown>;

function str(v: unknown): string { return typeof v === "string" ? v : ""; }
function num(v: unknown): number { return typeof v === "number" && Number.isFinite(v) ? v : 0; }
function rec(v: unknown): Rec { return isRecord(v) ? v : {}; }

function fnv1aHex(text: string): string {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619);
  return (h >>> 0).toString(16).padStart(8, "0");
}

function extractTimeValue(v: unknown): string | number | null {
  if (typeof v === "number" && Number.isFinite(v) && v > 0) return v;
  if (typeof v === "string" && v.trim()) return v.trim();
  if (v instanceof Date || Object.prototype.toString.call(v) === "[object Date]") {
    try { const ms = Date.prototype.getTime.call(v); return Number.isFinite(ms) && ms > 0 ? ms : null; } catch { /* fall through */ }
  }
  if (isRecord(v)) {
    const ms = v["epochMilliseconds"] ?? v["epochMillis"] ?? v["ms"];
    if (typeof ms === "number" && Number.isFinite(ms) && ms > 0) return ms;
    const toIso = (v as { toISOString?: () => unknown }).toISOString;
    if (typeof toIso === "function") { try { const iso = toIso.call(v); if (typeof iso === "string" && iso.trim()) return iso.trim(); } catch { /* ignore */ } }
    const valOf = (v as { valueOf?: () => unknown }).valueOf;
    if (typeof valOf === "function") { try { const raw = valOf.call(v); if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) return raw; } catch { /* ignore */ } }
  }
  return null;
}

function createdValue(item: Rec): string | number | null { return extractTimeValue(item["createdAt"] ?? item["created_at"] ?? item["timestamp"] ?? item["createdAtMs"] ?? item["createdMs"]); }
function timeMs(v: unknown): number | null {
  const tv = extractTimeValue(v); if (tv === null) return null;
  const ms = typeof tv === "number" ? tv : Date.parse(tv); return Number.isFinite(ms) && ms > 0 ? ms : null;
}

function textOf(item: Rec): string {
  const direct = str(item["text"]) || str(item["redactedText"]); if (direct) return direct;
  const content = item["content"];
  if (typeof content === "string") return content;
  if (Array.isArray(content)) return content.map((part) => typeof part === "string" ? part : (str(rec(part)["text"]) || str(rec(part)["content"]) || "")).join("");
  const payload = rec(item["payload"]);
  return str(payload["text"]) || (typeof payload["content"] === "string" ? payload["content"] : "");
}

function attachmentsOf(item: Rec): readonly RemoteAttachmentMeta[] | undefined {
  const files = item["attachments"];
  if (!Array.isArray(files) || !files.length) return undefined;
  const out: RemoteAttachmentMeta[] = files.map((f) => { const file = rec(f); return { name: str(file["name"]) || str(file["fileName"]) || "attachment", mimeType: str(file["mimeType"]) || str(file["mime"]) || str(file["type"]) || "" }; });
  return out.length ? out : undefined;
}

function mapMessage(item: Rec, allowMissingCreated = false): RemoteProjectionMessage | null {
  const messageId = str(item["messageId"]) || str(item["id"]);
  if (!messageId) return null;
  const kind = (str(item["kind"]) || str(item["type"])).toLowerCase();
  let role = str(item["role"]).toLowerCase();
  if (!role) {
    if (kind.includes("user")) role = "user";
    else if (kind.includes("assistant")) role = "assistant";
    else return null;
  }
  const versionRaw = num(item["version"]);
  const version = versionRaw > 0 ? Math.round(versionRaw) : 1;
  const deleted = item["deleted"] === true || item["revoked"] === true || (item["deletedAt"] !== null && item["deletedAt"] !== undefined);
  if (deleted) {
    return { messageId, role, text: "", createdAt: createdValue(item) ?? 1, version, deleted: true };
  }
  const createdAt = createdValue(item);
  if (createdAt === null && !allowMissingCreated) return null;
  const createdBy = str(item["createdBy"]);
  const attachments = attachmentsOf(item);
  return {
    messageId, role, text: textOf(item), createdAt: createdAt ?? -1, version,
    ...(item["streaming"] === true ? { streaming: true } : {}),
    ...(createdBy ? { createdBy } : {}),
    ...(item["delegatedCompletion"] === true ? { delegatedCompletion: true } : {}),
    ...(attachments ? { attachments } : {}),
  };
}

function collectMergedMessages(raw: Rec, strictPrimary: boolean): RemoteProjectionMessage[] | null {
  const thread = rec(raw["thread"]);
  const sourceLists: unknown[][] = [raw["messages"], thread["messages"], raw["turnItems"], raw["items"], raw["visibleTurnItems"]]
    .filter((v): v is unknown[] => Array.isArray(v));
  const messages: RemoteProjectionMessage[] = [];
  const seenIds = new Set<string>();
  for (const list of sourceLists) {
    for (const rawItem of list) {
      const mapped = mapMessage(rec(rawItem), !strictPrimary);
      if (!mapped && strictPrimary && list === raw["messages"]) return null;
      if (!mapped || seenIds.has(mapped.messageId)) continue;
      seenIds.add(mapped.messageId);
      messages.push(mapped);
    }
  }
  return messages;
}

function firstArray(...values: unknown[]): Rec[] {
  for (const v of values) if (Array.isArray(v) && v.length) return v.map((x) => rec(x)).filter((x) => Object.keys(x).length > 0);
  return [];
}
function itemStatus(item: Rec): string { return str(item["status"]).toLowerCase(); }

const ACTIVE_RUN_STATUSES: ReadonlySet<string> = new Set(["running", "starting", "in_progress", "queued", "pending", "preparing"]);
const WAITING_RUN_STATUSES: ReadonlySet<string> = new Set(["waiting", "waiting_user"]);
const INTERRUPTED_RUN_STATUSES: ReadonlySet<string> = new Set(["interrupted", "cancelled", "canceled"]);
const SETTLED_REQ_STATUSES: ReadonlySet<string> = new Set(["resolved", "completed", "cancelled", "canceled", "rejected", "approved", "dismissed"]);

const DISPLAY_ONLY_KINDS: ReadonlySet<string> = new Set(["todo_list", "plan", "checkpoint", "notification"]);
const isDisplayOnlyItem = (it: Rec): boolean => DISPLAY_ONLY_KINDS.has((str(it["kind"]) || str(it["type"])).toLowerCase());

const RUN_TIME_KEYS = ["updatedAt", "updated_at", "completedAt", "completedMs", "startedAt", "startedMs", "requestedAt", "requested_at", "createdAt", "created_at"] as const;
function pickLatestRun(runs: readonly Rec[]): Rec | null {
  let best: Rec | null = null, bestMs: number | null = null, bestOrd: number | null = null;
  for (const r of runs) {
    let ms: number | null = null;
    for (const k of RUN_TIME_KEYS) { ms = timeMs(r[k]); if (ms !== null) break; }
    const rawOrd = r["ordinal"], ord = typeof rawOrd === "number" && Number.isFinite(rawOrd) ? rawOrd : null;
    const beats = !best
      || (ms !== null && (bestMs === null || ms > bestMs || (ms === bestMs && (ord === null || bestOrd === null || ord >= bestOrd))))
      || (ms === null && bestMs === null && (ord === null || bestOrd === null || ord >= bestOrd));
    if (beats) { best = r; bestMs = ms; bestOrd = ord; }
  }
  return best;
}

function payloadFrom(raw: Rec, threadId: string, messages: readonly RemoteProjectionMessage[], sequence: number, full = true): RemoteProjectionPayload {
  const thread = rec(raw["thread"]);
  const items = firstArray(raw["turnItems"], raw["items"], raw["visibleTurnItems"]);
  const execItems = items.filter((it) => !isDisplayOnlyItem(it));
  const subagents = Array.isArray(raw["subagents"]) ? raw["subagents"].map((x) => rec(x)) : [];
  const waitingItem = execItems.some((it) => { const s = itemStatus(it); return s === "waiting" || s === "waiting_user"; });
  const runningItem = execItems.some((it) => itemStatus(it) === "running");
  const interruptedItem = execItems.some((it) => INTERRUPTED_RUN_STATUSES.has(itemStatus(it)));
  const runs = Array.isArray(raw["runs"]) ? raw["runs"].map((x) => rec(x)).filter((r) => Object.keys(r).length > 0 && itemStatus(r) !== "rolled_back") : [];
  const hasRuns = runs.length > 0, latestRun = pickLatestRun(runs), lastRunStatus = latestRun ? itemStatus(latestRun) : "";
  const runningRun = ACTIVE_RUN_STATUSES.has(lastRunStatus), waitingRun = WAITING_RUN_STATUSES.has(lastRunStatus), interruptedRun = INTERRUPTED_RUN_STATUSES.has(lastRunStatus);
  const streamingMsg = messages.some((m) => !m.deleted && m.streaming === true);
  const runtimeReqs = Array.isArray(raw["runtimeRequests"]) ? raw["runtimeRequests"].map((x) => rec(x)).filter((r) => Object.keys(r).length > 0) : [];
  const pendingRuntimeReq = runtimeReqs.some((r) => r["resolvedAt"] == null && !SETTLED_REQ_STATUSES.has(itemStatus(r)));
  return {
    threadId, sequence, messages, full,
    waitingUser: raw["waitingUser"] === true || thread["waitingUser"] === true || pendingRuntimeReq || waitingRun || (hasRuns ? (runningRun && waitingItem) : waitingItem),
    interrupted: raw["interrupted"] === true || thread["interrupted"] === true || (hasRuns ? interruptedRun : interruptedItem),
    running: raw["running"] === true || raw["isRunning"] === true || thread["running"] === true || runningRun || streamingMsg || (!hasRuns && runningItem),
    activeSubagent: raw["activeSubagent"] === true || num(raw["activeSubagentCount"]) > 0 || subagents.some((s) => itemStatus(s) === "running"),
  };
}

const MAX_REMOTE_WIRE_BYTES = 512 * 1024, MAX_CLIPPED_MSG_CHARS = 65536, MAX_OMITTED_IDS_BYTES = 256 * 1024, utf8Enc = typeof TextEncoder === "function" ? new TextEncoder() : null;
const jsonBytes = (v: unknown): number => { const s = JSON.stringify(v); return utf8Enc ? utf8Enc.encode(s).length : s.length * 3; };
const clipWireText = (t: string): string => { const h = 16384, b = t.length - 49152, hc = t.charCodeAt(h - 1), tc = t.charCodeAt(b); return `${t.slice(0, hc >= 0xd800 && hc <= 0xdbff ? h - 1 : h)}\n…\n${t.slice(tc >= 0xdc00 && tc <= 0xdfff ? b + 1 : b)}`; };
function clipWireMessages(msgs: RemoteProjectionMessage[]): { readonly messages: RemoteProjectionMessage[]; readonly truncated: boolean } {
  let total = 2, used = 2; for (let i = 0; i < msgs.length; i++) total += jsonBytes(msgs[i]) + (i ? 1 : 0);
  if (total <= MAX_REMOTE_WIRE_BYTES) return { messages: msgs, truncated: false };
  const kept: RemoteProjectionMessage[] = [], cap = MAX_REMOTE_WIRE_BYTES - 512;
  for (let i = msgs.length - 1; i >= 0; i--) { const m = msgs[i]!, c = m.text.length > MAX_CLIPPED_MSG_CHARS ? { ...m, text: clipWireText(m.text), clipped: true } : m, cost = jsonBytes(c) + (kept.length ? 1 : 0); if (kept.length && used + cost > cap) break; kept.push(c); used += cost; }
  return { messages: kept.reverse(), truncated: kept.length < msgs.length };
}
function windowMetaFor(messages: readonly RemoteProjectionMessage[], kept: readonly RemoteProjectionMessage[]): Pick<RemoteProjectionPayload, "windowed" | "omittedStreaming" | "omittedMessageIds" | "omittedMessageIdsComplete"> {
  const keptIds = new Set(kept.map((m) => m.messageId)), omittedIds: string[] = [];
  let omittedStreaming = false, omittedBytes = 2, omittedComplete = true;
  for (const m of messages) {
    if (keptIds.has(m.messageId) || m.deleted) continue;
    if (m.streaming === true) omittedStreaming = true;
    if (!omittedComplete) continue;
    const cost = jsonBytes(m.messageId) + (omittedIds.length ? 1 : 0);
    if (omittedBytes + cost > MAX_OMITTED_IDS_BYTES) { omittedComplete = false; omittedIds.length = 0; }
    else { omittedIds.push(m.messageId); omittedBytes += cost; }
  }
  return omittedComplete ? { windowed: true, omittedStreaming, omittedMessageIds: omittedIds, omittedMessageIdsComplete: true } : { windowed: true, omittedStreaming };
}
// Only retain a digest, never raw thread content. Status-only transitions
// also advance the synthetic cursor, while unchanged polls keep it stable.
const cursors = new Map<string, { digest: number; sequence: number }>();
function sequenceFor(key: string, value: RemoteProjectionPayload, floor: number): number {
  const text = JSON.stringify(value);
  let digest = 2166136261;
  for (let i = 0; i < text.length; i++) digest = Math.imul(digest ^ text.charCodeAt(i), 16777619);
  const prev = cursors.get(key);
  if (prev?.digest === digest) return prev.sequence;
  const sequence = Math.max(floor, (prev?.sequence ?? 0) + 1);
  cursors.set(key, { digest, sequence });
  return sequence;
}

export function buildRemoteProjectionPayload(rawValue: unknown, threadId: string, scopeKey = threadId): RemoteProjectionPayload | null {
  if (!threadId || !isRecord(rawValue)) return null;
  const raw = rawValue;
  if (!Array.isArray(raw["messages"]) || raw["full"] === false || !matchesThread(raw, threadId)) return null;
  const messages = collectMergedMessages(raw, true);
  if (!messages) return null;
  let maxCreated = 0;
  for (const mapped of messages) {
    if (mapped.deleted) continue;
    const c = typeof mapped.createdAt === "number" ? mapped.createdAt : Date.parse(mapped.createdAt);
    if (Number.isFinite(c) && c > maxCreated) maxCreated = c;
  }
  const hasStreaming = messages.some((m) => !m.deleted && m.streaming === true), wire = clipWireMessages(messages);
  const seq = num(raw["sequence"]) || num(raw["syncSequence"]);
  if (seq && (!Number.isSafeInteger(seq) || seq < 0)) return null;
  const base = payloadFrom(raw, threadId, wire.messages, seq, !wire.truncated);
  const payload: RemoteProjectionPayload = { ...base, ...(hasStreaming && !base.running ? { running: true } : {}), ...(wire.truncated ? windowMetaFor(messages, wire.messages) : {}) };
  if (seq) return payload;
  const floor = Math.round(maxCreated) + messages.length;
  return { ...payload, sequence: sequenceFor(scopeKey, payload, Number.isSafeInteger(floor) ? floor : 1) };
}

export function normalizeRemoteProjectionPayload(value: unknown, threadId: string): RemoteProjectionPayload | null {
  if (!isRecord(value) || value["threadId"] !== threadId || num(value["sequence"]) <= 0) return null;
  return buildRemoteProjectionPayload(value, threadId);
}

function matchesThread(raw: Rec, threadId: string): boolean {
  const thread = rec(raw["thread"]);
  const ids = [thread["id"], thread["threadId"], raw["threadId"]].filter(v => v != null);
  return ids.length > 0 && ids.every(id => id === threadId);
}

export interface ProjectionIdentity {
  environmentId: string; projectId: string; worktreeId: string;
  local: boolean; readonly remoteFlag: boolean;
}
export function projectionIdentity(raw: Rec, expectedEnv: string): ProjectionIdentity | null {
  const thread = rec(raw["thread"]);
  const sources = [raw, thread, rec(raw["hookScope"]), rec(raw["propsScope"])];
  const ids = (field: string, nested: string): string[] => sources.flatMap(s =>
    [str(s[field]).trim(), str(rec(s[nested])["id"]).trim()].filter(Boolean));
  const envs = ids("environmentId", "environment");
  const projects = ids("projectId", "project");
  const trees = ids("worktreeId", "worktree");
  const spaces = ids("workspaceId", "workspace");
  const environmentId = envs[0] || expectedEnv;
  if ((expectedEnv && !sameEnvironment(expectedEnv, environmentId)) ||
      envs.some(id => !sameEnvironment(environmentId, id)) ||
      projects.some(id => id !== projects[0]) || trees.some(id => id !== trees[0])) return null;
  const flags = sources.flatMap(s => [s["remote"], s["isRemote"]]);
  const remoteFlag = flags.includes(true);
  const local = !remoteFlag && (flags.includes(false) || sources.some(s => s["isLocal"] === true));
  let worktreeId = trees[0] || spaces[0] || "";
  if (!worktreeId && projects[0] && Object.prototype.hasOwnProperty.call(thread, "worktreePath")) {
    const wt = thread["worktreePath"];
    if (typeof wt === "string" && wt.trim()) worktreeId = `wt:${fnv1aHex(wt.trim())}`;
    else if (wt === null || (typeof wt === "string" && !wt.trim())) worktreeId = "main";
  }
  return { environmentId, projectId: projects[0] || (trees.length ? spaces[0] : "") || "",
    worktreeId, local, remoteFlag };
}

export interface RemoteFallbackEntry {
  readonly epoch: number; readonly envId: string; readonly threadId: string;
  readonly scope: Record<string, string>; readonly source: Rec;
}

export function applyRemoteFallback(
  resolved: { readonly input: CompanionScopeInput; readonly source: Rec | null },
  fallback: RemoteFallbackEntry | null,
  epoch: number,
): { input: CompanionScopeInput; source: Rec | null } {
  const tid = resolved.input.threadId?.trim() || "";
  const env = resolved.input.routeEnvId?.trim() || resolved.input.environmentId?.trim() || "";
  if (!fallback || fallback.epoch !== epoch || !resolved.input.remote || fallback.threadId !== tid || !env || !sameEnvironment(fallback.envId, env)) return resolved;
  const built = buildCompanionScope(resolved.input);
  if (built.ok && buildRemoteProjectionPayload(resolved.source, tid, JSON.stringify(built.scope))) return resolved;
  if (!built.ok && built.reason !== "remote_scope_incomplete") return resolved;
  return {
    input: {
      ...resolved.input, remote: true, environmentId: fallback.scope["environmentId"],
      projectId: resolved.input.projectId || fallback.scope["projectId"],
      worktreeId: resolved.input.worktreeId || fallback.scope["worktreeId"],
    },
    source: fallback.source,
  };
}

export function matchRemoteRpcFallback(
  input: CompanionScopeInput, envId: string, threadId: string, fetched: Rec, epoch: number,
): { readonly entry: RemoteFallbackEntry; readonly built: Extract<CompanionScopeResult, { ok: true }>; readonly payload: RemoteProjectionPayload } | null {
  const ident = projectionIdentity(fetched, envId);
  if (!ident) return null;
  if ((input.projectId && ident.projectId && input.projectId !== ident.projectId) ||
      (input.worktreeId && ident.worktreeId && input.worktreeId !== ident.worktreeId)) return null;
  const nextInput: CompanionScopeInput = {
    ...input, remote: true, environmentId: ident.environmentId || envId,
    projectId: input.projectId || ident.projectId, worktreeId: input.worktreeId || ident.worktreeId,
  };
  const built = buildCompanionScope(nextInput);
  if (!built.ok || !built.remote) return null;
  const payload = buildRemoteProjectionPayload(fetched, threadId, JSON.stringify(built.scope));
  if (!payload) return null;
  return { entry: { epoch, envId, threadId, scope: built.scope, source: fetched }, built, payload };
}

export async function fetchRemoteProjectionViaRpc(envId: string, threadId: string): Promise<Rec | null> {
  const env = envId.trim(), tid = threadId.trim();
  if (!env || !tid || typeof window === "undefined" || typeof window.__t3HudRemoteRpc !== "function") return null;
  try {
    const res = await window.__t3HudRemoteRpc(env, "orchestration.getThreadProjection", { threadId: tid }, 4500);
    if (!res?.ok || !isRecord(res.value)) return null;
    const val = res.value;
    if (!matchesThread(val, tid) || !projectionIdentity(val, env)) return null;
    return { ...val, environmentId: env };
  } catch { return null; }
}

function fiberItemsOf(state: Rec, proj: Rec): Rec[] {
  const projItems = Array.isArray(proj["turnItems"]) && proj["turnItems"].length ? proj["turnItems"] : null;
  const stateItems = Array.isArray(state["turnItems"]) && state["turnItems"].length ? state["turnItems"] : null;
  const plainItems = Array.isArray(state["items"]) && state["items"].length ? state["items"] : null;
  const picked = projItems ?? stateItems ?? plainItems ?? [];
  return picked.map((x) => rec(x));
}

/**
 * Bounded traversal of the #root React fiber tree for the projection whose
 * thread matches threadId. Mirrors renderer/projection.ts readFiberThreadProjection.
 */
function readFiberSource(threadId: string, expectedEnv: string, doc?: Document | null): Rec | null {
  if (!threadId) return null;
  const documentRef = doc ?? (typeof document !== "undefined" ? document : null);
  if (!documentRef) return null;
  try {
    const rootEl = (documentRef.getElementById?.("root") ?? documentRef.querySelector?.("#root")) as Rec | null;
    if (!rootEl || typeof rootEl !== "object") return null;
    const fk = Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
    if (!fk) return null;
    const entry = rootEl[fk] as Rec | undefined;
    const stack: unknown[] = [rec(entry?.["stateNode"])["current"] ?? entry?.["current"] ?? entry];
    const seen = new Set<unknown>();
    let visited = 0;
    while (stack.length && visited < 20000) {
      const f = stack.pop() as Rec | null | undefined;
      if (!f || typeof f !== "object" || seen.has(f)) continue;
      seen.add(f);
      visited += 1;
      if (f["sibling"]) stack.push(f["sibling"]);
      const mp = rec(f["memoizedProps"]);
      if (rec(mp["popout"])["threadRef"] || mp["data-side-chat-pane"] !== undefined) {
        continue;
      }
      let hook = isRecord(f["memoizedState"]) ? (f["memoizedState"] as Rec) : null;
      let depth = 0;
      while (hook && depth < 40) {
        const st = isRecord(hook["projection"]) ? hook : rec(hook["memoizedState"]);
        const proj = rec(st["projection"]);
        if (Object.keys(proj).length) {
          const candidate: Rec = { ...proj, threadId: proj["threadId"] ?? st["threadId"] ?? rec(proj["thread"])["id"],
            hookScope: st, propsScope: mp, turnItems: fiberItemsOf(st, proj) };
          if (matchesThread(candidate, threadId) && (!st["threadId"] || st["threadId"] === threadId) &&
              (!mp["threadId"] || mp["threadId"] === threadId) && projectionIdentity(candidate, expectedEnv)) return candidate;
        }
        hook = isRecord(hook["next"]) ? (hook["next"] as Rec) : null;
        depth += 1;
      }
      if (f["child"]) stack.push(f["child"]);
    }
  } catch { return null; }
  return null;
}

export function readFiberRemoteProjection(threadId: string, doc?: Document | null): RemoteProjectionPayload | null {
  return buildRemoteProjectionPayload(readFiberSource(threadId, "", doc), threadId);
}

// Identity and sanitized messages come from the same matched projection.
// The raw Fiber object is only inspected locally and never spread onto the wire.
export function createRemoteProjectionReader(
  hooksRef: () => { readonly readRemoteProjection?: (threadId: string) => unknown } | undefined,
  doc?: Document | null,
): (threadId: string, environmentId: string) => Rec | null {
  return (threadId, environmentId) => {
    try {
      const injected = hooksRef()?.readRemoteProjection;
      if (!injected || injected === readFiberRemoteProjection) return readFiberSource(threadId, environmentId, doc);
      const raw = injected(threadId);
      return isRecord(raw) && matchesThread(raw, threadId) && projectionIdentity(raw, environmentId) ? raw : null;
    } catch { return null; }
  };
}

export interface RemoteCompanionMirror {
  readonly chatTurns: readonly unknown[]; readonly strategyCard: Rec | null; readonly wiki: Rec | null;
  readonly claims: readonly unknown[]; readonly riskAlert: Rec | null; readonly tabSuggestionText: string; readonly tabSuggestionDirections?: readonly TabDirection[];
}
const MIRROR_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export async function sha256Hex(text: string): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle || typeof TextEncoder !== "function") return "";
  try { return Array.from(new Uint8Array(await subtle.digest("SHA-256", new TextEncoder().encode(text))), (b) => b.toString(16).padStart(2, "0")).join(""); } catch { return ""; }
}
export async function companionMirrorKey(threadId: string): Promise<string> {
  const tid = threadId.trim();
  if (!tid) return "";
  if (MIRROR_UUID_RE.test(tid)) return tid.toLowerCase();
  const digest = await sha256Hex(`t3-hub-companion-mirror-v1\0${tid}`);
  if (digest.length < 32) return "";
  const h = digest.slice(0, 32).split(""); h[12] = "5"; h[16] = ((parseInt(h[16]!, 16) & 3) | 8).toString(16); const c = h.join("");
  return `${c.slice(0, 8)}-${c.slice(8, 12)}-${c.slice(12, 16)}-${c.slice(16, 20)}-${c.slice(20)}`;
}
function validAbsRoot(v: unknown): string {
  if (typeof v !== "string" || !v || v.trim() !== v || !(v.startsWith("/") || /^[A-Za-z]:[\\/]/.test(v))) return "";
  for (let i = 0; i < v.length; i++) { const c = v.charCodeAt(i); if (c < 32 || c === 127) return ""; }
  return v.split(/[\\/]+/).includes("..") ? "" : v;
}
export function resolveRemoteProjectRoot(source: Rec | null, envId: string, threadId: string): string {
  try {
    const info = typeof window !== "undefined" ? window.__t3HudRemoteProject?.({ environmentId: envId, threadId }) : null;
    if (info && (!info.environmentId || sameEnvironment(info.environmentId, envId)) && (!info.threadId || info.threadId === threadId)) {
      const hit = validAbsRoot(info.projectRoot); if (hit) return hit;
    }
  } catch { /* fall through */ }
  const props = rec(source?.["propsScope"]), direct = validAbsRoot(props["gitCwd"]) || validAbsRoot(props["threadCwd"]);
  if (direct) return direct;
  const sessions = Array.isArray(source?.["providerSessions"]) ? source["providerSessions"] : [];
  for (let i = sessions.length - 1; i >= 0; i--) { const s = rec(sessions[i]), hit = validAbsRoot(s["cwd"]) || validAbsRoot(s["workspaceRoot"]); if (hit) return hit; }
  return "";
}
export function lastFinishedAssistantMessageId(source: Rec | null): string {
  const merged = source ? collectMergedMessages(source, false) : null;
  if (!merged) return "";
  let latest: RemoteProjectionMessage | null = null, bestTs = -1;
  for (const m of merged) {
    if (m.deleted) continue;
    const ts = typeof m.createdAt === "number" ? m.createdAt : Date.parse(m.createdAt);
    const validTs = Number.isFinite(ts) && ts >= 0;
    if (!latest || (validTs ? ts >= bestTs : bestTs < 0)) { latest = m; if (validTs) bestTs = ts; }
  }
  return latest && latest.role === "assistant" && latest.streaming !== true && latest.messageId ? latest.messageId : "";
}
function parseMirrorJson(res: unknown): Rec | null {
  if (!isRecord(res) || res["ok"] !== true) return null;
  const v = rec(res["value"]), d = rec(res["data"]), raw = v["contents"] ?? v["content"] ?? d["contents"] ?? d["content"] ?? res["contents"];
  if (typeof raw !== "string" || !raw.trim()) return null;
  try { const p: unknown = JSON.parse(raw); return isRecord(p) ? p : null; } catch { return null; }
}
export async function fetchRemoteCompanionMirror(input: { envId: string; threadId: string; projectId: string; projectRoot: string; lastAssistantMessageId: string }): Promise<RemoteCompanionMirror | null> {
  const { envId, threadId, projectId, projectRoot, lastAssistantMessageId } = input;
  const rpc = typeof window !== "undefined" ? window.__t3HudRemoteRpc : undefined;
  if (!projectRoot || !envId || !threadId || !projectId || typeof rpc !== "function") return null;
  const readOne = (relativePath: string) => relativePath ? rpc(envId, "projects.readFile", { cwd: projectRoot, relativePath, allowMissing: true }, 4500).then(parseMirrorJson, () => null) : Promise.resolve(null);
  const key = await companionMirrorKey(threadId);
  const [projRaw, threadRaw] = await Promise.all([readOne(".t3-hub/companion/project.json"), readOne(key ? `.t3-hub/companion/threads/${key}.json` : "")]);
  const proj = projRaw && projRaw["schemaVersion"] === 1 && projRaw["projectId"] === projectId ? projRaw : null;
  const thr = threadRaw && threadRaw["schemaVersion"] === 1 && threadRaw["projectId"] === projectId && threadRaw["threadId"] === threadId ? threadRaw : null;
  if (!proj && !thr) return null;
  const blocked = thr?.["blocked"] === true, tsObj = !blocked && isRecord(thr?.["tabSuggestion"]) ? thr["tabSuggestion"] : null;
  const tsText = str(tsObj?.["text"]).trim(), anchor = (str(thr?.["anchorMessageIdHash"]).trim() || str(tsObj?.["anchorMessageIdHash"]).trim()).toLowerCase();
  const anchorOk = Boolean(anchor && lastAssistantMessageId && (await sha256Hex(lastAssistantMessageId)) === anchor);
  const tabSuggestionText = tsText && anchorOk ? tsText : "";
  const tabSuggestionDirections = anchorOk ? narrowTabDirections(tsObj?.["directions"]) : [];
  const claims: unknown[] = [], seenClaim = new Set<string>();
  for (const src of [Array.isArray(proj?.["claims"]) ? proj["claims"] : [], !blocked && Array.isArray(thr?.["claims"]) ? thr["claims"] : []]) {
    for (const c of src) { const cid = str(rec(c)["id"]); if (!cid || !seenClaim.has(cid)) { if (cid) seenClaim.add(cid); claims.push(c); } }
  }
  const chatTurns = !blocked && Array.isArray(thr?.["chatTurns"]) ? thr["chatTurns"] : [], wiki = isRecord(proj?.["wiki"]) ? proj["wiki"] : null;
  const rawRisk = !blocked && isRecord(thr?.["riskAlert"]) ? thr["riskAlert"] : null;
  const posSeq = (v: unknown): number => typeof v === "number" && Number.isSafeInteger(v) && v > 0 ? v : 0;
  const hostSeq = Math.max(posSeq(thr?.["syncSequence"]), posSeq(tsObj?.["sequence"])), riskSeq = posSeq(rawRisk?.["sequence"]);
  const riskAlert = rawRisk && anchorOk && !(hostSeq > 0 && (riskSeq <= 0 || riskSeq < hostSeq)) ? rawRisk : null;
  const strategyCard = isRecord(proj?.["strategyCard"]) ? proj["strategyCard"] : (!blocked && isRecord(thr?.["strategyCard"]) ? thr["strategyCard"] : null);
  return !chatTurns.length && !strategyCard && !wiki && !claims.length && !riskAlert && !tabSuggestionText && !tabSuggestionDirections.length ? null : { chatTurns, strategyCard, wiki, claims, riskAlert, tabSuggestionText, ...(tabSuggestionDirections.length ? { tabSuggestionDirections } : {}) };
}
export function mergeMirroredTurns(mirrored: readonly CompanionChatTurn[], local: readonly CompanionChatTurn[]): CompanionChatTurn[] {
  const seen = new Set<string>(), out: CompanionChatTurn[] = [];
  for (const t of [...mirrored, ...local]) { const k = `${t.threadId ?? ""}|${t.role}|${t.createdAtMs ?? 0}|${t.text}`; if (!seen.has(k)) { seen.add(k); out.push(t); } }
  return out.sort((a, b) => (a.createdAtMs ?? 0) - (b.createdAtMs ?? 0)).slice(-60);
}
