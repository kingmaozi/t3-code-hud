// Companion gateway: scoped RPC queues, sanitized payloads, and versioned view state.
import type { PluginContext } from "../drawer/types";
import {
  buildCompanionScope, companionErrorCode, isRecord, narrowAdvisorStatus, narrowClaims, narrowModelPresets, narrowProjectBrief, narrowSettings, narrowStatus, narrowThreadState, sanitizeCompanionPayload,
  type CompanionAction, type CompanionAdvisorAdvice, type CompanionAdvisorSettings, type CompanionAdvisorStatus, type CompanionBrief, type CompanionClaim, type CompanionFinal, type CompanionMessage, type CompanionModelPreset, type CompanionRoute,
  type CompanionSettings, type CompanionThreadState, type CompanionScopeInput, type CompanionScopeResult, type CompanionRedactionOutcome, type CompanionProbeResult, type CompanionStatus,
} from "./types";
import { applyRemoteFallback, buildRemoteProjectionPayload, fetchRemoteCompanionMirror, fetchRemoteProjectionViaRpc, lastFinishedAssistantMessageId, matchRemoteRpcFallback, mergeMirroredTurns, resolveRemoteProjectRoot, type RemoteFallbackEntry, type createRemoteProjectionReader } from "./remote-projection";
import { applySuperviseWriteResult, clearedChatThreadState, mergeStaleThreadMeta, resolveSession, verifiedLocalEnvId } from "./scope";
import { narrowChatHistory, type CompanionChatTurn } from "./chat-history";
import { currentTurnRiskAlert, isRemoteRiskDismissed, normalizeRiskAlert, sameRisk, wikiRpcPayload } from "./wiki-panel";
import { isProtocolV3, narrowExecutionDraft, narrowSessionMeta, narrowStrategyCard, narrowSupervisionOutcome, scopeSignatureOf, stableStringify, type CompanionSessionMeta, type CompanionStrategyCard, type CompanionSupervisionOutcome } from "./protocol-v3";
export { scopeSignatureOf } from "./protocol-v3";

export type SettingsPatch = Partial<Omit<CompanionSettings, "redaction" | "supervision" | "advisor">> & {
  redaction?: Partial<CompanionSettings["redaction"]>; supervision?: Partial<CompanionSettings["supervision"]>; advisor?: Partial<CompanionAdvisorSettings>;
};
export type SettingsUpdate = SettingsPatch | ((current: CompanionSettings) => SettingsPatch);

export interface CompanionViewState {
  settings: CompanionSettings | null; models: CompanionModelPreset[]; route: CompanionRoute | null;
  status: CompanionStatus | null; threadState: CompanionThreadState | null; lastFinal: CompanionFinal | null;
  claims: CompanionClaim[]; ledgerRevision: number; redactionStats: { messages: number; blocked: number } | null; evidencePreview: { refId: string; messages: CompanionMessage[]; truncated: boolean } | null;
  rewriteText: string; forgetTerm: string; redactionTestText: string; redactionOutcome: CompanionRedactionOutcome | null; probeResult: CompanionProbeResult | null;
  busyOp: string | null; errorText: string; scopeHint: string; rulePrefix: string; ruleAction: string; savingRule: boolean; refreshingRoute: boolean;
  brief: CompanionBrief | null; briefMarkdown: string; advisorStatus: CompanionAdvisorStatus | null; lastAdvice: CompanionAdvisorAdvice | null;
  briefRuleText: string; chatTurns: CompanionChatTurn[]; projectChatTurns: CompanionChatTurn[]; projectChatLoaded: boolean;
  statusProtocolVersion: number; threadProtocolVersion: number; strategyCard: CompanionStrategyCard | null; sessionMeta: CompanionSessionMeta | null; lastSupervision: CompanionSupervisionOutcome | null; lastExecutionDraft: string | null;
}

export function rec(v: unknown): Record<string, unknown> { return isRecord(v) ? v : {}; }
export function strVal(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }
export function codedError(code: string, message: string): Error & { code?: string } { return Object.assign(new Error(message || code), { code }); }
export function staleError(): Error & { code?: string } { return codedError("STALE_SCOPE", "stale_scope"); }

const UNSCOPED_ACTIONS: ReadonlySet<string> = new Set(["companion:status", "companion:models:list", "companion:config:get", "companion:config:set", "companion:redaction:test", "companion:advisor:status"]);

export type EnsureRemoteProjectionResult = "reported" | "current" | "unavailable" | "not_remote" | "incomplete" | "stale";

export interface CompanionClientHooks {
  readonly isDisposed: () => boolean; readonly onScopeIncomplete: (reason: string) => void;
  readonly fail: (error: unknown) => void; readonly syncMascot: () => void; readonly renderPanes: () => void;
  readonly renderAll?: (routeChanged?: boolean) => void; readonly syncScope: (scope: CompanionScopeResult) => void;
  readonly revalidate?: () => void; readonly onThreadLoaded?: () => void; readonly onSettingsLoaded?: () => void; readonly isPanelsClosed?: () => boolean; readonly readRemoteProjection: ReturnType<typeof createRemoteProjectionReader>;
}

export type LoadedScope = Readonly<{ atEpoch: number; remote: boolean; sig: string }>;
export type CompanionLivePatch = (payload: Record<string, unknown>) => Record<string, unknown> | Promise<Record<string, unknown>>;
export type StrategyPreferencesPatch = (latest: Record<string, unknown>) => Record<string, unknown>;
function isPrefsPatch(v: Record<string, unknown> | StrategyPreferencesPatch): v is StrategyPreferencesPatch { return typeof v === "function"; }
export type GrillApplyInput = { readonly op: string; readonly grillRevision?: number; readonly projectBaseRevision?: number; readonly reframe?: unknown; readonly question?: unknown; readonly decision?: unknown; readonly spec?: unknown; readonly value?: string; readonly questionId?: string; readonly choiceId?: string; readonly label?: string; readonly customText?: string; readonly approvalId?: string; readonly approvedSpecDigest?: string };
export type StrategyApplyInput =
  | { readonly op: "add"; readonly item: { readonly kind: string; readonly text: string; readonly id?: string } } | { readonly op: "update"; readonly item: { readonly id: string; readonly kind?: string; readonly text?: string } }
  | { readonly op: "remove"; readonly id: string } | { readonly op: "setMode"; readonly mode: "stable" | "active" }
  | { readonly op: "setPreferences"; readonly preferences: Record<string, unknown> | ((latest: Record<string, unknown>) => Record<string, unknown>) } | { readonly op: "packHandoff"; readonly ids: readonly string[] };
export interface CompanionClient {
  readonly state: CompanionViewState;
  loadedScope(): LoadedScope | null; scopeNow(): CompanionScopeResult; currentScopeInput(): CompanionScopeInput;
  callRpc(action: CompanionAction, extra?: Record<string, unknown>, opts?: { scoped?: boolean; op?: string; target?: LoadedScope; liveBase?: boolean; livePatch?: CompanionLivePatch; surviveSameProject?: boolean }): Promise<Record<string, unknown>>;
  ensureRemoteProjection(): Promise<EnsureRemoteProjectionResult>;
  cancelScope(payload: Record<string, string> | null): void; stopScope(payload: Record<string, unknown> | null): void;
  bumpCancelGeneration(): void; briefWriteSeq(): number; bumpEpoch(): void; clearInflight(): void; epoch(): number;
  loadSettings(): Promise<void>; loadModelsAndStatus(): Promise<void>; loadAdvisorStatus(): Promise<void>; loadThread(opts?: { readonly steady?: boolean }): Promise<void>; needsFullRefresh?(): boolean;
  readonly isConfigSaving: () => boolean; saveSettings(patch: SettingsUpdate): Promise<boolean>;
  protocolVersion(): number; isProtocolV3(): boolean; loadStrategy(): Promise<void>;
  setProjectMode(mode: "stable" | "active"): Promise<void>; setSessionModelOverride(modelId: string): Promise<void>;
  applyGrill(input: GrillApplyInput): Promise<Record<string, unknown>>; applyStrategy(input: StrategyApplyInput): Promise<Record<string, unknown>>;
}

const V3_WRITE_ACTIONS: ReadonlySet<string> = new Set(["companion:strategy:apply", "companion:session:apply", "companion:grill:apply"]);
const STRATEGY_MUTATING_OPS: ReadonlySet<string> = new Set(["add", "update", "remove", "setMode", "setPreferences"]);
const WRITE_ACTIONS: ReadonlySet<string> = new Set([
  "companion:ledger:confirm", "companion:ledger:forget", "companion:config:set", "companion:supervise:start", "companion:supervise:stop", "companion:wiki:boundarySet",
  "companion:analyze", "companion:rewrite", "companion:thread:reportRemoteProjection", "companion:advisor:run", "companion:chat:clear", ...V3_WRITE_ACTIONS,
]);
const CANCELLABLE_WRITES: ReadonlySet<string> = new Set(["companion:analyze", "companion:rewrite", "companion:advisor:run"]);
const BRIEF_WRITE_ACTIONS: ReadonlySet<string> = new Set(["companion:strategy:apply", "companion:advisor:run", "companion:ledger:confirm", "companion:ledger:forget"]);

export function createCompanionViewState(): CompanionViewState {
  return {
    settings: null, models: [], route: null, status: null, threadState: null, lastFinal: null, claims: [], ledgerRevision: 0, redactionStats: null, evidencePreview: null, rewriteText: "", forgetTerm: "",
    redactionTestText: "", redactionOutcome: null, probeResult: null, busyOp: null, errorText: "", scopeHint: "", rulePrefix: "", ruleAction: "Mask", savingRule: false, refreshingRoute: false, brief: null, briefMarkdown: "",
    advisorStatus: null, lastAdvice: null, briefRuleText: "", chatTurns: [], projectChatTurns: [], projectChatLoaded: false, statusProtocolVersion: 0, threadProtocolVersion: 0, strategyCard: null, sessionMeta: null, lastSupervision: null, lastExecutionDraft: null,
  };
}

export function createCompanionClient(ctx: PluginContext, hooks: CompanionClientHooks): CompanionClient {
  const state = createCompanionViewState();
  let epoch = 0, loadedScope: LoadedScope | null = null, superviseIntentGen = 0, superviseDesired: boolean | null = null, knownLocalEnvId = "";
  const inflight = new Map<string, Promise<Record<string, unknown>>>(), renderAll = hooks.renderAll ?? (() => { hooks.syncMascot(); hooks.renderPanes(); });
  const session = () => { const v = verifiedLocalEnvId(ctx); if (v && (!knownLocalEnvId || v !== "local")) knownLocalEnvId = v; return applyRemoteFallback(resolveSession(ctx, hooks.readRemoteProjection, knownLocalEnvId), remoteFallback, epoch); };
  const currentScopeInput = (): CompanionScopeInput => session().input;
  const scopeNow = (): CompanionScopeResult => buildCompanionScope(currentScopeInput());
  const rawRequest = async (action: CompanionAction, payload: Record<string, unknown>): Promise<Record<string, unknown>> => {
    const record = rec(typeof ctx.request === "function" ? await ctx.request(action, payload) : await ctx.hubRpc(action, payload));
    if (record["ok"] === false || record["success"] === false) {
      const errObj = rec(record["error"]);
      throw codedError(strVal(errObj["code"]) || strVal(record["code"]) || "COMPANION_UNAVAILABLE", strVal(errObj["message"]) || strVal(record["message"]) || strVal(record["error"]));
    }
    return record;
  };

  const cancelGenerations = new Map<string, number>();
  const cancelGenOf = (scopeSig: string): number => cancelGenerations.get(scopeSig) ?? 0;
  const bumpCancelGen = (scopeSig: string): void => { cancelGenerations.set(scopeSig, cancelGenOf(scopeSig) + 1); };
  const bumpCancelGeneration = (): void => { const built = scopeNow(); if (built.ok) bumpCancelGen(scopeSignatureOf(built.scope)); };
  const cancelScope = (payload: Record<string, string> | null): void => { if (payload) { bumpCancelGen(scopeSignatureOf(payload)); void rawRequest("companion:cancel", { ...payload }).catch(() => undefined); } };
  let pendingStop: Promise<unknown> | undefined;
  const stopScope = (payload: Record<string, unknown> | null): void => { if (payload) pendingStop = enqueueWrite(`companion:session|${scopeSignatureOf(payload)}`, () => rawRequest("companion:supervise:stop", { ...payload })).catch(() => undefined); };
  // Session mutations share one FIFO per scope. Reads dedupe by payload signature.
  const writeTails = new Map<string, Promise<void>>();
  const enqueueWrite = (key: string, task: () => Promise<Record<string, unknown>>): Promise<Record<string, unknown>> => {
    const run = (writeTails.get(key) ?? Promise.resolve()).then(task);
    const tail: Promise<void> = run.then(() => undefined, () => undefined);
    writeTails.set(key, tail);
    void tail.then(() => { if (writeTails.get(key) === tail) writeTails.delete(key); });
    return run;
  };

  let lastReportedScopeKey = "", lastReportedSequence = -1, configVersion = 0, observedChangedSig = "", observedChangedSeq = -1, observedChanged = 0, steadySkipped = false, remoteFallback: RemoteFallbackEntry | null = null, remoteMirrorWiki: Record<string, unknown> | null = null, remoteMirrorPending: Promise<void> | null = null, remoteMirrorHadRisk = false, remoteMirrorHadCard = false;
  let ledgerGeneration = 0, briefGeneration = 0, briefWriteSeq = 0, chatGeneration = 0, chatWritesInflight = 0;
  const negotiated = () => isProtocolV3(state.statusProtocolVersion, state.threadProtocolVersion);
  const syncThreadMeta = (raw: Record<string, unknown>, sigNow: string, remote: boolean, prev = state.threadState): void => {
    let ts = narrowThreadState(raw);
    if (!ts) { state.threadState = null; state.threadProtocolVersion = 0; return; }
    if (prev && ts.generation < prev.generation) return;
    if (ts.sync && sigNow) {
      if (sigNow === observedChangedSig && ts.sync.sequence === observedChangedSeq) {
        observedChanged = Math.max(observedChanged, ts.sync.changed);
        if (observedChanged > ts.sync.changed) ts = { ...ts, sync: { ...ts.sync, changed: observedChanged } };
      } else if (sigNow !== observedChangedSig || ts.sync.sequence > observedChangedSeq) {
        observedChangedSig = sigNow; observedChangedSeq = ts.sync.sequence; observedChanged = ts.sync.changed;
      }
    }
    state.ledgerRevision = Math.max(state.ledgerRevision, ts.revision);
    state.threadProtocolVersion = ts.protocolVersion;
    if (state.sessionMeta && ts.sessionRevision < state.sessionMeta.sessionRevision) ts = mergeStaleThreadMeta(ts, state.sessionMeta, prev);
    const rawRisk = remote ? normalizeRiskAlert(raw["riskAlert"]) : currentTurnRiskAlert(normalizeRiskAlert(raw["riskAlert"]), ts.sync?.sequence, ts.tabSuggestion?.sequence), keepRisk = remote && !rawRisk && remoteMirrorHadRisk && prev?.riskAlert && loadedScope?.sig === sigNow && prev.sync && ts.sync && prev.sync.sequence > 0 && prev.sync.sequence === ts.sync.sequence && !["running", "waiting_user"].includes(ts.sync.state) && !isRemoteRiskDismissed(sigNow, prev.riskAlert) ? prev.riskAlert : null;
    if (rawRisk) remoteMirrorHadRisk = false;
    state.threadState = { ...ts, riskAlert: keepRisk ?? (remote && isRemoteRiskDismissed(sigNow, rawRisk) ? null : rawRisk) };
    state.sessionMeta = narrowSessionMeta(ts);
    // A confirmed decision must not wait for unrelated history or ledger reads.
    if (!sameRisk(state.threadState.riskAlert, prev?.riskAlert)) { loadedScope = { atEpoch: epoch, remote, sig: sigNow }; renderAll(); }
  };
  const syncCard = (res: Record<string, unknown>, force = false): void => {
    if (!force && (typeof res["revision"] !== "number" || res["revision"] < (state.strategyCard?.revision ?? 0))) return;
    const card = narrowStrategyCard(force ? res : { ...state.strategyCard, ...res });
    state.strategyCard = card;
    const ts = state.threadState;
    if (ts) state.threadState = { ...ts, strategySummary: { ...ts.strategySummary, mode: card.mode, revision: card.revision, count: card.items.length } };
  };
  const syncWrite = (action: CompanionAction, res: Record<string, unknown>, currentIntent: boolean, preGen?: number): void => {
    if (isRecord(res["strategyCard"])) syncCard(res["strategyCard"]);
    const strategy = action === "companion:strategy:apply";
    if (strategy) syncCard(res);
    const ts = state.threadState, rev = res["sessionRevision"];
    if (action === "companion:chat:clear") { if (ts) state.threadState = clearedChatThreadState(ts, res, preGen); hooks.revalidate?.(); return; }
    if (!ts || (typeof rev === "number" && rev < ts.sessionRevision)) return;
    if (action === "companion:supervise:start" || action === "companion:supervise:stop") {
      state.threadState = applySuperviseWriteResult(ts, res, currentIntent);
      state.sessionMeta = narrowSessionMeta(state.threadState); return;
    }
    if (!(strategy || action === "companion:session:apply" || action === "companion:grill:apply"
        || action === "companion:analyze" || action === "companion:rewrite")) return;
    const meta = narrowSessionMeta({ ...ts, ...res });
    const revision = !strategy && typeof res["revision"] === "number" ? Math.max(ts.revision, res["revision"]) : ts.revision;
    state.sessionMeta = meta;
    state.ledgerRevision = Math.max(state.ledgerRevision, revision);
    state.threadState = { ...ts, ...meta, revision };
    if (action === "companion:analyze" || action === "companion:rewrite") { state.lastSupervision = narrowSupervisionOutcome(res["supervision"]); state.lastExecutionDraft = narrowExecutionDraft(res); }
  };
  const ensureRemoteProjection = async (resolved = session()): Promise<EnsureRemoteProjectionResult> => {
    const { input, source } = resolved, atEpoch = epoch, version = configVersion;
    let built = buildCompanionScope(input);
    if (!built.ok && !(built.remote && built.reason === "remote_scope_incomplete")) { hooks.onScopeIncomplete(built.reason); return "incomplete"; }
    if (!built.remote) return "not_remote";
    const threadId = input.threadId?.trim() || "";
    let payload = built.ok ? buildRemoteProjectionPayload(source, threadId, JSON.stringify(built.scope)) : null, pendingFallback: RemoteFallbackEntry | null = null;
    if (!payload) {
      const envId = input.routeEnvId?.trim() || input.environmentId?.trim() || "", fetched = envId && envId !== "local" && threadId ? await fetchRemoteProjectionViaRpc(envId, threadId) : null;
      if (hooks.isDisposed() || epoch !== atEpoch || version !== configVersion) return "stale";
      const matched = fetched ? matchRemoteRpcFallback(input, envId, threadId, fetched, atEpoch) : null;
      if (!matched) { hooks.onScopeIncomplete(built.ok ? "remote_projection_unavailable" : built.reason); return built.ok ? "unavailable" : "incomplete"; }
      built = matched.built; payload = matched.payload; pendingFallback = matched.entry;
    }
    if (!built.ok) { hooks.onScopeIncomplete(built.reason); return "incomplete"; }
    const scopeKey = JSON.stringify(built.scope), prevFallback = remoteFallback;
    state.scopeHint = "";
    if (pendingFallback) remoteFallback = pendingFallback;
    if (scopeKey === lastReportedScopeKey && payload.sequence === lastReportedSequence) return "current";
    if (scopeKey === lastReportedScopeKey && payload.sequence < lastReportedSequence) return "stale";
    try { const res = await send("companion:thread:reportRemoteProjection", { ...built.scope, projection: payload }, true); if (hooks.isDisposed() || epoch !== atEpoch || version !== configVersion) return "stale"; lastReportedScopeKey = scopeKey; lastReportedSequence = payload.sequence; syncThreadMeta(res, scopeSignatureOf(built.scope), built.remote); return "reported"; }
    catch (e) { if (pendingFallback && remoteFallback === pendingFallback) remoteFallback = prevFallback; throw e; }
  };
  const callRpc: CompanionClient["callRpc"] = (action, extra = {}, opts = {}) => {
    const wiki = action === "companion:wiki:get" || action === "companion:wiki:dismissAlert" || action === "companion:wiki:compile" || action === "companion:wiki:boundarySet";
    const scoped = wiki || (opts.scoped ?? !UNSCOPED_ACTIONS.has(action));
    let payload: Record<string, unknown> = { ...extra }, surviveSameProject = false;
    if (scoped || action === "companion:probe") {
      const built = scopeNow();
      if (!built.ok) { hooks.onScopeIncomplete(built.reason); return Promise.reject(codedError("COMPANION_SCOPE_INCOMPLETE", built.reason)); }
      const target = opts.target;
      if (target && (epoch !== target.atEpoch || built.remote !== target.remote || scopeSignatureOf(built.scope) !== target.sig)) return Promise.reject(staleError());
      if (wiki) {
        if (!target || hooks.isDisposed() || (target.remote && action !== "companion:wiki:get")) return Promise.reject(target?.remote && action === "companion:wiki:boundarySet" ? codedError("REMOTE_READONLY", "remote_readonly") : staleError());
        const wikiPayload = wikiRpcPayload(action, built.scope, built.remote, extra), atEpoch = epoch, scopeSig = scopeSignatureOf(built.scope);
        if (action === "companion:wiki:get" && built.remote) return (async () => { if (remoteMirrorPending) await remoteMirrorPending; const cur = scopeNow(); if (hooks.isDisposed() || epoch !== atEpoch || !cur.ok || !cur.remote || cur.remote !== target.remote || scopeSignatureOf(cur.scope) !== scopeSig) throw staleError(); return remoteMirrorWiki ?? rawRequest(action, wikiPayload); })();
        return action === "companion:wiki:boundarySet" ? enqueueWrite(`${action}|${scopeSig}`, () => { const cur = scopeNow(); return hooks.isDisposed() || epoch !== atEpoch || !cur.ok || cur.remote || scopeSignatureOf(cur.scope) !== scopeSig || cur.remote !== target.remote ? Promise.reject(staleError()) : rawRequest(action, wikiPayload); }) : rawRequest(action, wikiPayload);
      }
      payload = sanitizeCompanionPayload({ ...built.scope, ...extra }, built.remote);
      surviveSameProject = opts.surviveSameProject === true && !built.remote && (action === "companion:analyze" || action === "companion:rewrite") && extra["automatic"] !== true;
    }
    return send(action, payload, scoped || action === "companion:probe", { target: opts.target, liveBase: opts.liveBase, livePatch: opts.livePatch, surviveSameProject });
  };
  const send = (action: CompanionAction, payload: Record<string, unknown>, scoped: boolean, { rearmGen, liveBase, target, livePatch, surviveSameProject }: { rearmGen?: number; liveBase?: boolean; target?: LoadedScope; livePatch?: CompanionLivePatch; surviveSameProject?: boolean } = {}) => {
    const atEpoch = epoch, scopeSig = scoped ? scopeSignatureOf(payload) : "global";
    const isSupervise = action === "companion:supervise:start" || action === "companion:supervise:stop";
    // Only explicit toggles change intent. Record them synchronously, before the FIFO.
    if (isSupervise && rearmGen === undefined) { superviseIntentGen++; superviseDesired = action === "companion:supervise:start"; }
    const intent = superviseIntentGen, sessionWrite = isSupervise || action === "companion:session:apply" || action === "companion:grill:apply";
    const isCancellable = scoped && CANCELLABLE_WRITES.has(action), isBriefWrite = BRIEF_WRITE_ACTIONS.has(action);
    const survive = surviveSameProject === true && scoped && (action === "companion:analyze" || action === "companion:rewrite") && payload["automatic"] !== true;
    const isChatWrite = action === "companion:chat:clear" || action === "companion:analyze" || action === "companion:rewrite", trackChatWrite = isChatWrite && (action === "companion:chat:clear" || payload["automatic"] !== true);
    if (action === "companion:cancel") bumpCancelGen(scopeSig);
    if (isBriefWrite) { briefGeneration += 1; briefWriteSeq += 1; }
    if (isChatWrite) { chatGeneration++; if (trackChatWrite) chatWritesInflight++; }
    const atCancelGen = isCancellable ? cancelGenOf(scopeSig) : 0;
    const revalidateV3 = (): void => {
      if (!V3_WRITE_ACTIONS.has(action)) return;
      if (!(action === "companion:session:apply" && payload["op"] === "reportL2Attempt") && !negotiated()) throw codedError("PROTOCOL_RETIRED", "protocol_v3_required");
      const cur = scopeNow(); if (!cur.ok) throw staleError();
      const sig = scopeSignatureOf(cur.scope), op = payload["op"];
      if (sig !== scopeSig || (target && (epoch !== target.atEpoch || cur.remote !== target.remote || sig !== target.sig))) throw staleError();
      if (action === "companion:strategy:apply" && cur.remote && typeof op === "string" && STRATEGY_MUTATING_OPS.has(op)) throw codedError("REMOTE_READONLY", "remote_readonly");
    };
    const exec = async (): Promise<Record<string, unknown>> => {
      let result: Record<string, unknown>, preGen: number | undefined;
      try {
        const isManualStop = action === "companion:supervise:stop" && payload["auto"] !== true;
        if ((!isManualStop && (hooks.isDisposed() || (scoped && epoch !== atEpoch))) || (rearmGen !== undefined && rearmGen !== superviseIntentGen)) throw staleError();
        if (isCancellable && cancelGenOf(scopeSig) !== atCancelGen) throw codedError("CANCELLED", "cancelled");
        revalidateV3();
        if (action === "companion:ledger:confirm") payload["baseRevision"] = state.ledgerRevision;
        if (liveBase && action === "companion:session:apply") {
          if (!state.threadState) throw staleError();
          if (payload["op"] === "claimL2Attempt" && payload["authGeneration"] !== state.threadState.authGeneration) throw codedError("INVALID_PARAMS", "stale_candidate");
          payload["baseRevision"] = state.threadState.sessionRevision;
        } else if (liveBase && action === "companion:strategy:apply" && state.strategyCard) payload["baseRevision"] = state.strategyCard.revision;
        if (livePatch) {
          payload = await livePatch(payload);
          if (hooks.isDisposed() || (scoped && epoch !== atEpoch) || (rearmGen !== undefined && rearmGen !== superviseIntentGen)) throw staleError();
          revalidateV3();
        }
        preGen = state.threadState?.generation; result = await rawRequest(action, payload);
      } finally {
        // A CAS failure also requires a new list, never reuse a pre-write read.
        if (atEpoch === epoch) {
          if (action === "companion:ledger:confirm" || action === "companion:ledger:forget") ledgerGeneration++;
          if (isBriefWrite) briefGeneration++;
          if (trackChatWrite) chatWritesInflight = Math.max(0, chatWritesInflight - 1);
        }
        if (isChatWrite && (atEpoch === epoch || survive)) chatGeneration++;
      }
      const cur = scoped ? scopeNow() : null, scopeMatches = !scoped || Boolean(cur?.ok && scopeSignatureOf(cur.scope) === scopeSig);
      if (hooks.isDisposed() || (!survive && ((scoped && epoch !== atEpoch) || !scopeMatches))) throw staleError();
      if (isCancellable && cancelGenOf(scopeSig) !== atCancelGen) throw codedError("CANCELLED", "cancelled");
      if (survive && (epoch !== atEpoch || !scopeMatches)) return result;
      if (action === "companion:ledger:confirm" && typeof result["revision"] === "number") state.ledgerRevision = Math.max(state.ledgerRevision, result["revision"]);
      if ((action === "companion:ledger:confirm" || action === "companion:ledger:forget") && isRecord(result["brief"])) {
        state.brief = narrowProjectBrief(result["brief"]);
        if (typeof result["markdown"] === "string") state.briefMarkdown = result["markdown"];
      }
      syncWrite(action, result, intent === superviseIntentGen, preGen);
      return result;
    };
    if (action === "companion:cancel") return exec();
    if (WRITE_ACTIONS.has(action)) return enqueueWrite(`${sessionWrite ? "companion:session" : action}|${scopeSig}`, exec);
    const generation = action === "companion:ledger:list" ? ledgerGeneration : action === "companion:brief:get" ? briefGeneration : action === "companion:chat:history" ? chatGeneration : 0;
    const key = `${action}|${generation}|${stableStringify(payload)}`;
    const existing = inflight.get(key);
    if (existing) return existing;
    const run = exec();
    inflight.set(key, run);
    const clear = () => { if (inflight.get(key) === run) inflight.delete(key); };
    void run.then(clear, clear);
    return run;
  };
  const loadSettings = async (): Promise<void> => {
    try { const version = configVersion, res = await callRpc("companion:config:get", {}, { scoped: false, op: "config-get" }); if (hooks.isDisposed() || version !== configVersion) return; state.settings = narrowSettings(isRecord(res["config"]) ? res["config"] : res); renderAll(); hooks.onSettingsLoaded?.(); } catch (e) { if (!hooks.isDisposed()) { hooks.fail(e); renderAll(); } }
  };
  let latestStatusSeq = 0, statusPending: Promise<void> | null = null;
  const refreshStatus = ({ force = false } = {}): Promise<void> => {
    if (!force && statusPending) return statusPending;
    const seq = ++latestStatusSeq;
    statusPending = rawRequest("companion:status", {}).then(res => {
      if (hooks.isDisposed() || seq !== latestStatusSeq) return;
      const wasV3 = negotiated(), status = narrowStatus(res);
      state.status = status; state.route = status?.route ?? null; state.statusProtocolVersion = status?.protocolVersion ?? 0;
      if (!wasV3 && negotiated() && state.threadState) hooks.onThreadLoaded?.(); else if (wasV3 && !negotiated()) hooks.revalidate?.();
    }).catch(error => {
      if (!hooks.isDisposed() && seq === latestStatusSeq) { state.statusProtocolVersion = 0; hooks.fail(error); hooks.revalidate?.(); }
    }).finally(() => {
      if (hooks.isDisposed() || seq !== latestStatusSeq) return;
      statusPending = null;
      const changed = state.refreshingRoute; state.refreshingRoute = false;
      if (state.busyOp !== "config") renderAll(changed);
    });
    return statusPending;
  };

  const loadModelsAndStatus = async (): Promise<void> => {
    await Promise.all([refreshStatus(), callRpc("companion:models:list").then(res => { if (!hooks.isDisposed()) { state.models = narrowModelPresets(res); renderAll(); } }).catch(hooks.fail)]);
  };
  const loadAdvisorStatus = async (): Promise<void> => {
    try { const res = await callRpc("companion:advisor:status", {}, { scoped: false, op: "advisor-status" }); if (!hooks.isDisposed()) { state.advisorStatus = narrowAdvisorStatus(res); renderAll(); } } catch { state.advisorStatus = null; }
  };
  const loadStrategy = async (): Promise<void> => {
    try { const res = await callRpc("companion:strategy:get", {}, { op: "strategy-get" }); if (!hooks.isDisposed()) { syncCard(res); renderAll(); } } catch (e) { if (!hooks.isDisposed()) hooks.fail(e); }
  };
  const reloadStrategyIfLive = async (target: LoadedScope): Promise<void> => {
    const cur = scopeNow(); if (epoch === target.atEpoch && cur.ok && cur.remote === target.remote && scopeSignatureOf(cur.scope) === target.sig) await loadStrategy();
  };
  const changeSetting = async (action: "companion:strategy:apply" | "companion:session:apply", extra: Record<string, unknown>): Promise<void> => {
    const target = loadedScope, strategy = action === "companion:strategy:apply";
    if (!target || !negotiated()) return;
    if (strategy && target.remote) throw codedError("REMOTE_READONLY", "remote_readonly");
    if (!state.threadState || pendingSettings || settingChange) return;
    settingChange = true; renderAll();
    try {
      if (strategy && !state.strategyCard) await loadStrategy();
      const baseRevision = strategy ? state.strategyCard?.revision : state.threadState.sessionRevision;
      if (baseRevision === undefined) throw staleError();
      await callRpc(action, { ...extra, baseRevision }, { target, liveBase: !strategy });
    } catch (error) {
      if (strategy && companionErrorCode(error) === "REVISION_CONFLICT") await reloadStrategyIfLive(target);
      throw error;
    } finally { settingChange = false; if (!hooks.isDisposed()) renderAll(); }
  };
  const setProjectMode = (mode: "stable" | "active") => changeSetting("companion:strategy:apply", { op: "setMode", mode });
  const setSessionModelOverride = (modelId: string) => changeSetting("companion:session:apply", { op: "setModelOverride", modelId });

  const applyGrill = async (input: GrillApplyInput): Promise<Record<string, unknown>> => {
    if (!negotiated()) throw codedError("PROTOCOL_RETIRED", "protocol_v3_required");
    const target = loadedScope, payload: Record<string, unknown> = { op: input.op };
    const keys: ReadonlyArray<Exclude<keyof GrillApplyInput, "op">> = ["grillRevision", "projectBaseRevision", "reframe", "question", "decision", "spec", "value", "questionId", "choiceId", "label", "customText", "approvalId", "approvedSpecDigest"];
    for (const k of keys) if (input[k] !== undefined) payload[k] = input[k];
    const liveRev = state.threadState?.sessionRevision ?? state.sessionMeta?.sessionRevision;
    if (payload["baseRevision"] === undefined && typeof liveRev === "number") payload["baseRevision"] = liveRev;
    if (input.op === "approve" && input.projectBaseRevision === undefined) {
      if (!state.strategyCard) await loadStrategy();
      const rev = state.strategyCard?.revision;
      if (rev === undefined) throw codedError("COMPANION_UNAVAILABLE", "strategy_unavailable");
      payload["projectBaseRevision"] = rev;
    }
    const res = await callRpc("companion:grill:apply", payload, { op: "grill-apply", ...(target ? { target } : {}) });
    if (!hooks.isDisposed()) renderAll();
    return res;
  };
  const applyStrategy = async (input: StrategyApplyInput): Promise<Record<string, unknown>> => {
    if (!negotiated()) throw codedError("PROTOCOL_RETIRED", "protocol_v3_required");
    const target = loadedScope; if (!target) throw staleError();
    if (target.remote && input.op !== "packHandoff") throw codedError("REMOTE_READONLY", "remote_readonly");
    const patchFn = input.op === "setPreferences" && isPrefsPatch(input.preferences) ? input.preferences : null;
    if (!state.strategyCard) await loadStrategy();
    const card = state.strategyCard;
    if (!patchFn && (!card || (input.op === "remove" && !card.items.some((item) => item.id === input.id)))) throw staleError();
    const payload: Record<string, unknown> = { op: input.op, baseRevision: card?.revision ?? 0 };
    if (input.op === "add" || input.op === "update") payload["item"] = input.item;
    else if (input.op === "remove") payload["id"] = input.id;
    else if (input.op === "setMode") payload["mode"] = input.mode;
    else if (input.op === "setPreferences") payload["preferences"] = patchFn ? {} : input.preferences;
    else if (input.op === "packHandoff") payload["ids"] = [...input.ids];
    const livePatch: CompanionLivePatch | undefined = patchFn ? async (next) => {
      if (!state.strategyCard) await loadStrategy();
      if (hooks.isDisposed() || epoch !== target.atEpoch) throw staleError();
      const latest = state.strategyCard;
      if (!latest) throw codedError("COMPANION_UNAVAILABLE", "strategy_unavailable");
      next["baseRevision"] = latest.revision; next["preferences"] = patchFn({ ...latest.preferences });
      return next;
    } : undefined;
    try { return await callRpc("companion:strategy:apply", payload, { op: "strategy-apply", target, liveBase: true, ...(livePatch ? { livePatch } : {}) }); }
    catch (error) { if (companionErrorCode(error) === "REVISION_CONFLICT") await reloadStrategyIfLive(target); throw error; }
  };
  const loadThreadInner = async (forceFull: boolean, retried = false): Promise<void> => {
    if (hooks.isDisposed()) return;
    const resolved = session();
    let built = buildCompanionScope(resolved.input);
    hooks.syncScope(built);
    const atEpoch = epoch;
    if (!built.ok && !(built.remote && built.reason === "remote_scope_incomplete")) { hooks.onScopeIncomplete(built.reason); renderAll(); return; }
    let skipThreadState = false;
    if (built.remote) {
      let reported: EnsureRemoteProjectionResult;
      try { reported = await ensureRemoteProjection(resolved); }
      catch (error) { if (atEpoch === epoch && !hooks.isDisposed()) { hooks.fail(error); renderAll(); } return; }
      if (reported === "reported") { skipThreadState = true; built = buildCompanionScope(session().input); }
      else if (reported !== "current") { if (epoch === atEpoch && !hooks.isDisposed()) renderAll(); return; }
    } else if (pendingStop) await pendingStop; // Release the old slot before reading or arming the next local scope.
    if (epoch !== atEpoch || hooks.isDisposed() || !built.ok) return;
    const prevTs = state.threadState, sigNow = scopeSignatureOf(built.scope), firstForScope = loadedScope?.sig !== sigNow;
    const steady = !forceFull && !built.remote && !firstForScope && !!prevTs && hooks.isPanelsClosed?.() === true;
    steadySkipped = steady;
    const maybeSend = (action: CompanionAction, payload: Record<string, unknown>) => (steady ? Promise.resolve(null) : send(action, payload, true));
    // A slow history or ledger read must never delay revoking permission to send.
    const threadPromise = skipThreadState ? null : send("companion:thread:state", { ...built.scope }, true).then(raw => {
      if (epoch !== atEpoch || hooks.isDisposed()) return;
      syncThreadMeta(raw, sigNow, built.remote);
      hooks.revalidate?.();
    }, error => {
      if (epoch === atEpoch && !hooks.isDisposed()) { state.threadProtocolVersion = 0; hooks.revalidate?.(); }
      throw error;
    });
    const generation = ledgerGeneration, briefGen = briefGeneration, chatGen = chatGeneration;
    const briefPromise = firstForScope && !built.remote ? send("companion:brief:get", { ...built.scope }, true) : Promise.resolve(null);
    const chatPromise = maybeSend("companion:chat:history", { ...built.scope, ...(built.remote ? {} : { allThreads: true }), limit: 40 });
    const activeSrc = built.remote ? (session().source ?? resolved.source) : null, mirrorPromise = built.remote ? fetchRemoteCompanionMirror({ envId: built.scope["environmentId"] ?? "", threadId: built.scope["threadId"] ?? "", projectId: built.scope["projectId"] ?? "", projectRoot: resolveRemoteProjectRoot(activeSrc, built.scope["environmentId"] ?? "", built.scope["threadId"] ?? ""), lastAssistantMessageId: lastFinishedAssistantMessageId(activeSrc) }) : Promise.resolve(null);
    if (built.remote) remoteMirrorPending = mirrorPromise.then((m) => { if (epoch === atEpoch && !hooks.isDisposed()) remoteMirrorWiki = isRecord(m?.wiki) ? m.wiki : null; }, () => undefined);
    const [threadRes, ledgerRes, statsRes, briefRes, chatRes, strategyRes, mirrorRes] = await Promise.allSettled([threadPromise, maybeSend("companion:ledger:list", { ...built.scope }), maybeSend("companion:redaction:stats", { ...built.scope }), briefPromise, chatPromise, maybeSend("companion:strategy:get", { ...built.scope }), mirrorPromise]);
    // Epoch guard: a stale load must never write thread-scoped state back.
    if (epoch !== atEpoch || hooks.isDisposed()) return;
    if (skipThreadState || threadRes.status === "fulfilled" || (ledgerRes.status === "fulfilled" && ledgerRes.value) || (briefRes.status === "fulfilled" && briefRes.value)) loadedScope = { atEpoch, remote: built.remote, sig: sigNow };
    if (generation === ledgerGeneration && ledgerRes.status === "fulfilled" && ledgerRes.value) {
      state.claims = narrowClaims(ledgerRes.value);
      if (typeof ledgerRes.value["revision"] === "number") state.ledgerRevision = Math.max(state.ledgerRevision, ledgerRes.value["revision"]);
    }
    if (statsRes.status === "fulfilled" && statsRes.value) {
      state.redactionStats = { messages: typeof statsRes.value["messages"] === "number" ? statsRes.value["messages"] : 0, blocked: typeof statsRes.value["blocked"] === "number" ? statsRes.value["blocked"] : 0 };
    }
    if (!built.remote && briefGen === briefGeneration && briefRes.status === "fulfilled" && briefRes.value) {
      state.brief = narrowProjectBrief(briefRes.value["brief"]);
      state.briefMarkdown = typeof briefRes.value["markdown"] === "string" ? briefRes.value["markdown"] : "";
    }
    if (chatGen === chatGeneration && chatWritesInflight === 0 && chatRes.status === "fulfilled" && chatRes.value) state.chatTurns = narrowChatHistory(chatRes.value["turns"], state.chatTurns);
    if (strategyRes.status === "fulfilled" && strategyRes.value) syncCard(strategyRes.value);
    if (built.remote && mirrorRes.status === "fulfilled") { const m = mirrorRes.value, sc = m?.strategyCard, raCand = m?.riskAlert ? normalizeRiskAlert(m.riskAlert) : null, ra = raCand && !isRemoteRiskDismissed(sigNow, raCand) ? raCand : null; remoteMirrorWiki = isRecord(m?.wiki) ? m.wiki : null; if (m?.chatTurns.length) state.chatTurns = mergeMirroredTurns(narrowChatHistory(m.chatTurns), state.chatTurns); if (!state.claims.length && m?.claims.length) state.claims = narrowClaims({ claims: m.claims }); if (isRecord(sc)) { remoteMirrorHadCard = true; syncCard(sc, true); } else if (remoteMirrorHadCard) { remoteMirrorHadCard = false; if (strategyRes.status === "fulfilled" && strategyRes.value) syncCard(strategyRes.value, true); else state.strategyCard = null; } const curTs = state.threadState, sy = curTs?.sync; if (curTs && ra) { remoteMirrorHadRisk = true; if (!sameRisk(curTs.riskAlert, ra)) { state.threadState = { ...curTs, riskAlert: ra }; hooks.revalidate?.(); } } else if (curTs && remoteMirrorHadRisk) { remoteMirrorHadRisk = false; if (curTs.riskAlert) { state.threadState = { ...curTs, riskAlert: null }; hooks.revalidate?.(); } } if (state.threadState && !state.threadState.riskAlert && (m?.tabSuggestionText || m?.tabSuggestionDirections?.length) && sy && sy.sequence > 0 && !["running", "waiting_user"].includes(sy.state)) { const dirs = m.tabSuggestionDirections?.length ? { directions: m.tabSuggestionDirections } : {}, curTab = state.threadState.tabSuggestion; if (!curTab || curTab.sequence !== sy.sequence) { state.threadState = { ...state.threadState, tabSuggestion: { sequence: sy.sequence, text: m.tabSuggestionText, ...dirs } }; hooks.revalidate?.(); } else if ((m.tabSuggestionDirections?.length ?? 0) > (curTab.directions?.length ?? 0)) { state.threadState = { ...state.threadState, tabSuggestion: { ...curTab, ...(curTab.text ? {} : { text: m.tabSuggestionText }), ...dirs } }; hooks.revalidate?.(); } } }
    if (!skipThreadState && threadRes.status === "rejected") hooks.fail(threadRes.reason);
    const nextTs = state.threadState;
    if (built.remote && !skipThreadState && !retried && nextTs && (!nextTs.sync || nextTs.sync.sequence <= 0)) { lastReportedScopeKey = ""; lastReportedSequence = -1; await loadThreadInner(true, true); return; }
    if (steady && prevTs && nextTs && (nextTs.sync?.sequence !== prevTs.sync?.sequence || nextTs.sessionRevision !== prevTs.sessionRevision || nextTs.revision !== prevTs.revision || nextTs.generation !== prevTs.generation)) {
      await loadThreadInner(true); return;
    }
    renderAll(); hooks.onThreadLoaded?.();
  };

  let pendingSettings = 0, settingChange = false;
  const saveSettings = async (update: SettingsUpdate): Promise<boolean> => {
    const atEpoch = epoch, target = loadedScope;
    pendingSettings++; state.busyOp = "config"; renderAll();
    try {
      await enqueueWrite("companion:config:set|global", async () => {
        if (hooks.isDisposed() || !state.settings) throw staleError();
        const prev = state.settings, genBefore = superviseIntentGen, wasSupervising = state.threadState?.supervising === true;
        const config = typeof update === "function" ? update(prev) : update;
        const res = await rawRequest("companion:config:set", { config });
        if (hooks.isDisposed()) return res;
        // Commit before releasing the FIFO so derived patches always see the latest settings.
        configVersion++; lastReportedScopeKey = ""; lastReportedSequence = -1;
        state.settings = narrowSettings(res["config"] ?? res);
        if (state.settings.backend !== prev.backend || state.settings.modelId !== prev.modelId) {
          state.statusProtocolVersion = 0; state.status = state.route = state.probeResult = null; state.refreshingRoute = true; renderAll(true); hooks.revalidate?.();
        }
        void refreshStatus({ force: true });
        if (atEpoch !== epoch || hooks.isDisposed()) return res;
        const built = scopeNow();
        if (!built.ok || (target && scopeSignatureOf(built.scope) !== target.sig)) return res;
        const shouldRearm = superviseIntentGen === genBefore ? wasSupervising : superviseDesired === true;
        if (!shouldRearm) { if (state.threadState?.supervising) state.threadState = { ...state.threadState, supervising: false, ...(state.threadState.supervisionLevel !== undefined ? { supervisionLevel: "off" } : {}) }; return res; }
        const rearmGen = superviseIntentGen;
        try {
          const supRes = await send("companion:supervise:start", { ...built.scope, level: "l1", auto: true }, true, { rearmGen });
          if (supRes["supervising"] !== true) {
            if (supRes["manualStopped"] === true) return res;
            throw codedError("COMPANION_UNAVAILABLE", "supervision_restore_failed");
          }
        } catch (supErr) {
          if (rearmGen !== superviseIntentGen || atEpoch !== epoch || hooks.isDisposed()) return res;
          if (state.threadState) state.threadState = { ...state.threadState, supervising: false, ...(state.threadState.supervisionLevel !== undefined ? { supervisionLevel: "off" } : {}) };
          hooks.fail(supErr);
        }
        return res;
      });
      return true;
    } catch (e) { if (!hooks.isDisposed()) hooks.fail(e); return false; }
    finally {
      if (--pendingSettings === 0 && state.busyOp === "config") state.busyOp = null;
      if (!hooks.isDisposed()) renderAll();
    }
  };

  return {
    state, scopeNow, currentScopeInput, callRpc, ensureRemoteProjection, cancelScope, stopScope, bumpCancelGeneration,
    loadedScope: () => loadedScope, briefWriteSeq: (): number => briefWriteSeq,
    epoch: () => epoch, bumpEpoch: (): void => { epoch++; loadedScope = null; remoteFallback = null; remoteMirrorWiki = null; remoteMirrorPending = null; remoteMirrorHadRisk = false; remoteMirrorHadCard = false; state.threadProtocolVersion = 0; state.sessionMeta = null; state.strategyCard = null; briefGeneration++; chatGeneration++; chatWritesInflight = 0; superviseIntentGen++; superviseDesired = null; observedChangedSig = ""; observedChangedSeq = -1; observedChanged = 0; steadySkipped = false; },
    clearInflight: () => inflight.clear(), loadSettings, loadModelsAndStatus, loadAdvisorStatus, loadThread: (opts) => loadThreadInner(opts?.steady !== true), needsFullRefresh: (): boolean => steadySkipped,
    isConfigSaving: (): boolean => pendingSettings > 0 || settingChange, saveSettings,
    protocolVersion: () => negotiated() ? 3 : 0, isProtocolV3: negotiated,
    loadStrategy, setProjectMode, setSessionModelOverride, applyGrill, applyStrategy,
  };
}
