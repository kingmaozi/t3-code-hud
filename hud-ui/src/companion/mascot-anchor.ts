// Mascot anchoring at the main composer top-right edge, dual 2.5D skins.
// Muse 3D plush PNGs and Claude 2.5D clay webp are bundled as data URLs.

import type { CompanionSkin, CompanionVerdict } from "./types";
import { createMascotHybrid, type MascotHybridController } from "./muse-hybrid";
import claude25dBodyUrl from "../../../plugins/t3-hub-companion/assets/claude-25d-body.webp";
import museAskUrl from "../../../plugins/t3-hub-companion/assets/muse-ask.png";
import museCheckingUrl from "../../../plugins/t3-hub-companion/assets/muse-checking.png";
import museOkUrl from "../../../plugins/t3-hub-companion/assets/muse-ok.png";
import museWarnUrl from "../../../plugins/t3-hub-companion/assets/muse-warn.png";

export type MascotSkin = CompanionSkin;
export type MascotVisualState =
  | "idle" | "rewrite" | "complete" | "checking" | "running" | "verifying"
  | "missing_items" | "waiting_user" | "blocked" | "insufficient_evidence";

export const MUSE_ASSETS = { ask: museAskUrl, checking: museCheckingUrl, ok: museOkUrl, warn: museWarnUrl } as const;

/** complete -> ask (glasses); idle/rewrite -> ok; checking-family -> checking; warn-family -> warn. */
export function selectMuseAsset(state: MascotVisualState): string {
  switch (state) {
    case "complete": return museAskUrl;
    case "checking": case "running": case "verifying": return museCheckingUrl;
    case "missing_items": case "waiting_user": case "blocked": case "insufficient_evidence": return museWarnUrl;
    case "idle": case "rewrite": return museOkUrl;
  }
}

export function resolveMascotVisualState(input: {
  readonly verdict?: CompanionVerdict | null;
  readonly syncState?: string | null;
  readonly busy?: boolean;
  readonly rewriteReady?: boolean;
}): MascotVisualState {
  const s = input.syncState ?? "";
  if (s === "verifying") return "verifying";
  if (s === "running") return "running";
  if (input.busy) return "checking";
  const v = input.verdict;
  if (v === "complete") return "complete";
  if (v === "missing_items") return "missing_items";
  if (v === "waiting_user") return "waiting_user";
  if (v === "insufficient_evidence") return "insufficient_evidence";
  if (input.rewriteReady) return "rewrite";
  if (s === "interrupted") return "blocked";
  return "idle";
}

export function resolveMascotVisualStateForVerdict(verdict: CompanionVerdict): MascotVisualState {
  return resolveMascotVisualState({ verdict });
}

function stateBadge(state: MascotVisualState): string {
  if (state === "waiting_user") return "?";
  if (state === "missing_items" || state === "blocked" || state === "insufficient_evidence") return "!";
  return "";
}

function isWarningState(state: MascotVisualState): boolean {
  return state === "missing_items" || state === "waiting_user" || state === "blocked" || state === "insufficient_evidence";
}

function isCheckingState(state: MascotVisualState): boolean {
  return state === "checking" || state === "running" || state === "verifying";
}

/** 2.5D matte-clay Claude: #d97757/#e6896b/#b85a3d tokens, transparent webp body, 4 foot shadows, crisp vector face. */
export function renderClaudePixelSvg(state: MascotVisualState, lively = true): string {
  const checking = isCheckingState(state);
  const complete = state === "complete";
  const eyeShift = checking ? 2 : 0;
  const badge = stateBadge(state);
  const badgeFill = state === "waiting_user" ? "#7c3aed" : "#b45309";
  const badgeText = badge
    ? `<g class="t3-comp-mascot-badge-svg"><rect x="59" y="1" width="16" height="16" rx="5" fill="${badgeFill}" filter="url(#t3c-shadow)"/><text x="67" y="12.6" text-anchor="middle" font-size="10.5" font-weight="800" fill="#ffffff" font-family="-apple-system,BlinkMacSystemFont,sans-serif">${badge}</text></g>`
    : "";
  const glasses = complete
    ? `<g fill="rgba(255,255,255,0.22)" stroke="#18181b" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="20.6" y="17.8" width="12.2" height="13.6" rx="4.2"/><rect x="39.1" y="17.8" width="12.2" height="13.6" rx="4.2"/><path d="M32.8 23.6h6.3M14 23.2h6.6M51.3 23.2h7.2" fill="none"/></g>`
    : "";
  const thinkDot = checking
    ? `<g class="t3-comp-think-dot"><circle cx="67" cy="9" r="5.2" fill="rgba(96,165,250,0.28)"/><circle cx="67" cy="9" r="3.1" fill="#60a5fa"/><circle cx="66" cy="8" r="1" fill="#eff6ff" opacity="0.9"/></g>`
    : "";
  const livelyClass = lively ? " t3-comp-lively-svg" : "";
  return `<svg class="t3-comp-claude-svg${livelyClass}" viewBox="0 0 80 58" aria-hidden="true" focusable="false">` +
    `<defs><filter id="t3c-shadow" x="-20%" y="-20%" width="140%" height="150%"><feDropShadow dx="0" dy="1.4" stdDeviation="1.4" flood-color="#b85a3d" flood-opacity="0.28"/></filter>` +
    `<linearGradient id="t3c-eye" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#3d2217"/><stop offset="100%" stop-color="#18181b"/></linearGradient>` +
    `<linearGradient id="t3c-clay" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#e6896b"/><stop offset="55%" stop-color="#d97757"/><stop offset="100%" stop-color="#b85a3d"/></linearGradient>` +
    `<radialGradient id="t3c-perch" cx="50%" cy="50%" r="50%"><stop offset="0%" stop-color="#18181b" stop-opacity="0.24"/><stop offset="70%" stop-color="#b85a3d" stop-opacity="0.09"/><stop offset="100%" stop-color="#b85a3d" stop-opacity="0"/></radialGradient></defs>` +
    `<ellipse cx="40" cy="51.2" rx="28" ry="4.4" fill="url(#t3c-perch)"/>` +
    `<g fill="rgba(184,90,61,0.22)"><ellipse class="t3-comp-claude-foot" cx="20" cy="48.8" rx="4.4" ry="1.8"/><ellipse class="t3-comp-claude-foot" cx="30.1" cy="49" rx="4.4" ry="1.8"/><ellipse class="t3-comp-claude-foot" cx="49.6" cy="50" rx="4.6" ry="1.9"/><ellipse class="t3-comp-claude-foot" cx="59.7" cy="50.2" rx="4.6" ry="1.9"/></g>` +
    `<g class="t3-comp-claude-body" filter="url(#t3c-shadow)"><image href="${claude25dBodyUrl}" x="3" y="4" width="74" height="47.5" preserveAspectRatio="xMidYMid meet"/>` +
    `<g class="t3-comp-claude-arm-r"><circle cx="71.8" cy="31" r="4.2" fill="url(#t3c-clay)" opacity="0.01"/></g>` +
    `<ellipse cx="21.5" cy="31.5" rx="4.2" ry="2.2" fill="#fb7185" opacity="0.34"/><ellipse cx="50.5" cy="31.5" rx="4.2" ry="2.2" fill="#fb7185" opacity="0.34"/>` +
    `<g class="t3-comp-claude-eyes"><g class="t3-comp-claude-blink">` +
    `<rect x="${24 + eyeShift}" y="19.5" width="5.4" height="10.2" rx="2.7" fill="url(#t3c-eye)"/><circle cx="${25.7 + eyeShift}" cy="22.1" r="1.2" fill="#ffffff" opacity="0.92"/><circle cx="${27.8 + eyeShift}" cy="26.5" r="0.55" fill="#ffffff" opacity="0.55"/>` +
    `<rect x="${42.5 + eyeShift}" y="19.5" width="5.4" height="10.2" rx="2.7" fill="url(#t3c-eye)"/><circle cx="${44.2 + eyeShift}" cy="22.1" r="1.2" fill="#ffffff" opacity="0.92"/><circle cx="${46.3 + eyeShift}" cy="26.5" r="0.55" fill="#ffffff" opacity="0.55"/>` +
    `</g></g>${glasses}</g>${thinkDot}${badgeText}</svg>`;
}

/** Sync right-dock / above-mascot / stacked classes onto the mounted bubble element. */
export function syncBubblePlacementClasses(el: Element | null | undefined, host: HTMLElement | null | undefined): void {
  if (!el || !host) return;
  const placement = host.dataset?.["bubblePlacement"] ?? "";
  const isRight = placement === "right";
  const isAbove = placement === "above";
  el.classList?.toggle?.("is-right-dock", isRight);
  el.classList?.toggle?.("is-above-mascot", isAbove);
  if (!isRight) { el.classList?.toggle?.("is-stacked", false); return; }
  const h = el as HTMLElement;
  const rawW = (h.style?.width || "").trim() || (host.style?.getPropertyValue?.("--t3-comp-right-w") ?? "").trim();
  const parsed = Number.parseFloat(rawW);
  const px = Number.isFinite(parsed) && parsed > 0 ? parsed : 516;
  el.classList?.toggle?.("is-stacked", px < 700);
}

// ---- anchoring ------------------------------------------------------------

const EXCLUDE_SELECTORS: readonly string[] = [
  "[data-side-chat-pane]",
  "[data-subagent-pane]",
  "[data-subagent-thread-id]",
  '[role="dialog"]',
  '[role="alertdialog"]',
  '[aria-modal="true"]',
];

function safeClosest(el: Element, selector: string): Element | null {
  try { return el.closest?.(selector) ?? null; } catch { return null; }
}
function rectOf(el: Element): { width: number; height: number; top: number; right: number; bottom: number; left: number } | null {
  try {
    const r = el.getBoundingClientRect?.();
    return r ? { width: r.width, height: r.height, top: r.top, right: r.right, bottom: r.bottom, left: r.left } : null;
  } catch { return null; }
}
export function isComposerExcluded(el: Element): boolean {
  for (const sel of EXCLUDE_SELECTORS) if (safeClosest(el, sel)) return true;
  return false;
}

const NON_CHAT_ROUTE_SEGMENTS: ReadonlySet<string> = new Set([
  "settings", "usage", "pair", "projects", "project", "workspaces", "workspace", "draft", "new",
]);

export function findMainComposerShell(doc: Document | null | undefined, pathname?: string): Element | null {
  if (!doc || typeof doc.querySelectorAll !== "function") return null;
  const path = pathname ?? (typeof location !== "undefined" ? location.pathname : "");
  const cleanPath = String(path || "").split(/[?#]/, 1)[0] || "";
  // The packaged shell may sit at "/" or "/index.html" with hash routing; only
  // an explicit/app-like pathname gets the strict chat-route shape check.
  const shellDefaultPath = pathname === undefined && (cleanPath === "" || cleanPath === "/" || /index\.html$/i.test(cleanPath));
  if (!shellDefaultPath) {
    const segments = cleanPath.split("/").filter(Boolean);
    // Chat routes are at least /<environment>/<thread> (or the _t3_env_ scoped form).
    if (segments.length < 2) return null;
    const first = (segments[0] || "").toLowerCase();
    if (NON_CHAT_ROUTE_SEGMENTS.has(first)) return null;
    if (first === "_t3_env_" && segments.length < 3) return null;
  }
  let candidates: Element[] = [];
  try {
    candidates = Array.from(doc.querySelectorAll('[data-slot="composer-shell"]'));
  } catch {
    candidates = [];
  }
  if (!candidates.length) {
    try {
      candidates = Array.from(doc.querySelectorAll('[data-testid="composer-shell"], [data-composer]'));
    } catch {
      candidates = [];
    }
  }
  let fallback: Element | null = null;
  for (const shell of candidates) {
    if (isComposerExcluded(shell)) continue;
    const rect = rectOf(shell);
    if (rect && (rect.width <= 0 || rect.height <= 0)) continue;
    let hasEditor = false;
    try {
      hasEditor = Boolean(shell.querySelector?.('[data-testid="composer-editor"]'));
    } catch {
      hasEditor = false;
    }
    if (hasEditor) return shell;
    if (!fallback) fallback = shell;
  }
  return fallback;
}

export function isComposerOccludedByModal(doc: Document | null | undefined): boolean {
  if (!doc || typeof doc.querySelectorAll !== "function") return false;
  try {
    try {
      if (doc.querySelector?.("#t3-sidecar-hub-root.is-open")) return true;
    } catch { /* unsupported selector in test doubles: fall through to getElementById */ }
    if (typeof doc.getElementById === "function") {
      if (doc.getElementById("t3-sidecar-hub-root")?.classList?.contains("is-open")) return true;
    }
    let settingsPanel: HTMLElement | null = null;
    try {
      settingsPanel = (doc.querySelector?.("#t3-hub-settings-panel") as HTMLElement | null) ?? null;
    } catch { settingsPanel = null; }
    if (!settingsPanel && typeof doc.getElementById === "function") {
      settingsPanel = doc.getElementById("t3-hub-settings-panel");
    }
    if (settingsPanel && !settingsPanel.hidden) return true;
    const dialogs = doc.querySelectorAll('[role="dialog"], [role="alertdialog"], [aria-modal="true"]');
    for (const d of Array.from(dialogs)) {
      const rect = rectOf(d);
      if (rect && rect.width > 0 && rect.height > 0 && !safeClosest(d, ".t3-comp-mascot-host") && !safeClosest(d, "#t3-comp-panorama-host") && !safeClosest(d, ".t3-comp-pano-dialog")) return true;
    }
  } catch {
    return false;
  }
  return false;
}

export interface MascotMicroPill {
  readonly text: string;
  readonly tone: "idle" | "checking" | "advisor" | "warn" | "ask" | "ok";
}

export interface MascotAnchorOptions {
  readonly document?: Document;
  readonly onClick?: () => void;
  readonly onPillClick?: () => void;
  readonly initialSkin?: MascotSkin;
  readonly initialState?: MascotVisualState;
  readonly livelyMotion?: boolean;
}

export interface MascotAnchorController {
  readonly host: HTMLElement;
  readonly bubbleHost: HTMLElement;
  readonly microPill: HTMLElement;
  setState(state: MascotVisualState): void;
  setSkin(skin: MascotSkin): void;
  setLively(lively: boolean): void;
  setMicroPill(pill: MascotMicroPill | null): void;
  refresh(): void;
  dispose(): void;
}

export function createMascotAnchor(opts: MascotAnchorOptions = {}): MascotAnchorController {
  const doc = opts.document ?? (typeof document !== "undefined" ? document : null);
  if (!doc || typeof doc.createElement !== "function" || !doc.body) {
    throw new Error("mascot_anchor_unavailable");
  }
  let skin: MascotSkin = opts.initialSkin ?? "muse-3d";
  let state: MascotVisualState = opts.initialState ?? "idle";
  let lively = opts.livelyMotion !== false;
  let disposed = false, sawShell = false;
  let rafId = 0, pokeRafId = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const host = doc.createElement("div");
  host.className = "t3-comp-mascot-host";
  host.id = "t3-comp-mascot-host";
  host.hidden = true;

  const button = doc.createElement("button");
  button.className = "t3-comp-mascot-btn";
  button.type = "button";
  button.setAttribute("aria-label", "伴随小助手");
  host.appendChild(button);

  const bubbleHost = doc.createElement("div");
  bubbleHost.className = "t3-comp-bubble-host";
  host.appendChild(bubbleHost);

  const microPillEl = doc.createElement("button");
  microPillEl.className = "t3-comp-micro-pill is-idle";
  microPillEl.type = "button";
  microPillEl.setAttribute("aria-label", "伴随小助手状态");
  microPillEl.textContent = "";
  microPillEl.hidden = true;
  const onPillClick = (): void => {
    if (disposed) return;
    (opts.onPillClick ?? opts.onClick)?.();
  };
  microPillEl.addEventListener("click", onPillClick);
  host.appendChild(microPillEl);

  let prevStateClass = "";
  let hybrid: MascotHybridController | null = null;
  let hybridFailed = false;
  const ensureHybrid = (): void => {
    if (hybrid || hybridFailed) return;
    try {
      hybrid = createMascotHybrid(doc, { livelyMotion: lively, isVisible: () => skin === "muse-3d" && !host.hidden && !button.hidden });
    } catch {
      hybridFailed = true;
    }
  };
  const cancelClaudePoke = (): void => {
    if (pokeRafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(pokeRafId);
    pokeRafId = 0;
    host.classList.remove("t3-comp-poke");
  };
  const renderVisual = (): void => {
    const warn = isWarningState(state);
    const badge = stateBadge(state);
    host.classList.toggle("t3-comp-lively", lively);
    host.classList.toggle("t3-comp-motion-off", !lively);
    host.classList.toggle("t3-comp-state-warning", warn);
    host.classList.toggle("t3-comp-skin-claude", skin === "claude-pixel");
    host.classList.toggle("t3-comp-skin-muse-3d", skin === "muse-3d");
    if (prevStateClass) host.classList.remove(prevStateClass);
    prevStateClass = `t3-comp-state-${state}`;
    host.classList.add(prevStateClass);
    if (skin === "claude-pixel") {
      hybrid?.setSuspended(true);
      button.innerHTML = renderClaudePixelSvg(state, lively);
    } else {
      cancelClaudePoke();
      ensureHybrid();
      if (hybrid) {
        if (hybrid.root.parentElement !== button) {
          button.innerHTML = "";
          button.appendChild(hybrid.root);
        }
        hybrid.setSuspended(false);
        hybrid.setLively(lively);
        hybrid.setBaseState(state);
      } else {
        const badgeHtml = badge
          ? `<span class="t3-comp-mascot-badge${state === "waiting_user" ? " is-ask" : ""}" aria-hidden="true">${badge}</span>`
          : "";
        button.innerHTML = `<img class="t3-comp-avatar" src="${selectMuseAsset(state)}" alt="" draggable="false">${badgeHtml}`;
      }
    }
  };

  const onButtonClick = (): void => {
    if (skin === "muse-3d" && hybrid) {
      hybrid.notePoke();
    } else {
      cancelClaudePoke();
      const restart = (): void => { pokeRafId = 0; if (!disposed && skin === "claude-pixel") host.classList.add("t3-comp-poke"); };
      if (typeof requestAnimationFrame === "function") pokeRafId = requestAnimationFrame(restart);
      else restart();
    }
    opts.onClick?.();
  };
  button.addEventListener("click", onButtonClick);

  const position = (): void => {
    if (disposed) return;
    const shell = findMainComposerShell(doc), rect = shell ? rectOf(shell) : null;
    if (isComposerOccludedByModal(doc)) { host.hidden = true; hybrid?.syncVisibility(); return; }
    if (!shell || !rect) {
      const keepBubble = sawShell && (bubbleHost.childElementCount ?? bubbleHost.children?.length ?? 0) > 0;
      host.hidden = !keepBubble; button.hidden = keepBubble; microPillEl.hidden = keepBubble || !microPillEl.textContent;
      hybrid?.syncVisibility(); return;
    }
    sawShell = true; host.hidden = false; button.hidden = false; microPillEl.hidden = !microPillEl.textContent;
    const hostLeft = skin === "muse-3d" ? Math.max(0, rect.right - 88) : Math.max(0, rect.right - 66);
    const hostTop = skin === "muse-3d" ? Math.max(0, rect.top - 64) : Math.max(0, rect.top - 52);
    host.style.left = `${hostLeft}px`; host.style.top = `${hostTop}px`;
    const vw = view?.innerWidth || 0, vh = view?.innerHeight || 0;
    if (vw > 0) {
      const mascotRight = Math.max(rect.right, hostLeft + (skin === "muse-3d" ? 80 : 64));
      const rightAvail = Math.floor(vw - mascotRight - 24);
      if (rightAvail >= 400) {
        host.dataset["bubblePlacement"] = "right";
        host.style.setProperty?.("--t3-comp-right-w", `${Math.min(920, rightAvail)}px`);
      } else {
        host.dataset["bubblePlacement"] = "above";
        host.style.setProperty?.("--t3-comp-above-bottom", `${Math.max(162, Math.round(vh - hostTop + 14))}px`);
        host.style.setProperty?.("--t3-comp-above-max-h", `${Math.max(280, Math.round(hostTop - 68))}px`);
      }
      syncBubblePlacementClasses(bubbleHost.querySelector?.(".t3-comp-bubble"), host);
    }
    hybrid?.syncVisibility();
    if (skin === "muse-3d" && hybrid) {
      let editorEl: Element | null = null;
      try {
        editorEl = shell.querySelector?.('[data-testid="composer-editor"]')
          ?? shell.querySelector?.("textarea")
          ?? shell.querySelector?.("input")
          ?? null;
      } catch { editorEl = null; }
      hybrid.attachInputTarget(editorEl);
    }
  };

  const schedule = (): void => {
    if (disposed) return;
    if (typeof requestAnimationFrame === "function") {
      if (!rafId) rafId = requestAnimationFrame(() => { rafId = 0; position(); });
      return;
    }
    if (!timer) timer = setTimeout(() => { timer = null; position(); }, 50);
  };

  const view = doc.defaultView ?? (typeof window !== "undefined" ? window : null);
  const onViewportChange = (): void => schedule();
  view?.addEventListener?.("resize", onViewportChange);
  view?.addEventListener?.("scroll", onViewportChange, true);

  let mutation: MutationObserver | null = null;
  if (typeof MutationObserver === "function") {
    try {
      mutation = new MutationObserver(() => schedule());
      mutation.observe(doc.body, { childList: true, subtree: true, attributes: false });
      for (const id of ["t3-sidecar-hub-root", "t3-hub-settings-panel"]) {
        const panel = doc.getElementById?.(id);
        if (panel) mutation.observe(panel, { attributes: true, attributeFilter: ["class", "hidden"] });
      }
    } catch {
      mutation = null;
    }
  }

  doc.body.appendChild(host);
  renderVisual();
  position();

  return {
    host,
    bubbleHost,
    microPill: microPillEl,
    setState(next: MascotVisualState): void {
      if (disposed || next === state) {
        if (!disposed && next === state) renderVisual();
        return;
      }
      state = next;
      renderVisual();
    },
    setSkin(next: MascotSkin): void {
      if (disposed) return;
      skin = next;
      renderVisual();
      position();
    },
    setLively(next: boolean): void {
      if (disposed) return;
      lively = next;
      hybrid?.setLively(next);
      renderVisual();
    },
    setMicroPill(pill: MascotMicroPill | null): void {
      if (disposed) return;
      if (!pill || !pill.text) {
        microPillEl.textContent = "";
        microPillEl.hidden = true;
        return;
      }
      // textContent only — pill text is never parsed as HTML.
      microPillEl.textContent = pill.text;
      microPillEl.className = `t3-comp-micro-pill is-${pill.tone}`;
      microPillEl.hidden = button.hidden;
    },
    refresh(): void {
      if (disposed) return;
      renderVisual();
      schedule();
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      cancelClaudePoke();
      hybrid?.dispose();
      hybrid = null;
      button.removeEventListener("click", onButtonClick);
      microPillEl.removeEventListener("click", onPillClick);
      view?.removeEventListener?.("resize", onViewportChange);
      view?.removeEventListener?.("scroll", onViewportChange, true);
      mutation?.disconnect();
      mutation = null;
      if (rafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(rafId);
      rafId = 0;
      if (timer) clearTimeout(timer);
      timer = null;
      host.remove();
    },
  };
}
