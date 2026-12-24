// V9 headless WebSocket message dispatcher for Fleet Attention Tower.
// Delivers claimed permits via window.__t3HudRemoteRpc("orchestration.dispatchCommand")
// even when document.hidden === true, never drops claimed permits on dispose/switch,
// persists+retries undelivered reports, and conservatively reports OUTCOME_UNKNOWN.

import { type FleetClaimDispatchResult, type FleetDispatchPermit, type FleetReportDispatchStatus } from "./bus-types";
import {
  DISPATCH_TIMEOUT_MS, PROJECTION_POLL_ATTEMPTS, PROJECTION_POLL_DELAY_MS, PROJECTION_POLL_TIMEOUT_MS,
  buildMessageDispatchPayload, detectFleetHighRiskPrompt, extractDispatchErrorText, extractWsSequence,
  hasProjectionMessage, isDefectOrFailureEnvelope, isExplicitPreSendRejection, resolveDispatchEnvId,
} from "./dispatch-protocol";
import { fleetErrorCode, fleetScopeSignature, isFleetScopeRemote, type FleetScope } from "./fleet-types";
import {
  MAX_PENDING_REPORTS, PENDING_REPORTS_STORAGE_KEY, createPendingReportStore, isTerminalReportError,
  type PendingReportStorage,
} from "./pending-reports";

export {
  DISPATCH_TIMEOUT_MS, MAX_PENDING_REPORTS, PENDING_REPORTS_STORAGE_KEY, PROJECTION_POLL_ATTEMPTS,
  PROJECTION_POLL_DELAY_MS, PROJECTION_POLL_TIMEOUT_MS, extractWsSequence, hasProjectionMessage,
  isExplicitPreSendRejection, resolveDispatchEnvId,
};

export const MAX_DRAIN_BATCH = 4;
export const REPORT_RETRY_DELAYS_MS: readonly number[] = [0, 250, 750];

export type HeadlessRemoteRpcFn = (
  environmentId: string, tag: string, payload: Record<string, unknown>, timeoutMs?: number,
) => Promise<unknown>;

export interface ReportDispatchInput {
  readonly attemptId: string;
  readonly status: FleetReportDispatchStatus;
  readonly wsSequence?: number;
  readonly errorText?: string;
}

export interface ClaimDispatchRequest {
  readonly attemptId?: string;
  readonly authGeneration?: number;
  readonly projectWide?: boolean;
}

export type HeadlessDispatchOutcome =
  | { readonly state: "skipped" | "busy" | "unavailable" | "empty" | "conflict" | "error"; readonly errorText?: string }
  | {
      readonly state: FleetReportDispatchStatus;
      readonly attemptId: string;
      readonly commandId: string;
      readonly messageId: string;
      readonly wsSequence: number | null;
      readonly confirmed: boolean;
      readonly errorText?: string;
    };

export interface HeadlessDispatcherDeps {
  readonly claimDispatch: (scope: FleetScope, input?: ClaimDispatchRequest) => Promise<FleetClaimDispatchResult | null>;
  readonly reportDispatch: (scope: FleetScope, input: ReportDispatchInput) => Promise<boolean>;
  readonly isGlobalPaused: () => boolean;
  readonly isDisposed?: () => boolean;
  readonly getRemoteRpc?: () => HeadlessRemoteRpcFn | null;
  readonly resolveEnvId?: (scope: FleetScope) => string;
  readonly getContextEnvId?: () => string;
  readonly storage?: PendingReportStorage | null;
  readonly schedule?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  readonly cancelSchedule?: (id: ReturnType<typeof setTimeout>) => void;
  readonly pollDelayMs?: number;
  readonly pollAttempts?: number;
  readonly reportRetryDelaysMs?: readonly number[];
  readonly maxBatch?: number;
  readonly onOutcome?: (outcome: HeadlessDispatchOutcome, scope: FleetScope) => void;
}

export interface HeadlessDispatcher {
  drain(scope: FleetScope | null, input?: ClaimDispatchRequest): Promise<HeadlessDispatchOutcome>;
  flushPendingReports(scope?: FleetScope | null): Promise<number>;
  isInflight(scope: FleetScope | null): boolean;
  dispose(): void;
}

function defaultRemoteRpc(): HeadlessRemoteRpcFn | null {
  if (typeof window === "undefined") return null;
  const fn = window.__t3HudRemoteRpc;
  return typeof fn === "function" ? fn : null;
}

export function createHeadlessDispatcher(deps: HeadlessDispatcherDeps): HeadlessDispatcher {
  const inflightScopes = new Set<string>();
  const inflightThreads = new Map<string, number>();
  const drainingProjects = new Set<string>();
  const inflightAttempts = new Set<string>();
  const flushingAttempts = new Set<string>();
  const pendingTimers = new Set<ReturnType<typeof setTimeout>>();

  const enterThread = (threadId: string): void => {
    const id = threadId.trim();
    if (!id) return;
    inflightThreads.set(id, (inflightThreads.get(id) ?? 0) + 1);
  };
  const leaveThread = (threadId: string): void => {
    const id = threadId.trim();
    if (!id) return;
    const next = (inflightThreads.get(id) ?? 1) - 1;
    if (next <= 0) inflightThreads.delete(id);
    else inflightThreads.set(id, next);
  };
  const reportStore = createPendingReportStore(deps.storage);
  const pollDelayMs = deps.pollDelayMs ?? PROJECTION_POLL_DELAY_MS;
  const pollAttempts = deps.pollAttempts ?? PROJECTION_POLL_ATTEMPTS;
  const retryDelays = deps.reportRetryDelaysMs?.length ? deps.reportRetryDelaysMs : REPORT_RETRY_DELAYS_MS;
  const maxBatch = Math.max(1, deps.maxBatch ?? MAX_DRAIN_BATCH);
  const scheduleFn = deps.schedule ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const cancelFn = deps.cancelSchedule ?? ((id: ReturnType<typeof setTimeout>) => clearTimeout(id));
  let disposed = false;

  const alive = (): boolean => !disposed && deps.isDisposed?.() !== true;

  const delay = (ms: number, allowWhenDisposed = false): Promise<void> => {
    if (ms <= 0 || (!allowWhenDisposed && !alive())) return Promise.resolve();
    return new Promise((resolve) => {
      const timer = scheduleFn(() => { pendingTimers.delete(timer); resolve(); }, ms);
      if (!allowWhenDisposed) pendingTimers.add(timer);
    });
  };

  const emit = (outcome: HeadlessDispatchOutcome, scope: FleetScope): HeadlessDispatchOutcome => {
    if (alive()) deps.onOutcome?.(outcome, scope);
    return outcome;
  };

  const deliverReport = async (scope: FleetScope, input: ReportDispatchInput): Promise<boolean> => {
    reportStore.upsert({
      attemptId: input.attemptId, status: input.status,
      ...(input.wsSequence !== undefined ? { wsSequence: input.wsSequence } : {}),
      ...(input.errorText ? { errorText: input.errorText } : {}),
      scope, updatedAtMs: Date.now(),
    });
    for (let i = 0; i < retryDelays.length; i += 1) {
      const waitMs = retryDelays[i] ?? 0;
      if (waitMs > 0) await delay(waitMs, true);
      try {
        await deps.reportDispatch(scope, input);
        reportStore.remove(input.attemptId);
        return true;
      } catch (err) {
        if (isTerminalReportError(err)) {
          reportStore.remove(input.attemptId);
          return false;
        }
      }
    }
    return false;
  };

  const flushPendingReports = async (activeScope?: FleetScope | null): Promise<number> => {
    if (activeScope && isFleetScopeRemote(activeScope)) return 0;
    const entries = reportStore.load();
    let flushed = 0;
    for (const entry of entries) {
      let reportScope = entry.scope;
      if (activeScope) {
        const sameProject = Boolean(activeScope.projectId) && entry.scope.projectId === activeScope.projectId;
        const sameThread = entry.scope.threadId === activeScope.threadId;
        if (!sameProject && !sameThread) continue;
        if (sameThread && !entry.scope.projectId && activeScope.projectId) {
          reportScope = {
            ...entry.scope,
            projectId: activeScope.projectId,
            ...(entry.scope.worktreeId ? {} : { worktreeId: activeScope.worktreeId }),
            ...(entry.scope.environmentId ? {} : { environmentId: activeScope.environmentId }),
            ...(entry.scope.projectRoot || !activeScope.projectRoot ? {} : { projectRoot: activeScope.projectRoot }),
          };
        }
      }
      if (flushingAttempts.has(entry.attemptId)) continue;
      flushingAttempts.add(entry.attemptId);
      try {
        await deps.reportDispatch(reportScope, {
          attemptId: entry.attemptId, status: entry.status,
          ...(entry.wsSequence !== undefined ? { wsSequence: entry.wsSequence } : {}),
          ...(entry.errorText ? { errorText: entry.errorText } : {}),
        });
        reportStore.remove(entry.attemptId);
        flushed += 1;
      } catch (err) {
        if (isTerminalReportError(err)) reportStore.remove(entry.attemptId);
      } finally {
        flushingAttempts.delete(entry.attemptId);
      }
    }
    return flushed;
  };

  const pollProjectionConfirm = async (
    rpc: HeadlessRemoteRpcFn, envId: string, permit: FleetDispatchPermit,
  ): Promise<{ confirmed: boolean; sequence: number | null }> => {
    for (let attempt = 0; attempt < pollAttempts; attempt += 1) {
      try {
        const res = await rpc(envId, "orchestration.getThreadProjection", { threadId: permit.threadId }, PROJECTION_POLL_TIMEOUT_MS);
        if (hasProjectionMessage(res, permit.messageId)) return { confirmed: true, sequence: extractWsSequence(res) };
      } catch { /* continue bounded poll; caller uses wsSequence or outcome_unknown */ }
      if (attempt + 1 < pollAttempts && pollDelayMs > 0 && alive()) await delay(pollDelayMs);
    }
    return { confirmed: false, sequence: null };
  };

  const finishFailure = async (
    scope: FleetScope, permit: FleetDispatchPermit, status: "failed" | "outcome_unknown", errorText: string,
  ): Promise<HeadlessDispatchOutcome> => {
    await deliverReport(scope, { attemptId: permit.attemptId, status, errorText });
    return emit({
      state: status, attemptId: permit.attemptId, commandId: permit.commandId, messageId: permit.messageId,
      wsSequence: null, confirmed: false, errorText,
    }, scope);
  };

  const deliverPermit = async (
    scope: FleetScope, envId: string, rpc: HeadlessRemoteRpcFn, permit: FleetDispatchPermit,
  ): Promise<HeadlessDispatchOutcome> => {
    if (!alive()) return finishFailure(scope, permit, "failed", "client_disposed_before_send");
    if (deps.isGlobalPaused() || isFleetScopeRemote(scope)) return finishFailure(scope, permit, "failed", "paused_before_send");
    const redlineRule = detectFleetHighRiskPrompt(permit.promptText);
    if (redlineRule) return finishFailure(scope, permit, "failed", `redline_blocked:${redlineRule}`);
    let dispatchRes: unknown;
    try {
      dispatchRes = await rpc(envId, "orchestration.dispatchCommand", buildMessageDispatchPayload(permit), DISPATCH_TIMEOUT_MS);
    } catch (err) {
      const errorText = extractDispatchErrorText(err) || "dispatch_exception";
      return finishFailure(scope, permit, isExplicitPreSendRejection(err) ? "failed" : "outcome_unknown", errorText);
    }
    if (isDefectOrFailureEnvelope(dispatchRes)) {
      const errorText = extractDispatchErrorText(dispatchRes) || "dispatch_rejected";
      return finishFailure(scope, permit, isExplicitPreSendRejection(dispatchRes) ? "failed" : "outcome_unknown", errorText);
    }
    const wsSequence = extractWsSequence(dispatchRes);
    const poll = await pollProjectionConfirm(rpc, envId, permit);
    const finalSeq = wsSequence ?? poll.sequence;
    if (poll.confirmed || finalSeq !== null) {
      await deliverReport(scope, {
        attemptId: permit.attemptId, status: "sent",
        ...(finalSeq !== null ? { wsSequence: finalSeq } : {}),
      });
      return emit({
        state: "sent", attemptId: permit.attemptId, commandId: permit.commandId, messageId: permit.messageId,
        wsSequence: finalSeq, confirmed: poll.confirmed,
      }, scope);
    }
    return finishFailure(scope, permit, "outcome_unknown", "missing_ws_sequence");
  };

  const claimAndDeliverOne = async (
    scope: FleetScope, envId: string, rpc: HeadlessRemoteRpcFn, input?: ClaimDispatchRequest,
  ): Promise<HeadlessDispatchOutcome> => {
    let claimed: FleetClaimDispatchResult | null;
    try {
      claimed = await deps.claimDispatch(scope, input);
    } catch (err) {
      const code = fleetErrorCode(err);
      if (code === "REVISION_CONFLICT") return emit({ state: "conflict", errorText: code }, scope);
      return emit({ state: "error", errorText: extractDispatchErrorText(err) || code || "claim_failed" }, scope);
    }
    if (!claimed || !claimed.claimed || !claimed.permit) return { state: "empty" };
    const permit = claimed.permit;
    if (inflightScopes.has(permit.scopeKey)) {
      return finishFailure(scope, permit, "failed", "scope_dispatch_already_inflight");
    }
    inflightScopes.add(permit.scopeKey);
    enterThread(permit.threadId);
    try {
      return await deliverPermit(scope, envId, rpc, permit);
    } finally {
      leaveThread(permit.threadId);
      inflightScopes.delete(permit.scopeKey);
    }
  };

  const drain = async (scope: FleetScope | null, input?: ClaimDispatchRequest): Promise<HeadlessDispatchOutcome> => {
    if (!alive() || !scope || isFleetScopeRemote(scope) || deps.isGlobalPaused()) return { state: "skipped" };
    const rpc = (deps.getRemoteRpc ?? defaultRemoteRpc)();
    const envId = resolveDispatchEnvId(scope, deps.resolveEnvId, deps.getContextEnvId);
    if (typeof rpc !== "function" || !envId) return { state: "unavailable" };

    const targetAttempt = input?.attemptId?.trim() ?? "";
    if (targetAttempt) {
      if (inflightAttempts.has(targetAttempt)) return { state: "busy" };
      inflightAttempts.add(targetAttempt);
      enterThread(scope.threadId);
      try {
        await flushPendingReports(scope);
        return await claimAndDeliverOne(scope, envId, rpc, input);
      } finally {
        leaveThread(scope.threadId);
        inflightAttempts.delete(targetAttempt);
      }
    }

    const projectKey = scope.projectId.trim() || fleetScopeSignature(scope);
    if (!projectKey || drainingProjects.has(projectKey)) return { state: "busy" };
    drainingProjects.add(projectKey);
    try {
      await flushPendingReports(scope);
      const limit = input?.projectWide ? maxBatch : 1;
      let last: HeadlessDispatchOutcome = { state: "empty" };
      for (let i = 0; i < limit; i += 1) {
        if (!alive() || deps.isGlobalPaused() || isFleetScopeRemote(scope)) break;
        const outcome = await claimAndDeliverOne(scope, envId, rpc, input);
        if (outcome.state === "empty") return i === 0 ? outcome : last;
        last = outcome;
        if (outcome.state === "conflict" || outcome.state === "error") break;
      }
      return last;
    } finally {
      drainingProjects.delete(projectKey);
    }
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    for (const timer of pendingTimers) {
      try { cancelFn(timer); } catch { /* already cleared */ }
    }
    pendingTimers.clear();
  };

  return {
    drain,
    flushPendingReports,
    isInflight: (scope: FleetScope | null) => {
      if (!scope) return false;
      const pk = scope.projectId.trim() || fleetScopeSignature(scope);
      return drainingProjects.has(pk) || (inflightThreads.get(scope.threadId.trim()) ?? 0) > 0;
    },
    dispose,
  };
}
