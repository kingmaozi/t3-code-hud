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
  readonly runAnalyze: (mode: "verdict" | "translate_question", opts: { readonly automatic: true }) => Promise<void>;
  readonly runAdvisor?: (opts: { readonly automatic: boolean; readonly trigger: string }) => Promise<void>;
  readonly refresh: () => Promise<void>;
  readonly isDocumentHidden: () => boolean;
  readonly later: (fn: () => void, delay: number) => ReturnType<typeof setTimeout>;
  readonly cancelTimer: (tid: ReturnType<typeof setTimeout>) => void;
}

export interface SupervisionController {
  /** Re-evaluate the trigger after a fresh thread-state load. */
  maybeRun(): Promise<void>;
  /** Feed a task-runtime isRunning sample; returns true on a true->false edge. */
  onTaskRuntime(running: boolean | null): boolean;
  startFallback(): void;
  dispose(): void;
}

const FALLBACK_MS = 15000;

export function createSupervisionController(deps: SupervisionDeps): SupervisionController {
  let current = { epoch: deps.epoch(), busy: false, sequence: -1, advisorKey: "" };
  let lastRunning: boolean | null = null;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const isDisposed = (): boolean => disposed || deps.isDisposed();

  const maybeRun = async (): Promise<void> => {
    if (isDisposed()) return;
    const epoch = deps.epoch();
    if (epoch !== current.epoch) current = { epoch, busy: false, sequence: -1, advisorKey: "" };
    const run = current;
    if (run.busy) return;
    const { threadState, settings, busyOp } = deps.snapshot();
    if (!threadState?.supervising || threadState.muted) return;
    const sync = threadState.sync;
    if (!sync) return;
    // M7.1 advisor radar: local-only (remote hint is null), deduped per
    // epoch+trigger+autoRunsUsed+sequence so polling never double-spends.
    const hint = threadState.advisorHint;
    const advisor = settings?.advisor;
    if (deps.runAdvisor && hint?.available && hint.triggerReason && advisor?.enabled && advisor.autoEscalate &&
      hint.cooldownRemainingSecs <= 0 && hint.autoRunsUsed < (hint.maxAutoPerThread || advisor.maxAutoPerThread) &&
      busyOp !== "advisor" && busyOp !== "analyze") {
      const key = `${epoch}|${hint.triggerReason}|${hint.autoRunsUsed}|${sync.sequence}`;
      if (key !== run.advisorKey) {
        run.advisorKey = key;
        run.busy = true;
        try {
          await deps.runAdvisor({ automatic: true, trigger: hint.triggerReason });
          return;
        } catch {
          // runAdvisor surfaces its own errors in the bubble.
        } finally {
          run.busy = false;
        }
        return;
      }
    }
    const maxRounds = settings?.supervision.maxRounds ?? 5;
    if (threadState.rounds >= maxRounds) return;
    if (sync.state !== "candidate_done" && sync.state !== "waiting_user") return;
    if (!(sync.sequence > 0) || sync.sequence <= threadState.analyzedThrough) return;
    if (run.sequence === sync.sequence) return;
    if (busyOp === "analyze") return;
    run.busy = true;
    run.sequence = sync.sequence;
    try {
      await deps.runAnalyze(sync.state === "waiting_user" ? "translate_question" : "verdict", { automatic: true });
    } catch {
      // runAnalyze surfaces its own errors; the trigger must never throw.
    } finally {
      run.busy = false;
    }
  };

  const onTaskRuntime = (running: boolean | null): boolean => {
    if (running === null) return false;
    const was = lastRunning;
    lastRunning = running;
    return was === true && running === false;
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

  return {
    maybeRun,
    onTaskRuntime,
    startFallback(): void { scheduleFallback(); },
    dispose(): void {
      disposed = true;
      if (fallbackTimer !== null) { deps.cancelTimer(fallbackTimer); fallbackTimer = null; }
    },
  };
}
