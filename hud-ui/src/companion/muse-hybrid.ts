import type { MascotVisualState } from "./mascot-anchor";
import bodyHappyUrl from "../../../plugins/t3-hub-companion/assets/hybrid/bodyHappy.webp";
import bodyBlankUrl from "../../../plugins/t3-hub-companion/assets/hybrid/bodyBlank.webp";
import bodyCheckingUrl from "../../../plugins/t3-hub-companion/assets/hybrid/bodyChecking.webp";
import bodyWarnUrl from "../../../plugins/t3-hub-companion/assets/hybrid/bodyWarn.webp";
import fullCompleteUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullComplete.webp";
import pawLUrl from "../../../plugins/t3-hub-companion/assets/hybrid/pawL.webp";
import pawRUrl from "../../../plugins/t3-hub-companion/assets/hybrid/pawR.webp";
import fullStandUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullStand.webp";
import fullCheerUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullCheer.webp";
import fullNapUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullNap.webp";
import fullBackUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullBack.webp";
import fullSideUrl from "../../../plugins/t3-hub-companion/assets/hybrid/fullSide.webp";

export const HYBRID_ASSETS = {
  bodyHappy: bodyHappyUrl, bodyBlank: bodyBlankUrl, bodyChecking: bodyCheckingUrl,
  bodyWarn: bodyWarnUrl, fullComplete: fullCompleteUrl, pawL: pawLUrl, pawR: pawRUrl,
  fullStand: fullStandUrl, fullCheer: fullCheerUrl, fullNap: fullNapUrl, fullBack: fullBackUrl,
  fullSide: fullSideUrl,
} as const;

const IDLE_ACTS = [
  ["wave", 2400], ["stand", 2800], ["wiggle", 3200],
  ["hop", 2400], ["cheer", 2600], ["stroll", 3200],
] as const;
type IdleActName = (typeof IDLE_ACTS)[number][0];

export type HybridVisualState = "idle" | "checking" | "warn" | "waiting" | "complete" | "typing" | "sleep" | "poke" | "peekaboo";
type BaseHybridState = "idle" | "checking" | "warn" | "waiting" | "complete";
type TimerHandle = ReturnType<typeof setTimeout>;

export function mapMascotStateToHybrid(state: MascotVisualState): BaseHybridState {
  switch (state) {
    case "idle": case "rewrite": return "idle";
    case "checking": case "running": case "verifying": return "checking";
    case "missing_items": case "blocked": case "insufficient_evidence": return "warn";
    case "waiting_user": return "waiting";
    case "complete": return "complete";
  }
}

export interface MascotHybridController {
  readonly root: HTMLElement;
  setBaseState(state: MascotVisualState): void;
  setLively(lively: boolean): void;
  setSuspended(suspended: boolean): void;
  notePoke(): void;
  attachInputTarget(target: Element | null): void;
  syncVisibility(): void;
  dispose(): void;
}

const FACE_SVG_MARKUP = `<svg class="t3-comp-hybrid-face-svg" viewBox="0 0 204 164" aria-hidden="true" focusable="false"><defs><filter id="t3-comp-hybrid-soft3d" x="-20%" y="-20%" width="140%" height="140%"><feDropShadow dx="0" dy="1.4" stdDeviation="1.1" flood-color="#4e1b16" flood-opacity="0.22"/></filter></defs><g class="t3-comp-f-blush" filter="url(#t3-comp-hybrid-soft3d)"><ellipse cx="67" cy="80" rx="13" ry="8.5" fill="#fb7185" opacity="0.26"/><ellipse cx="137" cy="80" rx="13" ry="8.5" fill="#fb7185" opacity="0.26"/></g><g class="t3-comp-f-open-eyes" filter="url(#t3-comp-hybrid-soft3d)"><g class="t3-comp-gaze-pupils"><g class="t3-comp-blink-lid"><ellipse cx="76" cy="70" rx="5.5" ry="6.1" fill="#23140e"/><circle cx="74.1" cy="67.8" r="1.85" fill="#fff" opacity="0.96"/><circle cx="77.7" cy="72" r="0.85" fill="#fff" opacity="0.72"/><ellipse cx="128" cy="70" rx="5.5" ry="6.1" fill="#23140e"/><circle cx="126.1" cy="67.8" r="1.85" fill="#fff" opacity="0.96"/><circle cx="129.7" cy="72" r="0.85" fill="#fff" opacity="0.72"/></g></g></g><g class="t3-comp-f-sleep-eyes" filter="url(#t3-comp-hybrid-soft3d)" fill="none" stroke="#2c1a12" stroke-width="3" stroke-linecap="round"><path d="M68 71 Q76 76.5 84 71"/><path d="M120 71 Q128 76.5 136 71"/></g><g class="t3-comp-f-poke-eyes" filter="url(#t3-comp-hybrid-soft3d)" fill="none" stroke="#2c1a12" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M69 65 L81 70 L69 75"/><path d="M135 65 L123 70 L135 75"/></g><g class="t3-comp-f-mouth-smile" filter="url(#t3-comp-hybrid-soft3d)" fill="none" stroke="#2c1a12" stroke-width="2.7" stroke-linecap="round"><path d="M96 80 Q102 85.2 108 80"/></g><g class="t3-comp-f-mouth-dot" filter="url(#t3-comp-hybrid-soft3d)"><ellipse cx="102" cy="81.5" rx="2.7" ry="3.2" fill="#4e1b16"/></g><g class="t3-comp-f-mouth-w" filter="url(#t3-comp-hybrid-soft3d)" fill="none" stroke="#2c1a12" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M94.5 80 Q98.2 84.5 102 80 Q105.8 84.5 109.5 80"/></g></svg>`;
const FX_SVGS_MARKUP = `<svg class="t3-comp-fx-zzz" viewBox="0 0 34 34" aria-hidden="true" focusable="false"><text class="t3-comp-z1" x="4" y="28" font-size="10" font-weight="700" fill="#64748b" font-family="system-ui,sans-serif">z</text><text class="t3-comp-z2" x="12" y="19" font-size="13" font-weight="700" fill="#64748b" font-family="system-ui,sans-serif">Z</text><text class="t3-comp-z3" x="22" y="11" font-size="9" font-weight="700" fill="#94a3b8" font-family="system-ui,sans-serif">z</text></svg><svg class="t3-comp-fx-heart" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M12 20.5s-7.5-4.7-9.2-9.1C1.4 7.8 3.7 4.5 7.2 4.5c2 0 3.7 1.1 4.8 2.8 1.1-1.7 2.8-2.8 4.8-2.8 3.5 0 5.8 3.3 4.4 6.9-1.7 4.4-9.2 9.1-9.2 9.1z" fill="#fb7185"/></svg><svg class="t3-comp-fx-star" viewBox="0 0 60 36" aria-hidden="true" focusable="false"><path class="t3-comp-s1" d="M12 4 L14.2 10.8 L21 13 L14.2 15.2 L12 22 L9.8 15.2 L3 13 L9.8 10.8 Z" fill="#f5c451"/><path class="t3-comp-s2" d="M47 2 L48.8 7.5 L54.3 9.3 L48.8 11.1 L47 16.6 L45.2 11.1 L39.7 9.3 L45.2 7.5 Z" fill="#fde68a"/></svg>`;
const M25_STAGE_MARKUP = `<div class="t3-comp-m25-track"><div class="t3-comp-m25-ground"></div><div class="t3-comp-m25-persp"><div class="t3-comp-m25-actor"><svg class="t3-comp-m25-svg" viewBox="0 0 100 100" aria-hidden="true" focusable="false"><defs><image id="t3m25-stand" href="${fullStandUrl}" x="0" y="0" width="100" height="100"/><image id="t3m25-side" href="${fullSideUrl}" x="0" y="0" width="100" height="100"/><clipPath id="t3m-al"><path d="M 0,36 L 29,38 L 27,59 L 16,69 L 0,68 Z"/></clipPath><clipPath id="t3m-ar"><path d="M 71,38 L 100,36 L 100,68 L 84,69 L 73,59 Z"/></clipPath><clipPath id="t3m-ll"><path d="M 24,75 L 50,75 L 50,100 L 24,100 Z"/></clipPath><clipPath id="t3m-lr"><path d="M 50,75 L 76,75 L 76,100 L 50,100 Z"/></clipPath><clipPath id="t3m-torso"><path d="M 22,0 L 78,0 L 75,39 L 74.5,52 L 77,64 L 74,77 Q 50,84 26,77 L 23,64 L 25.5,52 L 25,39 Z"/></clipPath></defs><g class="t3-comp-m25-pose t3-comp-m25-pose-peek"><g class="t3-comp-m25-pk-body"><image href="${bodyHappyUrl}" x="14" y="37" width="72" height="60" preserveAspectRatio="xMidYMax meet"/></g><g class="t3-comp-m25-pk-pl"><image href="${pawLUrl}" x="20" y="79" width="27" height="22"/></g><g class="t3-comp-m25-pk-pr"><image href="${pawRUrl}" x="53" y="79" width="27" height="22"/></g></g><g class="t3-comp-m25-pose t3-comp-m25-pose-stand"><g class="t3-comp-m25-al"><use href="#t3m25-stand" clip-path="url(#t3m-al)"/></g><g class="t3-comp-m25-ar"><use href="#t3m25-stand" clip-path="url(#t3m-ar)"/></g><g class="t3-comp-m25-ll"><use href="#t3m25-stand" clip-path="url(#t3m-ll)"/></g><g class="t3-comp-m25-lr"><use href="#t3m25-stand" clip-path="url(#t3m-lr)"/></g><g class="t3-comp-m25-torso"><use href="#t3m25-stand" clip-path="url(#t3m-torso)"/></g></g><g class="t3-comp-m25-pose t3-comp-m25-pose-side-r"><use href="#t3m25-side"/></g><g class="t3-comp-m25-pose t3-comp-m25-pose-side-l"><g transform="translate(100 0) scale(-1 1)"><use href="#t3m25-side"/></g></g><image class="t3-comp-m25-pose t3-comp-m25-pose-back" href="${fullBackUrl}" x="0" y="0" width="100" height="100"/><image class="t3-comp-m25-pose t3-comp-m25-pose-cheer" href="${fullCheerUrl}" x="0" y="0" width="100" height="100"/><image class="t3-comp-m25-pose t3-comp-m25-pose-nap" href="${fullNapUrl}" x="0" y="0" width="100" height="100"/></svg></div></div></div>`;

function unrefTimer(t: TimerHandle): TimerHandle {
  if (t && typeof t === "object" && "unref" in t && typeof (t as { unref?: () => void }).unref === "function") (t as { unref: () => void }).unref();
  return t;
}
function setStaticSvg(el: HTMLElement, markup: string): void { el.innerHTML = markup; }
function makeImg(doc: Document, className: string, src: string): HTMLImageElement {
  const img = doc.createElement("img");
  img.className = className; img.setAttribute("src", src); img.setAttribute("alt", ""); img.setAttribute("draggable", "false");
  return img;
}
function isGazeBlinkState(eff: HybridVisualState): boolean { return eff === "typing" || eff === "waiting" || eff === "peekaboo"; }

export function createMascotHybrid(doc: Document, opts?: { livelyMotion?: boolean; isVisible?: () => boolean }): MascotHybridController {
  const view = doc.defaultView ?? (typeof window !== "undefined" ? window : null);
  const isReduced = (): boolean => {
    try { return Boolean(view?.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches); } catch { return false; }
  };

  let base: BaseHybridState = "idle";
  let lively = opts?.livelyMotion !== false, suspended = false, disposed = false, runtimeAttached = false;
  let typing = false, poke = false, peek = false, sleep = false, streak = 0;
  let typingTimer: TimerHandle | null = null, pokeTimer: TimerHandle | null = null, peekTimer: TimerHandle | null = null;
  let streakTimer: TimerHandle | null = null, sleepTimer: TimerHandle | null = null;
  let idleActTimer: TimerHandle | null = null, idleActEndTimer: TimerHandle | null = null;
  let idleAct: IdleActName | null = null, lastIdleAct: IdleActName | null = null, idleActBag: (readonly [IdleActName, number])[] = [];
  let blinkTimer: TimerHandle | null = null, blinkOffTimer: TimerHandle | null = null, blinkDoubleTimer: TimerHandle | null = null;
  let gazeRaf = 0, pendingClientX = 0, pendingClientY = 0, lastGazeX = 999, lastGazeY = 999;
  let inputTarget: Element | null = null;

  const root = doc.createElement("div");
  root.className = "t3-comp-hybrid is-m25";
  const shadow = doc.createElement("div");
  shadow.className = "t3-comp-perch-shadow";
  root.appendChild(shadow);

  const upperStage = doc.createElement("div");
  upperStage.className = "t3-comp-upper-stage";
  const bodyMover = doc.createElement("div");
  bodyMover.className = "t3-comp-body-mover";
  bodyMover.appendChild(makeImg(doc, "t3-comp-body-img is-happy", bodyHappyUrl));
  bodyMover.appendChild(makeImg(doc, "t3-comp-body-img is-blank", bodyBlankUrl));
  bodyMover.appendChild(makeImg(doc, "t3-comp-body-img is-checking", bodyCheckingUrl));
  bodyMover.appendChild(makeImg(doc, "t3-comp-body-img is-warn", bodyWarnUrl));

  const faceLayer = doc.createElement("div");
  faceLayer.className = "t3-comp-face-layer";
  setStaticSvg(faceLayer, FACE_SVG_MARKUP);
  bodyMover.appendChild(faceLayer);
  upperStage.appendChild(bodyMover);
  root.appendChild(upperStage);
  root.appendChild(makeImg(doc, "t3-comp-full-complete", fullCompleteUrl));
  root.appendChild(makeImg(doc, "t3-comp-fg-paw t3-comp-paw-l", pawLUrl));
  root.appendChild(makeImg(doc, "t3-comp-fg-paw t3-comp-paw-r", pawRUrl));

  const m25Stage = doc.createElement("div");
  m25Stage.className = "t3-comp-m25-stage";
  setStaticSvg(m25Stage, M25_STAGE_MARKUP);
  root.appendChild(m25Stage);

  const fxLayer = doc.createElement("div");
  fxLayer.className = "t3-comp-fx-layer";
  setStaticSvg(fxLayer, FX_SVGS_MARKUP);
  root.appendChild(fxLayer);

  const badgeEl = doc.createElement("span");
  badgeEl.className = "t3-comp-mascot-badge";
  badgeEl.setAttribute("aria-hidden", "true");
  badgeEl.hidden = true;
  root.appendChild(badgeEl);

  let pupils: HTMLElement | SVGElement | null = null;
  try { pupils = root.querySelector?.(".t3-comp-gaze-pupils") as HTMLElement | SVGElement | null; } catch { pupils = null; }

  const effectiveState = (): HybridVisualState => (peek ? "peekaboo" : poke ? "poke" : typing ? "typing" : sleep ? "sleep" : base);
  const canAnimate = (): boolean => !disposed && lively && !suspended && !isReduced() && opts?.isVisible?.() !== false && !doc.hidden;
  const clearTimer = (ref: TimerHandle | null): null => { if (ref) clearTimeout(ref); return null; };

  const applyGaze = (dx: number, dy: number): void => {
    const eff = effectiveState();
    let tx = dx, ty = dy;
    if (eff === "typing") { tx = -1.6 + dx * 0.32; ty = 2.6 + dy * 0.18; }
    else if (eff === "waiting") { tx = -1.2 + dx * 0.55; ty = -0.5 + dy * 0.45; }
    else if (eff === "peekaboo") { tx = dx * 0.65; ty = -1.2 + dy * 0.35; }
    tx = Math.max(-3.6, Math.min(3.6, tx));
    ty = Math.max(-2.8, Math.min(3.2, ty));
    if (Math.abs(tx - lastGazeX) < 0.2 && Math.abs(ty - lastGazeY) < 0.2) return;
    lastGazeX = tx; lastGazeY = ty;
    if (pupils) pupils.style.transform = `translate3d(${tx.toFixed(2)}px, ${ty.toFixed(2)}px, 0)`;
  };

  const applyState = (): void => {
    if (disposed) return;
    root.dataset.hybridState = effectiveState();
    if (base === "warn") { badgeEl.textContent = "!"; badgeEl.className = "t3-comp-mascot-badge"; badgeEl.hidden = false; }
    else if (base === "waiting") { badgeEl.textContent = "?"; badgeEl.className = "t3-comp-mascot-badge is-ask"; badgeEl.hidden = false; }
    else { badgeEl.textContent = ""; badgeEl.className = "t3-comp-mascot-badge"; badgeEl.hidden = true; }
    lastGazeX = 999; lastGazeY = 999;
    applyGaze(0, 0);
  };

  const stopBlink = (): void => {
    blinkTimer = clearTimer(blinkTimer); blinkOffTimer = clearTimer(blinkOffTimer); blinkDoubleTimer = clearTimer(blinkDoubleTimer);
    root.classList.remove("t3-comp-blinking");
  };

  const stopIdleAct = (): void => {
    idleActTimer = clearTimer(idleActTimer);
    idleActEndTimer = clearTimer(idleActEndTimer);
    idleAct = null;
    if (root.dataset) delete root.dataset.idleAct;
  };

  const pickIdleAct = (): readonly [IdleActName, number] => {
    if (idleActBag.length === 0) {
      idleActBag = IDLE_ACTS.slice();
      for (let i = idleActBag.length - 1; i > 0; i -= 1) {
        const j = Math.floor(Math.random() * (i + 1));
        const tmp = idleActBag[i]!; idleActBag[i] = idleActBag[j]!; idleActBag[j] = tmp;
      }
      if (lastIdleAct && idleActBag[0]![0] === lastIdleAct) {
        const lastIdx = idleActBag.length - 1;
        const tmp = idleActBag[0]!; idleActBag[0] = idleActBag[lastIdx]!; idleActBag[lastIdx] = tmp;
      }
    }
    const chosen = idleActBag.shift()!;
    lastIdleAct = chosen[0];
    return chosen;
  };

  const scheduleIdleAct = (): void => {
    if (idleActTimer || idleAct || base !== "idle" || !canAnimate() || typing || poke || peek || sleep) return;
    const delay = 9000 + Math.floor(Math.random() * 4001);
    idleActTimer = unrefTimer(setTimeout(() => {
      idleActTimer = null;
      if (disposed || suspended || base !== "idle" || !canAnimate() || typing || poke || peek || sleep) return;
      const [act, dur] = pickIdleAct();
      idleAct = act;
      root.dataset.idleAct = act;
      idleActEndTimer = clearTimer(idleActEndTimer);
      idleActEndTimer = unrefTimer(setTimeout(() => {
        idleActEndTimer = null;
        if (disposed || suspended) return;
        idleAct = null;
        if (root.dataset) delete root.dataset.idleAct;
        scheduleIdleAct();
      }, dur));
    }, delay));
  };

  const cancelAllTimers = (): void => {
    typingTimer = clearTimer(typingTimer); pokeTimer = clearTimer(pokeTimer); peekTimer = clearTimer(peekTimer);
    streakTimer = clearTimer(streakTimer); sleepTimer = clearTimer(sleepTimer);
    stopIdleAct();
    stopBlink();
    if (gazeRaf && typeof cancelAnimationFrame === "function") cancelAnimationFrame(gazeRaf);
    gazeRaf = 0;
  };

  const clearTransient = (): void => { typing = false; poke = false; peek = false; sleep = false; streak = 0; };

  const scheduleBlink = (): void => {
    if (!canAnimate()) return;
    blinkTimer = clearTimer(blinkTimer);
    blinkTimer = unrefTimer(setTimeout(() => {
      blinkTimer = null;
      if (disposed || suspended) return;
      if (lively && !doc.hidden && !isReduced() && isGazeBlinkState(effectiveState())) {
        root.classList.add("t3-comp-blinking");
        blinkOffTimer = clearTimer(blinkOffTimer);
        blinkOffTimer = unrefTimer(setTimeout(() => {
          blinkOffTimer = null;
          if (disposed) return;
          root.classList.remove("t3-comp-blinking");
          if (canAnimate() && isGazeBlinkState(effectiveState()) && Math.random() < 0.25) {
            blinkDoubleTimer = clearTimer(blinkDoubleTimer);
            blinkDoubleTimer = unrefTimer(setTimeout(() => {
              blinkDoubleTimer = null;
              if (!canAnimate() || !isGazeBlinkState(effectiveState())) return;
              root.classList.add("t3-comp-blinking");
              blinkOffTimer = unrefTimer(setTimeout(() => { blinkOffTimer = null; if (!disposed) root.classList.remove("t3-comp-blinking"); }, 110));
            }, 130));
          }
        }, 120));
      }
      scheduleBlink();
    }, 2800 + Math.random() * 2400));
  };

  const resetSleepTimer = (): void => {
    sleepTimer = clearTimer(sleepTimer);
    if (base === "idle" && canAnimate()) {
      sleepTimer = unrefTimer(setTimeout(() => {
        sleepTimer = null;
        if (!disposed && base === "idle" && canAnimate()) { stopIdleAct(); sleep = true; applyState(); }
      }, 45000));
    }
  };

  const syncVisibility = (): void => {
    if (disposed) return;
    if (suspended || doc.hidden || !lively || isReduced() || opts?.isVisible?.() === false) {
      cancelAllTimers();
      if (suspended || doc.hidden) { clearTransient(); applyState(); }
      return;
    }
    if (!blinkTimer) scheduleBlink();
    if (!sleepTimer && !sleep && base === "idle") resetSleepTimer();
    scheduleIdleAct();
  };

  const onInput = (): void => {
    if (disposed || suspended || !runtimeAttached || !inputTarget) return;
    const tag = inputTarget.tagName?.toUpperCase();
    const val = (tag === "INPUT" || tag === "TEXTAREA") && typeof (inputTarget as HTMLInputElement).value === "string"
      ? (inputTarget as HTMLInputElement).value
      : ((inputTarget as HTMLInputElement).value || inputTarget.textContent || "");
    const hasText = val.trim().length > 0, wasSleep = sleep;
    sleep = false;
    if (hasText && base === "idle" && lively && !isReduced()) {
      stopIdleAct();
      const changed = !typing || wasSleep;
      typing = true;
      typingTimer = clearTimer(typingTimer);
      typingTimer = unrefTimer(setTimeout(() => {
        typingTimer = null;
        if (disposed || suspended) return;
        typing = false; applyState(); resetSleepTimer(); scheduleIdleAct();
      }, 2400));
      if (changed) applyState();
    } else {
      const changed = typing || wasSleep;
      typing = false; typingTimer = clearTimer(typingTimer);
      if (changed) { applyState(); scheduleIdleAct(); }
    }
    resetSleepTimer();
  };

  const onPointerMove = (e: Event): void => {
    if (disposed || !lively || suspended || doc.hidden || isReduced() || !isGazeBlinkState(effectiveState())) return;
    const pe = e as PointerEvent;
    if (typeof pe.clientX !== "number" || typeof pe.clientY !== "number") return;
    pendingClientX = pe.clientX; pendingClientY = pe.clientY;
    if (gazeRaf || typeof requestAnimationFrame !== "function") return;
    gazeRaf = requestAnimationFrame(() => {
      gazeRaf = 0;
      if (disposed || !lively || suspended || doc.hidden || isReduced() || !isGazeBlinkState(effectiveState())) return;
      let rect: DOMRect | null = null;
      try { rect = root.getBoundingClientRect?.() ?? null; } catch { rect = null; }
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      const rx = pendingClientX - (rect.left + rect.width / 2), ry = pendingClientY - (rect.top + rect.height * 0.42);
      if (Math.hypot(rx, ry) > 280) return;
      applyGaze(rx / 68, ry / 68);
    });
  };

  const onVisibilityChange = (): void => {
    if (disposed || suspended) return;
    if (doc.hidden) { cancelAllTimers(); clearTransient(); applyState(); } else syncVisibility();
  };

  const attachRuntime = (): void => {
    if (disposed || suspended || runtimeAttached) return;
    view?.addEventListener?.("pointermove", onPointerMove, { passive: true });
    doc.addEventListener?.("visibilitychange", onVisibilityChange);
    if (inputTarget) inputTarget.addEventListener("input", onInput);
    runtimeAttached = true;
  };

  const detachRuntime = (): void => {
    view?.removeEventListener?.("pointermove", onPointerMove);
    doc.removeEventListener?.("visibilitychange", onVisibilityChange);
    if (inputTarget) inputTarget.removeEventListener("input", onInput);
    runtimeAttached = false;
  };

  attachRuntime();
  applyState();
  syncVisibility();

  return {
    root,
    setBaseState(state: MascotVisualState): void {
      if (disposed) return;
      const mapped = mapMascotStateToHybrid(state);
      if (mapped === base) return;
      base = mapped; sleep = false;
      if (base !== "idle") stopIdleAct();
      if (suspended) { typing = false; typingTimer = clearTimer(typingTimer); return; }
      if (typing) { typing = false; typingTimer = clearTimer(typingTimer); }
      applyState(); resetSleepTimer(); scheduleIdleAct();
    },
    setLively(next: boolean): void {
      if (disposed) return;
      lively = next;
      if (!lively) {
        cancelAllTimers(); clearTransient(); applyState();
      } else if (!suspended) {
        attachRuntime(); syncVisibility();
      }
    },
    setSuspended(next: boolean): void {
      if (disposed) return;
      suspended = next;
      if (suspended) {
        detachRuntime(); cancelAllTimers(); clearTransient(); applyState();
      } else {
        attachRuntime(); applyState(); syncVisibility();
      }
    },
    notePoke(): void {
      if (disposed || suspended) return;
      sleep = false;
      if (!lively || isReduced()) { applyState(); return; }
      stopIdleAct();
      streak += 1;
      streakTimer = clearTimer(streakTimer);
      streakTimer = unrefTimer(setTimeout(() => { streakTimer = null; if (!disposed && !suspended) streak = 0; }, 1800));
      if (streak >= 3) {
        streak = 0; streakTimer = clearTimer(streakTimer); pokeTimer = clearTimer(pokeTimer);
        poke = false; peek = true; applyState();
        peekTimer = clearTimer(peekTimer);
        peekTimer = unrefTimer(setTimeout(() => {
          peekTimer = null;
          if (disposed || suspended) return;
          peek = false; applyState(); resetSleepTimer(); scheduleIdleAct();
        }, 3200));
      } else {
        poke = true; applyState();
        pokeTimer = clearTimer(pokeTimer);
        pokeTimer = unrefTimer(setTimeout(() => {
          pokeTimer = null;
          if (disposed || suspended) return;
          poke = false; applyState(); resetSleepTimer(); scheduleIdleAct();
        }, 1100));
      }
    },
    attachInputTarget(target: Element | null): void {
      if (disposed) return;
      if (target === inputTarget) {
        if (!suspended) attachRuntime();
        return;
      }
      if (runtimeAttached && !suspended && inputTarget) inputTarget.removeEventListener("input", onInput);
      inputTarget = target;
      if (runtimeAttached && !suspended && inputTarget) inputTarget.addEventListener("input", onInput);
    },
    syncVisibility,
    dispose(): void {
      if (disposed) return;
      disposed = true;
      detachRuntime();
      cancelAllTimers();
      clearTransient();
      inputTarget = null;
    },
  };
}
