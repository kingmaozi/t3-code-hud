// Right-docked 4-row boss decision drawer & title-slot Needs You badge.
// Desktop-only; zero role="tab"; strict HTML escaping; independent #t3-fleet-style.

import {
  FLEET_CSS,
  FLEET_STYLE_ID,
  escapeFleetHtml,
  renderFleetCardHtml,
  renderFleetDrawerHtml,
  type FleetDrawerRenderModel,
} from "./drawer-render";
import {
  isFleetScopeRemote,
  type FleetAutopilotMode,
  type FleetCardAction,
} from "./fleet-types";

export {
  FLEET_STYLE_ID,
  escapeFleetHtml,
  renderFleetCardHtml,
  renderFleetDrawerHtml,
  type FleetDrawerRenderModel,
};

const VALID_MODES: ReadonlySet<string> = new Set([
  "off",
  "bounded",
  "red_hunter",
  "blue_solver",
]);

const styleRefCounts = new WeakMap<Document, number>();

function retainFleetStyle(doc: Document): () => void {
  const count = styleRefCounts.get(doc) ?? 0;
  let styleEl = doc.getElementById(FLEET_STYLE_ID);
  if (!styleEl && doc.head && typeof doc.createElement === "function") {
    styleEl = doc.createElement("style");
    styleEl.id = FLEET_STYLE_ID;
    styleEl.textContent = FLEET_CSS;
    doc.head.appendChild(styleEl);
  }
  styleRefCounts.set(doc, count + 1);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const next = Math.max(0, (styleRefCounts.get(doc) ?? 1) - 1);
    styleRefCounts.set(doc, next);
    if (next === 0) {
      const el = doc.getElementById(FLEET_STYLE_ID);
      el?.remove();
    }
  };
}

export interface NeedsYouDrawerDeps {
  readonly doc: Document | null;
  readonly getTitleSlot: () => HTMLElement | null;
  readonly isDark: () => boolean;
  readonly onResolveCard: (cardId: string, action: FleetCardAction, optionId?: string) => void;
  readonly onToggleGlobalPause: (nextPaused: boolean) => void;
  readonly onSetThreadMode?: (mode: FleetAutopilotMode) => void;
  readonly onToggleRecede: () => void;
  readonly onDismissError: () => void;
  readonly onOpenChange?: (open: boolean) => void;
}

export interface NeedsYouDrawerController {
  mount(): void;
  unmount(): void;
  update(state: Omit<FleetDrawerRenderModel, "dark">): void;
  isOpen(): boolean;
  setOpen(next: boolean): void;
  dispose(): void;
}

export function createNeedsYouDrawer(deps: NeedsYouDrawerDeps): NeedsYouDrawerController {
  const { doc } = deps;
  let badgeBtn: HTMLButtonElement | null = null;
  let drawerEl: HTMLElement | null = null;
  let releaseStyle: (() => void) | null = null;
  let mounted = false;
  let open = false;
  let lastState: Omit<FleetDrawerRenderModel, "dark"> = {
    snapshot: null,
    scope: null,
    recedeEnabled: true,
    busyKeys: new Set(),
    errorText: "",
    workBus: null,
    workBusEnabled: false,
  };

  const syncBadge = (): void => {
    if (!badgeBtn) return;
    const snap = lastState.snapshot;
    const openCards = (snap?.cards ?? []).filter((c) => c.status === "open");
    const count = Math.min(snap?.needsYouCount ?? openCards.length, 99);
    const hasP0 = openCards.some((c) => c.priority === 0);
    const paused = snap?.globalPaused === true;
    badgeBtn.classList.toggle("is-calm", count === 0);
    badgeBtn.classList.toggle("is-alert", count > 0);
    badgeBtn.classList.toggle("is-p0", hasP0);
    badgeBtn.classList.toggle("is-paused", paused);
    badgeBtn.setAttribute("aria-expanded", open ? "true" : "false");
    badgeBtn.textContent = count > 0 ? `Needs You ${count}` : paused ? "● 已急停" : "●";
    badgeBtn.setAttribute(
      "aria-label",
      count > 0 ? `打开 Needs You 拍板抽屉（${count} 项待处理）` : "打开 Needs You 拍板抽屉（当前无待办）",
    );
  };

  const renderDrawer = (): void => {
    if (!drawerEl) return;
    const dark = deps.isDark();
    drawerEl.classList.toggle("is-dark", dark);
    drawerEl.hidden = !open;
    if (!open) return;
    drawerEl.innerHTML = renderFleetDrawerHtml({ ...lastState, dark });
  };

  const setOpen = (next: boolean): void => {
    if (open === next) return;
    open = next;
    syncBadge();
    renderDrawer();
    deps.onOpenChange?.(open);
  };

  const onBadgeClick = (event: Event): void => {
    event?.stopPropagation?.();
    setOpen(!open);
  };

  const onDrawerClick = (event: Event): void => {
    const rawTarget: unknown = Reflect.get(event, "target");
    const closestFn = rawTarget && typeof rawTarget === "object" ? Reflect.get(rawTarget, "closest") : undefined;
    const btn = typeof closestFn === "function" ? closestFn.call(rawTarget, "button") : null;
    if (!btn || typeof btn !== "object" || Reflect.get(btn, "disabled") === true) return;
    const getAttr = Reflect.get(btn, "getAttribute");
    if (typeof getAttr !== "function") return;
    const action = String(getAttr.call(btn, "data-fleet-action") || "");
    if (!action) return;
    event?.stopPropagation?.();
    if (action === "close") {
      setOpen(false);
    } else if (action === "pause-all") {
      if (lastState.scope && !isFleetScopeRemote(lastState.scope)) {
        deps.onToggleGlobalPause(!(lastState.snapshot?.globalPaused === true));
      }
    } else if (action === "set-mode") {
      const modeRaw = String(getAttr.call(btn, "data-fleet-mode") || "");
      if (
        VALID_MODES.has(modeRaw) &&
        lastState.scope &&
        !isFleetScopeRemote(lastState.scope) &&
        !(lastState.snapshot?.globalPaused === true)
      ) {
        deps.onSetThreadMode?.(modeRaw as FleetAutopilotMode);
      }
    } else if (action === "toggle-recede") {
      deps.onToggleRecede();
    } else if (action === "dismiss-error") {
      deps.onDismissError();
    } else if (action === "resolve" || action === "defer_digest" || action === "dismiss" || action === "less_noise") {
      const cardId = String(getAttr.call(btn, "data-card-id") || "");
      const optionRaw = getAttr.call(btn, "data-option-id");
      const optionId = typeof optionRaw === "string" && optionRaw ? optionRaw : undefined;
      if (cardId) deps.onResolveCard(cardId, action, optionId);
    }
  };

  const onKeyDown = (event: Event): void => {
    const key = Reflect.get(event, "key");
    if (open && key === "Escape") {
      setOpen(false);
    }
  };

  const mount = (): void => {
    if (!doc || typeof doc.createElement !== "function") return;
    const slot = deps.getTitleSlot();
    if (!mounted) {
      releaseStyle = retainFleetStyle(doc);
      doc.addEventListener?.("keydown", onKeyDown);
      mounted = true;
    }
    if (slot && (!badgeBtn || badgeBtn.parentElement !== slot)) {
      if (!badgeBtn) {
        badgeBtn = doc.createElement("button");
        badgeBtn.className = "t3-fleet-needs-btn is-calm";
        badgeBtn.type = "button";
        badgeBtn.setAttribute("aria-controls", "t3-fleet-drawer");
        badgeBtn.addEventListener("click", onBadgeClick);
      }
      // Append strictly AFTER .t3-comp-title-btn so existing button[0] contracts stay intact.
      slot.appendChild(badgeBtn);
    }
    if (!drawerEl && doc.body) {
      drawerEl = doc.createElement("section");
      drawerEl.id = "t3-fleet-drawer";
      drawerEl.className = "t3-fleet-drawer";
      drawerEl.setAttribute("role", "region");
      drawerEl.setAttribute("aria-label", "Needs You 拍板抽屉");
      drawerEl.hidden = true;
      drawerEl.addEventListener("click", onDrawerClick);
      doc.body.appendChild(drawerEl);
    }
    syncBadge();
    renderDrawer();
  };

  const unmount = (): void => {
    open = false;
    if (badgeBtn) {
      badgeBtn.removeEventListener("click", onBadgeClick);
      badgeBtn.remove();
      badgeBtn = null;
    }
    if (drawerEl) {
      drawerEl.removeEventListener("click", onDrawerClick);
      drawerEl.remove();
      drawerEl = null;
    }
    if (mounted) {
      doc?.removeEventListener?.("keydown", onKeyDown);
      mounted = false;
    }
    releaseStyle?.();
    releaseStyle = null;
  };

  const update = (next: Omit<FleetDrawerRenderModel, "dark">): void => {
    lastState = next;
    syncBadge();
    renderDrawer();
  };

  return { mount, unmount, update, isOpen: () => open, setOpen, dispose: unmount };
}
