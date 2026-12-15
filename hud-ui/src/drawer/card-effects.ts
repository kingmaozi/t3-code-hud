export const HUB_CARD_EFFECT_SELECTOR = ".hub-card,.hub-plug-card,.hub-plug-installed-card,.hub-set-sec,.hub-arc-item";
const EDITING_AREA_SELECTOR = 'input,textarea,select,[contenteditable]:not([contenteditable="false"])';
const MAX_RIPPLES_PER_CARD = 2;
const RIPPLE_FALLBACK_MS = 720;
export interface CardEffectsController { destroy(): void; }

function prefersReducedMotion(): boolean {
  try {
    return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

function toElement(target: EventTarget | null): HTMLElement | null {
  if (!target || typeof target !== "object") return null;
  const node = target as { nodeType?: number; parentElement?: HTMLElement | null };
  if (node.nodeType === 1) return target as HTMLElement;
  return node.parentElement?.nodeType === 1 ? node.parentElement : null;
}

function closestCard(target: EventTarget | null, selector: string): HTMLElement | null {
  const el = toElement(target);
  return el && typeof el.closest === "function" ? (el.closest(selector) as HTMLElement | null) : null;
}

function isInsideEditingArea(target: EventTarget | null): boolean {
  const el = toElement(target);
  return Boolean(el && typeof el.closest === "function" && el.closest(EDITING_AREA_SELECTOR));
}

export function createCardEffects(
  targets: ReadonlyArray<HTMLElement | null | undefined>,
  selector: string = HUB_CARD_EFFECT_SELECTOR,
): CardEffectsController {
  const uniqueTargets: HTMLElement[] = [];
  for (const t of targets) {
    if (t && typeof t.addEventListener === "function" && !uniqueTargets.includes(t)) uniqueTargets.push(t);
  }
  let disposed = false;
  let rafId = 0;
  let activeCard: HTMLElement | null = null;
  let pendingMove: { card: HTMLElement; clientX: number; clientY: number } | null = null;
  const handledEvents = new WeakSet<Event>();
  const cardRipples = new WeakMap<HTMLElement, HTMLElement[]>();
  const liveRipples = new Set<HTMLElement>();
  const rippleTimers = new Map<HTMLElement, ReturnType<typeof setTimeout>>();
  const disposers: Array<() => void> = [];

  function clearActiveCard(): void {
    pendingMove = null;
    if (activeCard) {
      activeCard.classList.remove("is-pointer-active");
      activeCard = null;
    }
  }

  function removeRipple(ripple: HTMLElement, card: HTMLElement): void {
    const timer = rippleTimers.get(ripple);
    if (timer !== undefined) {
      clearTimeout(timer);
      rippleTimers.delete(ripple);
    }
    liveRipples.delete(ripple);
    const list = cardRipples.get(card);
    const idx = list ? list.indexOf(ripple) : -1;
    if (list && idx >= 0) list.splice(idx, 1);
    if (typeof ripple.remove === "function") ripple.remove();
  }

  function flushPointerMove(): void {
    rafId = 0;
    const move = pendingMove;
    pendingMove = null;
    if (disposed || !move || prefersReducedMotion()) return;
    const { card, clientX, clientY } = move;
    if (!card.isConnected || typeof card.getBoundingClientRect !== "function") return;
    const rect = card.getBoundingClientRect();
    card.style.setProperty("--hub-mx", `${(clientX - rect.left).toFixed(1)}px`);
    card.style.setProperty("--hub-my", `${(clientY - rect.top).toFixed(1)}px`);
    card.classList.add("is-pointer-active");
  }

  function onPointerMove(event: Event): void {
    if (disposed || handledEvents.has(event)) return;
    handledEvents.add(event);
    if (prefersReducedMotion()) { clearActiveCard(); return; }
    const pe = event as PointerEvent;
    const card = closestCard(pe.target, selector);
    if (card !== activeCard) {
      if (activeCard) activeCard.classList.remove("is-pointer-active");
      activeCard = card;
    }
    if (!card) { pendingMove = null; return; }
    pendingMove = { card, clientX: pe.clientX, clientY: pe.clientY };
    if (!rafId && typeof requestAnimationFrame === "function") rafId = requestAnimationFrame(flushPointerMove);
  }

  function onPointerOut(event: Event): void {
    if (disposed || handledEvents.has(event) || !activeCard) return;
    handledEvents.add(event);
    const rel = (event as PointerEvent).relatedTarget as Node | null;
    if (!rel || !activeCard.contains(rel)) clearActiveCard();
  }

  function onPointerLeaveOrCancel(event: Event): void {
    if (disposed || handledEvents.has(event)) return;
    handledEvents.add(event);
    clearActiveCard();
  }

  function onPointerDown(event: Event): void {
    if (disposed || handledEvents.has(event)) return;
    handledEvents.add(event);
    if (prefersReducedMotion()) return;
    const pe = event as PointerEvent;
    if (pe.isPrimary === false) return;
    if (pe.pointerType === "mouse" && pe.button !== 0) return;
    if (typeof pe.button === "number" && pe.button > 0) return;
    if (isInsideEditingArea(pe.target)) return;
    const card = closestCard(pe.target, selector);
    if (!card || typeof card.getBoundingClientRect !== "function") return;
    if (typeof document === "undefined" || typeof document.createElement !== "function") return;
    let list = cardRipples.get(card);
    if (!list) { list = []; cardRipples.set(card, list); }
    while (list.length >= MAX_RIPPLES_PER_CARD) {
      const oldest = list[0];
      if (!oldest) break;
      removeRipple(oldest, card);
    }
    const rect = card.getBoundingClientRect();
    const size = Math.min(Math.max(rect.width, rect.height, 96) * 1.35, 420);
    const ripple = document.createElement("span");
    ripple.className = "hub-card-ripple";
    ripple.setAttribute("aria-hidden", "true");
    ripple.style.setProperty("--hub-rx", `${(pe.clientX - rect.left).toFixed(1)}px`);
    ripple.style.setProperty("--hub-ry", `${(pe.clientY - rect.top).toFixed(1)}px`);
    ripple.style.setProperty("--hub-rsize", `${size.toFixed(1)}px`);
    list.push(ripple);
    liveRipples.add(ripple);
    card.appendChild(ripple);
    const cleanup = (): void => removeRipple(ripple, card);
    ripple.addEventListener("animationend", cleanup, { once: true });
    rippleTimers.set(ripple, setTimeout(cleanup, RIPPLE_FALLBACK_MS));
  }

  for (const target of uniqueTargets) {
    const bind = (type: string, fn: EventListener): void => {
      target.addEventListener(type, fn, { passive: true });
      disposers.push(() => target.removeEventListener(type, fn));
    };
    bind("pointermove", onPointerMove);
    bind("pointerout", onPointerOut);
    bind("pointerleave", onPointerLeaveOrCancel);
    bind("pointercancel", onPointerLeaveOrCancel);
    bind("pointerdown", onPointerDown);
  }

  return {
    destroy(): void {
      if (disposed) return;
      disposed = true;
      if (rafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(rafId);
      rafId = 0;
      clearActiveCard();
      for (const timer of rippleTimers.values()) clearTimeout(timer);
      rippleTimers.clear();
      for (const ripple of liveRipples) if (typeof ripple.remove === "function") ripple.remove();
      liveRipples.clear();
      for (const dispose of disposers.splice(0)) {
        try { dispose(); } catch { /* ignore */ }
      }
    },
  };
}
