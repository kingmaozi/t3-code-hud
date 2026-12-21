// Mascot anchoring at the main composer top-right edge, dual skin.
// Muse 3D plush PNGs are bundled as data URLs (esbuild png loader).
// Claude skin is a classic pixel SVG drawn inline — no network assets.

import type { CompanionSkin, CompanionVerdict } from "./types";
import { createMascotHybrid, type MascotHybridController } from "./muse-hybrid";
import museAskUrl from "../../../plugins/t3-hub-companion/assets/muse-ask.png";
import museCheckingUrl from "../../../plugins/t3-hub-companion/assets/muse-checking.png";
import museOkUrl from "../../../plugins/t3-hub-companion/assets/muse-ok.png";
import museWarnUrl from "../../../plugins/t3-hub-companion/assets/muse-warn.png";

export type MascotSkin = CompanionSkin;
export type MascotVisualState =
  | "idle"
  | "rewrite"
  | "complete"
  | "checking"
  | "running"
  | "verifying"
  | "missing_items"
  | "waiting_user"
  | "blocked"
  | "insufficient_evidence";

export const MUSE_ASSETS = {
  ask: museAskUrl,
  checking: museCheckingUrl,
  ok: museOkUrl,
  warn: museWarnUrl,
} as const;

/** complete -> ask (glasses); idle/rewrite -> ok; checking-family -> checking; warn-family -> warn. */
export function selectMuseAsset(state: MascotVisualState): string {
  switch (state) {
    case "complete":
      return museAskUrl;
    case "checking":
    case "running":
    case "verifying":
      return museCheckingUrl;
    case "missing_items":
    case "waiting_user":
    case "blocked":
    case "insufficient_evidence":
      return museWarnUrl;
    case "idle":
    case "rewrite":
      return museOkUrl;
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

/** Classic pixel Claude: #d97757 body, #e6896b top light, #b85a3d base shade, 4 feet on the border. */
export function renderClaudePixelSvg(state: MascotVisualState, lively = true): string {
  const checking = isCheckingState(state);
  const complete = state === "complete";
  const eyeShift = checking ? 2 : 0;
  const badge = stateBadge(state);
  const badgeFill = state === "waiting_user" ? "#7c3aed" : "#b45309";
  const badgeText = badge
    ? `<g class="t3-comp-mascot-badge-svg"><rect x="46" y="1" width="13" height="13" rx="3" fill="${badgeFill}"/><text x="52.5" y="11" text-anchor="middle" font-size="10" font-weight="700" fill="#ffffff" font-family="monospace">${badge}</text></g>`
    : "";
  const glasses = complete
    ? `<g fill="rgba(255,255,255,0.2)" stroke="#18181b" stroke-width="1.6"><rect x="15" y="12" width="10" height="12"/><rect x="33" y="12" width="10" height="12"/><path d="M25 17h8M10 17h5M43 17h5" stroke="#18181b"/></g>`
    : "";
  const thinkDot = checking ? `<circle class="t3-comp-think-dot" cx="54" cy="7" r="3" fill="#60a5fa"/>` : "";
  const livelyClass = lively ? " t3-comp-lively-svg" : "";
  return `<svg class="t3-comp-claude-svg${livelyClass}" viewBox="0 0 60 44" shape-rendering="crispEdges" aria-hidden="true" focusable="false">` +
    `<rect x="4" y="14" width="6" height="7" fill="#d97757"/><rect x="4" y="14" width="6" height="2" fill="#e6896b"/>` +
    `<g class="t3-comp-claude-arm-r"><rect x="48" y="14" width="6" height="7" fill="#d97757"/><rect x="48" y="14" width="6" height="2" fill="#e6896b"/></g>` +
    `<rect x="10" y="8" width="38" height="22" fill="#d97757"/>` +
    `<rect x="10" y="8" width="38" height="3" fill="#e6896b"/>` +
    `<rect x="10" y="27" width="38" height="3" fill="#b85a3d"/>` +
    `<g class="t3-comp-claude-eyes" fill="#18181b"><rect x="${18 + eyeShift}" y="14" width="4" height="8"/><rect x="${36 + eyeShift}" y="14" width="4" height="8"/></g>` +
    `${glasses}${thinkDot}` +
    `<g fill="#d97757"><rect class="t3-comp-claude-foot" x="13" y="30" width="4" height="8"/><rect class="t3-comp-claude-foot" x="19" y="30" width="4" height="8"/><rect class="t3-comp-claude-foot" x="35" y="30" width="4" height="8"/><rect class="t3-comp-claude-foot" x="41" y="30" width="4" height="8"/></g>` +
    `<g fill="#b85a3d"><rect x="13" y="36" width="4" height="2"/><rect x="19" y="36" width="4" height="2"/><rect x="35" y="36" width="4" height="2"/><rect x="41" y="36" width="4" height="2"/></g>${badgeText}</svg>`;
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
  try {
    return el.closest?.(selector) ?? null;
  } catch {
    return null;
  }
}

function rectOf(el: Element): { width: number; height: number; top: number; right: number; bottom: number; left: number } | null {
  try {
    const r = el.getBoundingClientRect?.();
    if (!r) return null;
    return { width: r.width, height: r.height, top: r.top, right: r.right, bottom: r.bottom, left: r.left };
  } catch {
    return null;
  }
}

export function isComposerExcluded(el: Element): boolean {
  for (const sel of EXCLUDE_SELECTORS) {
    if (safeClosest(el, sel)) return true;
  }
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
    if (skin === "muse-3d") {
      host.style.left = `${Math.max(0, rect.right - 88)}px`;
      host.style.top = `${Math.max(0, rect.top - 64)}px`;
    } else {
      host.style.left = `${Math.max(0, rect.right - 66)}px`;
      host.style.top = `${Math.max(0, rect.top - 52)}px`;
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
      if (!rafId) {
        rafId = requestAnimationFrame(() => {
          rafId = 0;
          position();
        });
      }
      return;
    }
    if (!timer) {
      timer = setTimeout(() => {
        timer = null;
        position();
      }, 50);
    }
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
