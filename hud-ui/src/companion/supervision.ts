// L1 continuous-supervision trigger: decides when an automatic analyze may
// fire and owns the fallback throttled refresh. Results only ever surface as
// a suggestion bubble — this module never fills or sends anything itself.

import { isRecord, type CompanionSettings, type CompanionThreadState } from "./types";

export interface SupervisionSnapshot {
  readonly threadState: CompanionThreadState | null;
  readonly settings: CompanionSettings | null;
  readonly busyOp: string | null;
}

export interface SupervisionDeps {
  readonly isDisposed: () => boolean;
  readonly epoch: () => number;
  readonly snapshot: () => SupervisionSnapshot;
  readonly runAnalyze: (mode: "verdict" | "translate_question" | "director", opts: { readonly automatic: true }) => Promise<void>;
  readonly refresh: () => Promise<void>;
  readonly isDocumentHidden: () => boolean;
  readonly later: (fn: () => void, delay: number) => ReturnType<typeof setTimeout>;
  readonly cancelTimer: (tid: ReturnType<typeof setTimeout>) => void;
  readonly now?: () => number;
  readonly isAutopilotEffective?: () => boolean;
  readonly scopeSignature?: () => string;
  readonly isComposerEmpty?: () => boolean;
  readonly hasLiveSuggestion?: () => boolean;
  readonly wasSuggestionDismissed?: (sequence: number) => boolean;
}

export interface SupervisionController {
  /** Re-evaluate the trigger after a fresh thread-state load. */
  maybeRun(): Promise<void>;
  /** Record that the document transitioned to hidden even if maybeRun never runs in background. */
  markHidden(): void;
  /** Feed a task-runtime isRunning sample; returns true on a true->false edge. */
  onTaskRuntime(running: boolean | null): boolean;
  startFallback(): void;
  dispose(): void;
}

const FALLBACK_MS = 15000;
const EDGE_RETRY_MS = 1200;
const MAX_EDGE_RETRIES = 3;
const FRESH_WINDOW_MS = 5 * 60 * 1000;

interface EpochState {
  epoch: number;
  scopeSig: string;
  busy: boolean;
  sequence: number;
  firstSequence: number | null;
  firstLastMessageAtMs: number | null;
  pendingEdge: boolean;
  edgeRetries: number;
  lastRunning: boolean | null;
  sawHidden: boolean;
}

export function createSupervisionController(deps: SupervisionDeps): SupervisionController {
  const newEpochState = (epoch: number, scopeSig: string): EpochState => ({
    epoch, scopeSig, busy: false, sequence: -1,
    firstSequence: null, firstLastMessageAtMs: null, pendingEdge: false, edgeRetries: 0, lastRunning: null, sawHidden: false,
  });
  let current: EpochState = newEpochState(deps.epoch(), deps.scopeSignature?.() ?? "");
  const coldStartTriedKeys = new Set<string>();
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let edgeRetryTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const isDisposed = (): boolean => disposed || deps.isDisposed();
  const cancelEdgeRetry = (): void => {
    if (edgeRetryTimer !== null) {
      deps.cancelTimer(edgeRetryTimer);
      edgeRetryTimer = null;
    }
  };
  const syncEpoch = (): EpochState => {
    const epoch = deps.epoch();
    const sig = deps.scopeSignature?.() ?? "";
    if (epoch !== current.epoch) {
      cancelEdgeRetry();
      const carryEdge = Boolean(sig && sig === current.scopeSig && current.pendingEdge);
      current = newEpochState(epoch, sig);
      if (carryEdge) current.pendingEdge = true;
    } else if (!current.scopeSig && sig) {
      current.scopeSig = sig;
    }
    return current;
  };

  const maybeRun = async (): Promise<void> => {
    if (isDisposed()) return;
    const run = syncEpoch();
    if (deps.isDocumentHidden()) {
      run.sawHidden = true;
      cancelEdgeRetry();
    }
    if (run.busy) return;
    let { threadState, settings, busyOp } = deps.snapshot();
    if (!threadState?.supervising || threadState.muted) return;
    let sync = threadState.sync;
    if (!sync) return;
    const wakeCatchUp = run.sawHidden;
    if (!deps.isDocumentHidden()) run.sawHidden = false;
    if (run.firstSequence === null) {
      run.firstSequence = sync.sequence;
      run.firstLastMessageAtMs = typeof threadState.lastMessageAtMs === "number" && Number.isFinite(threadState.lastMessageAtMs)
        ? threadState.lastMessageAtMs
        : null;
    }
    const maxRounds = settings?.supervision.maxRounds ?? 5;
    const autopilotEffective = deps.isAutopilotEffective
      ? deps.isAutopilotEffective()
      : settings?.supervision.l2AutoSendExperimental === true;
    let withinRoundBudget = !autopilotEffective || threadState.rounds < maxRounds;
    const nowMs = (deps.now ?? Date.now)();
    const lastMsgMs = threadState.lastMessageAtMs;
    const recentMessage = typeof lastMsgMs === "number" && Number.isFinite(lastMsgMs) && lastMsgMs > 0
      && (nowMs - lastMsgMs) <= FRESH_WINDOW_MS;
    const msgAdvanced =
      (run.firstSequence !== null && sync.sequence > run.firstSequence && sync.changed > 0) ||
      (typeof lastMsgMs === "number" && run.firstLastMessageAtMs !== null && lastMsgMs > run.firstLastMessageAtMs);
    const fresh = run.pendingEdge || msgAdvanced || recentMessage || autopilotEffective;
    if (
      !deps.isDocumentHidden() &&
      withinRoundBudget &&
      (sync.state === "candidate_done" || sync.state === "waiting_user" || sync.state === "idle") &&
      sync.sequence > 0 &&
      sync.sequence > threadState.analyzedThrough &&
      run.sequence !== sync.sequence &&
      busyOp !== "analyze"
    ) {
      if (fresh) {
        run.busy = true;
        run.sequence = sync.sequence;
        run.pendingEdge = false;
        try {
          await deps.runAnalyze(sync.state === "waiting_user" ? "translate_question" : "director", { automatic: true });
        } catch {
          // runAnalyze surfaces its own errors; the trigger must never throw.
        } finally {
          run.busy = false;
        }
        if (isDisposed() || deps.epoch() !== run.epoch) return;
        const after = deps.snapshot();
        threadState = after.threadState;
        settings = after.settings;
        busyOp = after.busyOp;
        if (!threadState?.supervising || threadState.muted || !threadState.sync) {
          if (deps.isDocumentHidden()) cancelEdgeRetry();
          return;
        }
        sync = threadState.sync;
        const nextMaxRounds = settings?.supervision.maxRounds ?? 5;
        const nextAutopilot = deps.isAutopilotEffective
          ? deps.isAutopilotEffective()
          : settings?.supervision.l2AutoSendExperimental === true;
        withinRoundBudget = !nextAutopilot || threadState.rounds < nextMaxRounds;
      } else {
        const sig = deps.scopeSignature?.() ?? "";
        const coldKey = sig ? `${sig}:${sync.sequence}` : "";
        const neverAnalyzed = threadState.analyzedThrough === 0;
        const realAdvance = sync.changed > 0 && run.firstSequence !== null && sync.sequence > run.firstSequence;
        if (
          sig &&
          !coldStartTriedKeys.has(coldKey) &&
          (sync.state === "candidate_done" || sync.state === "idle") &&
          sync.sequence > threadState.analyzedThrough &&
          typeof lastMsgMs === "number" && Number.isFinite(lastMsgMs) && lastMsgMs > 0 &&
          !autopilotEffective &&
          settings?.supervision.l2AutoSendExperimental !== true &&
          !threadState.tabSuggestion &&
          (neverAnalyzed || wakeCatchUp || realAdvance) &&
          deps.isComposerEmpty?.() === true &&
          deps.hasLiveSuggestion?.() === false &&
          deps.wasSuggestionDismissed?.(sync.sequence) !== true
        ) {
          if (coldStartTriedKeys.size > 128) coldStartTriedKeys.clear();
          coldStartTriedKeys.add(coldKey);
          run.busy = true;
          run.sequence = sync.sequence;
          try {
            await deps.runAnalyze("director", { automatic: true });
          } catch {
            // runAnalyze surfaces its own errors; the trigger must never throw.
          } finally {
            run.busy = false;
          }
        }
      }
    }
    if (deps.isDocumentHidden()) {
      cancelEdgeRetry();
      if (sync.state === "interrupted") run.pendingEdge = false;
    } else if (run.pendingEdge && sync.state === "running") {
      if (
        withinRoundBudget &&
        busyOp !== "analyze" &&
        !deps.isDocumentHidden() &&
        run.edgeRetries < MAX_EDGE_RETRIES &&
        edgeRetryTimer === null
      ) {
        run.edgeRetries += 1;
        const atEpoch = run.epoch;
        edgeRetryTimer = deps.later(() => {
          edgeRetryTimer = null;
          if (isDisposed() || deps.epoch() !== atEpoch || deps.isDocumentHidden()) return;
          void deps.refresh();
        }, EDGE_RETRY_MS);
        if (isRecord(edgeRetryTimer) && typeof edgeRetryTimer["unref"] === "function") {
          const unref = edgeRetryTimer["unref"];
          unref.call(edgeRetryTimer);
        }
      }
    } else {
      cancelEdgeRetry();
      if (sync.state === "interrupted") run.pendingEdge = false;
    }
  };

  const onTaskRuntime = (running: boolean | null): boolean => {
    if (running === null) return false;
    const run = syncEpoch();
    const was = run.lastRunning;
    run.lastRunning = running;
    const edge = was === true && running === false;
    if (edge) {
      cancelEdgeRetry();
      run.pendingEdge = true;
      run.edgeRetries = 0;
    }
    return edge;
  };

  const scheduleFallback = (): void => {
    if (isDisposed()) return;
    fallbackTimer = deps.later(() => {
      fallbackTimer = null;
      if (isDisposed()) return;
      const { threadState } = deps.snapshot();
      if (threadState?.supervising && !threadState.muted && !deps.isDocumentHidden()) {
        void deps.refresh();
      }
      scheduleFallback();
    }, FALLBACK_MS);
    if (isRecord(fallbackTimer) && typeof fallbackTimer["unref"] === "function") {
      const unref = fallbackTimer["unref"];
      unref.call(fallbackTimer);
    }
  };

  const markHidden = (): void => {
    if (isDisposed()) return;
    const run = syncEpoch();
    run.sawHidden = true;
    cancelEdgeRetry();
  };

  return {
    maybeRun,
    markHidden,
    onTaskRuntime,
    startFallback(): void { scheduleFallback(); },
    dispose(): void {
      disposed = true;
      if (fallbackTimer !== null) { deps.cancelTimer(fallbackTimer); fallbackTimer = null; }
      cancelEdgeRetry();
    },
  };
}
