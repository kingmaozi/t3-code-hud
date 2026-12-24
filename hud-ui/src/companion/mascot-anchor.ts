// Mascot anchoring at the main composer top-right edge, dual 2.5D skins.
// Muse 3D plush PNGs and Claude 2.5D clay webp are bundled as data URLs.

import type { CompanionSkin, CompanionVerdict } from "./types";
import type { CompanionLayoutForm } from "./bubble-render";
import { createMascotHybrid, type MascotHybridController } from "./muse-hybrid";
import { fanLayoutHeights, readFanItemCount, registerMascotFanRelayout } from "./ghost-candidate";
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

/** HD 2.5D matte-clay Claude: 4-layer 3D stage, 7 zero-seam clipPath joints, #d97757/#e6896b/#b85a3d tokens. */
export function renderClaudePixelSvg(state: MascotVisualState, lively = true): string {
  const checking = isCheckingState(state), complete = state === "complete", eyeShift = checking ? 2 : 0;
  const badge = stateBadge(state), badgeFill = state === "waiting_user" ? "#7c3aed" : "#b45309";
  const badgeText = badge ? `<g class="t3-comp-mascot-badge-svg"><rect x="61.5" y="0.5" width="15.5" height="15.5" rx="4.8" fill="${badgeFill}" filter="url(#t3c-shadow)"/><text x="69.25" y="11.8" text-anchor="middle" font-size="10.5" font-weight="800" fill="#ffffff" font-family="-apple-system,BlinkMacSystemFont,sans-serif">${badge}</text></g>` : "";
  const glasses = complete ? `<g fill="rgba(255,255,255,0.2)" stroke="#18181b" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="21" y="13" width="12.3" height="15.2" rx="3.2"/><rect x="46.4" y="13" width="12.3" height="15.2" rx="3.2"/><path d="M33.3 20h13.1M12.6 19.6h8.4M58.7 19.6h8.4" fill="none"/></g><g clip-path="url(#t3c-cp-gl)"><rect class="t3-comp-claude-sheen" x="14" y="10" width="6" height="22" transform="skewX(-22)" fill="rgba(255,255,255,0.42)"/></g>` : "";
  const thinkDot = checking ? `<g class="t3-comp-think-dot"><circle class="t3-comp-think-pulse" cx="70.5" cy="7.5" r="5.2" fill="none" stroke="rgba(96,165,250,0.65)" stroke-width="1.3"/><circle cx="70.5" cy="7.5" r="5.2" fill="rgba(96,165,250,0.28)"/><circle cx="70.5" cy="7.5" r="3.1" fill="#60a5fa"/><circle cx="69.6" cy="6.6" r="1" fill="#eff6ff" opacity="0.9"/></g>` : "";
  const img = `<image href="${claude25dBodyUrl}" x="3" y="4" width="74" height="47.5" preserveAspectRatio="xMidYMid meet"/>`;
  const cp = `<clipPath id="t3c-cp-l1"><rect x="16.4" y="35.2" width="7.8" height="16.5"/></clipPath><clipPath id="t3c-cp-l2"><rect x="24.8" y="35.2" width="7.8" height="16.5"/></clipPath><clipPath id="t3c-cp-l3"><rect x="47.5" y="35.2" width="7.8" height="16.5"/></clipPath><clipPath id="t3c-cp-l4"><rect x="56" y="35.2" width="7.8" height="16.5"/></clipPath><clipPath id="t3c-cp-al"><rect x="2" y="13.5" width="13.2" height="11.8"/></clipPath><clipPath id="t3c-cp-ar"><rect x="64.8" y="13.5" width="13.2" height="11.8"/></clipPath><clipPath id="t3c-cp-torso"><rect x="12.5" y="4" width="54.9" height="33.9" rx="3.2"/></clipPath>${complete ? '<clipPath id="t3c-cp-gl"><rect x="21" y="13" width="12.3" height="15.2" rx="3.2"/><rect x="46.4" y="13" width="12.3" height="15.2" rx="3.2"/></clipPath>' : ""}`;
  const shadow = `<svg class="t3-comp-claude-shadow" viewBox="0 0 80 58" aria-hidden="true" focusable="false"><defs><radialGradient id="t3c-perch" cx="50%" cy="50%" r="50%"><stop offset="0%" stop-color="#18181b" stop-opacity="0.24"/><stop offset="70%" stop-color="#b85a3d" stop-opacity="0.09"/><stop offset="100%" stop-color="#b85a3d" stop-opacity="0"/></radialGradient></defs><ellipse class="t3-comp-claude-perch" cx="39.9" cy="51.2" rx="26.5" ry="3.6" fill="url(#t3c-perch)"/><g fill="rgba(184,90,61,0.2)"><ellipse class="t3-comp-claude-foot" cx="20.1" cy="49.5" rx="3.4" ry="1.3"/><ellipse class="t3-comp-claude-foot" cx="28.6" cy="49.5" rx="3.4" ry="1.3"/><ellipse class="t3-comp-claude-foot" cx="51.3" cy="49.5" rx="3.4" ry="1.3"/><ellipse class="t3-comp-claude-foot" cx="59.7" cy="49.5" rx="3.4" ry="1.3"/></g></svg>`;
  const body = `<g class="t3-comp-claude-body" filter="url(#t3c-shadow)">` +
    `<g class="t3-comp-claude-leg-a" style="transform-origin:20.1px 37.5px"><g clip-path="url(#t3c-cp-l1)">${img}</g></g><g class="t3-comp-claude-leg-b" style="transform-origin:28.6px 37.5px"><g clip-path="url(#t3c-cp-l2)">${img}</g></g>` +
    `<g class="t3-comp-claude-leg-a" style="transform-origin:51.3px 37.5px"><g clip-path="url(#t3c-cp-l3)">${img}</g></g><g class="t3-comp-claude-leg-b" style="transform-origin:59.7px 37.5px"><g clip-path="url(#t3c-cp-l4)">${img}</g></g>` +
    `<g class="t3-comp-claude-arm-l" style="transform-origin:13.8px 19.4px"><g clip-path="url(#t3c-cp-al)">${img}</g></g><g class="t3-comp-claude-arm-r" style="transform-origin:66.2px 19.4px"><g clip-path="url(#t3c-cp-ar)">${img}</g><circle cx="72.2" cy="21" r="3.6" fill="url(#t3c-clay)" opacity="0.01"/></g>` +
    `<g class="t3-comp-claude-torso" clip-path="url(#t3c-cp-torso)">${img}</g>` +
    `<g class="t3-comp-claude-eyes"><g class="t3-comp-claude-blink" filter="url(#t3c-eye-shadow)"><rect x="${24.4 + eyeShift}" y="14.6" width="5.5" height="12.1" rx="1.2" fill="url(#t3c-eye)" stroke="rgba(255,255,255,0.14)" stroke-width="0.45"/><rect x="${49.8 + eyeShift}" y="14.6" width="5.5" height="12.1" rx="1.2" fill="url(#t3c-eye)" stroke="rgba(255,255,255,0.14)" stroke-width="0.45"/></g></g>` +
    `<g class="t3-comp-claude-happy-eyes" fill="none" stroke="#18181b" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M23.6 22.2Q27.15 16.4 30.7 22.2"/><path d="M49 22.2Q52.55 16.4 56.1 22.2"/></g>${glasses}</g>`;
  const defs = `<defs><filter id="t3c-shadow" x="-20%" y="-20%" width="140%" height="150%"><feDropShadow dx="0" dy="1.4" stdDeviation="1.4" flood-color="#b85a3d" flood-opacity="0.28"/></filter><filter id="t3c-eye-shadow" x="-30%" y="-20%" width="160%" height="160%"><feDropShadow dx="0" dy="0.8" stdDeviation="0.5" flood-color="#5c2411" flood-opacity="0.42"/></filter><linearGradient id="t3c-eye" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#2b2b30"/><stop offset="100%" stop-color="#141418"/></linearGradient><linearGradient id="t3c-clay" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#e6896b"/><stop offset="55%" stop-color="#d97757"/><stop offset="100%" stop-color="#b85a3d"/></linearGradient>${cp}</defs>`;
  return `<div class="t3-comp-claude-stage">${shadow}<div class="t3-comp-claude-actor"><svg class="t3-comp-claude-svg${lively ? " t3-comp-lively-svg" : ""}" viewBox="0 0 80 58" aria-hidden="true" focusable="false">${defs}${body}${thinkDot}${badgeText}</svg></div></div>`;
}

/** Sync right-dock / above-mascot / stacked / form classes onto the mounted bubble element. */
export function syncBubblePlacementClasses(el: Element | null | undefined, host: HTMLElement | null | undefined, explicitForm?: CompanionLayoutForm | null): void {
  if (!el || !host) return;
  const placement = host.dataset?.["bubblePlacement"] ?? "", isRight = placement === "right", isAbove = placement === "above";
  if (explicitForm !== undefined && host.dataset) { if (explicitForm) host.dataset["layoutForm"] = explicitForm; else delete host.dataset["layoutForm"]; }
  const rawForm = explicitForm !== undefined ? explicitForm : (host.dataset?.["layoutForm"] ?? null);
  const form: CompanionLayoutForm | null = rawForm === "suggest" || rawForm === "single" || rawForm === "dual" ? rawForm : null;
  el.classList?.toggle?.("is-right-dock", isRight);
  el.classList?.toggle?.("is-above-mascot", isAbove);
  const h = el as HTMLElement;
  const parsed = Number.parseFloat(((h.style?.width || "").trim() || (host.style?.getPropertyValue?.("--t3-comp-right-w") ?? "").trim()));
  const adaptiveStacked = isRight && (Number.isFinite(parsed) && parsed > 0 ? parsed : 516) < 700;
  const adaptiveDual = !isRight || !adaptiveStacked;
  const stacked = form === "single" ? isRight : form === "suggest" || form === "dual" ? false : adaptiveStacked;
  el.classList?.toggle?.("is-stacked", stacked);
  el.classList?.toggle?.("is-form-suggest", form === "suggest");
  el.classList?.toggle?.("is-form-single", form === "single" || (form === null && isRight && adaptiveStacked));
  el.classList?.toggle?.("is-form-dual", form === "dual" || (form === null && adaptiveDual));
  const activeForm: CompanionLayoutForm = form ?? (adaptiveDual ? "dual" : "single"), btnForm = activeForm === "dual" ? "single" : activeForm;
  try { for (const b of Array.from(el.querySelectorAll?.('[data-bubble-action="layout-form"]') ?? [])) { const on = b.getAttribute?.("data-form") === btnForm; b.classList?.toggle?.("on", on); b.setAttribute?.("aria-pressed", String(on)); } } catch {}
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
const SKIP_OBSTACLE_IDS: ReadonlySet<string> = new Set(["t3-comp-mascot-host", "t3-comp-panorama-host", "t3-hud-root"]);
function isSkippedObstacle(el: Element): boolean {
  const he = el as HTMLElement;
  if (he.hidden === true || el.getAttribute?.("aria-hidden") === "true" || el.classList?.contains?.("closed")) return true;
  if (typeof el.getAttribute === "function" && el.getAttribute("hidden") !== null) return true;
  for (let cur: Element | null = el; cur; cur = cur.parentElement) {
    if (SKIP_OBSTACLE_IDS.has(cur.id)) return true;
    const cl = cur.classList;
    if (cl && (cl.contains("t3-comp-bubble") || cl.contains("t3-comp-fan-host"))) return true;
  }
  return false;
}
function findRightObstacleLeft(doc: Document, view: Window | null, mascotRight: number, vw: number, bandTop?: number, bandBottom?: number): number {
  let minLeft = vw, nodes: Element[] = [];
  if (typeof doc.querySelectorAll !== "function") return minLeft;
  try { nodes = Array.from(doc.querySelectorAll('aside, [role="complementary"], [role="region"]')); } catch { return minLeft; }
  for (const el of nodes) {
    if (isSkippedObstacle(el)) continue;
    const r = rectOf(el);
    if (!r || r.width < 100 || r.height < 160 || r.left < mascotRight - 8 || r.left >= vw - 16 || r.right > vw + 8) continue;
    if (bandTop !== undefined && bandBottom !== undefined && Number.isFinite(bandTop) && Number.isFinite(bandBottom) && Number.isFinite(r.top) && Number.isFinite(r.bottom) && (r.bottom <= bandTop || r.top >= bandBottom)) continue;
    if (typeof view?.getComputedStyle === "function") {
      try {
        const cs = view.getComputedStyle(el);
        if (cs.display === "none" || cs.visibility === "hidden" || Number.parseFloat(String(cs.opacity ?? "1")) <= 0.05) continue;
      } catch { /* ignore style probe errors */ }
    }
    if (r.left < minLeft) minLeft = r.left;
  }
  return minLeft;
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
  readonly initialState?: MascotVisualState; readonly livelyMotion?: boolean; readonly onLayoutChange?: () => void;
}
export interface MascotAnchorController {
  readonly host: HTMLElement; readonly bubbleHost: HTMLElement; readonly microPill: HTMLElement; readonly fanHost: HTMLElement;
  setState(state: MascotVisualState): void; setSkin(skin: MascotSkin): void; setLively(lively: boolean): void;
  setMicroPill(pill: MascotMicroPill | null): void; setFanAim(idx: number | null): void; getRightAvail(): number; triggerPoke?(): void;
  refresh(): void; dispose(): void;
}

export function createMascotAnchor(opts: MascotAnchorOptions = {}): MascotAnchorController {
  const doc = opts.document ?? (typeof document !== "undefined" ? document : null);
  if (!doc || typeof doc.createElement !== "function" || !doc.body) {
    throw new Error("mascot_anchor_unavailable");
  }
  let skin: MascotSkin = opts.initialSkin ?? "muse-3d";
  let state: MascotVisualState = opts.initialState ?? "idle";
  let lively = opts.livelyMotion !== false;
  let disposed = false, sawShell = false, claudeStreak = 0, claudeLastClick = 0, rightAvail = 0, lastClaudeHtml = "";
  let rafId = 0, pokeRafId = 0, timer: ReturnType<typeof setTimeout> | null = null;
  let claudeStreakTimer: ReturnType<typeof setTimeout> | null = null, claudeDanceTimer: ReturnType<typeof setTimeout> | null = null, claudePokeTimer: ReturnType<typeof setTimeout> | null = null;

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
  microPillEl.addEventListener("click", onPillClick); host.appendChild(microPillEl);
  const fanHost = doc.createElement("div"); fanHost.className = "t3-comp-fan-host"; fanHost.hidden = true; host.appendChild(fanHost);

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
    pokeRafId = 0; claudeStreak = 0; claudeLastClick = 0;
    if (claudePokeTimer) { clearTimeout(claudePokeTimer); claudePokeTimer = null; }
    if (claudeDanceTimer) { clearTimeout(claudeDanceTimer); claudeDanceTimer = null; }
    if (claudeStreakTimer) { clearTimeout(claudeStreakTimer); claudeStreakTimer = null; }
    host.classList.remove("t3-comp-poke", "t3-comp-claude-dance");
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
      const nextHtml = renderClaudePixelSvg(state, lively);
      if (nextHtml !== lastClaudeHtml || !button.innerHTML?.includes("t3-comp-claude-stage")) { button.innerHTML = nextHtml; lastClaudeHtml = nextHtml; }
    } else {
      lastClaudeHtml = ""; cancelClaudePoke();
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

  const fireClaudePoke = (dance: boolean): void => {
    if (pokeRafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(pokeRafId);
    pokeRafId = 0;
    if (claudePokeTimer) { clearTimeout(claudePokeTimer); claudePokeTimer = null; }
    if (dance) {
      claudeStreak = 0; if (claudeStreakTimer) { clearTimeout(claudeStreakTimer); claudeStreakTimer = null; }
      if (claudeDanceTimer) { clearTimeout(claudeDanceTimer); claudeDanceTimer = null; }
      host.classList.remove("t3-comp-poke", "t3-comp-claude-dance");
    } else { host.classList.remove("t3-comp-poke"); }
    const restart = (): void => {
      pokeRafId = 0; if (disposed || skin !== "claude-pixel" || !lively) return;
      if (dance) {
        host.classList.add("t3-comp-claude-dance");
        claudeDanceTimer = setTimeout(() => { claudeDanceTimer = null; host.classList.remove("t3-comp-claude-dance"); }, 2400);
      } else {
        host.classList.add("t3-comp-poke");
        claudePokeTimer = setTimeout(() => { claudePokeTimer = null; host.classList.remove("t3-comp-poke"); }, 700);
      }
    };
    if (typeof requestAnimationFrame === "function") pokeRafId = requestAnimationFrame(restart); else restart();
  };
  const onButtonClick = (): void => {
    if (skin === "muse-3d" && hybrid) { hybrid.notePoke(); }
    else if (skin === "claude-pixel" && lively) {
      const now = Date.now();
      claudeStreak = now - claudeLastClick <= 1800 ? claudeStreak + 1 : 1; claudeLastClick = now;
      if (claudeStreakTimer) clearTimeout(claudeStreakTimer);
      claudeStreakTimer = setTimeout(() => { claudeStreakTimer = null; claudeStreak = 0; }, 1800);
      fireClaudePoke(claudeStreak >= 3);
    }
    opts.onClick?.();
  };
  button.addEventListener("click", onButtonClick);

  const applyLayout = (rect: NonNullable<ReturnType<typeof rectOf>>): void => {
    const hostLeft = skin === "muse-3d" ? Math.max(0, rect.right - 52) : Math.max(0, rect.right - 66);
    const hostTop = skin === "muse-3d" ? Math.max(0, rect.top - 32) : Math.max(0, rect.top - 52);
    host.style.left = `${hostLeft}px`; host.style.top = `${hostTop}px`;
    const vw = view?.innerWidth || 0, vh = view?.innerHeight || 0;
    if (vw > 0) {
      const fanH = fanLayoutHeights(readFanItemCount(host)), mascotRight = Math.max(rect.right, hostLeft + (skin === "muse-3d" ? 40 : 64));
      const edgeOf = (top?: number, bottom?: number): number => { const l = findRightObstacleLeft(doc, view, mascotRight, vw, top, bottom); return Math.floor((l < vw ? l : vw) - 12); };
      const clearRightEdge = edgeOf(), fanBottom = hostTop + (skin === "muse-3d" ? 31 : 60), fanClearRightEdge = edgeOf(Math.max(0, fanBottom - fanH.rightBandH), fanBottom + fanH.rightBottomPad);
      const lowTop = Math.max(hostTop + (skin === "muse-3d" ? 24 : 44), rect.top - 4), lowBottom = lowTop + fanH.rightLowH;
      rightAvail = fanH.rightBottomPad === 0 || fanBottom >= fanH.rightBandH ? Math.max(0, Math.floor(fanClearRightEdge - mascotRight - 12)) : 0;
      const lowClear = rightAvail < 164 && vh > 0 && lowBottom <= vh - 8 ? edgeOf(lowTop, lowBottom) : -1;
      const useLow = lowClear >= 0 && Math.max(0, Math.floor(lowClear - mascotRight - 12)) >= 164;
      if (useLow) { host.dataset["fanRightLow"] = "1"; host.style.setProperty?.("--t3-comp-fan-low-top", `${Math.max(20, Math.round(lowTop - hostTop))}px`); }
      else { delete host.dataset["fanRightLow"]; host.style.removeProperty?.("--t3-comp-fan-low-top"); }
      host.style.setProperty?.("--t3-comp-fan-max-w", `${Math.max(120, Math.min(276, Math.floor((useLow ? lowClear : fanClearRightEdge) - mascotRight) - (useLow ? 24 : 44)))}px`);
      host.style.setProperty?.("--t3-comp-above-fan-w", `${Math.max(160, Math.min(300, Math.floor(mascotRight - 16)))}px`);
      const panelRightAvail = Math.max(0, Math.floor(vw - mascotRight - 24));
      if (panelRightAvail >= 400) {
        const rightW = Math.min(920, panelRightAvail), suggestW = Math.min(580, rightW), desiredLeft = Math.round(mascotRight + 12), maxLeft = clearRightEdge - suggestW >= desiredLeft ? clearRightEdge - suggestW : vw - suggestW - 12;
        host.dataset["bubblePlacement"] = "right";
        host.style.setProperty?.("--t3-comp-right-w", `${rightW}px`); host.style.setProperty?.("--t3-comp-suggest-left", `${Math.max(12, Math.min(vw - suggestW - 12, maxLeft, desiredLeft))}px`);
      } else {
        host.dataset["bubblePlacement"] = "above"; host.style.removeProperty?.("--t3-comp-suggest-left");
        host.style.setProperty?.("--t3-comp-above-bottom", `${Math.max(162, Math.round(vh - hostTop + 14))}px`);
        host.style.setProperty?.("--t3-comp-above-max-h", `${Math.max(280, Math.round(hostTop - 68))}px`);
      }
      syncBubblePlacementClasses(bubbleHost.querySelector?.(".t3-comp-bubble"), host);
    } else { rightAvail = 0; delete host.dataset["fanRightLow"]; host.style.removeProperty?.("--t3-comp-fan-low-top"); }
  };
  registerMascotFanRelayout(host, () => {
    if (disposed || isComposerOccludedByModal(doc)) return;
    const shell = findMainComposerShell(doc), rect = shell ? rectOf(shell) : null;
    if (shell && rect) applyLayout(rect);
  });
  const position = (): void => {
    if (disposed) return;
    const shell = findMainComposerShell(doc), rect = shell ? rectOf(shell) : null;
    if (isComposerOccludedByModal(doc)) { host.hidden = true; hybrid?.syncVisibility(); opts.onLayoutChange?.(); return; }
    if (!shell || !rect) {
      const keepBubble = sawShell && (bubbleHost.childElementCount ?? bubbleHost.children?.length ?? 0) > 0;
      host.hidden = !keepBubble; button.hidden = keepBubble; microPillEl.hidden = keepBubble || !microPillEl.textContent;
      hybrid?.syncVisibility(); opts.onLayoutChange?.(); return;
    }
    sawShell = true; host.hidden = false; button.hidden = false; microPillEl.hidden = !microPillEl.textContent;
    applyLayout(rect); hybrid?.syncVisibility(); opts.onLayoutChange?.();
    if (skin === "muse-3d" && hybrid) {
      let editorEl: Element | null = null;
      try { editorEl = shell.querySelector?.('[data-testid="composer-editor"]') ?? shell.querySelector?.("textarea") ?? shell.querySelector?.("input") ?? null; } catch { editorEl = null; }
      hybrid.attachInputTarget(editorEl);
    }
  };
  const schedule = (): void => {
    if (disposed) return;
    if (typeof requestAnimationFrame === "function") { if (!rafId) rafId = requestAnimationFrame(() => { rafId = 0; position(); }); return; }
    if (!timer) timer = setTimeout(() => { timer = null; position(); }, 50);
  };
  const view = doc.defaultView ?? (typeof window !== "undefined" ? window : null);
  const onViewportChange = (): void => schedule();
  view?.addEventListener?.("resize", onViewportChange); view?.addEventListener?.("scroll", onViewportChange, true);
  let mutation: MutationObserver | null = null;
  if (typeof MutationObserver === "function") {
    try {
      mutation = new MutationObserver(() => schedule());
      mutation.observe(doc.body, { childList: true, subtree: true, attributes: false });
      for (const id of ["t3-sidecar-hub-root", "t3-hub-settings-panel"]) {
        const panel = doc.getElementById?.(id);
        if (panel) mutation.observe(panel, { attributes: true, attributeFilter: ["class", "hidden"] });
      }
    } catch { mutation = null; }
  }
  doc.body.appendChild(host); renderVisual(); position();
  return {
    host, bubbleHost, microPill: microPillEl, fanHost,
    setState(next: MascotVisualState): void { if (disposed) return; if (next === state) { renderVisual(); return; } state = next; renderVisual(); },
    setSkin(next: MascotSkin): void { if (disposed) return; skin = next; renderVisual(); position(); },
    setLively(next: boolean): void { if (disposed) return; lively = next; if (!next) cancelClaudePoke(); hybrid?.setLively(next); renderVisual(); },
    setFanAim(idx: number | null): void {
      if (disposed) return;
      if (idx === 0 || idx === 1 || idx === 2 || idx === 3) { const v = String(idx); host.dataset["fanAim"] = v; host.setAttribute?.("data-fan-aim", v); }
      else { delete host.dataset["fanAim"]; host.removeAttribute?.("data-fan-aim"); }
    },
    getRightAvail: (): number => rightAvail,
    triggerPoke(): void { if (disposed) return; if (skin === "claude-pixel") { if (lively) fireClaudePoke(false); } else if (skin === "muse-3d") { hybrid?.notePoke(); } },
    setMicroPill(pill: MascotMicroPill | null): void {
      if (disposed) return;
      if (!pill || !pill.text) { microPillEl.textContent = ""; microPillEl.hidden = true; return; }
      microPillEl.textContent = pill.text; microPillEl.className = `t3-comp-micro-pill is-${pill.tone}`; microPillEl.hidden = button.hidden;
    },
    refresh(): void { if (disposed) return; renderVisual(); schedule(); },
    dispose(): void {
      if (disposed) return; disposed = true; registerMascotFanRelayout(host, null); lastClaudeHtml = ""; delete host.dataset["fanAim"]; host.removeAttribute?.("data-fan-aim");
      cancelClaudePoke(); hybrid?.dispose(); hybrid = null;
      button.removeEventListener("click", onButtonClick); microPillEl.removeEventListener("click", onPillClick);
      view?.removeEventListener?.("resize", onViewportChange); view?.removeEventListener?.("scroll", onViewportChange, true);
      mutation?.disconnect(); mutation = null;
      if (rafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(rafId); rafId = 0;
      if (timer) clearTimeout(timer); timer = null; host.remove();
    },
  };
}
