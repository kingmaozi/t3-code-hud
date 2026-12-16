import { isActiveHudInstance } from "./ws-rpc";
import type {
  AssistantStreamSnapshot,
  SessionSpeedState,
  StatsSnapshot,
  StreamSamplerState,
  TurnSpeedState,
  TurnSpeedView,
} from "./types";

export function createHudTurnSpeedState(routeKey?: string): TurnSpeedState {
  return {
    route: String(routeKey || ""),
    active: false,
    awaitingFreshSample: false,
    baselineStepCount: null,
    lastIdleStepCount: null,
    baselineMessageId: "",
    baselineCaptured: false,
    baselineProvider: "",
  };
}

export function resolveHudTurnSpeed(
  state: TurnSpeedState,
  stats: StatsSnapshot | null | undefined,
  liveTps: number | null | undefined,
  routeKey?: string,
  liveSample?:
    | boolean
    | {
        messageId?: string;
        liveSampleConfirmedNewTurn?: boolean;
        confirmedNewTurn?: boolean;
        confirmed?: boolean;
      }
    | null,
): TurnSpeedView {
  const route = String(routeKey ?? stats?.threadId ?? stats?.nonThreadRoute ?? "");
  const routeChanged = state.route !== route;
  if (routeChanged) {
    state.route = route;
    state.active = false;
    state.awaitingFreshSample = false;
    state.baselineStepCount = null;
    state.lastIdleStepCount = null;
    state.baselineMessageId = "";
    state.baselineCaptured = false;
    state.baselineProvider = "";
  }
  let liveMessageId = "";
  let liveSampleConfirmedNewTurn: boolean | null = null;
  if (typeof liveSample === "boolean") {
    liveSampleConfirmedNewTurn = liveSample;
  } else if (liveSample && typeof liveSample === "object") {
    liveMessageId = String(liveSample.messageId || "");
    if (typeof liveSample.liveSampleConfirmedNewTurn === "boolean") liveSampleConfirmedNewTurn = liveSample.liveSampleConfirmedNewTurn;
    else if (typeof liveSample.confirmedNewTurn === "boolean") liveSampleConfirmedNewTurn = liveSample.confirmedNewTurn;
    else if (typeof liveSample.confirmed === "boolean") liveSampleConfirmedNewTurn = liveSample.confirmed;
  }
  const currentProvider = String(stats?.provider || stats?.driver || "");

  const stepCount = typeof stats?.stepCount === "number" && Number.isFinite(stats.stepCount) ? stats.stepCount : null;
  const running = Boolean(stats?.ok && stats.isRunning);
  const providerMatches = !state.baselineProvider || !currentProvider || state.baselineProvider === currentProvider;
  const liveRate = !routeChanged && providerMatches && typeof liveTps === "number" && Number.isFinite(liveTps) && liveTps > 0 ? liveTps : null;
  let started = false;

  if (running && !state.active) {
    state.active = true;
    state.awaitingFreshSample = false;
    state.baselineStepCount = state.lastIdleStepCount ?? stepCount;
    started = true;
  }
  if (!running && state.active) {
    state.active = false;
    state.awaitingFreshSample = true;
  }

  if (running) {
    if (liveRate != null) {
      const baselineMessageId = state.baselineMessageId ? String(state.baselineMessageId) : "";
      const baselineProvider = state.baselineProvider ? String(state.baselineProvider) : "";
      if (started) {
        const confirmed =
          state.baselineCaptured === true &&
          liveSampleConfirmedNewTurn === true &&
          liveMessageId !== "" &&
          liveMessageId !== baselineMessageId &&
          (!baselineProvider || !currentProvider || baselineProvider === currentProvider);
        if (confirmed) return { kind: "estimated", value: liveRate, routeChanged, started };
      } else if (!(state.baselineCaptured === true && baselineMessageId !== "" && liveMessageId !== "" && liveMessageId === baselineMessageId)) {
        return { kind: "estimated", value: liveRate, routeChanged, started };
      }
    }
    const currentEstimate = Number(stats?.speed?.currentTurnEstimateTps);
    if (Number.isFinite(currentEstimate) && currentEstimate > 0) return { kind: "estimated", value: currentEstimate, routeChanged, started };
    return { kind: "waiting", value: null, routeChanged, started };
  }

  if (liveRate != null) {
    if (!state.active && !state.awaitingFreshSample) {
      state.active = true;
      state.baselineStepCount = state.lastIdleStepCount ?? stepCount;
      started = true;
    }
    return { kind: "estimated", value: liveRate, routeChanged, started };
  }

  if (state.awaitingFreshSample) {
    const freshTurn = stepCount != null && state.baselineStepCount != null && stepCount > state.baselineStepCount;
    if (!freshTurn) return { kind: "none", value: null, routeChanged, started };
    state.awaitingFreshSample = false;
  }

  const lastTurnTps = Number(stats?.speed?.lastDecodeTps);
  const view: TurnSpeedView =
    Number.isFinite(lastTurnTps) && lastTurnTps > 0
      ? { kind: "turn", value: lastTurnTps, routeChanged, started }
      : { kind: "none", value: null, routeChanged, started };
  if (!state.active && !state.awaitingFreshSample && stepCount != null) state.lastIdleStepCount = stepCount;
  return view;
}

export function formatHudTurnSpeed(
  view: TurnSpeedView | null | undefined,
  labels: { approx: string; turn: string; waiting: string },
): string {
  if (view?.kind === "estimated" && view.value != null) return `${labels.approx}${view.value.toFixed(1)} tok/s`;
  if (view?.kind === "turn" && view.value != null) return `${labels.turn} ${view.value.toFixed(1)} tok/s`;
  if (view?.kind === "waiting") return labels.waiting;
  return "-- tok/s";
}

export function createHudSessionSpeedState(): SessionSpeedState {
  return { route: "", threadId: "", provider: "", kind: "unknown", value: null };
}

export function resolveHudSessionSpeed(
  state: SessionSpeedState,
  stats: StatsSnapshot | null | undefined,
  routeKey?: string,
): { kind: SessionSpeedState["kind"]; value: number | null } {
  const route = String(routeKey || "");
  const clear = (): void => {
    state.threadId = "";
    state.provider = "";
    state.kind = "unknown";
    state.value = null;
  };
  if (state.route !== route) {
    state.route = route;
    clear();
  }
  if (stats?.nonThreadRoute === "new") {
    clear();
    state.kind = "new";
    state.value = 0;
  } else if (stats?.ok) {
    const threadId = String(stats.threadId || "");
    const provider = String(stats.provider || "");
    if (state.threadId && threadId && state.threadId !== threadId) clear();
    if (state.kind === "new") {
      state.kind = "unknown";
      state.value = null;
    }
    if (state.kind === "last" && state.provider && provider && state.provider !== provider) {
      state.kind = "unknown";
      state.value = null;
    }
    if (threadId) state.threadId = threadId;
    if (provider) state.provider = provider;
    const valid = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value > 0;
    if (valid(stats.speed?.tokPerSec)) {
      state.kind = "average";
      state.value = stats.speed.tokPerSec;
    } else if (state.kind !== "average" && valid(stats.speed?.lastDecodeTps)) {
      state.kind = "last";
      state.value = stats.speed.lastDecodeTps;
    } else if (state.kind === "unknown" && stats.turnCount === 0 && stats.tokens?.output === 0) {
      state.kind = "new";
      state.value = 0;
    }
  }
  return { kind: state.kind, value: state.value };
}

export function isCurrentStatsSnapshot(
  requestId: number,
  latestRequestId: number,
  requestedRoute: unknown,
  currentRoute: unknown,
): boolean {
  if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return false;
  return requestId === latestRequestId && String(requestedRoute ?? "") === String(currentRoute ?? "");
}

type StreamNodeLike = Node & {
  hidden?: boolean;
  open?: boolean;
  offsetParent?: Element | null;
  isConnected?: boolean;
  tagName?: string;
  localName?: string;
  style?: CSSStyleDeclaration | string;
  dataset?: DOMStringMap;
  innerText?: string;
  children?: HTMLCollection;
  parent?: StreamNodeLike | null;
  getAttribute?: (name: string) => string | null;
  querySelectorAll?: (selector: string) => NodeListOf<Element> | StreamNodeLike[];
  checkVisibility?: (options?: { checkOpacity?: boolean; checkVisibilityCSS?: boolean; contentVisibilityAuto?: boolean }) => boolean;
};

export function isHiddenStreamNode(
  el: StreamNodeLike | null,
  root: Node | null,
  cache?: WeakMap<object, boolean>,
): boolean {
  let cur: StreamNodeLike | null = el;
  const trail: StreamNodeLike[] = [];
  const finish = (hidden: boolean): boolean => {
    if (cache) for (const node of trail) cache.set(node, hidden);
    return hidden;
  };
  for (let guard = 0; cur && guard < 128; guard++) {
    if (cache?.has(cur)) return finish(cache.get(cur) as boolean);
    if (cur.nodeType === 1) trail.push(cur);
    try {
      if (cur.nodeType !== 3) {
        if (cur.hidden === true || cur.getAttribute?.("hidden") != null || cur.getAttribute?.("aria-hidden") === "true") return finish(true);
        const tag = String(cur.tagName || cur.localName || cur.nodeName || "").toLowerCase();
        if (tag === "details" && cur.open !== true && cur.getAttribute?.("open") == null) return finish(true);
        const style = cur.style;
        if (style && typeof style !== "string") {
          const inlineDisplay = String(style.display || "");
          if (inlineDisplay === "none" || style.visibility === "hidden" || style.visibility === "collapse") return finish(true);
        } else if (typeof style === "string") {
          if (/display\s*:\s*none|visibility\s*:\s*(hidden|collapse)/i.test(style)) return finish(true);
        }
        // Fast path: checkVisibility({ checkVisibilityCSS: true }) verifies
        // stylesheet display/visibility without calling getComputedStyle.
        // Otherwise (or when checkVisibility returns false, e.g. display:contents)
        // consult getComputedStyle at most once per unique node/ancestor via cache.
        let visOk: boolean | null = null;
        if (typeof cur.checkVisibility === "function") {
          try {
            visOk = cur.checkVisibility({ checkVisibilityCSS: true });
          } catch {
            visOk = null;
          }
        }
        if (visOk !== true) {
          const view = cur.ownerDocument?.defaultView;
          const computed =
            typeof view?.getComputedStyle === "function"
              ? view.getComputedStyle(cur as unknown as Element)
              : typeof getComputedStyle === "function"
                ? getComputedStyle(cur as unknown as Element)
                : null;
          const cDisplay = computed?.display || "";
          const cVis = computed?.visibility || "";
          const cPos = computed?.position || "";
          if (cDisplay === "none" || cVis === "hidden" || cVis === "collapse") return finish(true);
          if (visOk === false && cur.isConnected !== false && cDisplay !== "contents") return finish(true);
          if (
            cur.offsetParent === null &&
            tag !== "html" &&
            tag !== "body" &&
            cur.isConnected !== false &&
            cPos !== "fixed" &&
            cDisplay !== "contents"
          ) {
            return finish(true);
          }
        }
      }
    } catch {
      // ignore
    }
    if (cur === root) break;
    cur = (cur.parentElement || cur.parentNode || cur.parent || null) as StreamNodeLike | null;
  }
  return finish(false);
}

export function visibleStreamText(
  el: StreamNodeLike | null,
  root: Node | null,
  cache?: WeakMap<object, boolean>,
): string {
  const seen = cache || new WeakMap<object, boolean>();
  const collect = (node: StreamNodeLike | null): string => {
    if (!node || isHiddenStreamNode(node, root, seen)) return "";
    if (node.nodeType === 3) return String(node.textContent || node.nodeValue || "");
    const kids = node.childNodes?.length ? node.childNodes : node.children;
    if (kids?.length) return Array.from(kids, (k) => collect(k as StreamNodeLike)).join("");
    try {
      return typeof node.innerText !== "string" ? String(node.textContent || "") : node.innerText;
    } catch {
      return "";
    }
  };
  return collect(el);
}

export function getAssistantStreamSnapshot(chatCol: Element | null | undefined): AssistantStreamSnapshot | null {
  if (!chatCol || typeof chatCol.querySelectorAll !== "function") return null;
  let nodes: StreamNodeLike[];
  try {
    nodes = Array.from(chatCol.querySelectorAll('[data-message-role], [data-timeline-row-kind="thinking"]')) as unknown as StreamNodeLike[];
  } catch {
    return null;
  }
  const attr = (node: StreamNodeLike | null | undefined, name: string, key: string): string =>
    node?.getAttribute?.(name) || node?.dataset?.[key] || "";
  const role = (node: StreamNodeLike | null | undefined): string => attr(node, "data-message-role", "messageRole");
  const fiberTurnId = (node: StreamNodeLike | null | undefined): string => {
    try {
      const rec = node as unknown as Record<string, unknown> | null;
      for (const k of Object.keys(rec || {})) {
        if (!k.startsWith("__reactFiber$") && !k.startsWith("__reactProps$")) continue;
        let cur = rec?.[k] as Record<string, unknown> | null | undefined;
        for (let depth = 0; cur && depth < 5; depth++) {
          const props = (cur.memoizedProps || cur) as Record<string, unknown>;
          const row = props?.row as Record<string, unknown> | undefined;
          const message = props?.message as Record<string, unknown> | undefined;
          const item = props?.item as Record<string, unknown> | undefined;
          const tid =
            props?.turnId ||
            props?.providerTurnId ||
            row?.turnId ||
            row?.providerTurnId ||
            message?.turnId ||
            item?.providerTurnId;
          if (typeof tid === "string" && tid.trim()) return tid.trim();
          cur = (cur.return || null) as Record<string, unknown> | null;
        }
      }
    } catch {
      // ignore
    }
    return "";
  };
  const nodeTurnId = (node: StreamNodeLike | null | undefined): string =>
    attr(node, "data-turn-id", "turnId") || attr(node, "data-provider-turn-id", "providerTurnId") || fiberTurnId(node);
  const hiddenCache = new WeakMap<object, boolean>();
  let lastUserIdx = -1;
  for (let i = 0; i < nodes.length; i++) if (role(nodes[i]) === "user") lastUserIdx = i;
  let turnNodes = nodes
    .slice(lastUserIdx + 1)
    .filter((node) => role(node) === "assistant" || attr(node, "data-timeline-row-kind", "timelineRowKind") === "thinking");
  let visible = turnNodes.filter((node) => !isHiddenStreamNode(node, chatCol, hiddenCache));
  if (!visible.length) return null;
  let unboundedNoUser = false;
  const tail = visible[visible.length - 1]!;
  const tailTurnId = nodeTurnId(tail);
  let lockedTurnId: string | null = tailTurnId || null;
  let start = nodes.indexOf(tail);
  while (start > lastUserIdx + 1) {
    const prev = nodes[start - 1];
    const rowTurnId = nodeTurnId(prev);
    if (lockedTurnId && rowTurnId !== lockedTurnId) break;
    if (!lockedTurnId && rowTurnId) lockedTurnId = rowTurnId;
    start--;
  }
  if (lastUserIdx === -1 && !lockedTurnId) {
    if (nodes.length !== 1 || visible.length !== 1) return null;
    unboundedNoUser = true;
  }
  const tailIdx = nodes.indexOf(tail);
  turnNodes = turnNodes.filter((node) => nodes.indexOf(node) >= start && nodes.indexOf(node) <= tailIdx);
  visible = turnNodes.filter((node) => !isHiddenStreamNode(node, chatCol, hiddenCache));
  const rowId = (node: StreamNodeLike | null | undefined): string =>
    attr(node, "data-message-id", "messageId") || attr(node, "data-timeline-row-id", "timelineRowId");
  const messageId = String(rowId(turnNodes.find((node) => rowId(node)) || visible[0]));
  const snapshotTurnId = lockedTurnId;
  const texts: string[] = [];
  for (const node of visible) {
    let text = visibleStreamText(node, chatCol, hiddenCache);
    const extras = node.querySelectorAll?.('[data-streaming="true"], [data-thinking="true"], [class*="streaming"], [class*="thinking"]') || [];
    for (const extra of extras) {
      const extraText = visibleStreamText(extra as unknown as StreamNodeLike, chatCol, hiddenCache);
      if (extraText && !text.includes(extraText)) text += extraText;
    }
    texts.push(text);
  }
  return { messageId, turnId: snapshotTurnId, text: texts.join("\n"), unboundedNoUser, hasUserAnchor: lastUserIdx >= 0 };
}

export function canSampleHudStream(
  stats: StatsSnapshot | null | undefined,
  snapshot: AssistantStreamSnapshot | null | undefined,
): boolean {
  if (!(stats?.ok === true && stats.isRunning === true && Boolean(snapshot))) return false;
  const hasExplicitList = Array.isArray(stats.activeTurnIds);
  const activeIds = hasExplicitList
    ? (stats.activeTurnIds || []).filter(Boolean).map(String)
    : stats.activeTurnId != null && String(stats.activeTurnId) !== ""
      ? [String(stats.activeTurnId)]
      : null;
  const snapTurnId = String(snapshot?.turnId || "");
  if (hasExplicitList) {
    if (!activeIds || activeIds.length === 0 || !snapTurnId || !activeIds.includes(snapTurnId)) return false;
  } else if (activeIds) {
    if (!snapTurnId || !activeIds.includes(snapTurnId)) return false;
  } else if (snapTurnId) {
    return false;
  }
  return true;
}

export function createHudStreamSampler(): StreamSamplerState {
  return { samples: [], messageId: "", provider: "", lastGrowthAt: 0, liveTps: null };
}

export function advanceHudStreamSampler(
  sampler: StreamSamplerState,
  snapshot: AssistantStreamSnapshot | null | undefined,
  now: number,
  enabled: boolean,
  estimateTokens: (text: string) => number,
): { liveTps: number | null; changed: boolean; stalled: boolean } {
  const previousRate = sampler.liveTps;
  const clear = (stalled = false) => {
    const changed = sampler.liveTps != null || sampler.samples.length > 0;
    sampler.samples = [];
    sampler.messageId = "";
    sampler.provider = "";
    sampler.lastGrowthAt = 0;
    sampler.liveTps = null;
    return { liveTps: null, changed, stalled };
  };
  if (!enabled || !snapshot) return clear();

  const messageId = String(snapshot.messageId || "");
  if (sampler.messageId && messageId && sampler.messageId !== messageId) {
    sampler.samples = [];
    sampler.lastGrowthAt = 0;
    sampler.liveTps = null;
  }
  if (messageId) sampler.messageId = messageId;

  const estTok = estimateTokens(snapshot.text);
  if (sampler.samples.length > 0) {
    const prev = sampler.samples[sampler.samples.length - 1]!;
    if (estTok > prev.tok + 1.2) {
      sampler.lastGrowthAt = now;
    } else if (estTok < prev.tok - 20) {
      sampler.samples = [{ t: now, tok: estTok }];
      sampler.lastGrowthAt = 0;
      sampler.liveTps = null;
      return { liveTps: null, changed: previousRate != null, stalled: false };
    }
  }
  sampler.samples.push({ t: now, tok: estTok });
  while (sampler.samples.length > 1 && now - sampler.samples[0]!.t > 1600) sampler.samples.shift();

  if (sampler.lastGrowthAt > 0 && now - sampler.lastGrowthAt <= 1300 && sampler.samples.length >= 2) {
    const first = sampler.samples[0]!;
    const last = sampler.samples[sampler.samples.length - 1]!;
    const dt = (last.t - first.t) / 1000;
    const dTok = last.tok - first.tok;
    if (dt >= 0.22 && dTok >= 1.8) {
      const inst = Math.min(950, dTok / dt);
      sampler.liveTps = sampler.liveTps != null ? sampler.liveTps * 0.55 + inst * 0.45 : inst;
    }
  } else if (sampler.liveTps != null && now - sampler.lastGrowthAt > 1400) {
    return clear(true);
  }

  return { liveTps: sampler.liveTps, changed: sampler.liveTps !== previousRate, stalled: false };
}
