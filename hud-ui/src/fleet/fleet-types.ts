// V8 Fleet Attention Tower wire DTOs and strict runtime narrowers.
// Mirrors rust/crates/t3-companion/src/store/fleet.rs & server/fleet.rs (camelCase).

import { narrowAutoloopBudget, narrowStallReport, type AutoloopBudgetState, type StallSeverity } from "../wiki-viz/types";
import type { CompanionScopeResult } from "../companion/types";

export type FleetPriority = 0 | 1 | 2;
export type FleetCardKind = "circuit_break" | "defer_redline" | "grill_mini" | "boost_proposal" | "pr_ready";
export type FleetCardStatus = "open" | "resolved" | "deferred_digest" | "dismissed";
export type FleetState = "quiet" | "cruising" | "needs_you" | "held_quota" | "paused_circuit" | "done";
export type FleetAutopilotMode = "off" | "bounded" | "red_hunter" | "blue_solver";
export type FleetModelTier = "unlimited" | "limited" | "unknown";
export type FleetCardAction = "resolve" | "defer_digest" | "dismiss" | "less_noise";
export type FleetAlertLevel = "p0" | "p1" | "p2";

export interface FleetCardOption {
  readonly id: string;
  readonly label: string;
  readonly tradeoff?: string;
  readonly recommended?: boolean;
}

export interface NeedsYouCard {
  readonly cardId: string;
  readonly projectId: string;
  readonly scopeKey: string;
  readonly threadId: string;
  readonly priority: FleetPriority;
  readonly cardKind: FleetCardKind;
  readonly dedupeKey: string;
  readonly status: FleetCardStatus;
  readonly line1State: string;
  readonly line2Blocker: string;
  readonly line3Options: readonly FleetCardOption[];
  readonly evidence: unknown;
  readonly resolution: Record<string, unknown> | null;
  readonly createdAtMs: number;
  readonly updatedAtMs: number;
}

export interface FleetThreadRow {
  readonly repeatToolCount: number;
  readonly repeatErrorCount: number;
  readonly zeroDiffTurns: number;
  readonly spinningOn: string;
  readonly stallSeverity: StallSeverity;
  readonly suggestedAction: string;
  readonly stallUpdatedAtMs: number;
  readonly scopeKey: string;
  readonly projectId: string;
  readonly threadId: string;
  readonly watched: boolean;
  readonly autopilotMode: FleetAutopilotMode;
  readonly modelTier: FleetModelTier;
  readonly fleetState: FleetState;
  readonly holdReason: string | null;
  readonly lastSeq: number;
  readonly lastDiffHash: string;
  readonly lastTestSig: string;
  readonly idleStallCount: number;
  readonly grillCommitDelta: number;
  readonly boostReworkCount: number;
  readonly updatedAtMs: number;
}

export interface FleetStats {
  readonly total: number;
  readonly quiet: number;
  readonly cruising: number;
  readonly needsYou: number;
  readonly heldQuota: number;
  readonly pausedCircuit: number;
}

export interface FleetSnapshot {
  readonly autoloop?: AutoloopBudgetState | null;
  readonly globalPaused: boolean;
  readonly needsYouCount: number;
  readonly cards: readonly NeedsYouCard[];
  readonly threads: readonly FleetThreadRow[];
  readonly stats: FleetStats;
}

export interface FleetScope {
  readonly environmentId: string;
  readonly projectId: string;
  readonly worktreeId: string;
  readonly threadId: string;
  readonly projectRoot?: string;
  readonly remote?: boolean;
}

const CARD_KINDS: ReadonlySet<string> = new Set([
  "circuit_break",
  "defer_redline",
  "grill_mini",
  "boost_proposal",
  "pr_ready",
]);
const CARD_STATUSES: ReadonlySet<string> = new Set([
  "open",
  "resolved",
  "deferred_digest",
  "dismissed",
]);
const FLEET_STATES: ReadonlySet<string> = new Set([
  "quiet",
  "cruising",
  "needs_you",
  "held_quota",
  "paused_circuit",
  "done",
]);
const AUTOPILOT_MODES: ReadonlySet<string> = new Set([
  "off",
  "bounded",
  "red_hunter",
  "blue_solver",
]);
const MODEL_TIERS: ReadonlySet<string> = new Set([
  "unlimited",
  "limited",
  "unknown",
]);

export function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function nonEmptyStr(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function rawStr(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function nonNegInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : fallback;
}

function finiteInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? Math.trunc(value) : fallback;
}

function narrowPriority(value: unknown): FleetPriority | null {
  if (value === 0 || value === 1 || value === 2) return value;
  return null;
}

function narrowCardKind(value: unknown): FleetCardKind | null {
  return typeof value === "string" && CARD_KINDS.has(value) ? (value as FleetCardKind) : null;
}

function narrowCardStatus(value: unknown): FleetCardStatus | null {
  return typeof value === "string" && CARD_STATUSES.has(value) ? (value as FleetCardStatus) : null;
}

function narrowFleetState(value: unknown): FleetState | null {
  return typeof value === "string" && FLEET_STATES.has(value) ? (value as FleetState) : null;
}

function narrowAutopilotMode(value: unknown): FleetAutopilotMode | null {
  return typeof value === "string" && AUTOPILOT_MODES.has(value) ? (value as FleetAutopilotMode) : null;
}

function narrowModelTier(value: unknown): FleetModelTier | null {
  return typeof value === "string" && MODEL_TIERS.has(value) ? (value as FleetModelTier) : null;
}

export function priorityToAlertLevel(priority: FleetPriority): FleetAlertLevel {
  if (priority === 0) return "p0";
  if (priority === 1) return "p1";
  return "p2";
}

export function narrowFleetCardOptions(raw: unknown): readonly FleetCardOption[] {
  if (!Array.isArray(raw)) return [];
  const out: FleetCardOption[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const id = nonEmptyStr(item["id"]);
    const label = rawStr(item["label"]).trim();
    if (!id || !label || seen.has(id)) continue;
    seen.add(id);
    const tradeoff = rawStr(item["tradeoff"]).trim();
    out.push({
      id,
      label,
      ...(tradeoff ? { tradeoff } : {}),
      ...(item["recommended"] === true ? { recommended: true } : {}),
    });
  }
  return out;
}

export function narrowNeedsYouCard(raw: unknown): NeedsYouCard | null {
  if (!isRecord(raw)) return null;
  const cardId = nonEmptyStr(raw["cardId"]);
  const projectId = nonEmptyStr(raw["projectId"]);
  const scopeKey = nonEmptyStr(raw["scopeKey"]);
  const threadId = nonEmptyStr(raw["threadId"]);
  const dedupeKey = nonEmptyStr(raw["dedupeKey"]);
  const line1State = rawStr(raw["line1State"]).trim();
  const line2Blocker = rawStr(raw["line2Blocker"]).trim();
  const priority = narrowPriority(raw["priority"]);
  const cardKind = narrowCardKind(raw["cardKind"]);
  const status = narrowCardStatus(raw["status"]);
  if (
    !cardId || !projectId || !scopeKey || !threadId || !dedupeKey ||
    !line1State || !line2Blocker || priority === null || cardKind === null || status === null
  ) {
    return null;
  }
  const resolution = isRecord(raw["resolution"]) ? raw["resolution"] : null;
  return {
    cardId,
    projectId,
    scopeKey,
    threadId,
    priority,
    cardKind,
    dedupeKey,
    status,
    line1State,
    line2Blocker,
    line3Options: narrowFleetCardOptions(raw["line3Options"]),
    evidence: raw["evidence"] ?? null,
    resolution,
    createdAtMs: nonNegInt(raw["createdAtMs"], 0),
    updatedAtMs: nonNegInt(raw["updatedAtMs"], 0),
  };
}

export function narrowFleetThreadRow(raw: unknown): FleetThreadRow | null {
  if (!isRecord(raw)) return null;
  const scopeKey = nonEmptyStr(raw["scopeKey"]);
  const projectId = nonEmptyStr(raw["projectId"]);
  const threadId = nonEmptyStr(raw["threadId"]);
  const autopilotMode = narrowAutopilotMode(raw["autopilotMode"]);
  const modelTier = narrowModelTier(raw["modelTier"]);
  const fleetState = narrowFleetState(raw["fleetState"]);
  if (!scopeKey || !projectId || !threadId || !autopilotMode || !modelTier || !fleetState) {
    return null;
  }
  const stall = narrowStallReport({ ...raw, severity: raw["stallSeverity"] });
  if (!stall) return null;
  const holdRaw = raw["holdReason"];
  const holdReason = typeof holdRaw === "string" && holdRaw.trim() ? holdRaw.trim() : null;
  return {
    scopeKey,
    projectId,
    threadId,
    repeatToolCount: stall.repeatToolCount,
    repeatErrorCount: stall.repeatErrorCount,
    zeroDiffTurns: stall.zeroDiffTurns,
    spinningOn: stall.spinningOn,
    stallSeverity: stall.severity,
    suggestedAction: stall.suggestedAction,
    stallUpdatedAtMs: nonNegInt(raw["stallUpdatedAtMs"]),
    watched: raw["watched"] === true,
    autopilotMode,
    modelTier,
    fleetState,
    holdReason,
    lastSeq: finiteInt(raw["lastSeq"], 0),
    lastDiffHash: rawStr(raw["lastDiffHash"]),
    lastTestSig: rawStr(raw["lastTestSig"]),
    idleStallCount: nonNegInt(raw["idleStallCount"], 0),
    grillCommitDelta: finiteInt(raw["grillCommitDelta"], 0),
    boostReworkCount: nonNegInt(raw["boostReworkCount"], 0),
    updatedAtMs: nonNegInt(raw["updatedAtMs"], 0),
  };
}

function narrowFleetStats(raw: unknown, threads: readonly FleetThreadRow[]): FleetStats {
  if (isRecord(raw)) {
    return {
      total: nonNegInt(raw["total"], threads.length),
      quiet: nonNegInt(raw["quiet"], 0),
      cruising: nonNegInt(raw["cruising"], 0),
      needsYou: nonNegInt(raw["needsYou"], 0),
      heldQuota: nonNegInt(raw["heldQuota"], 0),
      pausedCircuit: nonNegInt(raw["pausedCircuit"], 0),
    };
  }
  let quiet = 0;
  let cruising = 0;
  let needsYou = 0;
  let heldQuota = 0;
  let pausedCircuit = 0;
  for (const row of threads) {
    if (row.fleetState === "quiet") quiet += 1;
    else if (row.fleetState === "cruising") cruising += 1;
    else if (row.fleetState === "needs_you") needsYou += 1;
    else if (row.fleetState === "held_quota") heldQuota += 1;
    else if (row.fleetState === "paused_circuit") pausedCircuit += 1;
  }
  return { total: threads.length, quiet, cruising, needsYou, heldQuota, pausedCircuit };
}

export function narrowFleetSnapshot(raw: unknown): FleetSnapshot | null {
  if (!isRecord(raw) || raw["ok"] === false || raw["success"] === false) return null;
  const rawCards = Array.isArray(raw["cards"]) ? raw["cards"] : null;
  const rawThreads = Array.isArray(raw["threads"]) ? raw["threads"] : null;
  if (!rawCards || !rawThreads || typeof raw["globalPaused"] !== "boolean") return null;
  const cards: NeedsYouCard[] = [];
  for (const item of rawCards) {
    const narrowed = narrowNeedsYouCard(item);
    if (narrowed) cards.push(narrowed);
  }
  const threads: FleetThreadRow[] = [];
  for (const item of rawThreads) {
    const narrowed = narrowFleetThreadRow(item);
    if (narrowed) threads.push(narrowed);
  }
  const openCount = cards.filter((c) => c.status === "open").length;
  return {
    autoloop: narrowAutoloopBudget(raw["autoloop"]),
    globalPaused: raw["globalPaused"],
    needsYouCount: nonNegInt(raw["needsYouCount"], openCount),
    cards,
    threads,
    stats: narrowFleetStats(raw["stats"], threads),
  };
}

export function fleetScopeFromCompanion(result: CompanionScopeResult): FleetScope | null {
  if (!result.ok) return null;
  const s = result.scope;
  const threadId = nonEmptyStr(s["threadId"]);
  if (!threadId) return null;
  if (result.remote) {
    const environmentId = nonEmptyStr(s["environmentId"]);
    const projectId = nonEmptyStr(s["projectId"]);
    const worktreeId = nonEmptyStr(s["worktreeId"]);
    if (!environmentId || environmentId === "local" || !projectId || !worktreeId) return null;
    return { environmentId, projectId, worktreeId, threadId, remote: true };
  }
  const projectRoot = nonEmptyStr(s["projectRoot"]);
  return {
    environmentId: nonEmptyStr(s["environmentId"]),
    projectId: nonEmptyStr(s["projectId"]),
    worktreeId: nonEmptyStr(s["worktreeId"]),
    threadId,
    ...(projectRoot ? { projectRoot } : {}),
    remote: false,
  };
}

export function isFleetScopeRemote(scope: FleetScope | null): boolean {
  return scope?.remote === true;
}

export function fleetScopePayload(scope: FleetScope): Record<string, unknown> {
  if (isFleetScopeRemote(scope)) {
    return {
      environmentId: scope.environmentId,
      projectId: scope.projectId,
      worktreeId: scope.worktreeId,
      threadId: scope.threadId,
      remote: true,
    };
  }
  const payload: Record<string, unknown> = {
    threadId: scope.threadId,
  };
  const envId = nonEmptyStr(scope.environmentId);
  if (envId && envId !== "local") payload["environmentId"] = envId;
  if (scope.projectId) payload["projectId"] = scope.projectId;
  if (scope.worktreeId) payload["worktreeId"] = scope.worktreeId;
  if (scope.projectRoot) payload["projectRoot"] = scope.projectRoot;
  return payload;
}

export function fleetScopeSignature(scope: FleetScope | null): string {
  if (!scope) return "";
  return JSON.stringify([
    scope.remote ? "r" : "l",
    scope.environmentId,
    scope.projectId,
    scope.worktreeId,
    scope.threadId,
  ]);
}

export interface FleetCodedError extends Error {
  readonly code: string;
}

export function createFleetError(code: string, message: string): FleetCodedError {
  return Object.assign(new Error(message || code), { code });
}

export function fleetErrorCode(error: unknown): string {
  if (isRecord(error) && typeof error["code"] === "string") return error["code"];
  return "";
}
