// Sidebar receding annotator for V8 Fleet Attention Tower.
// Strictly read-only DOM/fiber inspection; never mutates React state.

import {
  isRecord,
  priorityToAlertLevel,
  type FleetAlertLevel,
  type FleetSnapshot,
} from "./fleet-types";

export const FLEET_RECEDE_STORAGE_KEY = "t3-fleet-recede-v1";
export const FLEET_RECEDE_CLASS = "t3-fleet-recede";
export const FLEET_ALERT_ATTR = "data-t3-fleet-alert";

const SIDEBAR_CONTAINERS = 'aside, nav, [data-sidebar], [data-slot="sidebar"]';
const ROW_CANDIDATES = 'a, button, li, [role="listitem"], [data-thread-id], [data-testid]';
const NON_THREAD_SEGMENTS: ReadonlySet<string> = new Set([
  "settings",
  "preferences",
  "projects",
  "project",
  "workspaces",
  "workspace",
  "login",
  "auth",
  "onboarding",
  "usage",
  "pair",
  "new",
  "draft",
]);

export function readFleetRecedePref(): boolean {
  try {
    const raw = globalThis.localStorage?.getItem(FLEET_RECEDE_STORAGE_KEY);
    if (raw === "0" || raw === "false") return false;
    return true;
  } catch {
    return true;
  }
}

export function writeFleetRecedePref(enabled: boolean): void {
  try {
    globalThis.localStorage?.setItem(FLEET_RECEDE_STORAGE_KEY, enabled ? "1" : "0");
  } catch {
    /* ignore unavailable storage */
  }
}

function threadIdFromHref(href: string): string {
  const trimmed = href.trim();
  if (!trimmed) return "";
  const qMatch = trimmed.match(/[?&]threadId=([^&#]+)/);
  if (qMatch && qMatch[1]) {
    try { return decodeURIComponent(qMatch[1]).trim(); } catch { return qMatch[1].trim(); }
  }
  const pathPart = trimmed.replace(/^[a-z][a-z0-9+.-]*:\/\/[^/?#]*/i, "").split(/[?#]/, 1)[0] ?? "";
  const segs = pathPart.split("/").filter(Boolean);
  if (segs.length < 2) return "";
  const head = (segs[0] ?? "").toLowerCase();
  if (NON_THREAD_SEGMENTS.has(head)) return "";
  const last = segs[segs.length - 1] ?? "";
  if (!last || NON_THREAD_SEGMENTS.has(last.toLowerCase())) return "";
  try { return decodeURIComponent(last).trim(); } catch { return last.trim(); }
}

function threadIdFromFiberProps(el: Element, knownIds: ReadonlySet<string>): string {
  let keys: string[];
  try {
    keys = Object.keys(el);
  } catch {
    return "";
  }
  const propKey = keys.find((k) => k.startsWith("__reactProps$"));
  if (propKey) {
    const props = Reflect.get(el, propKey);
    if (isRecord(props)) {
      const direct = readThreadIdFromPropsObj(props, knownIds);
      if (direct) return direct;
    }
  }
  const fiberKey = keys.find((k) => k.startsWith("__reactFiber$"));
  if (!fiberKey) return "";
  const fiberRoot = Reflect.get(el, fiberKey);
  if (!isRecord(fiberRoot)) return "";
  let cur: Record<string, unknown> | null = fiberRoot;
  for (let depth = 0; cur && depth < 6; depth += 1) {
    const mp = cur["memoizedProps"];
    if (isRecord(mp)) {
      const hit = readThreadIdFromPropsObj(mp, knownIds);
      if (hit) return hit;
    }
    const parent: unknown = cur["return"];
    cur = isRecord(parent) ? parent : null;
  }
  return "";
}

function readThreadIdFromPropsObj(props: Record<string, unknown>, knownIds: ReadonlySet<string>): string {
  const candidates: unknown[] = [
    props["threadId"],
    isRecord(props["thread"]) ? props["thread"]["id"] : undefined,
    isRecord(props["params"]) ? props["params"]["threadId"] : undefined,
    isRecord(props["item"]) ? props["item"]["threadId"] : undefined,
  ];
  for (const val of candidates) {
    if (typeof val === "string") {
      const tid = val.trim();
      if (tid && knownIds.has(tid)) return tid;
    }
  }
  return "";
}

function extractRowThreadId(el: Element, knownIds: ReadonlySet<string>): string {
  const attr = el.getAttribute?.("data-thread-id")?.trim() ?? "";
  if (attr && knownIds.has(attr)) return attr;
  const href = el.getAttribute?.("href")?.trim() ?? "";
  if (href) {
    const parsed = threadIdFromHref(href);
    if (parsed && knownIds.has(parsed)) return parsed;
  }
  return threadIdFromFiberProps(el, knownIds);
}

export interface SidebarRecedeDeps {
  readonly doc: Document | null;
  readonly schedule: (fn: () => void, delayMs: number) => ReturnType<typeof setTimeout>;
  readonly cancelSchedule: (id: ReturnType<typeof setTimeout>) => void;
  readonly initialEnabled?: boolean;
}

export interface SidebarRecedeController {
  isEnabled(): boolean;
  setEnabled(enabled: boolean): void;
  update(snapshot: FleetSnapshot | null, currentThreadId: string): void;
  applyNow(): void;
  dispose(): void;
}

function alertRank(level: FleetAlertLevel): number {
  return level === "p0" ? 0 : level === "p1" ? 1 : 2;
}

export function createSidebarRecedeController(deps: SidebarRecedeDeps): SidebarRecedeController {
  const { doc } = deps;
  let enabled = deps.initialEnabled ?? readFleetRecedePref();
  let disposed = false;
  let snapshot: FleetSnapshot | null = null;
  let currentThreadId = "";
  let observer: MutationObserver | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const recededEls = new Set<Element>();
  const alertEls = new Set<Element>();

  const clearTimer = (): void => {
    if (timer !== null) {
      deps.cancelSchedule(timer);
      timer = null;
    }
  };

  const clearMarks = (): void => {
    for (const el of recededEls) {
      el.classList?.remove(FLEET_RECEDE_CLASS);
    }
    recededEls.clear();
    for (const el of alertEls) {
      el.removeAttribute?.(FLEET_ALERT_ATTR);
    }
    alertEls.clear();
    if (!doc || typeof doc.querySelectorAll !== "function") return;
    for (const el of doc.querySelectorAll(`[${FLEET_ALERT_ATTR}]`)) {
      el.removeAttribute?.(FLEET_ALERT_ATTR);
    }
    for (const el of doc.querySelectorAll(`.${FLEET_RECEDE_CLASS}`)) {
      el.classList?.remove(FLEET_RECEDE_CLASS);
    }
  };

  const applyNow = (): void => {
    if (disposed || !doc || typeof doc.querySelectorAll !== "function") return;
    if (!enabled || !snapshot) {
      clearMarks();
      return;
    }
    const alertByThread = new Map<string, FleetAlertLevel>();
    const knownIds = new Set<string>();
    const stateByThread = new Map<string, string>();
    for (const row of snapshot.threads) {
      knownIds.add(row.threadId);
      stateByThread.set(row.threadId, row.fleetState);
    }
    for (const card of snapshot.cards) {
      if (card.status !== "open") continue;
      knownIds.add(card.threadId);
      const next = priorityToAlertLevel(card.priority);
      const prev = alertByThread.get(card.threadId);
      if (!prev || alertRank(next) < alertRank(prev)) {
        alertByThread.set(card.threadId, next);
      }
    }
    if (!knownIds.size) {
      clearMarks();
      return;
    }

    const nextReceded = new Set<Element>();
    const nextAlert = new Set<Element>();
    const containers = doc.querySelectorAll(SIDEBAR_CONTAINERS);
    for (const container of containers) {
      const rows = container.querySelectorAll(ROW_CANDIDATES);
      for (const row of rows) {
        const tid = extractRowThreadId(row, knownIds);
        if (!tid) continue;
        const alert = alertByThread.get(tid);
        const quiet = stateByThread.get(tid) === "quiet";
        if (alert) {
          row.setAttribute?.(FLEET_ALERT_ATTR, alert);
          nextAlert.add(row);
        } else if (tid !== currentThreadId && quiet) {
          row.classList?.add(FLEET_RECEDE_CLASS);
          nextReceded.add(row);
        }
      }
    }

    for (const prev of recededEls) {
      if (!nextReceded.has(prev)) prev.classList?.remove(FLEET_RECEDE_CLASS);
    }
    for (const prev of alertEls) {
      if (!nextAlert.has(prev)) prev.removeAttribute?.(FLEET_ALERT_ATTR);
    }
    recededEls.clear();
    for (const el of nextReceded) recededEls.add(el);
    alertEls.clear();
    for (const el of nextAlert) alertEls.add(el);
  };

  const scheduleApply = (): void => {
    if (disposed || !enabled || !snapshot) return;
    clearTimer();
    timer = deps.schedule(() => {
      timer = null;
      applyNow();
    }, 120);
  };

  const syncObserver = (): void => {
    if (!doc?.body || typeof MutationObserver !== "function") return;
    if (enabled && !disposed && snapshot) {
      if (!observer) {
        observer = new MutationObserver(() => scheduleApply());
        // Observe structural list updates only; never attributes, avoiding feedback loops.
        observer.observe(doc.body, { childList: true, subtree: true });
      }
    } else if (observer) {
      observer.disconnect();
      observer = null;
    }
  };

  const update = (nextSnapshot: FleetSnapshot | null, nextThreadId: string): void => {
    snapshot = nextSnapshot;
    currentThreadId = nextThreadId;
    syncObserver();
    applyNow();
  };

  const setEnabled = (next: boolean): void => {
    enabled = Boolean(next);
    writeFleetRecedePref(enabled);
    clearTimer();
    syncObserver();
    applyNow();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clearTimer();
    if (observer) {
      observer.disconnect();
      observer = null;
    }
    clearMarks();
    snapshot = null;
    currentThreadId = "";
  };

  return {
    isEnabled: () => enabled,
    setEnabled,
    update,
    applyNow,
    dispose,
  };
}
