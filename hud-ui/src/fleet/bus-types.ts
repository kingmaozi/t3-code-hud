// V9 + V10 Fleet headless dispatch permit & red-blue Work Bus DTOs and strict narrowers.
// Mirrors rust/crates/t3-companion/src/store/fleet.rs & work_bus.rs (camelCase).

import { isRecord } from "./fleet-types";

export type FleetDispatchStatus = "pending" | "claimed" | "sent" | "outcome_unknown" | "failed" | "cancelled";
export type FleetReportDispatchStatus = "sent" | "outcome_unknown" | "failed";
export type WorkItemKind = "bug_issue" | "boundary_gap" | "perf_proposal";
export type WorkItemStatus = "open" | "leased" | "verifying" | "pr_ready" | "deferred_human" | "closed" | "rejected";

export interface FleetDispatchPermit {
  readonly attemptId: string;
  readonly projectId: string;
  readonly scopeKey: string;
  readonly threadId: string;
  readonly commandId: string;
  readonly messageId: string;
  readonly authGeneration: number;
  readonly draftDigest: string;
  readonly promptText: string;
  readonly workItemId: string | null;
  readonly initiatorKind: string;
  readonly status: FleetDispatchStatus;
  readonly wsSequence: number | null;
  readonly errorText: string | null;
  readonly createdAtMs: number;
  readonly updatedAtMs: number;
}

export interface FleetClaimDispatchResult {
  readonly claimed: boolean;
  readonly permit: FleetDispatchPermit | null;
  readonly authGeneration: number;
}

export interface WorkItemRow {
  readonly id: string;
  readonly projectId: string;
  readonly kind: WorkItemKind;
  readonly dedupeKey: string;
  readonly priority: number;
  readonly status: WorkItemStatus;
  readonly sourceThreadId: string;
  readonly assigneeThreadId: string | null;
  readonly leaseOwner: string | null;
  readonly leaseExpiresAtMs: number | null;
  readonly hopDepth: number;
  readonly payload: Readonly<Record<string, unknown>>;
  readonly result: unknown;
  readonly failCount: number;
  readonly createdAtMs: number;
  readonly updatedAtMs: number;
}

export interface WorkBusStats {
  readonly open: number;
  readonly leased: number;
  readonly prReady: number;
  readonly deferredHuman: number;
  readonly closed: number;
}

export interface WorkBusSnapshot {
  readonly items: readonly WorkItemRow[];
  readonly stats: WorkBusStats;
}

export interface FleetFeatures {
  readonly fleet: boolean;
  readonly whipEngine: boolean;
  readonly workBus: boolean;
}

const DISPATCH_STATUSES: ReadonlySet<string> = new Set(["pending", "claimed", "sent", "outcome_unknown", "failed", "cancelled"]);
const WORK_ITEM_KINDS: ReadonlySet<string> = new Set(["bug_issue", "boundary_gap", "perf_proposal"]);
const WORK_ITEM_STATUSES: ReadonlySet<string> = new Set(["open", "leased", "verifying", "pr_ready", "deferred_human", "closed", "rejected"]);

function nonEmptyStr(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function nullableStr(value: unknown): string | null {
  const s = nonEmptyStr(value);
  return s ? s : null;
}

function nonNegInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : fallback;
}

function finiteInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? Math.trunc(value) : fallback;
}

function nullableNonNegInt(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

function positiveInt(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 ? value : null;
}

export function resolveFleetFeatures(raw: unknown): FleetFeatures | null {
  if (!isRecord(raw) || raw["ok"] === false || !isRecord(raw["features"])) return null;
  const f = raw["features"];
  return {
    fleet: f["fleet"] === true,
    whipEngine: f["whipEngine"] === true,
    workBus: f["workBus"] === true,
  };
}

export function narrowDispatchPermit(raw: unknown): FleetDispatchPermit | null {
  if (!isRecord(raw)) return null;
  const attemptId = nonEmptyStr(raw["attemptId"]);
  const projectId = nonEmptyStr(raw["projectId"]);
  const scopeKey = nonEmptyStr(raw["scopeKey"]);
  const threadId = nonEmptyStr(raw["threadId"]);
  const commandId = nonEmptyStr(raw["commandId"]);
  const messageId = nonEmptyStr(raw["messageId"]);
  const draftDigest = nonEmptyStr(raw["draftDigest"]);
  const initiatorKind = nonEmptyStr(raw["initiatorKind"]);
  const statusRaw = nonEmptyStr(raw["status"]);
  const authGeneration = positiveInt(raw["authGeneration"]);
  const promptText = raw["promptText"];
  if (
    !attemptId || !projectId || !scopeKey || !threadId || !commandId ||
    !messageId || !draftDigest || !initiatorKind || !DISPATCH_STATUSES.has(statusRaw) ||
    authGeneration === null || typeof promptText !== "string"
  ) {
    return null;
  }
  return {
    attemptId,
    projectId,
    scopeKey,
    threadId,
    commandId,
    messageId,
    authGeneration,
    draftDigest,
    promptText,
    workItemId: nullableStr(raw["workItemId"]),
    initiatorKind,
    status: statusRaw as FleetDispatchStatus,
    wsSequence: nullableNonNegInt(raw["wsSequence"]),
    errorText: nullableStr(raw["errorText"]),
    createdAtMs: nonNegInt(raw["createdAtMs"], 0),
    updatedAtMs: nonNegInt(raw["updatedAtMs"], 0),
  };
}

export function narrowClaimDispatchResult(raw: unknown): FleetClaimDispatchResult | null {
  if (!isRecord(raw) || raw["ok"] === false || raw["success"] === false) return null;
  if (typeof raw["claimed"] !== "boolean") return null;
  const authGeneration = positiveInt(raw["authGeneration"]) ?? 1;
  if (!raw["claimed"]) return { claimed: false, permit: null, authGeneration };
  const permit = narrowDispatchPermit(raw["permit"]);
  return permit ? { claimed: true, permit, authGeneration } : null;
}

export function narrowWorkItemRow(raw: unknown): WorkItemRow | null {
  if (!isRecord(raw)) return null;
  const id = nonEmptyStr(raw["id"]);
  const projectId = nonEmptyStr(raw["projectId"]);
  const kindRaw = nonEmptyStr(raw["kind"]);
  const dedupeKey = nonEmptyStr(raw["dedupeKey"]);
  const statusRaw = nonEmptyStr(raw["status"]);
  const sourceThreadId = nonEmptyStr(raw["sourceThreadId"]);
  if (
    !id || !projectId || !dedupeKey || !sourceThreadId ||
    !WORK_ITEM_KINDS.has(kindRaw) || !WORK_ITEM_STATUSES.has(statusRaw)
  ) {
    return null;
  }
  return {
    id,
    projectId,
    kind: kindRaw as WorkItemKind,
    dedupeKey,
    priority: finiteInt(raw["priority"], 50),
    status: statusRaw as WorkItemStatus,
    sourceThreadId,
    assigneeThreadId: nullableStr(raw["assigneeThreadId"]),
    leaseOwner: nullableStr(raw["leaseOwner"]),
    leaseExpiresAtMs: nullableNonNegInt(raw["leaseExpiresAtMs"]),
    hopDepth: nonNegInt(raw["hopDepth"], 0),
    payload: isRecord(raw["payload"]) ? raw["payload"] : {},
    result: raw["result"] === undefined ? null : raw["result"],
    failCount: nonNegInt(raw["failCount"], 0),
    createdAtMs: nonNegInt(raw["createdAtMs"], 0),
    updatedAtMs: nonNegInt(raw["updatedAtMs"], 0),
  };
}

function narrowWorkBusStats(raw: unknown, items: readonly WorkItemRow[]): WorkBusStats {
  if (isRecord(raw)) {
    return {
      open: nonNegInt(raw["open"], 0),
      leased: nonNegInt(raw["leased"], 0),
      prReady: nonNegInt(raw["prReady"], 0),
      deferredHuman: nonNegInt(raw["deferredHuman"], 0),
      closed: nonNegInt(raw["closed"], 0),
    };
  }
  let open = 0, leased = 0, prReady = 0, deferredHuman = 0, closed = 0;
  for (const item of items) {
    if (item.status === "open") open += 1;
    else if (item.status === "leased" || item.status === "verifying") leased += 1;
    else if (item.status === "pr_ready") prReady += 1;
    else if (item.status === "deferred_human") deferredHuman += 1;
    else if (item.status === "closed" || item.status === "rejected") closed += 1;
  }
  return { open, leased, prReady, deferredHuman, closed };
}

export function narrowWorkBusSnapshot(raw: unknown): WorkBusSnapshot | null {
  if (!isRecord(raw) || raw["ok"] === false || raw["success"] === false) return null;
  const rawItems = Array.isArray(raw["items"]) ? raw["items"] : null;
  if (!rawItems) return null;
  const items: WorkItemRow[] = [];
  for (const entry of rawItems) {
    const narrowed = narrowWorkItemRow(entry);
    if (narrowed) items.push(narrowed);
  }
  return { items, stats: narrowWorkBusStats(raw["stats"], items) };
}
