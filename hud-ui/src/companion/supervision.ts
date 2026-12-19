// L1 continuous-supervision & dual-track fast Tab prediction trigger: decides
// when fast tab:predict or automatic analyze may fire and owns the fallback
// throttled refresh. Results only ever surface as a suggestion — this module
// never fills or sends anything itself.

import { isRecord, type CompanionSettings, type CompanionThreadState } from "./types";

export type PredictTabResult = "shown" | "pending" | "skipped" | "retry";

export interface SupervisionSnapshot {
  readonly threadState: CompanionThreadState | null;
  readonly settings: CompanionSettings | null;
  readonly busyOp: string | null;
  readonly hasLiveSuggestion?: boolean;
  readonly lastFinal?: unknown;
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
  readonly isProtocolV3?: () => boolean;
  readonly predictTab?: (sequence: number) => Promise<PredictTabResult>;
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
  /** Report whether the current epoch observed an active running task. */
  isTaskRunning(): boolean;
  startFallback(): void;
  dispose(): void;
}

const FALLBACK_MS = 15000;
const EDGE_RETRY_MS = 1200;
const MAX_EDGE_RETRIES = 3;
const FRESH_WINDOW_MS = 5 * 60 * 1000;
const ANALYZE_RETRY_MS = 10_000;
const MAX_ANALYZE_RETRIES = 3;
const TAB_DEBOUNCE_MS = 150;
const TAB_RETRY_MS = 6_000;
const MAX_TAB_RETRIES = 3;
const TAB_PENDING_REFRESH_MS = 2_500;
const MAX_TAB_PENDING_REFRESHES = 18;

interface RetryState {
  count: number;
  nextAtMs: number;
}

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
  tabInflight: boolean;
  tabDebounceSeq: number;
}

function unrefTimer(tid: ReturnType<typeof setTimeout>): void {
  if (isRecord(tid) && typeof tid["unref"] === "function") {
    const unref = tid["unref"];
    unref.call(tid);
  }
}

export function createSupervisionController(deps: SupervisionDeps): SupervisionController {
  const newEpochState = (epoch: number, scopeSig: string): EpochState => ({
    epoch, scopeSig, busy: false, sequence: -1,
    firstSequence: null, firstLastMessageAtMs: null, pendingEdge: false, edgeRetries: 0, lastRunning: null, sawHidden: false,
    tabInflight: false, tabDebounceSeq: -1,
  });
  let current: EpochState = newEpochState(deps.epoch(), deps.scopeSignature?.() ?? "");
  const analyzeRetries = new Map<string, RetryState>();
  const coldStartSucceededKeys = new Set<string>();
  const coldRetries = new Map<string, RetryState>();
  const tabSucceededKeys = new Set<string>();
  const tabRetries = new Map<string, RetryState>();
  const tabPendingCounts = new Map<string, number>();
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let edgeRetryTimer: ReturnType<typeof setTimeout> | null = null;
  let tabDebounceTimer: ReturnType<typeof setTimeout> | null = null;
  let tabPendingRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  let tabTimerKey = "";
  let disposed = false;

  const isDisposed = (): boolean => disposed || deps.isDisposed();
  const isTaskRunning = (): boolean => deps.epoch() === current.epoch && current.lastRunning === true;
  const tabKeyOf = (ts: CompanionThreadState | null): string => (ts?.sync ? `${deps.scopeSignature?.() ?? ""}:${ts.sync.sequence}:${ts.generation}` : "");
  const nowMs = (): number => (deps.now ?? Date.now)();
  const recordRetry = (map: Map<string, RetryState>, key: string, backoffMs: number): number => {
    const prev = map.get(key);
    const count = (prev?.count ?? 0) + 1;
    if (map.size > 128) map.clear();
    map.set(key, { count, nextAtMs: nowMs() + backoffMs });
    return count;
  };
  const cancelEdgeRetry = (): void => { if (edgeRetryTimer !== null) { deps.cancelTimer(edgeRetryTimer); edgeRetryTimer = null; } };
  const cancelTabDebounce = (): void => { if (tabDebounceTimer !== null) { deps.cancelTimer(tabDebounceTimer); tabDebounceTimer = null; } current.tabDebounceSeq = -1; };
  const cancelTabPendingRefresh = (): void => { if (tabPendingRefreshTimer !== null) { deps.cancelTimer(tabPendingRefreshTimer); tabPendingRefreshTimer = null; } tabTimerKey = ""; };
  const cancelTabTimers = (): void => { cancelTabDebounce(); cancelTabPendingRefresh(); };
  const syncEpoch = (): EpochState => {
    const epoch = deps.epoch();
    const sig = deps.scopeSignature?.() ?? "";
    if (epoch !== current.epoch) {
      cancelEdgeRetry();
      cancelTabTimers();
      const prevSig = current.scopeSig;
      const carryEdge = Boolean(sig && sig === prevSig && current.pendingEdge);
      if (sig && prevSig && sig !== prevSig) {
        const prefix = `${sig}:`;
        for (const [k, v] of coldRetries) if (k.startsWith(prefix)) v.nextAtMs = 0;
        for (const [k, v] of tabRetries) if (k.startsWith(prefix)) v.nextAtMs = 0;
        for (const k of [...tabPendingCounts.keys()]) if (k.startsWith(prefix)) tabPendingCounts.delete(k);
      }
      current = newEpochState(epoch, sig);
      if (carryEdge) current.pendingEdge = true;
    } else if (!current.scopeSig && sig) {
      current.scopeSig = sig;
    }
    return current;
  };

  const canPredictTabNow = (
    ts: CompanionThreadState | null,
    settings: CompanionSettings | null,
    expectedSeq?: number,
  ): { readonly seq: number; readonly generation: number; readonly tabKey: string } | null => {
    if (!deps.predictTab || deps.isDocumentHidden() || isTaskRunning()) return null;
    if (!ts || ts.muted || ts.supervisionLevel === "l2") return null;
    if (deps.isProtocolV3?.() === false) return null;
    const autopilotEffective = deps.isAutopilotEffective
      ? deps.isAutopilotEffective()
      : settings?.supervision.l2AutoSendExperimental === true;
    if (autopilotEffective) return null;
    const sync = ts.sync;
    if (!sync || sync.sequence <= 0) return null;
    if (expectedSeq !== undefined && sync.sequence !== expectedSeq) return null;
    if (sync.state !== "idle" && sync.state !== "candidate_done") return null;
    if (ts.tabSuggestion && ts.tabSuggestion.sequence === sync.sequence) return null;
    if (deps.isComposerEmpty?.() !== true) return null;
    if (deps.hasLiveSuggestion?.() !== false) return null;
    if (deps.wasSuggestionDismissed?.(sync.sequence) === true) return null;
    const tabKey = tabKeyOf(ts);
    if (tabSucceededKeys.has(tabKey)) return null;
    const retry = tabRetries.get(tabKey);
    if (retry && (retry.count >= MAX_TAB_RETRIES || nowMs() < retry.nextAtMs)) return null;
    return { seq: sync.sequence, generation: ts.generation, tabKey };
  };

  const scheduleTabProbe = (
    atEpoch: number, targetSeq: number, atGen: number, tabKey: string, delayMs: number, clearRetryAt: boolean,
  ): void => {
    if (tabPendingRefreshTimer !== null) return;
    tabTimerKey = tabKey;
    tabPendingRefreshTimer = deps.later(() => {
      tabPendingRefreshTimer = null;
      tabTimerKey = "";
      if (isDisposed() || deps.epoch() !== atEpoch || deps.isDocumentHidden() || isTaskRunning()) return;
      if (deps.isProtocolV3?.() === false) return;
      const latest = deps.snapshot();
      const lts = latest.threadState;
      const ls = lts?.sync;
      if (!lts || lts.muted || lts.supervisionLevel === "l2" || lts.generation !== atGen || !ls || ls.sequence !== targetSeq) return;
      const ap = deps.isAutopilotEffective ? deps.isAutopilotEffective() : latest.settings?.supervision.l2AutoSendExperimental === true;
      if (ap || (lts.tabSuggestion && lts.tabSuggestion.sequence === targetSeq)) return;
      if (deps.isComposerEmpty?.() !== true || deps.hasLiveSuggestion?.() !== false) return;
      if (deps.wasSuggestionDismissed?.(targetSeq) === true) return;
      if (clearRetryAt) { const r = tabRetries.get(tabKey); if (r) r.nextAtMs = 0; }
      void deps.refresh();
    }, delayMs);
    unrefTimer(tabPendingRefreshTimer);
  };

  const recordTabRetry = (atEpoch: number, targetSeq: number, atGen: number, tabKey: string): void => {
    const count = recordRetry(tabRetries, tabKey, TAB_RETRY_MS);
    if (count < MAX_TAB_RETRIES && tabKeyOf(deps.snapshot().threadState) === tabKey) {
      scheduleTabProbe(atEpoch, targetSeq, atGen, tabKey, TAB_RETRY_MS, true);
    }
  };

  const maybePredictTab = (run: EpochState, ts: CompanionThreadState | null, settings: CompanionSettings | null): void => {
    const curKey = tabKeyOf(ts);
    if (tabPendingRefreshTimer !== null && (!ts || ts.muted || ts.supervisionLevel === "l2" || isTaskRunning() || tabTimerKey !== curKey || (ts.tabSuggestion && ts.tabSuggestion.sequence === ts.sync?.sequence))) {
      cancelTabPendingRefresh();
    }
    if (run.tabInflight || tabPendingRefreshTimer !== null) return;
    const eligible = canPredictTabNow(ts, settings);
    if (!eligible) {
      cancelTabDebounce();
      return;
    }
    if (tabDebounceTimer !== null && run.tabDebounceSeq === eligible.seq) return;
    cancelTabDebounce();
    const atEpoch = run.epoch;
    const targetSeq = eligible.seq;
    run.tabDebounceSeq = targetSeq;
    tabDebounceTimer = deps.later(() => {
      tabDebounceTimer = null;
      run.tabDebounceSeq = -1;
      if (isDisposed() || deps.epoch() !== atEpoch || run.tabInflight) return;
      const snap = deps.snapshot();
      const check = canPredictTabNow(snap.threadState, snap.settings, targetSeq);
      if (!check || !deps.predictTab) return;
      run.tabInflight = true;
      const predict = deps.predictTab;
      void Promise.resolve().then(() => predict(targetSeq)).then(
        (outcome) => {
          run.tabInflight = false;
          if (isDisposed() || deps.epoch() !== atEpoch) return;
          if (outcome === "shown") {
            if (tabSucceededKeys.size > 128) tabSucceededKeys.clear();
            tabSucceededKeys.add(check.tabKey);
            tabRetries.delete(check.tabKey);
            tabPendingCounts.delete(check.tabKey);
            cancelTabPendingRefresh();
          } else if (outcome === "pending") {
            const pCount = (tabPendingCounts.get(check.tabKey) ?? 0) + 1;
            if (pCount <= MAX_TAB_PENDING_REFRESHES && tabPendingRefreshTimer === null) {
              if (tabPendingCounts.size > 128) tabPendingCounts.clear();
              tabPendingCounts.set(check.tabKey, pCount);
              scheduleTabProbe(atEpoch, targetSeq, check.generation, check.tabKey, TAB_PENDING_REFRESH_MS, false);
            } else {
              recordTabRetry(atEpoch, targetSeq, check.generation, check.tabKey);
            }
          } else if (outcome === "retry") {
            recordTabRetry(atEpoch, targetSeq, check.generation, check.tabKey);
          } else {
            const latest = deps.snapshot();
            const latestKey = tabKeyOf(latest.threadState);
            if (latestKey && latestKey !== check.tabKey) maybePredictTab(run, latest.threadState, latest.settings);
          }
        },
        () => {
          run.tabInflight = false;
          if (isDisposed() || deps.epoch() !== atEpoch) return;
          recordTabRetry(atEpoch, targetSeq, check.generation, check.tabKey);
        },
      );
    }, TAB_DEBOUNCE_MS);
    unrefTimer(tabDebounceTimer);
  };

  const maybeRun = async (): Promise<void> => {
    if (isDisposed()) return;
    const run = syncEpoch();
    if (deps.isDocumentHidden()) {
      run.sawHidden = true;
      cancelEdgeRetry();
      cancelTabTimers();
    }
    let snap = deps.snapshot();
    let { threadState, settings, busyOp } = snap;
    // Dual-track fast Tab prediction runs before supervising/manualStopped/busy gates.
    maybePredictTab(run, threadState, settings);
    if (run.busy) return;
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
    const now = nowMs();
    const lastMsgMs = threadState.lastMessageAtMs;
    const recentMessage = typeof lastMsgMs === "number" && Number.isFinite(lastMsgMs) && lastMsgMs > 0
      && (now - lastMsgMs) <= FRESH_WINDOW_MS;
    const msgAdvanced =
      (run.firstSequence !== null && sync.sequence > run.firstSequence && sync.changed > 0) ||
      (typeof lastMsgMs === "number" && run.firstLastMessageAtMs !== null && lastMsgMs > run.firstLastMessageAtMs);
    const fresh = run.pendingEdge || msgAdvanced || recentMessage || autopilotEffective;
    const targetSeq = sync.sequence;
    const sig = deps.scopeSignature?.() ?? "";
    const analyzeKey = `${sig}:${targetSeq}`;
    if (
      !deps.isDocumentHidden() &&
      withinRoundBudget &&
      (sync.state === "candidate_done" || sync.state === "waiting_user" || sync.state === "idle") &&
      targetSeq > 0 &&
      targetSeq > threadState.analyzedThrough &&
      run.sequence !== targetSeq &&
      busyOp !== "analyze"
    ) {
      if (fresh) {
        const retry = analyzeRetries.get(analyzeKey) ?? coldRetries.get(analyzeKey);
        if (!retry || (retry.count < MAX_ANALYZE_RETRIES && now >= retry.nextAtMs)) {
          const wasPendingEdge = run.pendingEdge;
          const prevFinal = snap.lastFinal ?? null;
          run.busy = true;
          run.sequence = targetSeq;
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
          const afterTs = after.threadState;
          const finalUpdated = after.lastFinal !== undefined && after.lastFinal !== null && after.lastFinal !== prevFinal;
          const progressed = !afterTs || afterTs.analyzedThrough >= targetSeq || finalUpdated;
          if (!progressed) {
            run.sequence = -1;
            const nextCount = recordRetry(analyzeRetries, analyzeKey, ANALYZE_RETRY_MS);
            if (wasPendingEdge && nextCount < MAX_ANALYZE_RETRIES) run.pendingEdge = true;
          } else {
            analyzeRetries.delete(analyzeKey);
            coldRetries.delete(analyzeKey);
          }
          snap = after;
          threadState = afterTs;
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
        }
      } else {
        const coldKey = sig ? `${sig}:${targetSeq}` : "";
        const neverAnalyzed = threadState.analyzedThrough === 0;
        const realAdvance = sync.changed > 0 && run.firstSequence !== null && targetSeq > run.firstSequence;
        const coldRetry = coldKey ? coldRetries.get(coldKey) : undefined;
        const coldRetrying = Boolean(coldRetry && coldRetry.count > 0 && coldRetry.count < MAX_ANALYZE_RETRIES);
        const canRetryCold = !coldRetry || (coldRetry.count < MAX_ANALYZE_RETRIES && now >= coldRetry.nextAtMs);
        if (
          sig &&
          !coldStartSucceededKeys.has(coldKey) &&
          canRetryCold &&
          (sync.state === "candidate_done" || sync.state === "idle") &&
          targetSeq > threadState.analyzedThrough &&
          typeof lastMsgMs === "number" && Number.isFinite(lastMsgMs) && lastMsgMs > 0 &&
          !autopilotEffective &&
          settings?.supervision.l2AutoSendExperimental !== true &&
          // A failed cold start keeps retrying even if the fast lane already filled the ghost.
          (coldRetrying || !(threadState.tabSuggestion && threadState.tabSuggestion.sequence === targetSeq)) &&
          (neverAnalyzed || wakeCatchUp || realAdvance || coldRetrying) &&
          deps.isComposerEmpty?.() === true &&
          (coldRetrying || deps.hasLiveSuggestion?.() === false) &&
          deps.wasSuggestionDismissed?.(targetSeq) !== true
        ) {
          const prevFinal = snap.lastFinal ?? null;
          run.busy = true;
          run.sequence = targetSeq;
          try {
            await deps.runAnalyze("director", { automatic: true });
          } catch {
            // runAnalyze surfaces its own errors; the trigger must never throw.
          } finally {
            run.busy = false;
          }
          if (isDisposed() || deps.epoch() !== run.epoch) return;
          const after = deps.snapshot();
          const afterTs = after.threadState;
          const finalUpdated = after.lastFinal !== undefined && after.lastFinal !== null && after.lastFinal !== prevFinal;
          const succeeded = Boolean(afterTs && (afterTs.analyzedThrough >= targetSeq || finalUpdated));
          if (succeeded) {
            if (coldStartSucceededKeys.size > 128) coldStartSucceededKeys.clear();
            coldStartSucceededKeys.add(coldKey);
            coldRetries.delete(coldKey);
          } else {
            run.sequence = -1;
            recordRetry(coldRetries, coldKey, ANALYZE_RETRY_MS);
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
        unrefTimer(edgeRetryTimer);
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
    if (running) cancelTabTimers();
    const edge = was === true && running === false;
    if (edge) { cancelEdgeRetry(); run.pendingEdge = true; run.edgeRetries = 0; }
    return edge;
  };

  const scheduleFallback = (): void => {
    if (isDisposed()) return;
    fallbackTimer = deps.later(() => {
      fallbackTimer = null;
      if (isDisposed()) return;
      const { threadState } = deps.snapshot();
      if (threadState?.supervising && !threadState.muted && !deps.isDocumentHidden()) void deps.refresh();
      scheduleFallback();
    }, FALLBACK_MS);
    unrefTimer(fallbackTimer);
  };

  const markHidden = (): void => {
    if (isDisposed()) return;
    syncEpoch().sawHidden = true;
    cancelEdgeRetry();
    cancelTabTimers();
  };

  return {
    maybeRun, markHidden, onTaskRuntime, isTaskRunning,
    startFallback(): void { scheduleFallback(); },
    dispose(): void {
      disposed = true;
      if (fallbackTimer !== null) { deps.cancelTimer(fallbackTimer); fallbackTimer = null; }
      cancelEdgeRetry();
      cancelTabTimers();
    },
  };
}
