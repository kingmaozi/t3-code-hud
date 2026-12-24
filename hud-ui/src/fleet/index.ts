// V8/V9/V10 Fleet Attention Tower entry point.
// Mounts the title-slot Needs You badge, docked decision drawer with mode bar & Work Bus strip,
// sidebar receding annotator, and headless dispatch + short RPC fleet client.

import type { CompanionScopeResult } from "../companion/types";
import type { PluginContext } from "../drawer/types";
import { resolveFleetFeatures, type FleetFeatures, type WorkBusSnapshot } from "./bus-types";
import { createFleetClient } from "./fleet-client";
import type { FleetLoopViewState } from "../wiki-viz/types";
import { isFleetScopeRemote, isRecord, type FleetAutopilotMode, type FleetScope, type FleetSnapshot } from "./fleet-types";
import { createNeedsYouDrawer } from "./needs-you-drawer";
import { createSidebarRecedeController } from "./sidebar-recede";

export interface MountFleetTowerOptions {
  readonly ctx: PluginContext;
  readonly doc: Document | null;
  readonly win?: EventTarget | null;
  readonly getScope: () => CompanionScopeResult;
  readonly isDisposed: () => boolean;
  readonly isEnabled: () => boolean;
  readonly isWhipEngineEnabled?: () => boolean;
  readonly isWorkBusEnabled?: () => boolean;
}

export interface FleetTowerHandle {
  readonly syncScope: () => void;
  readonly refresh: () => Promise<void>;
  readonly getViewState: () => FleetLoopViewState;
  readonly subscribe: (listener: () => void) => () => void;
  readonly setMode: (mode: FleetAutopilotMode) => Promise<boolean>;
  readonly toggleGlobalPause: (nextPaused?: boolean) => Promise<boolean>;
  readonly dispose: () => void;
}

const observedFeaturesByCtx = new WeakMap<PluginContext, FleetFeatures>();

/** Passively taps companion:status to detect features.{fleet, whipEngine, workBus} without extra RPCs. */
export function observeFleetStatus(
  ctx: PluginContext,
  onFleetFlag: (enabled: boolean, features?: FleetFeatures) => void,
): PluginContext {
  const tap = <T>(promise: Promise<T>): Promise<T> =>
    promise.then((res) => {
      const features = resolveFleetFeatures(res);
      if (features) {
        observedFeaturesByCtx.set(ctx, features);
        onFleetFlag(features.fleet, features);
      }
      return res;
    });
  return new Proxy(ctx, {
    get(target, prop, receiver) {
      if (prop === "request" && typeof target.request === "function") {
        return (action: string, payload?: Record<string, unknown>) =>
          action === "companion:status" ? tap(target.request(action, payload)) : target.request(action, payload);
      }
      if (prop === "hubRpc" && typeof target.hubRpc === "function") {
        return (action: string, payload?: Record<string, unknown>) =>
          action === "companion:status" ? tap(target.hubRpc(action, payload)) : target.hubRpc(action, payload);
      }
      return Reflect.get(target, prop, receiver);
    },
  });
}

function detectDark(ctx: PluginContext, doc: Document | null): boolean {
  if (ctx.state?.dark === true) return true;
  if (doc?.documentElement?.classList?.contains("dark")) return true;
  if (doc?.body?.classList?.contains("dark")) return true;
  return false;
}

function readContextEnvId(ctx: PluginContext): string {
  const rawCtx: unknown = ctx.state?.context;
  if (!isRecord(rawCtx) || rawCtx["remote"] === true) return "";
  const env = rawCtx["environmentId"];
  return typeof env === "string" ? env.trim() : "";
}

export function mountFleetTower(opts: MountFleetTowerOptions): FleetTowerHandle {
  const { ctx, doc } = opts;
  let disposed = false;
  let snapshot: FleetSnapshot | null = null;
  let workBus: WorkBusSnapshot | null = null;
  let scope: FleetScope | null = null;
  let busyKeys: ReadonlySet<string> = new Set();
  let errorText = "";
  const offList: Array<() => void> = [];
  const listeners = new Set<() => void>();
  const notifyListeners = (): void => {
    for (const fn of [...listeners]) {
      try { fn(); } catch { /* listener isolated */ }
    }
  };
  const getViewState = (): FleetLoopViewState => {
    const row = snapshot && scope ? snapshot.threads.find((r) => r.threadId === scope!.threadId) ?? null : null;
    return {
      enabled: opts.isEnabled(),
      scopeReady: Boolean(scope),
      remoteReadonly: isFleetScopeRemote(scope),
      globalPaused: snapshot?.globalPaused === true,
      threadMode: row?.autopilotMode ?? "off",
      fleetState: row?.fleetState ?? "quiet",
      holdReason: row?.holdReason ?? null,
      idleStallCount: row?.idleStallCount ?? 0,
      boostReworkCount: row?.boostReworkCount ?? 0,
      needsYouCount: snapshot?.needsYouCount ?? 0,
      stats: snapshot?.stats ?? { total: 0, quiet: 0, cruising: 0, needsYou: 0, heldQuota: 0, pausedCircuit: 0 },
      workBusEnabled: isWorkBusEnabled(),
      workBusStats: workBus?.stats ?? { open: 0, leased: 0, prReady: 0, deferredHuman: 0, closed: 0 },
      busyGlobal: busyKeys.has("setMode:global"),
      busyMode: busyKeys.has("setMode:thread"),
      errorText,
    };
  };

  const alive = (): boolean => !disposed && !opts.isDisposed() && !ctx.isDisposed();
  const isWhipEngineEnabled = (): boolean =>
    opts.isWhipEngineEnabled?.() ?? (opts.isEnabled() && observedFeaturesByCtx.get(ctx)?.whipEngine === true);
  const isWorkBusEnabled = (): boolean =>
    opts.isWorkBusEnabled?.() ?? (opts.isEnabled() && observedFeaturesByCtx.get(ctx)?.workBus === true);

  const recede = createSidebarRecedeController({
    doc,
    schedule: (fn, delay) => ctx.later(fn, delay),
    cancelSchedule: (id) => ctx.cancelTimer(id),
  });

  const render = (): void => {
    if (!alive() || !opts.isEnabled()) return;
    drawer.update({
      snapshot,
      scope,
      recedeEnabled: recede.isEnabled(),
      busyKeys,
      errorText,
      workBus,
      workBusEnabled: isWorkBusEnabled(),
    });
    notifyListeners();
  };

  const client = createFleetClient({
    ctx,
    doc,
    win: opts.win,
    getScope: opts.getScope,
    isDisposed: () => disposed || opts.isDisposed(),
    isEnabled: opts.isEnabled,
    isWhipEngineEnabled,
    isWorkBusEnabled,
    getContextEnvId: () => readContextEnvId(ctx),
    onSnapshot: (nextSnap, nextScope) => {
      if (!alive()) return;
      if (nextSnap || nextScope?.threadId !== scope?.threadId) errorText = "";
      snapshot = nextSnap;
      scope = nextScope;
      recede.update(opts.isEnabled() ? nextSnap : null, nextScope?.threadId ?? "");
      render();
    },
    onWorkBus: (nextBus) => {
      if (!alive()) return;
      workBus = nextBus;
      render();
    },
    onBusyChange: (nextBusy) => {
      busyKeys = nextBusy;
      render();
    },
    onError: (msg) => {
      errorText = msg;
      render();
    },
  });

  const drawer = createNeedsYouDrawer({
    doc,
    getTitleSlot: () => ctx.titleSlot,
    isDark: () => detectDark(ctx, doc),
    onResolveCard: (cardId, action, optionId) => {
      void client.resolveCard(cardId, action, optionId);
    },
    onToggleGlobalPause: (nextPaused) => {
      void client.setMode({ globalPaused: nextPaused });
    },
    onSetThreadMode: (mode) => {
      void client.setThreadMode(mode);
    },
    onToggleRecede: () => {
      recede.setEnabled(!recede.isEnabled());
      render();
    },
    onDismissError: () => {
      errorText = "";
      render();
    },
  });

  const syncScope = (): void => {
    if (!alive()) return;
    if (!opts.isEnabled()) {
      workBus = null;
      drawer.unmount();
      recede.update(null, "");
      client.syncScope();
      notifyListeners();
      return;
    }
    drawer.mount();
    client.syncScope();
    render();
  };

  const refresh = async (): Promise<void> => {
    if (!alive() || !opts.isEnabled()) return;
    await client.refresh();
  };

  const subscribe = (listener: () => void): (() => void) => {
    if (disposed) return () => {};
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  };
  const setMode = (mode: FleetAutopilotMode): Promise<boolean> => {
    if (!alive() || !opts.isEnabled() || !scope || isFleetScopeRemote(scope)) return Promise.resolve(false);
    return client.setThreadMode(mode);
  };
  const toggleGlobalPause = (nextPaused?: boolean): Promise<boolean> => {
    if (!alive() || !opts.isEnabled() || !scope || isFleetScopeRemote(scope)) return Promise.resolve(false);
    return client.setMode({ globalPaused: nextPaused ?? !(snapshot?.globalPaused === true) });
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    listeners.clear();
    for (const off of offList.splice(0)) {
      try { off(); } catch { /* already removed */ }
    }
    client.dispose();
    recede.dispose();
    drawer.dispose();
    observedFeaturesByCtx.delete(ctx);
    snapshot = null;
    workBus = null;
    scope = null;
    busyKeys = new Set();
    errorText = "";
  };

  offList.push(ctx.on("route", syncScope));
  offList.push(ctx.on("context", syncScope));
  offList.push(ctx.on("project-reset", syncScope));
  offList.push(ctx.on("theme", render));
  offList.push(ctx.on("lang", render));
  offList.push(ctx.on("visible", () => {
    if (alive() && opts.isEnabled()) {
      drawer.mount();
      void client.reportWatched(true);
      void client.refresh();
    }
  }));
  offList.push(ctx.on("dispose", dispose));

  syncScope();
  return { syncScope, refresh, getViewState, subscribe, setMode, toggleGlobalPause, dispose };
}
