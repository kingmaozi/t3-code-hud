// Companion gateway client: scope derivation, inflight dedupe, epoch guard,
// plus config/models/thread data loading. Remote payloads are sanitized here.

import type { PluginContext } from "../drawer/types";
import {
  buildCompanionScope, isRecord, narrowClaims, narrowModelPresets, narrowSettings,
  narrowStatus, narrowThreadState, sanitizeCompanionPayload,
  type CompanionAction, type CompanionClaim, type CompanionFinal, type CompanionMessage,
  type CompanionModelPreset, type CompanionRoute, type CompanionSettings, type CompanionThreadState,
  type CompanionScopeInput, type CompanionScopeResult, type CompanionRedactionOutcome,
  type CompanionProbeResult, type CompanionStatus,
} from "./types";
import { buildRemoteProjectionPayload, type createRemoteProjectionReader } from "./remote-projection";
import { resolveSession } from "./scope";
import { narrowAdvisorStatus, narrowProjectBrief, type CompanionAdvisorAdvice, type CompanionAdvisorSettings, type CompanionAdvisorStatus, type CompanionBrief } from "./handoff-types";
import { narrowChatHistory, type CompanionChatTurn } from "./chat-history";

export type SettingsPatch = Partial<Omit<CompanionSettings, "redaction" | "supervision" | "advisor">> & {
  redaction?: Partial<CompanionSettings["redaction"]>;
  supervision?: Partial<CompanionSettings["supervision"]>;
  advisor?: Partial<CompanionAdvisorSettings>;
};
export type SettingsUpdate = SettingsPatch | ((current: CompanionSettings) => SettingsPatch);

export interface CompanionViewState {
  settings: CompanionSettings | null;
  models: CompanionModelPreset[];
  route: CompanionRoute | null;
  status: CompanionStatus | null;
  threadState: CompanionThreadState | null;
  lastFinal: CompanionFinal | null;
  claims: CompanionClaim[];
  ledgerRevision: number;
  redactionStats: { messages: number; blocked: number } | null;
  evidencePreview: { refId: string; messages: CompanionMessage[]; truncated: boolean } | null;
  rewriteText: string;
  forgetTerm: string;
  redactionTestText: string;
  redactionOutcome: CompanionRedactionOutcome | null;
  probeResult: CompanionProbeResult | null;
  busyOp: string | null;
  errorText: string;
  scopeHint: string;
  rulePrefix: string;
  ruleAction: string;
  savingRule: boolean;
  refreshingRoute: boolean;
  brief: CompanionBrief | null;
  briefMarkdown: string;
  advisorStatus: CompanionAdvisorStatus | null;
  lastAdvice: CompanionAdvisorAdvice | null;
  briefRuleText: string; chatTurns: CompanionChatTurn[]; projectChatTurns: CompanionChatTurn[]; projectChatLoaded: boolean;
}

export function rec(v: unknown): Record<string, unknown> { return isRecord(v) ? v : {}; }
export function strVal(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }
export function codedError(code: string, message: string): Error & { code?: string } {
  const e = new Error(message || code) as Error & { code?: string };
  e.code = code;
  return e;
}
export function staleError(): Error & { code?: string } { return codedError("STALE_SCOPE", "stale_scope"); }

const UNSCOPED_ACTIONS: ReadonlySet<string> = new Set(["companion:status", "companion:models:list", "companion:config:get", "companion:config:set", "companion:redaction:test", "companion:advisor:status"]);

export type EnsureRemoteProjectionResult = "reported" | "current" | "unavailable" | "not_remote" | "incomplete" | "stale";

export interface CompanionClientHooks {
  readonly isDisposed: () => boolean;
  readonly onScopeIncomplete: (reason: string) => void;
  readonly fail: (error: unknown) => void;
  readonly syncMascot: () => void;
  readonly renderPanes: () => void;
  readonly renderAll?: (routeChanged?: boolean) => void;
  readonly syncScope: (scope: CompanionScopeResult) => void;
  readonly onThreadLoaded?: () => void;
  readonly readRemoteProjection: ReturnType<typeof createRemoteProjectionReader>;
}

export type LoadedScope = Readonly<{ atEpoch: number; remote: boolean; sig: string }>;
export interface CompanionClient {
  readonly state: CompanionViewState;
  loadedScope(): LoadedScope | null;
  scopeNow(): CompanionScopeResult;
  currentScopeInput(): CompanionScopeInput;
  callRpc(action: CompanionAction, extra?: Record<string, unknown>, opts?: { scoped?: boolean; op?: string; target?: LoadedScope }): Promise<Record<string, unknown>>;
  ensureRemoteProjection(): Promise<EnsureRemoteProjectionResult>;
  cancelScope(payload: Record<string, string> | null): void;
  stopScope(payload: Record<string, string> | null): void;
  bumpCancelGeneration(): void;
  briefWriteSeq(): number;
  bumpEpoch(): void;
  clearInflight(): void;
  epoch(): number;
  loadSettings(): Promise<void>;
  loadModelsAndStatus(): Promise<void>;
  loadAdvisorStatus(): Promise<void>;
  loadThread(): Promise<void>;
  readonly isConfigSaving: () => boolean;
  saveSettings(patch: SettingsUpdate): Promise<void>;
}

const WRITE_ACTIONS: ReadonlySet<string> = new Set([
  "companion:ledger:confirm", "companion:ledger:forget", "companion:config:set",
  "companion:supervise:start", "companion:supervise:stop", "companion:analyze", "companion:rewrite",
  "companion:thread:reportRemoteProjection", "companion:brief:refresh", "companion:brief:promote",
  "companion:brief:dismiss", "companion:brief:setMode", "companion:advisor:run", "companion:chat:clear",
]);
const CANCELLABLE_WRITES: ReadonlySet<string> = new Set(["companion:analyze", "companion:rewrite", "companion:advisor:run", "companion:brief:refresh"]);
const BRIEF_WRITE_ACTIONS: ReadonlySet<string> = new Set(["companion:brief:refresh", "companion:brief:promote", "companion:brief:dismiss", "companion:brief:setMode", "companion:advisor:run", "companion:ledger:confirm", "companion:ledger:forget"]);

function stableStringify(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value) ?? "null";
  if (Array.isArray(value)) return `[${value.map((v) => stableStringify(v)).join(",")}]`;
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record).sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(record[k])}`).join(",")}}`;
}

export function scopeSignatureOf(payload: Record<string, unknown>): string {
  return stableStringify({
    environmentId: payload["environmentId"] ?? "", projectId: payload["projectId"] ?? "",
    worktreeId: payload["worktreeId"] ?? "", threadId: payload["threadId"] ?? "", projectRoot: payload["projectRoot"] ?? "",
  });
}

export function createCompanionViewState(): CompanionViewState {
  return {
    settings: null, models: [], route: null, status: null, threadState: null, lastFinal: null,
    claims: [], ledgerRevision: 0, redactionStats: null, evidencePreview: null,
    rewriteText: "", forgetTerm: "", redactionTestText: "", redactionOutcome: null, probeResult: null,
    busyOp: null, errorText: "", scopeHint: "", rulePrefix: "", ruleAction: "Mask",
    savingRule: false, refreshingRoute: false,
    brief: null, briefMarkdown: "", advisorStatus: null, lastAdvice: null, briefRuleText: "", chatTurns: [], projectChatTurns: [], projectChatLoaded: false,
  };
}

export function createCompanionClient(ctx: PluginContext, hooks: CompanionClientHooks): CompanionClient {
  const state = createCompanionViewState();
  let epoch = 0;
  let loadedScope: LoadedScope | null = null;
  let superviseIntentGen = 0;
  let superviseDesired: boolean | null = null;
  const inflight = new Map<string, Promise<Record<string, unknown>>>();

  const renderAll = (routeChanged = false): void => {
    if (hooks.renderAll) hooks.renderAll(routeChanged);
    else { hooks.syncMascot(); hooks.renderPanes(); }
  };

  const session = () => resolveSession(ctx, hooks.readRemoteProjection);
  const currentScopeInput = (): CompanionScopeInput => session().input;
  const scopeNow = (): CompanionScopeResult => buildCompanionScope(currentScopeInput());

  const rawRequest = async (action: CompanionAction, payload: Record<string, unknown>): Promise<Record<string, unknown>> => {
    const res: unknown = typeof ctx.request === "function" ? await ctx.request(action, payload) : await ctx.hubRpc(action, payload);
    const record = rec(res);
    if (record["ok"] === false || record["success"] === false) {
      const errObj = rec(record["error"]);
      throw codedError(
        strVal(errObj["code"]) || strVal(record["code"]) || "COMPANION_UNAVAILABLE",
        strVal(errObj["message"]) || strVal(record["message"]) || strVal(record["error"]),
      );
    }
    return record;
  };

  const cancelGenerations = new Map<string, number>();
  const cancelGenOf = (scopeSig: string): number => cancelGenerations.get(scopeSig) ?? 0;
  const bumpCancelGen = (scopeSig: string): void => { cancelGenerations.set(scopeSig, cancelGenOf(scopeSig) + 1); };
  const bumpCancelGeneration = (): void => {
    const built = scopeNow();
    if (built.ok) bumpCancelGen(scopeSignatureOf(built.scope));
  };
  const cancelScope = (payload: Record<string, string> | null): void => {
    if (!payload) return;
    bumpCancelGen(scopeSignatureOf(payload));
    void rawRequest("companion:cancel", { ...payload }).catch(() => undefined);
  };
  let pendingStop: Promise<unknown> | undefined;
  const stopScope = (payload: Record<string, string> | null): void => {
    if (payload) pendingStop = enqueueWrite(`companion:supervise|${scopeSignatureOf(payload)}`,
      () => rawRequest("companion:supervise:stop", { ...payload })).catch(() => undefined);
  };
  // Parameterized writes serialize FIFO per action+scope; identical reads dedupe by payload signature.
  const writeTails = new Map<string, Promise<void>>();
  const enqueueWrite = (key: string, task: () => Promise<Record<string, unknown>>): Promise<Record<string, unknown>> => {
    const prev = writeTails.get(key) ?? Promise.resolve();
    const run = prev.then(task);
    const tail: Promise<void> = run.then(() => undefined, () => undefined);
    writeTails.set(key, tail);
    void tail.then(() => { if (writeTails.get(key) === tail) writeTails.delete(key); });
    return run;
  };

  let lastReportedScopeKey = "", lastReportedSequence = -1, configVersion = 0;
  let ledgerGeneration = 0, briefGeneration = 0, briefWriteSeq = 0, chatGeneration = 0, chatWritesInflight = 0;

  const ensureRemoteProjection = async (resolved = session()): Promise<EnsureRemoteProjectionResult> => {
    const { input, source } = resolved;
    const built = buildCompanionScope(input);
    if (!built.ok) { hooks.onScopeIncomplete(built.reason); return "incomplete"; }
    if (!built.remote) return "not_remote";
    const threadId = built.scope["threadId"] ?? "";
    const scopeKey = JSON.stringify(built.scope);
    const payload = buildRemoteProjectionPayload(source, threadId, scopeKey);
    if (!payload) {
      hooks.onScopeIncomplete("remote_projection_unavailable");
      return "unavailable";
    }
    state.scopeHint = "";
    const version = configVersion;
    if (scopeKey === lastReportedScopeKey && payload.sequence === lastReportedSequence) return "current";
    if (scopeKey === lastReportedScopeKey && payload.sequence < lastReportedSequence) return "stale";
    const atEpoch = epoch;
    const res = await send("companion:thread:reportRemoteProjection", { ...built.scope, projection: payload }, true);
    if (hooks.isDisposed() || epoch !== atEpoch) return "stale";
    if (version !== configVersion) return "stale";
    lastReportedScopeKey = scopeKey;
    lastReportedSequence = payload.sequence;
    const threadState = narrowThreadState(res);
    if (threadState) {
      state.threadState = threadState;
      state.ledgerRevision = Math.max(state.ledgerRevision, threadState.revision);
    }
    return "reported";
  };

  const callRpc: CompanionClient["callRpc"] = (action, extra = {}, opts = {}) => {
    const scoped = opts.scoped !== undefined ? opts.scoped : !UNSCOPED_ACTIONS.has(action);

    let payload: Record<string, unknown> = { ...extra };
    if (scoped || action === "companion:probe") {
      const built = scopeNow();
      if (!built.ok) {
        hooks.onScopeIncomplete(built.reason);
        return Promise.reject(codedError("COMPANION_SCOPE_INCOMPLETE", built.reason));
      }
      const target = opts.target;
      if (target && (epoch !== target.atEpoch || built.remote !== target.remote || scopeSignatureOf(built.scope) !== target.sig)) return Promise.reject(staleError());
      payload = sanitizeCompanionPayload({ ...built.scope, ...extra }, built.remote);
    }
    return send(action, payload, scoped || action === "companion:probe");
  };

  const send = (action: CompanionAction, payload: Record<string, unknown>, scoped: boolean, rearmGen?: number) => {
    const atEpoch = epoch;
    const scopeSig = scoped ? scopeSignatureOf(payload) : "global";
    const isSupervise = action === "companion:supervise:start" || action === "companion:supervise:stop";
    // Only explicit toggles change intent. Record them synchronously, before the FIFO.
    if (isSupervise && rearmGen === undefined) {
      superviseIntentGen++;
      superviseDesired = action === "companion:supervise:start";
    }
    const isCancellable = scoped && CANCELLABLE_WRITES.has(action);
    const isBriefWrite = BRIEF_WRITE_ACTIONS.has(action);
    const isChatWrite = action === "companion:chat:clear" || action === "companion:analyze" || action === "companion:rewrite";
    const trackChatWrite = isChatWrite && (action === "companion:chat:clear" || payload["automatic"] !== true);
    if (action === "companion:cancel") bumpCancelGen(scopeSig);
    if (isBriefWrite) { briefGeneration += 1; briefWriteSeq += 1; }
    if (isChatWrite) { chatGeneration++; if (trackChatWrite) chatWritesInflight++; }
    const atCancelGen = isCancellable ? cancelGenOf(scopeSig) : 0;
    const exec = async (): Promise<Record<string, unknown>> => {
      let result: Record<string, unknown>;
      try {
        if (hooks.isDisposed()) throw staleError();
        if (scoped && epoch !== atEpoch) throw staleError();
        if (rearmGen !== undefined && rearmGen !== superviseIntentGen) throw staleError();
        if (isCancellable && cancelGenOf(scopeSig) !== atCancelGen) throw codedError("CANCELLED", "cancelled");
        if (action === "companion:ledger:confirm") payload["baseRevision"] = state.ledgerRevision;
        result = await rawRequest(action, payload);
      } finally {
        // A CAS failure also requires a new list, never reuse a pre-write read.
        if (atEpoch === epoch) {
          if (action === "companion:ledger:confirm" || action === "companion:ledger:forget") ledgerGeneration++;
          if (isBriefWrite) briefGeneration++;
          if (trackChatWrite) chatWritesInflight = Math.max(0, chatWritesInflight - 1);
          if (isChatWrite) chatGeneration++;
        }
      }
      if (hooks.isDisposed()) throw staleError();
      if (scoped && epoch !== atEpoch) throw staleError();
      if (isCancellable && cancelGenOf(scopeSig) !== atCancelGen) throw codedError("CANCELLED", "cancelled");
      if (action === "companion:ledger:confirm" && typeof result["revision"] === "number") {
        state.ledgerRevision = Math.max(state.ledgerRevision, result["revision"]);
      }
      if ((action === "companion:ledger:confirm" || action === "companion:ledger:forget") && isRecord(result["brief"])) {
        state.brief = narrowProjectBrief(result["brief"]);
        if (typeof result["markdown"] === "string") state.briefMarkdown = result["markdown"];
      }
      return result;
    };
    if (action === "companion:cancel") return exec();
    if (WRITE_ACTIONS.has(action)) {
      const key = `${isSupervise ? "companion:supervise" : action}|${scopeSig}`;
      return enqueueWrite(key, exec);
    }
    const generation = action === "companion:ledger:list" ? ledgerGeneration : action === "companion:brief:get" ? briefGeneration : action === "companion:chat:history" ? chatGeneration : 0;
    const key = `${action}|${generation}|${stableStringify(payload)}`;
    const existing = inflight.get(key);
    if (existing) return existing;
    const run = exec();
    inflight.set(key, run);
    void run.then(
      () => { if (inflight.get(key) === run) inflight.delete(key); },
      () => { if (inflight.get(key) === run) inflight.delete(key); },
    );
    return run;
  };

  const loadSettings = async (): Promise<void> => {
    try {
      const version = configVersion;
      const res = await callRpc("companion:config:get", {}, { scoped: false, op: "config-get" });
      if (hooks.isDisposed() || version !== configVersion) return;
      state.settings = narrowSettings(isRecord(res["config"]) ? res["config"] : res);
      renderAll();
    } catch (e) {
      if (hooks.isDisposed()) return;
      hooks.fail(e);
      renderAll();
    }
  };

  let latestStatusSeq = 0;
  let statusPending: Promise<void> | null = null;
  const refreshStatus = ({ force = false } = {}): Promise<void> => {
    if (!force && statusPending) return statusPending;
    const seq = ++latestStatusSeq;
    statusPending = rawRequest("companion:status", {}).then(res => {
      if (hooks.isDisposed() || seq !== latestStatusSeq) return;
      const status = narrowStatus(res);
      state.status = status;
      state.route = status?.route ?? null;
    }).catch(error => {
      if (!hooks.isDisposed() && seq === latestStatusSeq) hooks.fail(error);
    }).finally(() => {
      if (hooks.isDisposed() || seq !== latestStatusSeq) return;
      statusPending = null;
      const changed = state.refreshingRoute;
      state.refreshingRoute = false;
      if (state.busyOp !== "config") renderAll(changed);
    });
    return statusPending;
  };

  const loadModelsAndStatus = async (): Promise<void> => {
    await Promise.all([refreshStatus(), callRpc("companion:models:list").then(res => {
      if (hooks.isDisposed()) return;
      state.models = narrowModelPresets(res);
      renderAll();
    }).catch(hooks.fail)]);
  };
  const loadAdvisorStatus = async (): Promise<void> => {
    try {
      const res = await callRpc("companion:advisor:status", {}, { scoped: false, op: "advisor-status" });
      if (hooks.isDisposed()) return;
      state.advisorStatus = narrowAdvisorStatus(res);
      renderAll();
    } catch {
      state.advisorStatus = null;
    }
  };

  const loadThread = async (): Promise<void> => {
    if (hooks.isDisposed()) return;
    const resolved = session();
    const built = buildCompanionScope(resolved.input);
    hooks.syncScope(built);
    const atEpoch = epoch;
    if (!built.ok) {
      hooks.onScopeIncomplete(built.reason);
      renderAll();
      return;
    }
    let skipThreadState = false;
    if (built.remote) {
      let reported: EnsureRemoteProjectionResult;
      try { reported = await ensureRemoteProjection(resolved); }
      catch (error) {
        if (atEpoch === epoch && !hooks.isDisposed()) { hooks.fail(error); renderAll(); }
        return;
      }
      if (reported === "reported") skipThreadState = true;
      else if (reported !== "current") {
        if (epoch === atEpoch && !hooks.isDisposed()) renderAll();
        return;
      }
    } else if (pendingStop) await pendingStop; // Release the old slot before reading or arming the next local scope.
    if (epoch !== atEpoch || hooks.isDisposed()) return;
    const threadPromise: Promise<Record<string, unknown> | null> = skipThreadState
      ? Promise.resolve(null)
      : send("companion:thread:state", { ...built.scope }, true);
    const generation = ledgerGeneration, briefGen = briefGeneration, chatGen = chatGeneration;
    const briefPromise = built.remote ? Promise.resolve(null) : send("companion:brief:get", { ...built.scope }, true);
    const chatPromise = send("companion:chat:history", { ...built.scope, limit: 40 }, true);
    const [threadRes, ledgerRes, statsRes, briefRes, chatRes] = await Promise.allSettled([
      threadPromise,
      send("companion:ledger:list", { ...built.scope }, true),
      send("companion:redaction:stats", { ...built.scope }, true),
      briefPromise,
      chatPromise,
    ]);
    // Epoch guard: a stale load must never write thread-scoped state back.
    if (epoch !== atEpoch || hooks.isDisposed()) return;
    if (skipThreadState || threadRes.status === "fulfilled" || ledgerRes.status === "fulfilled" || briefRes.status === "fulfilled") {
      loadedScope = { atEpoch, remote: built.remote, sig: scopeSignatureOf(built.scope) };
    }
    if (!skipThreadState && threadRes.status === "fulfilled" && threadRes.value) {
      state.threadState = narrowThreadState(threadRes.value);
      if (state.threadState) state.ledgerRevision = Math.max(state.ledgerRevision, state.threadState.revision);
    }
    if (generation === ledgerGeneration && ledgerRes.status === "fulfilled") {
      state.claims = narrowClaims(ledgerRes.value);
      if (typeof ledgerRes.value["revision"] === "number") state.ledgerRevision = Math.max(state.ledgerRevision, ledgerRes.value["revision"]);
    }
    if (statsRes.status === "fulfilled") {
      state.redactionStats = {
        messages: typeof statsRes.value["messages"] === "number" ? (statsRes.value["messages"] as number) : 0,
        blocked: typeof statsRes.value["blocked"] === "number" ? (statsRes.value["blocked"] as number) : 0,
      };
    }
    if (!built.remote && briefGen === briefGeneration && briefRes.status === "fulfilled" && briefRes.value) {
      state.brief = narrowProjectBrief(briefRes.value["brief"]);
      state.briefMarkdown = typeof briefRes.value["markdown"] === "string" ? briefRes.value["markdown"] : "";
    }
    if (chatGen === chatGeneration && chatWritesInflight === 0 && chatRes.status === "fulfilled" && chatRes.value) {
      state.chatTurns = narrowChatHistory(chatRes.value["turns"]);
    }
    if (!skipThreadState && threadRes.status === "rejected") hooks.fail(threadRes.reason);
    renderAll();
    hooks.onThreadLoaded?.();
  };

  let pendingSettings = 0;
  const saveSettings = async (update: SettingsUpdate): Promise<void> => {
    pendingSettings++;
    state.busyOp = "config";
    try {
      await enqueueWrite("companion:config:set|global", async () => {
        if (hooks.isDisposed() || !state.settings) throw staleError();
        const prev = state.settings;
        const genBefore = superviseIntentGen;
        const wasSupervising = state.threadState?.supervising === true;
        const atEpoch = epoch;
        const config = typeof update === "function" ? update(prev) : update;
        const res = await rawRequest("companion:config:set", { config });
        if (hooks.isDisposed()) throw staleError();
        // Commit before releasing the FIFO so derived patches always see the latest settings.
        configVersion++;
        lastReportedScopeKey = "";
        lastReportedSequence = -1;
        const next = narrowSettings(res["config"] ?? res);
        state.settings = next;
        if (next.backend !== prev.backend || next.modelId !== prev.modelId) {
          state.status = state.route = state.probeResult = null;
          state.refreshingRoute = true;
          renderAll(true);
        }
        void refreshStatus({ force: true });
        if (atEpoch !== epoch || hooks.isDisposed()) return res;
        const built = scopeNow();
        if (!built.ok) return res;
        const shouldRearm = superviseIntentGen === genBefore ? wasSupervising : superviseDesired === true;
        if (!shouldRearm) {
          if (state.threadState?.supervising) state.threadState = { ...state.threadState, supervising: false };
          return res;
        }
        const rearmGen = superviseIntentGen;
        const current = () => rearmGen === superviseIntentGen && atEpoch === epoch && !hooks.isDisposed();
        try {
          const supRes = await send("companion:supervise:start", built.scope, true, rearmGen);
          if (supRes["supervising"] !== true) throw codedError("COMPANION_UNAVAILABLE", "supervision_restore_failed");
          if (current() && state.threadState) state.threadState = { ...state.threadState, supervising: true };
        } catch (supErr) {
          if (!current()) return res;
          if (state.threadState) state.threadState = { ...state.threadState, supervising: false };
          hooks.fail(supErr);
        }
        return res;
      });
    } catch (e) {
      if (!hooks.isDisposed()) hooks.fail(e);
    } finally {
      if (--pendingSettings === 0 && state.busyOp === "config") state.busyOp = null;
      if (!hooks.isDisposed()) renderAll();
    }
  };

  return {
    state, scopeNow, currentScopeInput, callRpc, ensureRemoteProjection,
    cancelScope, stopScope, bumpCancelGeneration,
    loadedScope: () => loadedScope,
    briefWriteSeq: (): number => briefWriteSeq,
    epoch: () => epoch, bumpEpoch: (): void => { epoch++; loadedScope = null; briefGeneration++; chatGeneration++; chatWritesInflight = 0; superviseIntentGen++; superviseDesired = null; },
    clearInflight: (): void => { inflight.clear(); },
    loadSettings, loadModelsAndStatus, loadAdvisorStatus, loadThread,
    isConfigSaving: (): boolean => pendingSettings > 0, saveSettings,
  };
}
