// Remote projection extraction for companion:thread:reportRemoteProjection.
// Bounded React-fiber traversal of #root; payloads carry text + attachment
// [name, mimeType] metadata only — never image/binary bytes or URLs.

import { buildCompanionScope, isRecord, sameEnvironment, type CompanionScopeInput, type CompanionScopeResult } from "./types";

export interface RemoteAttachmentMeta { readonly name: string; readonly mimeType: string; }

export interface RemoteProjectionMessage {
  readonly messageId: string;
  readonly role: string;
  readonly text: string;
  readonly createdAt: string | number;
  readonly version?: number;
  readonly streaming?: boolean;
  readonly createdBy?: string;
  readonly delegatedCompletion?: boolean;
  readonly deleted?: boolean;
  readonly attachments?: readonly RemoteAttachmentMeta[];
}

export interface RemoteProjectionPayload {
  readonly threadId: string;
  readonly sequence: number;
  readonly messages: readonly RemoteProjectionMessage[];
  readonly full: true;
  readonly waitingUser: boolean;
  readonly interrupted: boolean;
  readonly running: boolean;
  readonly activeSubagent: boolean;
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

function createdValue(item: Rec): string | number | null {
  const v = item["createdAt"] ?? item["created_at"] ?? item["timestamp"] ?? item["createdAtMs"] ?? item["createdMs"];
  if (typeof v === "number" && Number.isFinite(v) && v > 0) return v;
  if (typeof v === "string" && v.trim()) return v.trim();
  if (v instanceof Date || Object.prototype.toString.call(v) === "[object Date]") {
    try {
      const ms = Date.prototype.getTime.call(v);
      return Number.isFinite(ms) && ms > 0 ? ms : null;
    } catch { /* fall through */ }
  }
  if (isRecord(v)) {
    const ms = v["epochMilliseconds"] ?? v["epochMillis"] ?? v["ms"];
    if (typeof ms === "number" && Number.isFinite(ms) && ms > 0) return ms;
    const toIso = (v as { toISOString?: () => unknown }).toISOString;
    if (typeof toIso === "function") {
      try {
        const iso = toIso.call(v);
        if (typeof iso === "string" && iso.trim()) return iso.trim();
      } catch { /* ignore */ }
    }
    const valOf = (v as { valueOf?: () => unknown }).valueOf;
    if (typeof valOf === "function") {
      try {
        const raw = valOf.call(v);
        if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) return raw;
      } catch { /* ignore */ }
    }
  }
  return null;
}

function textOf(item: Rec): string {
  const direct = str(item["text"]) || str(item["redactedText"]);
  if (direct) return direct;
  const content = item["content"];
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content.map((part) => {
      if (typeof part === "string") return part;
      const p = rec(part);
      return str(p["text"]) || str(p["content"]) || "";
    }).join("");
  }
  const payload = rec(item["payload"]);
  return str(payload["text"]) || (typeof payload["content"] === "string" ? payload["content"] : "");
}

function attachmentsOf(item: Rec): readonly RemoteAttachmentMeta[] | undefined {
  const files = item["attachments"];
  if (!Array.isArray(files) || !files.length) return undefined;
  const out: RemoteAttachmentMeta[] = [];
  for (const f of files) {
    const file = rec(f);
    const name = str(file["name"]) || str(file["fileName"]) || "attachment";
    const mimeType = str(file["mimeType"]) || str(file["mime"]) || str(file["type"]) || "";
    out.push({ name, mimeType });
  }
  return out.length ? out : undefined;
}

function mapMessage(item: Rec): RemoteProjectionMessage | null {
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
  if (createdAt === null) return null;
  const createdBy = str(item["createdBy"]);
  const attachments = attachmentsOf(item);
  return {
    messageId, role, text: textOf(item), createdAt, version,
    ...(item["streaming"] === true ? { streaming: true } : {}),
    ...(createdBy ? { createdBy } : {}),
    ...(item["delegatedCompletion"] === true ? { delegatedCompletion: true } : {}),
    ...(attachments ? { attachments } : {}),
  };
}

function firstArray(...values: unknown[]): Rec[] {
  for (const v of values) {
    if (Array.isArray(v) && v.length) return v.map((x) => rec(x)).filter((x) => Object.keys(x).length > 0);
  }
  return [];
}

function itemStatus(item: Rec): string { return str(item["status"]).toLowerCase(); }

const ACTIVE_RUN_STATUSES: ReadonlySet<string> = new Set(["running", "starting", "in_progress", "queued", "pending"]);
const INTERRUPTED_RUN_STATUSES: ReadonlySet<string> = new Set(["interrupted", "cancelled", "canceled"]);
const SETTLED_REQ_STATUSES: ReadonlySet<string> = new Set(["resolved", "completed", "cancelled", "canceled", "rejected", "approved", "dismissed"]);

function payloadFrom(raw: Rec, threadId: string, messages: readonly RemoteProjectionMessage[], sequence: number): RemoteProjectionPayload {
  const thread = rec(raw["thread"]);
  const items = firstArray(raw["turnItems"], raw["items"], raw["visibleTurnItems"]);
  const subagents = Array.isArray(raw["subagents"]) ? raw["subagents"].map((x) => rec(x)) : [];
  const waitingItem = items.some((it) => { const s = itemStatus(it); return s === "waiting" || s === "waiting_user"; });
  const runningItem = items.some((it) => itemStatus(it) === "running");
  const interruptedItem = items.some((it) => INTERRUPTED_RUN_STATUSES.has(itemStatus(it)));
  const runs = Array.isArray(raw["runs"]) ? raw["runs"].map((x) => rec(x)).filter((r) => Object.keys(r).length > 0 && itemStatus(r) !== "rolled_back") : [];
  const lastRunStatus = runs.length ? itemStatus(runs[runs.length - 1]!) : "";
  const runningRun = ACTIVE_RUN_STATUSES.has(lastRunStatus);
  const interruptedRun = INTERRUPTED_RUN_STATUSES.has(lastRunStatus);
  const streamingMsg = messages.some((m) => !m.deleted && m.streaming === true);
  const runtimeReqs = Array.isArray(raw["runtimeRequests"]) ? raw["runtimeRequests"].map((x) => rec(x)).filter((r) => Object.keys(r).length > 0) : [];
  const pendingRuntimeReq = runtimeReqs.some((r) => r["resolvedAt"] == null && !SETTLED_REQ_STATUSES.has(itemStatus(r)));
  return {
    threadId, sequence, messages, full: true,
    waitingUser: raw["waitingUser"] === true || thread["waitingUser"] === true || waitingItem || pendingRuntimeReq,
    interrupted: raw["interrupted"] === true || thread["interrupted"] === true || interruptedItem || interruptedRun,
    running: raw["running"] === true || raw["isRunning"] === true || thread["running"] === true || runningItem || runningRun || streamingMsg,
    activeSubagent: raw["activeSubagent"] === true || num(raw["activeSubagentCount"]) > 0 || subagents.some((s) => itemStatus(s) === "running"),
  };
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

/**
 * Build a sanitized remote-projection payload from a raw host projection
 * (fiber memoizedState.projection or an equivalent shape). Returns null when
 * the projection does not belong to threadId.
 */
export function buildRemoteProjectionPayload(rawValue: unknown, threadId: string, scopeKey = threadId): RemoteProjectionPayload | null {
  if (!threadId || !isRecord(rawValue)) return null;
  const raw = rawValue;
  const thread = rec(raw["thread"]);
  if (!Array.isArray(raw["messages"]) || raw["full"] === false) return null;
  if (!matchesThread(raw, threadId)) return null;
  // Merge every message-bearing list, deduped by messageId (messages win).
  const sourceLists: unknown[][] = [raw["messages"], thread["messages"], raw["turnItems"], raw["items"], raw["visibleTurnItems"]]
    .filter((v): v is unknown[] => Array.isArray(v));
  const messages: RemoteProjectionMessage[] = [];
  const seenIds = new Set<string>();
  let maxCreated = 0;
  for (const list of sourceLists) {
    for (const rawItem of list) {
      const mapped = mapMessage(rec(rawItem));
      if (!mapped && list === raw["messages"]) return null;
      if (!mapped || seenIds.has(mapped.messageId)) continue;
      seenIds.add(mapped.messageId);
      messages.push(mapped);
      if (mapped.deleted) continue;
      const c = typeof mapped.createdAt === "number" ? mapped.createdAt : Date.parse(mapped.createdAt);
      if (Number.isFinite(c) && c > maxCreated) maxCreated = c;
    }
  }
  const seq = num(raw["sequence"]) || num(raw["syncSequence"]);
  if (seq && (!Number.isSafeInteger(seq) || seq < 0)) return null;
  const payload = payloadFrom(raw, threadId, messages, seq);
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
  environmentId: string;
  projectId: string;
  worktreeId: string;
  local: boolean;
  readonly remoteFlag: boolean;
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
  readonly epoch: number;
  readonly envId: string;
  readonly threadId: string;
  readonly scope: Record<string, string>;
  readonly source: Rec;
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
  } catch {
    return null;
  }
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
  } catch {
    return null;
  }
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
    } catch {
      return null;
    }
  };
}
