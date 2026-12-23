// V8 Fleet Attention Tower entry point.
// Mounts the title-slot Needs You badge, docked 4-row decision drawer,
// sidebar receding annotator, and short non-heavy fleet RPC client.

import type { CompanionScopeResult } from "../companion/types";
import type { PluginContext } from "../drawer/types";
import { createFleetClient } from "./fleet-client";
import { isRecord, type FleetScope, type FleetSnapshot } from "./fleet-types";
import { createNeedsYouDrawer } from "./needs-you-drawer";
import { createSidebarRecedeController } from "./sidebar-recede";

export interface MountFleetTowerOptions {
  readonly ctx: PluginContext;
  readonly doc: Document | null;
  readonly win?: EventTarget | null;
  readonly getScope: () => CompanionScopeResult;
  readonly isDisposed: () => boolean;
  readonly isEnabled: () => boolean;
}

export interface FleetTowerHandle {
  readonly syncScope: () => void;
  readonly refresh: () => Promise<void>;
  readonly dispose: () => void;
}

/** Passively taps companion:status to detect features.fleet without adding an extra RPC. */
export function observeFleetStatus(
  ctx: PluginContext,
  onFleetFlag: (enabled: boolean) => void,
): PluginContext {
  const tap = <T>(promise: Promise<T>): Promise<T> =>
    promise.then((res) => {
      if (isRecord(res) && res["ok"] !== false && isRecord(res["features"])) {
        onFleetFlag(res["features"]["fleet"] === true);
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

export function mountFleetTower(opts: MountFleetTowerOptions): FleetTowerHandle {
  const { ctx, doc } = opts;
  let disposed = false;
  let snapshot: FleetSnapshot | null = null;
  let scope: FleetScope | null = null;
  let busyKeys: ReadonlySet<string> = new Set();
  let errorText = "";
  const offList: Array<() => void> = [];

  const alive = (): boolean => !disposed && !opts.isDisposed() && !ctx.isDisposed();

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
    });
  };

  const client = createFleetClient({
    ctx,
    doc,
    win: opts.win,
    getScope: opts.getScope,
    isDisposed: () => disposed || opts.isDisposed(),
    isEnabled: opts.isEnabled,
    onSnapshot: (nextSnap, nextScope) => {
      if (!alive()) return;
      if (nextSnap || nextScope?.threadId !== scope?.threadId) errorText = "";
      snapshot = nextSnap;
      scope = nextScope;
      recede.update(opts.isEnabled() ? nextSnap : null, nextScope?.threadId ?? "");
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
      drawer.unmount();
      recede.update(null, "");
      client.syncScope();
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

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    for (const off of offList.splice(0)) {
      try { off(); } catch { /* already removed */ }
    }
    client.dispose();
    recede.dispose();
    drawer.dispose();
    snapshot = null;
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
  return { syncScope, refresh, dispose };
}
