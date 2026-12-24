// Persistent pending report queue for V9 headless dispatch reconciliation.
// Stores undelivered reportDispatch payloads in localStorage (max 32 entries) with memory fallback.

import { type FleetReportDispatchStatus } from "./bus-types";
import { fleetErrorCode, isRecord, type FleetScope } from "./fleet-types";

export const PENDING_REPORTS_STORAGE_KEY = "t3-fleet-pending-reports-v1";
export const MAX_PENDING_REPORTS = 32;

export interface PendingReportStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface PendingReportEntry {
  readonly attemptId: string;
  readonly status: FleetReportDispatchStatus;
  readonly wsSequence?: number;
  readonly errorText?: string;
  readonly scope: FleetScope;
  readonly updatedAtMs: number;
}

export interface PendingReportStore {
  load(): PendingReportEntry[];
  upsert(entry: PendingReportEntry): void;
  remove(attemptId: string): void;
  size(): number;
}

const VALID_REPORT_STATUSES: ReadonlySet<string> = new Set(["sent", "outcome_unknown", "failed"]);
const TERMINAL_REPORT_CODES: ReadonlySet<string> = new Set(["NOT_FOUND", "INVALID_PARAMS"]);

export function isTerminalReportError(error: unknown): boolean {
  return TERMINAL_REPORT_CODES.has(fleetErrorCode(error));
}

function narrowScope(raw: unknown): FleetScope | null {
  if (!isRecord(raw)) return null;
  const threadId = typeof raw["threadId"] === "string" ? raw["threadId"].trim() : "";
  const projectId = typeof raw["projectId"] === "string" ? raw["projectId"].trim() : "";
  const worktreeId = typeof raw["worktreeId"] === "string" ? raw["worktreeId"].trim() : "";
  const environmentId = typeof raw["environmentId"] === "string" ? raw["environmentId"].trim() : "";
  const projectRoot = typeof raw["projectRoot"] === "string" ? raw["projectRoot"].trim() : "";
  if (!threadId || raw["remote"] === true) return null;
  return {
    environmentId,
    projectId,
    worktreeId,
    threadId,
    ...(projectRoot ? { projectRoot } : {}),
    remote: false,
  };
}

function narrowEntry(raw: unknown): PendingReportEntry | null {
  if (!isRecord(raw)) return null;
  const attemptId = typeof raw["attemptId"] === "string" ? raw["attemptId"].trim() : "";
  const statusRaw = typeof raw["status"] === "string" ? raw["status"].trim() : "";
  const scope = narrowScope(raw["scope"]);
  if (!attemptId || !VALID_REPORT_STATUSES.has(statusRaw) || !scope) return null;
  const seqRaw = raw["wsSequence"];
  const wsSequence = typeof seqRaw === "number" && Number.isInteger(seqRaw) && seqRaw >= 0 ? seqRaw : undefined;
  const errRaw = raw["errorText"];
  const errorText = typeof errRaw === "string" && errRaw.trim() ? errRaw.trim() : undefined;
  const tsRaw = raw["updatedAtMs"];
  const updatedAtMs = typeof tsRaw === "number" && Number.isFinite(tsRaw) && tsRaw >= 0 ? Math.floor(tsRaw) : 0;
  return {
    attemptId,
    status: statusRaw as FleetReportDispatchStatus,
    ...(wsSequence !== undefined ? { wsSequence } : {}),
    ...(errorText ? { errorText } : {}),
    scope,
    updatedAtMs,
  };
}

function resolveStorage(explicit?: PendingReportStorage | null): PendingReportStorage | null {
  if (explicit) return explicit;
  try {
    const ls: unknown = Reflect.get(globalThis, "localStorage");
    if (
      ls &&
      typeof ls === "object" &&
      typeof Reflect.get(ls, "getItem") === "function" &&
      typeof Reflect.get(ls, "setItem") === "function" &&
      typeof Reflect.get(ls, "removeItem") === "function"
    ) {
      return ls as PendingReportStorage;
    }
  } catch {
    /* fallback to in-memory store */
  }
  return null;
}

export function createPendingReportStore(explicitStorage?: PendingReportStorage | null): PendingReportStore {
  let memory: PendingReportEntry[] = [];

  const load = (): PendingReportEntry[] => {
    const storage = resolveStorage(explicitStorage);
    if (!storage) return memory.slice();
    try {
      const raw = storage.getItem(PENDING_REPORTS_STORAGE_KEY);
      if (!raw) {
        memory = [];
        return [];
      }
      const parsed: unknown = JSON.parse(raw);
      if (!Array.isArray(parsed)) return memory.slice();
      const out: PendingReportEntry[] = [];
      for (const item of parsed) {
        const entry = narrowEntry(item);
        if (entry) out.push(entry);
      }
      memory = out.slice(-MAX_PENDING_REPORTS);
      return memory.slice();
    } catch {
      return memory.slice();
    }
  };

  const persist = (entries: PendingReportEntry[]): void => {
    const bounded = entries.slice(-MAX_PENDING_REPORTS);
    memory = bounded;
    const storage = resolveStorage(explicitStorage);
    if (!storage) return;
    try {
      storage.setItem(PENDING_REPORTS_STORAGE_KEY, JSON.stringify(bounded));
    } catch {
      /* keep in-memory fallback */
    }
  };

  const upsert = (entry: PendingReportEntry): void => {
    const current = load().filter((item) => item.attemptId !== entry.attemptId);
    current.push(entry);
    persist(current);
  };

  const remove = (attemptId: string): void => {
    const next = load().filter((item) => item.attemptId !== attemptId);
    persist(next);
  };

  return {
    load,
    upsert,
    remove,
    size: () => load().length,
  };
}
