// Short RPC client for V8/V9/V10 Fleet Attention Tower, headless dispatch & Work Bus.
// Enforces remote read-only fail-closed guards, in-flight locks, scope epochs & SSE debounce.

import type { CompanionScopeResult } from "../companion/types";
import type { PluginContext } from "../drawer/types";
import { narrowClaimDispatchResult, narrowDispatchPermit, narrowWorkBusSnapshot, type WorkBusSnapshot } from "./bus-types";
import {
  createFleetError, fleetScopeFromCompanion, fleetScopePayload, fleetScopeSignature, isFleetScopeRemote, isRecord,
  narrowFleetSnapshot, type FleetAutopilotMode, type FleetCardAction, type FleetModelTier, type FleetScope, type FleetSnapshot,
} from "./fleet-types";
import {
  createHeadlessDispatcher, type ClaimDispatchRequest, type HeadlessDispatchOutcome, type HeadlessRemoteRpcFn,
} from "./headless-dispatch";
import { type PendingReportStorage } from "./pending-reports";

export interface FleetClientDeps {
  readonly ctx: Pick<PluginContext, "request" | "hubRpc" | "later" | "cancelTimer" | "listen" | "isDisposed">;
  readonly doc: Document | null;
  readonly win?: EventTarget | null;
  readonly getScope: () => CompanionScopeResult;
  readonly isDisposed: () => boolean;
  readonly isEnabled: () => boolean;
  readonly isWhipEngineEnabled?: () => boolean;
  readonly isWorkBusEnabled?: () => boolean;
  readonly onSnapshot: (snapshot: FleetSnapshot | null, scope: FleetScope | null) => void;
  readonly onWorkBus?: (workBus: WorkBusSnapshot | null, scope: FleetScope | null) => void;
  readonly onBusyChange?: (busyKeys: ReadonlySet<string>) => void;
  readonly onError?: (message: string) => void;
  readonly getRemoteRpc?: () => HeadlessRemoteRpcFn | null;
  readonly getContextEnvId?: () => string;
  readonly storage?: PendingReportStorage | null;
  readonly sseDebounceMs?: number;
  readonly pollDelayMs?: number;
  readonly reportRetryDelaysMs?: readonly number[];
}

export interface FleetClient {
  syncScope(): FleetScope | null;
  refresh(): Promise<FleetSnapshot | null>;
  fetchWorkBus(limit?: number): Promise<WorkBusSnapshot | null>;
  drainPendingDispatch(input?: ClaimDispatchRequest): Promise<HeadlessDispatchOutcome>;
  reportWatched(watchedOverride?: boolean, modelTier?: FleetModelTier): Promise<boolean>;
  resolveCard(cardId: string, action: FleetCardAction, optionId?: string): Promise<boolean>;
  setMode(input: { readonly autopilotMode?: FleetAutopilotMode; readonly globalPaused?: boolean }): Promise<boolean>;
  setThreadMode(mode: FleetAutopilotMode): Promise<boolean>;
  currentScope(): FleetScope | null;
  currentSnapshot(): FleetSnapshot | null;
  currentWorkBus(): WorkBusSnapshot | null;
  isBusy(key: string): boolean;
  dispose(): void;
}

const DEFAULT_SSE_DEBOUNCE_MS = 150;

function readErrorInfo(record: Record<string, unknown>): { code: string; message: string } {
  const errVal = record["error"];
  const errRec = isRecord(errVal) ? errVal : null;
  const codeRaw = errRec?.["code"] ?? record["code"];
  const msgRaw = errRec?.["message"] ?? record["message"] ?? (typeof errVal === "string" ? errVal : "");
  const code = typeof codeRaw === "string" && codeRaw.trim() ? codeRaw.trim() : "FLEET_RPC_ERROR";
  const message = typeof msgRaw === "string" && msgRaw.trim() ? msgRaw.trim() : code;
  return { code, message };
}

function isDocHidden(doc: Document | null): boolean {
  if (!doc) return false;
  if (doc.visibilityState === "hidden") return true;
  if (doc.visibilityState === "visible") return false;
  return doc.hidden === true;
}

function sseEventName(event: Event): string {
  const detail: unknown = Reflect.get(event, "detail");
  if (!isRecord(detail)) return "";
  for (const key of ["event", "type", "action"]) {
    const val = detail[key];
    if (typeof val === "string" && val.trim()) return val.trim();
  }
  return "";
}

export function createFleetClient(deps: FleetClientDeps): FleetClient {
  const { ctx, doc } = deps;
  const win: EventTarget | null = deps.win ?? (typeof window !== "undefined" ? window : null);
  const sseDebounceMs = deps.sseDebounceMs ?? DEFAULT_SSE_DEBOUNCE_MS;
  let disposed = false, epoch = 0, lastScopeSig = "", watchedKey = "", watchedSeq = 0, wasEnabled = false, refreshQueued = false;
  let currentScope: FleetScope | null = null, currentSnapshot: FleetSnapshot | null = null, currentWorkBus: WorkBusSnapshot | null = null;
  let sseTimer: ReturnType<typeof setTimeout> | null = null, drainTimer: ReturnType<typeof setTimeout> | null = null;
  let refreshInflight: Promise<FleetSnapshot | null> | null = null;
  const busyKeys = new Set<string>();
  const disposers: Array<() => void> = [];

  const alive = (): boolean => !disposed && !deps.isDisposed() && !ctx.isDisposed();
  const active = (): boolean => alive() && deps.isEnabled();
  const whipEnabled = (): boolean => active() && deps.isWhipEngineEnabled?.() === true;
  const busEnabled = (): boolean => active() && deps.isWorkBusEnabled?.() === true;
  const setBusy = (key: string, on: boolean): void => {
    if (on) busyKeys.add(key); else busyKeys.delete(key);
    if (alive()) deps.onBusyChange?.(new Set(busyKeys));
  };
  const cancelTimerRef = (timer: ReturnType<typeof setTimeout> | null): null => {
    if (timer !== null) ctx.cancelTimer(timer);
    return null;
  };
  const rawRpc = async (action: string, payload: Record<string, unknown>): Promise<Record<string, unknown>> => {
    const res = typeof ctx.request === "function" ? await ctx.request(action, payload) : await ctx.hubRpc(action, payload);
    const record = isRecord(res) ? res : {};
    if (record["ok"] === false || record["success"] === false) {
      const info = readErrorInfo(record);
      throw createFleetError(info.code, info.message);
    }
    return record;
  };
  const assertLocalWriteScope = (scope: FleetScope | null): FleetScope => {
    if (!scope) throw createFleetError("SCOPE_INCOMPLETE", "当前会话作用域不完整");
    if (isFleetScopeRemote(scope)) throw createFleetError("REMOTE_READONLY", "远端只读");
    return scope;
  };
  // Never gate background permit draining on the foreground thread's autopilotMode.
  const canDrain = (): boolean =>
    whipEnabled() && Boolean(currentScope) && !isFleetScopeRemote(currentScope) && currentSnapshot?.globalPaused !== true;

  const dispatcher = createHeadlessDispatcher({
    claimDispatch: async (scope, input) => {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope) };
      if (input?.attemptId) payload["attemptId"] = input.attemptId;
      if (input?.authGeneration !== undefined) payload["authGeneration"] = input.authGeneration;
      if (input?.projectWide === true) payload["projectWide"] = true;
      return narrowClaimDispatchResult(await rawRpc("companion:fleet:claimDispatch", payload));
    },
    reportDispatch: async (scope, input) => {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope), attemptId: input.attemptId, status: input.status };
      if (input.wsSequence !== undefined) payload["wsSequence"] = input.wsSequence;
      if (input.errorText) payload["errorText"] = input.errorText;
      await rawRpc("companion:fleet:reportDispatch", payload);
      return true;
    },
    isGlobalPaused: () => currentSnapshot?.globalPaused === true,
    isDisposed: () => !alive(),
    getRemoteRpc: deps.getRemoteRpc,
    getContextEnvId: deps.getContextEnvId,
    storage: deps.storage,
    schedule: (fn, ms) => ctx.later(fn, ms),
    cancelSchedule: (id) => ctx.cancelTimer(id),
    pollDelayMs: deps.pollDelayMs,
    reportRetryDelaysMs: deps.reportRetryDelaysMs,
    onOutcome: (outcome) => {
      if ((outcome.state === "sent" || outcome.state === "outcome_unknown" || outcome.state === "failed") && !isDocHidden(doc)) {
        void refresh();
      }
    },
  });

  const fetchWorkBus = async (limit = 100): Promise<WorkBusSnapshot | null> => {
    if (!busEnabled() || !currentScope) return null;
    const reqEpoch = epoch, reqScope = currentScope;
    try {
      const res = await rawRpc("companion:bus:list", { ...fleetScopePayload(reqScope), limit });
      if (!busEnabled() || reqEpoch !== epoch) return null;
      const bus = narrowWorkBusSnapshot(res);
      if (!bus) return null;
      currentWorkBus = bus;
      deps.onWorkBus?.(bus, reqScope);
      return bus;
    } catch { return null; }
  };

  const runRefreshOnce = async (): Promise<FleetSnapshot | null> => {
    if (!active() || !currentScope) return null;
    const reqEpoch = epoch, reqScope = currentScope;
    if (whipEnabled() && !isFleetScopeRemote(reqScope)) void dispatcher.flushPendingReports(reqScope);
    try {
      const res = await rawRpc("companion:fleet:snapshot", fleetScopePayload(reqScope));
      if (!active() || reqEpoch !== epoch) return null;
      const snap = narrowFleetSnapshot(res);
      if (!snap) { deps.onError?.("队列快照格式无效"); return null; }
      currentSnapshot = snap;
      deps.onSnapshot(snap, reqScope);
      if (busEnabled()) void fetchWorkBus();
      return snap;
    } catch (err) {
      if (active() && reqEpoch === epoch) {
        const msg = err instanceof Error ? err.message : String(err ?? "");
        if (msg) deps.onError?.(msg);
      }
      return null;
    }
  };

  const refresh = async (): Promise<FleetSnapshot | null> => {
    if (!active() || !currentScope) return null;
    if (refreshInflight) { refreshQueued = true; return refreshInflight; }
    const task = (async (): Promise<FleetSnapshot | null> => {
      let last: FleetSnapshot | null = null;
      do { refreshQueued = false; last = await runRefreshOnce(); } while (refreshQueued && active() && currentScope);
      return last;
    })();
    refreshInflight = task;
    try { return await task; } finally { if (refreshInflight === task) refreshInflight = null; }
  };

  const drainPendingDispatch = async (input?: ClaimDispatchRequest): Promise<HeadlessDispatchOutcome> =>
    canDrain() ? dispatcher.drain(currentScope, input) : { state: "skipped" };

  const scheduleRefresh = (): void => {
    if (!active() || !currentScope || isDocHidden(doc)) return;
    sseTimer = cancelTimerRef(sseTimer);
    const timerEpoch = epoch;
    const timer = ctx.later(() => {
      if (timer !== sseTimer) return;
      sseTimer = null;
      if (active() && timerEpoch === epoch && !isDocHidden(doc)) void refresh();
    }, sseDebounceMs);
    sseTimer = timer;
  };

  const scheduleDrain = (): void => {
    // Runs project-wide even when document.hidden === true or foreground autopilotMode === "off".
    if (!canDrain()) return;
    drainTimer = cancelTimerRef(drainTimer);
    const timerEpoch = epoch;
    const timer = ctx.later(() => {
      if (timer !== drainTimer) return;
      drainTimer = null;
      if (timerEpoch === epoch && canDrain()) void drainPendingDispatch({ projectWide: true });
    }, sseDebounceMs);
    drainTimer = timer;
  };

  const reportWatched = async (watchedOverride?: boolean, modelTier?: FleetModelTier): Promise<boolean> => {
    if (!active() || !currentScope || isFleetScopeRemote(currentScope)) return false;
    const watched = watchedOverride !== undefined ? watchedOverride : !isDocHidden(doc);
    const nextKey = `${fleetScopeSignature(currentScope)}|${watched ? 1 : 0}|${modelTier ?? ""}`;
    if (nextKey === watchedKey) return true;
    const reqEpoch = epoch, seq = ++watchedSeq, prevKey = watchedKey;
    watchedKey = nextKey;
    const payload: Record<string, unknown> = { ...fleetScopePayload(currentScope), watched };
    if (modelTier) payload["modelTier"] = modelTier;
    try {
      await rawRpc("companion:fleet:watched", payload);
      return alive() && reqEpoch === epoch;
    } catch {
      if (reqEpoch === epoch && seq === watchedSeq && watchedKey === nextKey) watchedKey = prevKey;
      return false;
    }
  };

  const runWrite = async (
    lockKey: string,
    fn: (scope: FleetScope, reqEpoch: number) => Promise<void>,
  ): Promise<boolean> => {
    if (!active() || busyKeys.has(lockKey)) return false;
    let scope: FleetScope;
    try { scope = assertLocalWriteScope(currentScope); } catch (err) {
      deps.onError?.(err instanceof Error ? err.message : "远端只读");
      return false;
    }
    const reqEpoch = epoch;
    setBusy(lockKey, true);
    try {
      await fn(scope, reqEpoch);
      return active() && reqEpoch === epoch;
    } catch (err) {
      if (active() && reqEpoch === epoch) deps.onError?.(err instanceof Error ? err.message : String(err ?? ""));
      return false;
    } finally { setBusy(lockKey, false); }
  };

  const resolveCard = (cardId: string, action: FleetCardAction, optionId?: string): Promise<boolean> => {
    const id = cardId.trim();
    if (!id) return Promise.resolve(false);
    return runWrite(`resolve:${id}`, async (scope, reqEpoch) => {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope), cardId: id, action };
      if (optionId) payload["optionId"] = optionId;
      const res = await rawRpc("companion:fleet:resolveCard", payload);
      if (!active() || reqEpoch !== epoch) return;
      void refresh();
      const permit = narrowDispatchPermit(res["dispatchPermit"]);
      if (permit && canDrain()) {
        void drainPendingDispatch({ attemptId: permit.attemptId, authGeneration: permit.authGeneration });
      }
    });
  };

  const setMode = (input: { readonly autopilotMode?: FleetAutopilotMode; readonly globalPaused?: boolean }): Promise<boolean> => {
    if (input.autopilotMode === undefined && input.globalPaused === undefined) return Promise.resolve(false);
    const lockKey = input.globalPaused !== undefined ? "setMode:global" : "setMode:thread";
    return runWrite(lockKey, async (scope, reqEpoch) => {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope) };
      if (input.autopilotMode !== undefined) payload["autopilotMode"] = input.autopilotMode;
      if (input.globalPaused !== undefined) payload["globalPaused"] = input.globalPaused;
      const res = await rawRpc("companion:fleet:setMode", payload);
      if (!active() || reqEpoch !== epoch) return;
      if (res["globalPaused"] === true) drainTimer = cancelTimerRef(drainTimer);
      if (typeof res["globalPaused"] === "boolean" && currentSnapshot) {
        currentSnapshot = { ...currentSnapshot, globalPaused: res["globalPaused"] };
        deps.onSnapshot(currentSnapshot, scope);
      }
      void refresh();
    });
  };

  const setThreadMode = (mode: FleetAutopilotMode): Promise<boolean> => setMode({ autopilotMode: mode });

  const attachListeners = (): void => {
    if (disposers.length > 0) return;
    if (doc) {
      disposers.push(ctx.listen(doc, "visibilitychange", () => {
        if (!active() || !currentScope) return;
        if (isDocHidden(doc)) {
          sseTimer = cancelTimerRef(sseTimer);
          if (!isFleetScopeRemote(currentScope)) void reportWatched(false);
        } else {
          if (!isFleetScopeRemote(currentScope)) void reportWatched(true);
          void refresh();
        }
      }));
    }
    if (win) {
      disposers.push(ctx.listen(win, "t3-hub-sse-event", (event) => {
        if (!active()) return;
        const name = sseEventName(event);
        if (name === "companion:fleet-changed" || name === "resync") {
          scheduleRefresh();
          scheduleDrain();
        }
      }));
    }
  };

  const detachListeners = (): void => {
    for (const off of disposers.splice(0)) {
      try { off(); } catch { /* already detached */ }
    }
  };

  const resetState = (nextScope: FleetScope | null, enabledFlag: boolean, nextSig: string): void => {
    wasEnabled = enabledFlag;
    epoch += 1;
    lastScopeSig = nextSig;
    watchedKey = "";
    currentScope = nextScope;
    currentSnapshot = null;
    currentWorkBus = null;
    sseTimer = cancelTimerRef(sseTimer);
    drainTimer = cancelTimerRef(drainTimer);
    deps.onSnapshot(null, nextScope);
    deps.onWorkBus?.(null, nextScope);
  };

  const syncScope = (): FleetScope | null => {
    if (!alive()) return null;
    if (!deps.isEnabled()) {
      detachListeners();
      if (wasEnabled || currentScope || currentSnapshot || currentWorkBus) resetState(null, false, "");
      return null;
    }
    attachListeners();
    const nextScope = fleetScopeFromCompanion(deps.getScope());
    const nextSig = fleetScopeSignature(nextScope);
    if (wasEnabled && nextSig === lastScopeSig) return currentScope;
    resetState(nextScope, true, nextSig);
    if (!nextScope) return null;
    if (!isFleetScopeRemote(nextScope) && !isDocHidden(doc)) void reportWatched(true);
    if (whipEnabled() && !isFleetScopeRemote(nextScope)) void dispatcher.flushPendingReports(nextScope);
    void refresh();
    if (canDrain()) scheduleDrain();
    return nextScope;
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    epoch += 1;
    sseTimer = cancelTimerRef(sseTimer);
    drainTimer = cancelTimerRef(drainTimer);
    watchedKey = "";
    busyKeys.clear();
    currentScope = null;
    currentSnapshot = null;
    currentWorkBus = null;
    dispatcher.dispose();
    detachListeners();
  };

  return {
    syncScope, refresh, fetchWorkBus, drainPendingDispatch, reportWatched, resolveCard, setMode, setThreadMode,
    currentScope: () => currentScope,
    currentSnapshot: () => currentSnapshot,
    currentWorkBus: () => currentWorkBus,
    isBusy: (key: string) => busyKeys.has(key),
    dispose,
  };
}
