// Candidate store for inline ghost-text prompt suggestions and the 4-direction radial fan strip.
// Tracks auto (sequence-scoped) vs manual (exchange-scoped) validity and suspend state.

import type { CompanionThreadState } from "./types";

export interface FanLayoutHeights {
  readonly rightBandH: number;
  readonly rightBottomPad: number;
  readonly rightLowH: number;
  readonly aboveMinTop: number;
}
/** Dynamic obstacle/clearance heights derived from fan CSS; <=3 items preserves legacy 132/116/112 thresholds. */
export function fanLayoutHeights(itemCount: number): FanLayoutHeights {
  const extra = Math.max(0, Math.floor(itemCount) - 3);
  return {
    // 4 items: 144.8px stack + 55.0px upward reach from idx=0 rotate(-11.5deg) at 276px max-w ≈ 200px (+4px margin = 204px).
    rightBandH: 132 + extra * 72,
    rightBottomPad: extra > 0 ? 22 : 0,
    rightLowH: 116 + extra * 34,
    aboveMinTop: 112 + extra * 40,
  };
}
const mascotRelayoutFns = new WeakMap<HTMLElement, () => void>();
export function registerMascotFanRelayout(mascotHost: HTMLElement, fn: (() => void) | null): void {
  if (fn) mascotRelayoutFns.set(mascotHost, fn);
  else mascotRelayoutFns.delete(mascotHost);
}
export function relayoutMascotForFan(mascotHost: HTMLElement | null | undefined): boolean {
  const fn = mascotHost ? mascotRelayoutFns.get(mascotHost) : undefined;
  if (!fn) return false;
  fn();
  return true;
}
export function readFanItemCount(host: HTMLElement): number {
  const raw = host.dataset?.["fanItemCount"] || host.getAttribute?.("data-fan-item-count") || "";
  const n = Number.parseInt(String(raw), 10);
  return Number.isFinite(n) && n > 0 ? n : 0;
}

export type SuggestionSource = "auto" | "manual";

export interface SuggestionCandidateInput {
  readonly text: string;
  readonly scopeSignature: string;
  readonly sourceSequence?: number | null;
  readonly exchangeId?: string | null;
  readonly source: SuggestionSource;
}

export interface SuggestionCandidate {
  readonly id: string;
  readonly text: string;
  readonly scopeSignature: string;
  readonly sourceSequence: number | null;
  readonly exchangeId: string | null;
  readonly source: SuggestionSource;
  readonly generation: number;
}

export interface GhostCandidateQuery {
  readonly sourceSequence?: number | null;
  readonly exchangeId?: string | null;
  readonly scopeSignature: string;
}

export function isCandidateCurrentFor(
  candidate: SuggestionCandidate | null,
  q: GhostCandidateQuery,
): boolean {
  if (!candidate) return false;
  if (candidate.scopeSignature !== q.scopeSignature) return false;
  if (candidate.source === "auto") {
    return candidate.sourceSequence !== null && candidate.sourceSequence === (q.sourceSequence ?? null);
  }
  return candidate.exchangeId !== null && candidate.exchangeId === (q.exchangeId ?? null);
}

export interface GhostCandidateStore {
  set(input: SuggestionCandidateInput): SuggestionCandidate;
  current(): SuggestionCandidate | null;
  suspend(): void;
  resume(): void;
  isSuspended(): boolean;
  invalidate(): void;
  generation(): number;
  isCurrentFor(q: GhostCandidateQuery): boolean;
}

export function createGhostCandidateStore(): GhostCandidateStore {
  let candidate: SuggestionCandidate | null = null;
  let generation = 0;
  let suspended = false;
  return {
    set(input: SuggestionCandidateInput): SuggestionCandidate {
      generation += 1;
      candidate = {
        id: `cand-${generation}`,
        text: input.text,
        scopeSignature: input.scopeSignature,
        sourceSequence: input.sourceSequence ?? null,
        exchangeId: input.exchangeId ? String(input.exchangeId) : null,
        source: input.source,
        generation,
      };
      suspended = false;
      return candidate;
    },
    current(): SuggestionCandidate | null {
      return candidate;
    },
    suspend(): void {
      suspended = true;
    },
    resume(): void {
      suspended = false;
    },
    isSuspended(): boolean {
      return suspended;
    },
    invalidate(): void {
      candidate = null;
      suspended = false;
      generation += 1;
    },
    generation(): number {
      return generation;
    },
    isCurrentFor(q: GhostCandidateQuery): boolean {
      return isCandidateCurrentFor(candidate, q);
    },
  };
}

// ---- Borderless 4-direction radial fan strip (coexists with inline Tab ghost) ----

export type TabDirectionTone = "green" | "amber" | "blue" | "purple";
export type FanStripStyle = "fan" | "step" | "ghost";
export const FAN_STYLE_KEY = "t3-comp-fan-style-v1";
export function narrowFanStyle(v: unknown): FanStripStyle { return v === "step" || v === "ghost" ? v : "fan"; }
function fanStyleStorage(): Storage | null {
  try { return globalThis.window?.localStorage ?? globalThis.localStorage ?? null; } catch { return null; }
}
export function readSavedFanStyle(): FanStripStyle {
  try { return narrowFanStyle(fanStyleStorage()?.getItem(FAN_STYLE_KEY)); } catch { return "fan"; }
}
export function writeSavedFanStyle(style: FanStripStyle): void {
  try { fanStyleStorage()?.setItem(FAN_STYLE_KEY, narrowFanStyle(style)); } catch {}
}
export function applyFanStyleToHost(host: HTMLElement | null | undefined, style?: FanStripStyle): FanStripStyle {
  const resolved = style ? narrowFanStyle(style) : readSavedFanStyle();
  if (host) {
    if (host.dataset) host.dataset["fanStyle"] = resolved;
    host.setAttribute?.("data-fan-style", resolved);
  }
  return resolved;
}
export const FAN_STYLE_MODE_CSS: string = [
  `.t3-comp-fan-item.is-tone-green{--fan-tone:#10b981}.t3-comp-fan-item.is-tone-amber{--fan-tone:#f59e0b}.t3-comp-fan-item.is-tone-blue{--fan-tone:#3b82f6}.t3-comp-fan-item.is-tone-purple{--fan-tone:#a855f7}`,
  `.t3-comp-fan-host[data-fan-style][data-hover-idx="0"] .t3-comp-fan-ray[data-ray-idx="0"],.t3-comp-fan-host[data-fan-style][data-hover-idx="1"] .t3-comp-fan-ray[data-ray-idx="1"],.t3-comp-fan-host[data-fan-style][data-hover-idx="2"] .t3-comp-fan-ray[data-ray-idx="2"],.t3-comp-fan-host[data-fan-style][data-hover-idx="3"] .t3-comp-fan-ray[data-ray-idx="3"]{opacity:.9;stroke-width:1.7}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-ray{stroke-dasharray:2 5;opacity:.24}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item{position:relative;overflow:hidden;border-radius:9px;padding:6px 12px;border-color:color-mix(in srgb,var(--t3-comp-border) 82%,transparent);box-shadow:0 1px 2px rgba(15,23,42,.04),0 6px 16px -8px rgba(15,23,42,.11);--step-x:0px;transform:translateX(var(--step-x)) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item::before{content:"";position:absolute;left:0;top:7px;bottom:7px;width:2.5px;border-radius:0 3px 3px 0;background:var(--fan-tone,#10b981);opacity:.72;transition:opacity .18s ease,width .18s ease}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="0"]{--step-x:0px}.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="1"]{--step-x:10px}.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="2"]{--step-x:20px}.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item[data-fan-idx="3"]{--step-x:30px}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item:focus-visible{transform:translateX(calc(var(--step-x) + 6px)) rotate(0deg);opacity:1;border-color:color-mix(in srgb,var(--fan-tone,#10b981) 52%,var(--t3-comp-border));box-shadow:0 0 0 1px color-mix(in srgb,var(--fan-tone,#10b981) 16%,transparent),0 4px 12px rgba(15,23,42,.08),0 14px 26px -12px rgba(15,23,42,.18)}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"]::before,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"]::before,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"]::before,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"]::before,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item:focus-visible::before{opacity:1;width:3.5px}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-ray{stroke-dasharray:2 6;opacity:.22}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item{position:relative;gap:6px;padding:6px 10px;background:transparent;backdrop-filter:none;-webkit-backdrop-filter:none;border:0;border-bottom:1px solid rgba(24,24,27,.16);border-radius:8px 8px 0 0;box-shadow:none;transform:rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-dot{box-shadow:0 0 0 3px color-mix(in srgb,var(--fan-tone,#10b981) 16%,transparent);transition:transform .2s ease,box-shadow .2s ease}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-tag{font-size:10.5px;font-weight:600;letter-spacing:.01em;color:var(--fan-tone,#10b981)}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-tag::after{content:"·";margin-left:5px;opacity:.45;color:var(--t3-comp-secondary)}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-label{font-weight:500;color:var(--t3-comp-ink)}`,
  `.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item:focus-visible{opacity:1;transform:translateX(6px) rotate(0deg);background:rgba(255,255,255,.84);backdrop-filter:blur(12px);-webkit-backdrop-filter:blur(12px);border:0;border-bottom:1.5px solid var(--fan-tone,#10b981);border-radius:9px 9px 2px 2px;box-shadow:0 1px 2px rgba(15,23,42,.04),0 6px 16px -8px rgba(15,23,42,.11)}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item:focus-visible .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"] .t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item:focus-visible .t3-comp-fan-dot{transform:scale(1.18);box-shadow:0 0 0 4px color-mix(in srgb,var(--fan-tone,#10b981) 24%,transparent)}`,
  `.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-hint,.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-hint{color:var(--fan-tone,#10b981);padding:1px 6px;border-radius:999px;border:1px solid color-mix(in srgb,var(--fan-tone,#10b981) 32%,transparent);background:color-mix(in srgb,var(--t3-comp-bg) 94%,var(--fan-tone,#10b981) 6%)}`,
  `@media (prefers-color-scheme:dark){.t3-comp-fan-host[data-fan-style="step"] .t3-comp-fan-item{box-shadow:0 2px 6px rgba(0,0,0,.28),0 8px 18px -10px rgba(0,0,0,.45)}.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item{border-bottom:1px solid rgba(255,255,255,.2)}.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-style="ghost"] .t3-comp-fan-item:focus-visible{background:rgba(37,37,46,.74);box-shadow:0 2px 6px rgba(0,0,0,.28),0 8px 18px -10px rgba(0,0,0,.45)}}`,
  `.t3-comp-motion-off .t3-comp-fan-item::before,.t3-comp-motion-off .t3-comp-fan-dot,.t3-comp-motion-off .t3-comp-fan-host[data-fan-style] .t3-comp-fan-item{transition:none!important;animation:none!important}`,
  `@media (prefers-reduced-motion:reduce){.t3-comp-fan-item::before,.t3-comp-fan-dot,.t3-comp-fan-host[data-fan-style] .t3-comp-fan-item{transition:none!important;animation:none!important}}`,
  `.t3-comp-fan-host[data-fan-placement="above"]{left:auto;right:0;bottom:calc(100% + 6px);align-items:flex-end;justify-content:flex-end}`,
  `.t3-comp-skin-muse-3d .t3-comp-fan-host[data-fan-placement="above"]{bottom:calc(100% + 8px)}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-rays{display:none}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-stack{align-items:flex-end;gap:5px;padding-top:16px}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-dismiss{left:auto;right:0}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-item,.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-item,.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-item{max-width:min(280px,var(--t3-comp-above-fan-w,260px));padding:5px 10px;transform-origin:right center;--step-x:0px;transform:translateX(0px) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-item[data-fan-idx],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-item[data-fan-idx],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-item[data-fan-idx]{--step-x:0px;transform:translateX(0px) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="above"] .t3-comp-fan-item:focus-visible,.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="step"] .t3-comp-fan-item:focus-visible,.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="above"][data-fan-style="ghost"] .t3-comp-fan-item:focus-visible{transform:translateX(-4px) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"]{left:calc(100% + 12px);right:auto;top:var(--t3-comp-fan-low-top,48px);bottom:auto;align-items:flex-start}`,
  `.t3-comp-skin-muse-3d .t3-comp-fan-host[data-fan-placement="right-low"]{left:calc(100% + 22px);top:var(--t3-comp-fan-low-top,28px);bottom:auto}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-rays{display:none}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack{align-items:flex-start;gap:6px;padding-top:14px}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-dismiss{left:0;right:auto}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-item,.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-item,.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-item{padding:5px 10px;transform-origin:left center;--step-x:0px;transform:translateX(0px) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-item[data-fan-idx],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-item[data-fan-idx],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-item[data-fan-idx]{--step-x:0px;transform:translateX(0px) rotate(0deg)}`,
  `.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="right-low"] .t3-comp-fan-item:focus-visible,.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="step"] .t3-comp-fan-item:focus-visible,.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="0"] .t3-comp-fan-item[data-fan-idx="0"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="1"] .t3-comp-fan-item[data-fan-idx="1"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="2"] .t3-comp-fan-item[data-fan-idx="2"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-stack[data-hover-idx="3"] .t3-comp-fan-item[data-fan-idx="3"],.t3-comp-fan-host[data-fan-placement="right-low"][data-fan-style="ghost"] .t3-comp-fan-item:focus-visible{transform:translateX(6px) rotate(0deg)}`,
].join("\n");
export interface TabDirection { readonly tag: string; readonly tone: TabDirectionTone; readonly label: string; readonly prompt: string; }
export interface FanDirectionsBatch { readonly key: string; readonly items: readonly TabDirection[]; }

const DEFAULT_FAN_TAGS: readonly [string, string, string, string] = ["推进", "优化", "探讨", "土豆姐"];
const RISK_FAN_TAGS: readonly [string, string, string] = ["推荐", "方案 B", "方案 C"];
const DEFAULT_FAN_TONES: readonly [TabDirectionTone, TabDirectionTone, TabDirectionTone, TabDirectionTone] = ["green", "amber", "blue", "purple"];
const MAX_DISMISSED_FAN_KEYS = 64;
const REDACTED_PLACEHOLDER_RE = /\{\{[A-Z][A-Z0-9_]*_[0-9a-f]{8,}\}\}/i;

function isPlainObject(v: unknown): v is Record<string, unknown> { return Boolean(v) && typeof v === "object" && !Array.isArray(v); }
function isFanTone(v: unknown): v is TabDirectionTone { return v === "green" || v === "amber" || v === "blue" || v === "purple"; }
function defaultEscHtml(v: unknown): string {
  return String(v ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}
function parseFanIdx(raw: string | null | undefined): number | null {
  return raw === "0" ? 0 : raw === "1" ? 1 : raw === "2" ? 2 : raw === "3" ? 3 : null;
}

export function narrowTabDirections(raw: unknown): readonly TabDirection[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>(), out: TabDirection[] = [];
  for (const entry of raw) {
    if (out.length >= 4 || !isPlainObject(entry)) continue;
    const label = typeof entry["label"] === "string" ? entry["label"].trim() : "";
    const prompt = typeof entry["prompt"] === "string" ? entry["prompt"].trim() : "";
    if (!label || !prompt || seen.has(prompt)) continue;
    const tag = (typeof entry["tag"] === "string" ? entry["tag"].trim() : "") || DEFAULT_FAN_TAGS[out.length]!;
    if (REDACTED_PLACEHOLDER_RE.test(tag) || REDACTED_PLACEHOLDER_RE.test(label) || REDACTED_PLACEHOLDER_RE.test(prompt)) continue;
    seen.add(prompt);
    const tone: TabDirectionTone = isFanTone(entry["tone"]) ? entry["tone"] : DEFAULT_FAN_TONES[out.length]!;
    out.push({ tag, tone, label, prompt });
  }
  return out;
}

export function deriveFanDirections(state: { readonly threadState?: CompanionThreadState | null }): FanDirectionsBatch | null {
  const ts = state.threadState;
  if (!ts) return null;
  const alert = ts.riskAlert;
  if (alert && Array.isArray(alert.options) && alert.options.length >= 2) {
    const rawRisk: Array<{ tag: string; tone: TabDirectionTone; label: string; prompt: string }> = [];
    for (const opt of alert.options) {
      if (rawRisk.length >= 3) break;
      const label = typeof opt?.label === "string" ? opt.label.trim() : "";
      if (!label) continue;
      const summary = typeof opt?.summary === "string" ? opt.summary.trim() : "";
      const idx = rawRisk.length;
      rawRisk.push({ tag: RISK_FAN_TAGS[idx] ?? "方案", tone: DEFAULT_FAN_TONES[idx] ?? "blue", label, prompt: summary ? `${label}：${summary}` : label });
    }
    const items = narrowTabDirections(rawRisk);
    if (items.length >= 2) return { key: `risk:${alert.sequence}:${alert.fingerprint}`, items };
  }
  const tab = ts.tabSuggestion, sync = ts.sync;
  if (tab && sync && sync.sequence === tab.sequence && sync.state !== "running" && sync.state !== "waiting_user") {
    const items = narrowTabDirections(tab.directions);
    if (items.length >= 1) return { key: `tab:${tab.sequence}`, items };
  }
  return null;
}

export interface FanSuggestionsDeps {
  readonly host: HTMLElement; readonly mascotHost: HTMLElement; readonly esc?: (value: unknown) => string;
  readonly getThreadState: () => CompanionThreadState | null; readonly isBubbleVisible: () => boolean;
  readonly isTaskRunning: () => boolean; readonly isAutopilotEffective: () => boolean; readonly isComposerEmpty: () => boolean;
  readonly getRightAvail: () => number; readonly getViewportWidth?: () => number;
  readonly onPick: (item: TabDirection) => boolean | Promise<boolean>; readonly setFanAim: (idx: number | null) => void;
  readonly onFilled?: () => void; readonly onSuspendGhost?: () => void;
}
export interface FanSuggestionsController { sync(): void; reset(): void; isVisible(): boolean; currentItems(): readonly TabDirection[]; dispose(): void; }

function setHostHidden(el: HTMLElement, hidden: boolean): void {
  el.hidden = hidden; if (hidden) el.setAttribute?.("hidden", ""); else el.removeAttribute?.("hidden");
}
function setDataAttr(el: HTMLElement | null, attr: string, dsKey: string, value: string | null): void {
  if (!el) return;
  if (value === null) { if (el.dataset) delete el.dataset[dsKey]; el.removeAttribute?.(attr); }
  else { if (el.dataset) el.dataset[dsKey] = value; el.setAttribute?.(attr, value); }
}

export function createFanSuggestionsController(deps: FanSuggestionsDeps): FanSuggestionsController {
  const { host, mascotHost } = deps, escFn = deps.esc ?? defaultEscHtml;
  const doc = host.ownerDocument ?? (typeof document !== "undefined" ? document : null);
  let disposed = false, visible = false, picking = false, pickToken = 0, currentKey: string | null = null, items: readonly TabDirection[] = [];
  let filledKey: string | null = null, sawNonEmptyAfterFill = false, lastRenderSig = "", stackEl: HTMLElement | null = null;
  const dismissedKeys = new Set<string>();
  setHostHidden(host, true); applyFanStyleToHost(host);

  const setHover = (idx: number | null): void => {
    const val = idx === 0 || idx === 1 || idx === 2 || idx === 3 ? String(idx) : null;
    setDataAttr(stackEl, "data-hover-idx", "hoverIdx", val); setDataAttr(host, "data-hover-idx", "hoverIdx", val);
    deps.setFanAim(val === null ? null : idx);
  };
  const hide = (): void => { setHover(null); visible = false; setHostHidden(host, true); };
  const recordDismiss = (key: string): void => {
    dismissedKeys.delete(key); dismissedKeys.add(key);
    while (dismissedKeys.size > MAX_DISMISSED_FAN_KEYS) {
      const oldest = dismissedKeys.values().next().value; if (oldest === undefined) break; dismissedKeys.delete(oldest);
    }
  };
  const pickItem = (idx: number): void => {
    if (disposed || picking) return;
    const item = items[idx], keyAtClick = currentKey;
    if (!item || !keyAtClick) return;
    picking = true; const token = ++pickToken;
    let res: boolean | Promise<boolean>;
    try { res = deps.onPick(item); } catch { picking = false; sync(); return; }
    void Promise.resolve(res).then(
      (filled) => {
        if (token === pickToken) picking = false;
        if (disposed || token !== pickToken) return;
        if (filled === true && currentKey === keyAtClick) {
          filledKey = keyAtClick; sawNonEmptyAfterFill = false;
          hide(); deps.onSuspendGhost?.(); deps.onFilled?.();
        } else { sync(); }
      },
      () => { if (token === pickToken) picking = false; if (!disposed && token === pickToken) sync(); },
    );
  };
  const dismissCurrent = (): void => { if (disposed || !currentKey) return; recordDismiss(currentKey); hide(); };

  const render = (nextItems: readonly TabDirection[]): void => {
    if (!doc || typeof doc.createElement !== "function") return;
    const svgH = Math.max(40, nextItems.length * 40), originY = Math.round(svgH * 0.62);
    const svg = typeof doc.createElementNS === "function" ? doc.createElementNS("http://www.w3.org/2000/svg", "svg") : doc.createElement("svg");
    svg.setAttribute("class", "t3-comp-fan-rays"); svg.setAttribute("viewBox", `0 0 28 ${svgH}`);
    svg.setAttribute("width", "28"); svg.setAttribute("height", String(svgH));
    svg.setAttribute("aria-hidden", "true"); svg.setAttribute("focusable", "false");
    svg.innerHTML = nextItems.map((it, i) => {
      const targetY = nextItems.length === 1 ? Math.round(svgH / 2) : 16 + Math.round((i * (svgH - 34)) / (nextItems.length - 1));
      return `<path class="t3-comp-fan-ray is-tone-${it.tone}" data-ray-idx="${i}" d="M0 ${originY} Q 14 ${Math.round((originY + targetY) / 2)} 28 ${targetY}" stroke-dasharray="3 3" fill="none"/>`;
    }).join("");
    const stack = doc.createElement("div");
    stack.className = "t3-comp-fan-stack"; stack.setAttribute("role", "group"); stack.setAttribute("aria-label", "下一步方向建议");
    const dismissBtn = doc.createElement("button");
    dismissBtn.className = "t3-comp-fan-dismiss"; dismissBtn.type = "button";
    dismissBtn.setAttribute("data-fan-action", "dismiss"); dismissBtn.setAttribute("aria-label", "暂时收起方向建议");
    dismissBtn.textContent = "×"; stack.appendChild(dismissBtn);
    nextItems.forEach((item, i) => {
      const btn = doc.createElement("button");
      btn.className = `t3-comp-fan-item is-tone-${item.tone}`; btn.type = "button";
      btn.setAttribute("data-fan-idx", String(i)); btn.setAttribute("data-fan-action", "fill"); btn.setAttribute("title", item.prompt);
      const dot = doc.createElement("span"); dot.className = "t3-comp-fan-dot"; dot.setAttribute("aria-hidden", "true");
      const tag = doc.createElement("span"); tag.className = "t3-comp-fan-tag"; tag.innerHTML = escFn(item.tag);
      const label = doc.createElement("span"); label.className = "t3-comp-fan-label"; label.innerHTML = escFn(item.label);
      const hint = doc.createElement("span"); hint.className = "t3-comp-fan-hint"; hint.setAttribute("aria-hidden", "true"); hint.textContent = "↵ 回填";
      btn.appendChild(dot); btn.appendChild(tag); btn.appendChild(label); btn.appendChild(hint); stack.appendChild(btn);
    });
    host.innerHTML = ""; host.appendChild(svg); host.appendChild(stack); stackEl = stack; applyFanStyleToHost(host);
  };

  const findFanItem = (target: unknown): HTMLElement | null => {
    const el = target as Element | null;
    return el && typeof el.closest === "function" ? (el.closest("[data-fan-idx]") as HTMLElement | null) : null;
  };
  const onPointerOver = (ev: Event): void => {
    if (disposed || !visible) return;
    const idx = parseFanIdx(findFanItem(ev.target)?.getAttribute?.("data-fan-idx"));
    if (idx !== null) setHover(idx);
  };
  const onPointerLeave = (): void => { if (!disposed) setHover(null); };
  const onFocusIn = (ev: Event): void => { onPointerOver(ev); };
  const onFocusOut = (ev: Event): void => {
    if (disposed) return;
    const next = (ev as FocusEvent).relatedTarget as Node | null;
    if (next && typeof host.contains === "function" && host.contains(next)) return;
    setHover(null);
  };
  const onClick = (ev: Event): void => {
    if (disposed) return;
    const el = ev.target as Element | null;
    const actionEl = el && typeof el.closest === "function" ? (el.closest("[data-fan-action]") as HTMLElement | null) : null;
    if (!actionEl) return;
    const action = actionEl.getAttribute?.("data-fan-action");
    if (action === "dismiss") { ev.preventDefault?.(); ev.stopPropagation?.(); dismissCurrent(); return; }
    if (action === "fill") {
      const idx = parseFanIdx(actionEl.getAttribute?.("data-fan-idx"));
      if (idx !== null) { ev.preventDefault?.(); ev.stopPropagation?.(); pickItem(idx); }
    }
  };
  const onKeyDown = (ev: Event): void => {
    if (disposed || !visible) return;
    const ke = ev as KeyboardEvent; if (ke.isComposing) return;
    if (ke.key === "Escape") { ev.preventDefault?.(); ev.stopPropagation?.(); dismissCurrent(); return; }
    if (ke.key !== "Enter" && ke.key !== " ") return;
    const idx = parseFanIdx(findFanItem(ev.target)?.getAttribute?.("data-fan-idx"));
    if (idx !== null) { ev.preventDefault?.(); ev.stopPropagation?.(); pickItem(idx); }
  };

  // All event listeners live strictly on .t3-comp-fan-host — zero window/document/editorEl listeners.
  host.addEventListener("pointerover", onPointerOver); host.addEventListener("pointerleave", onPointerLeave);
  host.addEventListener("focusin", onFocusIn); host.addEventListener("focusout", onFocusOut);
  host.addEventListener("click", onClick); host.addEventListener("keydown", onKeyDown);

  const sync = (): void => {
    if (disposed) return; applyFanStyleToHost(host);
    const ts = deps.getThreadState(), derived = deriveFanDirections({ threadState: ts }), composerEmpty = deps.isComposerEmpty();
    if (filledKey !== null && derived && filledKey !== derived.key) { filledKey = null; sawNonEmptyAfterFill = false; }
    if (filledKey !== null && derived && filledKey === derived.key) {
      if (!composerEmpty) sawNonEmptyAfterFill = true;
      else if (sawNonEmptyAfterFill) { filledKey = null; sawNonEmptyAfterFill = false; }
    }
    const nextCount = derived ? derived.items.length : 0;
    const prevCountAttr = mascotHost.dataset?.["fanItemCount"] || mascotHost.getAttribute?.("data-fan-item-count") || null;
    const nextCountAttr = nextCount > 0 ? String(nextCount) : null;
    if (prevCountAttr !== nextCountAttr) {
      setDataAttr(mascotHost, "data-fan-item-count", "fanItemCount", nextCountAttr);
      relayoutMascotForFan(mascotHost);
    }
    const fanH = fanLayoutHeights(nextCount);
    const vw = deps.getViewportWidth ? deps.getViewportWidth() : 0, rightAvail = deps.getRightAvail();
    const rawTop = String(mascotHost.style?.top ?? "").trim(), parsedTop = rawTop ? Number.parseFloat(rawTop) : Number.NaN;
    const rightLow = mascotHost.dataset?.["fanRightLow"] === "1" || mascotHost.getAttribute?.("data-fan-right-low") === "1";
    const placement: "right" | "right-low" | "above" | null = vw === 0 || rightAvail >= 164 ? "right" : rightLow ? "right-low" : vw >= 520 && (!Number.isFinite(parsedTop) || parsedTop >= fanH.aboveMinTop) ? "above" : null;
    if (!derived || deps.isBubbleVisible() || mascotHost.hidden === true || placement === null || !ts || ts.muted === true || deps.isTaskRunning() || ts.sync?.state === "running" || deps.isAutopilotEffective() || !composerEmpty || dismissedKeys.has(derived.key) || filledKey === derived.key) {
      if (!derived) { currentKey = null; items = []; }
      hide(); return;
    }
    setDataAttr(host, "data-fan-placement", "fanPlacement", placement);
    currentKey = derived.key; items = derived.items;
    const sig = `${derived.key}|${JSON.stringify(derived.items)}`;
    if (sig !== lastRenderSig) { render(derived.items); lastRenderSig = sig; }
    visible = true; setHostHidden(host, false);
  };
  const syncFanItemCountClear = (): void => {
    if (mascotHost.dataset?.["fanItemCount"] || mascotHost.getAttribute?.("data-fan-item-count")) {
      setDataAttr(mascotHost, "data-fan-item-count", "fanItemCount", null);
      relayoutMascotForFan(mascotHost);
    }
  };
  const reset = (): void => {
    pickToken += 1; picking = false; dismissedKeys.clear(); filledKey = null; sawNonEmptyAfterFill = false;
    currentKey = null; items = []; lastRenderSig = ""; stackEl = null; syncFanItemCountClear(); hide();
  };
  const dispose = (): void => {
    if (disposed) return; disposed = true; pickToken += 1; picking = false; syncFanItemCountClear(); hide();
    host.removeEventListener("pointerover", onPointerOver); host.removeEventListener("pointerleave", onPointerLeave);
    host.removeEventListener("focusin", onFocusIn); host.removeEventListener("focusout", onFocusOut);
    host.removeEventListener("click", onClick); host.removeEventListener("keydown", onKeyDown);
    stackEl = null; lastRenderSig = ""; currentKey = null; items = []; host.innerHTML = "";
  };
  return { sync, reset, isVisible: (): boolean => visible, currentItems: (): readonly TabDirection[] => items, dispose };
}
