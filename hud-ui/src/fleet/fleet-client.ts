// Short non-heavy RPC client for V8 Fleet Attention Tower.
// Enforces remote read-only fail-closed guards, in-flight idempotency locks,
// scope staleness epochs, watched reporting, and debounced SSE refresh.

import type { CompanionScopeResult } from "../companion/types";
import type { PluginContext } from "../drawer/types";
import {
  createFleetError,
  fleetScopeFromCompanion,
  fleetScopePayload,
  fleetScopeSignature,
  isFleetScopeRemote,
  isRecord,
  narrowFleetSnapshot,
  type FleetAutopilotMode,
  type FleetCardAction,
  type FleetModelTier,
  type FleetScope,
  type FleetSnapshot,
} from "./fleet-types";

export interface FleetClientDeps {
  readonly ctx: Pick<PluginContext, "request" | "hubRpc" | "later" | "cancelTimer" | "listen" | "isDisposed">;
  readonly doc: Document | null;
  readonly win?: EventTarget | null;
  readonly getScope: () => CompanionScopeResult;
  readonly isDisposed: () => boolean;
  readonly isEnabled: () => boolean;
  readonly onSnapshot: (snapshot: FleetSnapshot | null, scope: FleetScope | null) => void;
  readonly onBusyChange?: (busyKeys: ReadonlySet<string>) => void;
  readonly onError?: (message: string) => void;
  readonly sseDebounceMs?: number;
}

export interface FleetClient {
  syncScope(): FleetScope | null;
  refresh(): Promise<FleetSnapshot | null>;
  reportWatched(watchedOverride?: boolean, modelTier?: FleetModelTier): Promise<boolean>;
  resolveCard(cardId: string, action: FleetCardAction, optionId?: string): Promise<boolean>;
  setMode(input: { readonly autopilotMode?: FleetAutopilotMode; readonly globalPaused?: boolean }): Promise<boolean>;
  currentScope(): FleetScope | null;
  currentSnapshot(): FleetSnapshot | null;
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

  let disposed = false;
  let epoch = 0;
  let lastScopeSig = "";
  let currentScope: FleetScope | null = null;
  let currentSnapshot: FleetSnapshot | null = null;
  let wasEnabled = false;
  let sseTimer: ReturnType<typeof setTimeout> | null = null;
  let refreshInflight: Promise<FleetSnapshot | null> | null = null;
  let refreshQueued = false;
  let watchedKey = "";
  let watchedSeq = 0;
  const busyKeys = new Set<string>();
  const disposers: Array<() => void> = [];

  const alive = (): boolean => !disposed && !deps.isDisposed() && !ctx.isDisposed();
  const active = (): boolean => alive() && deps.isEnabled();

  const notifyBusy = (): void => {
    deps.onBusyChange?.(new Set(busyKeys));
  };

  const setBusy = (key: string, on: boolean): void => {
    if (on) busyKeys.add(key);
    else busyKeys.delete(key);
    if (alive()) notifyBusy();
  };

  const cancelSseTimer = (): void => {
    if (sseTimer !== null) {
      ctx.cancelTimer(sseTimer);
      sseTimer = null;
    }
  };

  const rawRpc = async (action: string, payload: Record<string, unknown>): Promise<Record<string, unknown>> => {
    const res = typeof ctx.request === "function"
      ? await ctx.request(action, payload)
      : await ctx.hubRpc(action, payload);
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

  const runRefreshOnce = async (): Promise<FleetSnapshot | null> => {
    if (!active() || !currentScope) return null;
    const reqEpoch = epoch;
    const reqScope = currentScope;
    try {
      const res = await rawRpc("companion:fleet:snapshot", fleetScopePayload(reqScope));
      if (!active() || reqEpoch !== epoch) return null;
      const snap = narrowFleetSnapshot(res);
      if (!snap) {
        deps.onError?.("队列快照格式无效");
        return null;
      }
      currentSnapshot = snap;
      deps.onSnapshot(snap, reqScope);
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
    if (refreshInflight) {
      refreshQueued = true;
      return refreshInflight;
    }
    const task = (async (): Promise<FleetSnapshot | null> => {
      let last: FleetSnapshot | null = null;
      do {
        refreshQueued = false;
        last = await runRefreshOnce();
      } while (refreshQueued && active() && currentScope);
      return last;
    })();
    refreshInflight = task;
    try {
      return await task;
    } finally {
      if (refreshInflight === task) refreshInflight = null;
    }
  };

  const scheduleRefresh = (): void => {
    if (!active() || !currentScope || isDocHidden(doc)) return;
    cancelSseTimer();
    const timerEpoch = epoch;
    const timer = ctx.later(() => {
      if (timer !== sseTimer) return;
      sseTimer = null;
      if (active() && timerEpoch === epoch && !isDocHidden(doc)) {
        void refresh();
      }
    }, sseDebounceMs);
    sseTimer = timer;
  };

  const reportWatched = async (watchedOverride?: boolean, modelTier?: FleetModelTier): Promise<boolean> => {
    if (!active() || !currentScope || isFleetScopeRemote(currentScope)) return false;
    const watched = watchedOverride !== undefined ? watchedOverride : !isDocHidden(doc);
    const tierPart = modelTier ?? "";
    const sig = fleetScopeSignature(currentScope);
    const nextKey = `${sig}|${watched ? 1 : 0}|${tierPart}`;
    if (nextKey === watchedKey) return true;
    const reqEpoch = epoch;
    const seq = ++watchedSeq;
    const prevKey = watchedKey;
    watchedKey = nextKey;
    const payload: Record<string, unknown> = { ...fleetScopePayload(currentScope), watched };
    if (modelTier) payload["modelTier"] = modelTier;
    try {
      await rawRpc("companion:fleet:watched", payload);
      return alive() && reqEpoch === epoch;
    } catch {
      if (reqEpoch === epoch && seq === watchedSeq && watchedKey === nextKey) {
        watchedKey = prevKey;
      }
      return false;
    }
  };

  const resolveCard = async (cardId: string, action: FleetCardAction, optionId?: string): Promise<boolean> => {
    if (!active()) return false;
    const id = cardId.trim();
    if (!id) return false;
    const lockKey = `resolve:${id}`;
    if (busyKeys.has(lockKey)) return false;
    let scope: FleetScope;
    try {
      scope = assertLocalWriteScope(currentScope);
    } catch (err) {
      deps.onError?.(err instanceof Error ? err.message : "远端只读");
      return false;
    }
    const reqEpoch = epoch;
    setBusy(lockKey, true);
    try {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope), cardId: id, action };
      if (optionId !== undefined && optionId !== "") payload["optionId"] = optionId;
      await rawRpc("companion:fleet:resolveCard", payload);
      if (!active() || reqEpoch !== epoch) return false;
      void refresh();
      return true;
    } catch (err) {
      if (active() && reqEpoch === epoch) {
        deps.onError?.(err instanceof Error ? err.message : String(err ?? ""));
      }
      return false;
    } finally {
      setBusy(lockKey, false);
    }
  };

  const setMode = async (input: {
    readonly autopilotMode?: FleetAutopilotMode;
    readonly globalPaused?: boolean;
  }): Promise<boolean> => {
    if (!active()) return false;
    if (input.autopilotMode === undefined && input.globalPaused === undefined) return false;
    const lockKey = input.globalPaused !== undefined ? "setMode:global" : "setMode:thread";
    if (busyKeys.has(lockKey)) return false;
    let scope: FleetScope;
    try {
      scope = assertLocalWriteScope(currentScope);
    } catch (err) {
      deps.onError?.(err instanceof Error ? err.message : "远端只读");
      return false;
    }
    const reqEpoch = epoch;
    setBusy(lockKey, true);
    try {
      const payload: Record<string, unknown> = { ...fleetScopePayload(scope) };
      if (input.autopilotMode !== undefined) payload["autopilotMode"] = input.autopilotMode;
      if (input.globalPaused !== undefined) payload["globalPaused"] = input.globalPaused;
      const res = await rawRpc("companion:fleet:setMode", payload);
      if (!active() || reqEpoch !== epoch) return false;
      if (typeof res["globalPaused"] === "boolean" && currentSnapshot) {
        currentSnapshot = { ...currentSnapshot, globalPaused: res["globalPaused"] };
        deps.onSnapshot(currentSnapshot, scope);
      }
      void refresh();
      return true;
    } catch (err) {
      if (active() && reqEpoch === epoch) {
        deps.onError?.(err instanceof Error ? err.message : String(err ?? ""));
      }
      return false;
    } finally {
      setBusy(lockKey, false);
    }
  };

  const attachListeners = (): void => {
    if (disposers.length > 0) return;
    if (doc) {
      disposers.push(
        ctx.listen(doc, "visibilitychange", () => {
          if (!active() || !currentScope) return;
          const hidden = isDocHidden(doc);
          if (hidden) {
            cancelSseTimer();
            if (!isFleetScopeRemote(currentScope)) void reportWatched(false);
          } else {
            if (!isFleetScopeRemote(currentScope)) void reportWatched(true);
            void refresh();
          }
        }),
      );
    }
    if (win) {
      disposers.push(
        ctx.listen(win, "t3-hub-sse-event", (event) => {
          if (!active()) return;
          const name = sseEventName(event);
          if (name === "companion:fleet-changed" || name === "resync") {
            scheduleRefresh();
          }
        }),
      );
    }
  };

  const detachListeners = (): void => {
    for (const off of disposers.splice(0)) {
      try { off(); } catch { /* already detached */ }
    }
  };

  const syncScope = (): FleetScope | null => {
    if (!alive()) return null;
    const enabled = deps.isEnabled();
    if (!enabled) {
      detachListeners();
      if (wasEnabled || currentScope || currentSnapshot) {
        wasEnabled = false;
        epoch += 1;
        lastScopeSig = "";
        watchedKey = "";
        currentScope = null;
        currentSnapshot = null;
        cancelSseTimer();
        deps.onSnapshot(null, null);
      }
      return null;
    }
    attachListeners();
    const nextScope = fleetScopeFromCompanion(deps.getScope());
    const nextSig = fleetScopeSignature(nextScope);
    if (wasEnabled && nextSig === lastScopeSig) return currentScope;
    wasEnabled = true;
    epoch += 1;
    lastScopeSig = nextSig;
    watchedKey = "";
    currentScope = nextScope;
    currentSnapshot = null;
    cancelSseTimer();
    if (!nextScope) {
      deps.onSnapshot(null, null);
      return null;
    }
    deps.onSnapshot(null, nextScope);
    if (!isFleetScopeRemote(nextScope) && !isDocHidden(doc)) {
      void reportWatched(true);
    }
    void refresh();
    return nextScope;
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    epoch += 1;
    cancelSseTimer();
    watchedKey = "";
    busyKeys.clear();
    currentScope = null;
    currentSnapshot = null;
    detachListeners();
  };

  return {
    syncScope,
    refresh,
    reportWatched,
    resolveCard,
    setMode,
    currentScope: () => currentScope,
    currentSnapshot: () => currentSnapshot,
    isBusy: (key: string) => busyKeys.has(key),
    dispose,
  };
}
