import type { PluginContext } from "../drawer/types";
import type { CompanionClient, LoadedScope } from "./companion-client";
import type { GhostSuggestController } from "./ghost-suggest";
import { scopeSignatureOf, type CompanionSessionMeta } from "./protocol-v3";
import { extractRouteEnvId, isRecord, sameEnvironment, type CompanionScopeInput, type CompanionScopeResult, type CompanionThreadState } from "./types";
import { projectionIdentity, type createRemoteProjectionReader } from "./remote-projection";

type Rec = Record<string, unknown>;
function rec(v: unknown): Rec { return isRecord(v) ? v : {}; }
function id(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }

export function routeKey(ctx: PluginContext): string {
  try { return ctx.routeKey() || ""; } catch { return ""; }
}

export function resolveSession(ctx: PluginContext, read: ReturnType<typeof createRemoteProjectionReader>) {
  const context = rec(ctx.state?.context);
  const env = rec(context["environment"]);
  const project = rec(context["project"]);
  const routeEnvId = extractRouteEnvId(routeKey(ctx));
  const threadId = id(ctx.currentThreadId()) || id(ctx.state?.threadId) || id(context["threadId"]);
  const hostEnv = id(context["environmentId"]) || id(env["id"]);
  const localEnv = id(context["localEnvironmentId"]);
  const matching = (!context["threadId"] || context["threadId"] === threadId) &&
    (!routeEnvId || !hostEnv || sameEnvironment(routeEnvId, hostEnv));
  const remote = [context, env].some(s => s["remote"] === true || s["isRemote"] === true);
  const hostLocal = matching && !remote && context["ok"] !== false && Object.keys(context).length > 0 &&
    (!routeEnvId || sameEnvironment(routeEnvId, localEnv || hostEnv));
  const base = { threadId, routeEnvId };
  const pending = { input: { ...base, remote: true }, source: null };
  if (!threadId) return pending;
  if (hostLocal) {
    const input: CompanionScopeInput = {
      ...base, remote: false, environmentId: hostEnv || localEnv,
      projectId: id(context["projectId"]) || id(project["id"]),
      worktreeId: id(context["worktreeId"]) || id(rec(context["worktree"])["id"]),
      projectRoot: id(context["projectRoot"]) || id(project["root"]) || id(project["path"]) || id(ctx.state?.projectRoot),
      projectSlug: id(context["projectSlug"]),
    };
    return { input, source: null };
  }

  // A stale local context cannot supply project/worktree IDs for a Connect route.
  const trusted = matching && remote ? context : {};
  const expectedEnv = routeEnvId || (matching && remote ? hostEnv : "");
  const source = read(threadId, expectedEnv);
  const fiber = source && projectionIdentity(source, expectedEnv);
  if (fiber?.local) {
    if (remote || (routeEnvId && !sameEnvironment(routeEnvId, localEnv))) return pending;
    return { input: { ...base, remote: false, environmentId: fiber.environmentId }, source: null };
  }
  const host = projectionIdentity(trusted, expectedEnv);
  if (!host || (host.projectId && fiber?.projectId && host.projectId !== fiber.projectId) ||
      (host.worktreeId && fiber?.worktreeId && host.worktreeId !== fiber.worktreeId)) return pending;
  const input: CompanionScopeInput = {
    ...base, remote: true, environmentId: host.environmentId || fiber?.environmentId,
    projectId: host.projectId || fiber?.projectId, worktreeId: host.worktreeId || fiber?.worktreeId,
  };
  return { input, source };
}

export function isLiveTarget(client: CompanionClient, target: LoadedScope): boolean {
  const cur = client.scopeNow();
  return client.epoch() === target.atEpoch && cur.ok && cur.remote === target.remote && scopeSignatureOf(cur.scope) === target.sig;
}

export function liveTargetSnapshot(
  client: CompanionClient,
  renderedSig: string | null,
  hasTurns: boolean,
): LoadedScope | null {
  const loaded = client.loadedScope();
  const live = client.scopeNow();
  if (loaded === null && !hasTurns) {
    if (live.ok) {
      return { atEpoch: client.epoch(), remote: live.remote, sig: scopeSignatureOf(live.scope) };
    }
    void client.loadThread();
    return null;
  }
  if (
    loaded &&
    loaded.atEpoch === client.epoch() &&
    (renderedSig === null || renderedSig === loaded.sig) &&
    live.ok &&
    live.remote === loaded.remote &&
    scopeSignatureOf(live.scope) === loaded.sig
  ) {
    return { atEpoch: loaded.atEpoch, remote: live.remote, sig: scopeSignatureOf(live.scope) };
  }
  void client.loadThread();
  return null;
}

export type SupervisionLevel = "off" | "l1" | "l2";

export function narrowSupervisionLevel(v: unknown): SupervisionLevel | undefined {
  return v === "off" || v === "l1" || v === "l2" ? v : undefined;
}

export function applySuperviseWriteResult(
  ts: CompanionThreadState,
  res: Record<string, unknown>,
  currentIntent: boolean,
): CompanionThreadState {
  const rev = res["sessionRevision"], auth = res["authGeneration"];
  const supervising = currentIntent ? res["supervising"] === true : ts.supervising;
  const lvl = narrowSupervisionLevel(res["supervisionLevel"]);
  const ms = typeof res["manualStopped"] === "boolean" ? res["manualStopped"] : undefined;
  const versioned = typeof rev === "number" && Number.isSafeInteger(rev) && typeof auth === "number" && Number.isSafeInteger(auth) && auth >= 0;
  return {
    ...ts,
    supervising,
    ...(currentIntent && lvl !== undefined ? { supervisionLevel: lvl } : {}),
    ...(currentIntent && ms !== undefined ? { manualStopped: ms } : {}),
    sessionRevision: versioned ? rev : ts.sessionRevision,
    authGeneration: versioned ? Math.max(ts.authGeneration, auth) : -1,
  };
}

/** `chat:clear` bumps the server generation and deletes the tab suggestion; mirror it without double-bumping after an out-of-order refresh. */
export function clearedChatThreadState(ts: CompanionThreadState, res: Rec, preGen?: number): CompanionThreadState {
  const g = res["generation"];
  const floor = typeof g === "number" && Number.isFinite(g) ? g : (preGen !== undefined ? preGen + 1 : ts.generation);
  const generation = Math.max(ts.generation, floor);
  return generation > ts.generation ? { ...ts, tabSuggestion: null, generation } : { ...ts, generation };
}

export function mergeStaleThreadMeta(
  ts: CompanionThreadState,
  sessionMeta: CompanionSessionMeta,
  prev: CompanionThreadState | null,
): CompanionThreadState {
  return {
    ...ts,
    ...sessionMeta,
    pendingL2: sessionMeta.pendingL2 ?? ts.pendingL2,
    supervising: prev?.supervising ?? ts.supervising,
    ...(prev?.supervisionLevel !== undefined ? { supervisionLevel: prev.supervisionLevel } : {}),
    ...(prev?.manualStopped !== undefined ? { manualStopped: prev.manualStopped } : {}),
    authGeneration: prev?.authGeneration === -1 ? -1 : Math.max(prev?.authGeneration ?? -1, ts.authGeneration),
    rounds: Math.max(ts.rounds, sessionMeta.rounds),
  };
}

export interface ScopeFlagStore {
  readonly autoArmedScopes: Set<string>;
  readonly stoppedScopes: Set<string>;
  readonly autoArmedOverflow: boolean;
  ownedAutoPayload: Record<string, unknown> | null;
  persist(): void;
}

export function canInheritInitialL2(
  store: ScopeFlagStore,
  sig: string,
  level: SupervisionLevel | undefined,
  hasLocalRef: boolean,
): boolean {
  if (level === "l1" || level === "off" || hasLocalRef) return false;
  if (sig && store.autoArmedScopes.has(sig)) return false;
  if (level === "l2") return true;
  return !store.autoArmedOverflow;
}

export function nextInitialBackendKey(input: {
  readonly prev: string; readonly curKey: string; readonly curSig: string; readonly hasLocalRef: boolean;
  readonly scopeSwitched: boolean; readonly ts: CompanionThreadState | null; readonly l2Enabled: boolean | undefined;
  readonly scopeFlags: ScopeFlagStore;
}): string {
  const { prev, curKey, curSig, hasLocalRef, scopeSwitched, ts, l2Enabled, scopeFlags } = input;
  const canInherit = canInheritInitialL2(scopeFlags, curSig, ts?.supervisionLevel, hasLocalRef);
  if (ts?.supervising === true && l2Enabled !== false && !scopeSwitched && curKey && canInherit) return curKey;
  if (curKey && prev === curKey && !canInherit) return "";
  return prev;
}

export function computeAutopilotEffective(input: {
  readonly scope: CompanionScopeResult; readonly key: string; readonly sig: string; readonly hasLocalRef: boolean;
  readonly ts: CompanionThreadState | null; readonly l2Enabled: boolean; readonly protocolV3: boolean;
  readonly hardStopped: boolean; readonly scopeSwitched: boolean; readonly initialBackendKey: string;
  readonly autopilotArmedThreads: ReadonlySet<string>; readonly manualStoppedThreads: ReadonlySet<string>;
  readonly scopeFlags: ScopeFlagStore;
}): boolean {
  const { scope, key, sig, hasLocalRef, ts, l2Enabled, protocolV3, hardStopped, scopeSwitched, initialBackendKey, autopilotArmedThreads, manualStoppedThreads, scopeFlags } = input;
  const lvl = ts?.supervisionLevel;
  const explicitlyArmed = Boolean(key && autopilotArmedThreads.has(key));
  const inherited = Boolean(key && !scopeSwitched && initialBackendKey === key && canInheritInitialL2(scopeFlags, sig, lvl, hasLocalRef));
  return Boolean(key && scope.ok && !scope.remote && ts?.supervising && !ts.muted && ts.manualStopped !== true
    && lvl !== "l1" && lvl !== "off" && protocolV3 && l2Enabled && !hardStopped
    && !(sig && scopeFlags.autoArmedScopes.has(sig)) && (explicitlyArmed || inherited)
    && !manualStoppedThreads.has(key) && !(sig && scopeFlags.stoppedScopes.has(sig)));
}

export function resolveDisposeAutoStop(input: {
  readonly lastScopePayload: Record<string, string> | null; readonly lastScopeRemote: boolean;
  readonly autoArmedScopePayload: Record<string, unknown> | null; readonly curKey: string;
  readonly ts: CompanionThreadState | null; readonly l2Enabled: boolean;
  readonly autopilotArmedThreads: ReadonlySet<string>; readonly manualStoppedThreads: ReadonlySet<string>;
  readonly scopeFlags: ScopeFlagStore;
}): Record<string, unknown> | null {
  const { autoArmedScopePayload, curKey, ts, l2Enabled, autopilotArmedThreads } = input;
  if (!l2Enabled) return null;
  const explicitL2 = Boolean((curKey && autopilotArmedThreads.has(curKey)) || ts?.supervisionLevel === "l2");
  if (explicitL2) return null;
  return autoArmedScopePayload ? { ...autoArmedScopePayload, level: "l1", auto: true } : null;
}

declare global {
  interface Window {
    __t3HubCompanionScopeFlags?: ScopeFlagStore;
  }
}

const SCOPE_FLAGS_STORAGE_KEY = "t3.hub.companion.scopeFlags.v1";

function readStorage(): { storage: Storage | null; failed: boolean } {
  try {
    return {
      storage: typeof window !== "undefined" && window.sessionStorage ? window.sessionStorage : null,
      failed: false,
    };
  } catch {
    return { storage: null, failed: true };
  }
}

function trimSet(set: Set<string>, max = 128): string[] {
  while (set.size > max) {
    const oldest = set.values().next().value;
    if (oldest === undefined) break;
    set.delete(oldest);
  }
  return [...set];
}

export function getCompanionScopeFlags(): ScopeFlagStore {
  const win = typeof window !== "undefined" ? window : null;
  if (win?.__t3HubCompanionScopeFlags) return win.__t3HubCompanionScopeFlags;
  const autoArmedScopes = new Set<string>();
  const stoppedScopes = new Set<string>();
  let overflow = false;
  const initial = readStorage();
  if (initial.failed) overflow = true;
  if (initial.storage) {
    try {
      const raw = initial.storage.getItem(SCOPE_FLAGS_STORAGE_KEY);
      if (raw) {
        const parsed: unknown = JSON.parse(raw);
        if (!isRecord(parsed)) {
          overflow = true;
        } else {
          if (parsed["o"] === 1 || parsed["o"] === true || parsed["autoArmedOverflow"] === true) overflow = true;
          const hasAuto = parsed["autoArmed"] !== undefined;
          const hasStopped = parsed["stopped"] !== undefined;
          if ((hasAuto && !Array.isArray(parsed["autoArmed"])) || (hasStopped && !Array.isArray(parsed["stopped"]))) {
            overflow = true;
          } else if (!overflow && !hasAuto && !hasStopped) {
            overflow = true;
          }
          if (Array.isArray(parsed["autoArmed"])) {
            for (const item of parsed["autoArmed"]) {
              if (typeof item === "string" && item) autoArmedScopes.add(item);
              else overflow = true;
            }
          }
          if (Array.isArray(parsed["stopped"])) {
            for (const item of parsed["stopped"]) {
              if (typeof item === "string" && item) stoppedScopes.add(item);
            }
          }
          if (autoArmedScopes.size > 128) {
            overflow = true;
            trimSet(autoArmedScopes, 128);
          }
        }
      }
    } catch {
      overflow = true;
    }
  }
  const store: ScopeFlagStore = {
    autoArmedScopes,
    stoppedScopes,
    ownedAutoPayload: null,
    get autoArmedOverflow(): boolean { return overflow; },
    persist(): void {
      if (autoArmedScopes.size > 128) overflow = true;
      const autoArmed = trimSet(autoArmedScopes, 128);
      const stopped = trimSet(stoppedScopes, 128);
      const { storage: st, failed } = readStorage();
      if (failed) { overflow = true; return; }
      if (!st) return;
      const payload = overflow ? JSON.stringify({ o: 1, autoArmed, stopped }) : JSON.stringify({ autoArmed, stopped });
      try {
        st.setItem(SCOPE_FLAGS_STORAGE_KEY, payload);
      } catch {
        overflow = true;
        try { st.removeItem(SCOPE_FLAGS_STORAGE_KEY); } catch { /* ignore */ }
        try { st.setItem(SCOPE_FLAGS_STORAGE_KEY, '{"o":1}'); } catch { /* quota/private */ }
      }
    },
  };
  if (win) {
    try {
      Object.defineProperty(win, "__t3HubCompanionScopeFlags", { value: store, enumerable: false, configurable: true, writable: true });
    } catch { /* non-extensible window */ }
  }
  return store;
}

/** Only an explicitly authorized local L2 session may request automatic analysis. */
export function createL2Trigger(
  client: CompanionClient, enabled: () => boolean,
  analyze: (mode: "director" | "translate_question") => Promise<void>,
): () => void {
  let last = "", attempts = 0, retryAt = 0;
  return () => {
    const { threadState: ts, settings, busyOp, lastFinal } = client.state;
    const target = client.loadedScope(), sync = ts?.sync;
    if (!ts || ts.askFinal || ts.riskAlert || !sync || !settings || !target || target.remote || busyOp || !enabled() || !isLiveTarget(client, target)) return;
    if (ts.rounds >= settings.supervision.maxRounds || sync.sequence <= Math.max(0, ts.analyzedThrough)
      || !["idle", "candidate_done", "waiting_user"].includes(sync.state)) return;
    const key = `${target.atEpoch}:${target.sig}:${sync.sequence}`;
    if (last !== key) { last = key; attempts = 0; retryAt = 0; }
    if (attempts >= 3 || Date.now() < retryAt) return;
    attempts++; retryAt = Infinity;
    const retryIfFailed = (): void => {
      if (last === key && isLiveTarget(client, target) && client.state.lastFinal === lastFinal) retryAt = Date.now() + 10000;
    };
    void analyze(sync.state === "waiting_user" ? "translate_question" : "director").then(retryIfFailed, retryIfFailed);
  };
}

export function createTabFollowups(ctx: PluginContext, client: CompanionClient, active: () => boolean) {
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const cancel = (): void => {
    for (const timer of timers) ctx.cancelTimer(timer);
    timers.clear();
  };
  const schedule = (): void => {
    cancel();
    const epoch = client.epoch();
    for (const delay of [3000, 6500]) {
      const timer = ctx.later(() => {
        if (timers.delete(timer) && epoch === client.epoch() && active()) void client.loadThread({ steady: true });
      }, delay);
      timers.add(timer);
    }
  };
  return { cancel, schedule };
}

export function restoreTabSuggestion(input: {
  readonly client: CompanionClient;
  readonly ghost: GhostSuggestController | null;
  readonly isTaskRunning: () => boolean;
  readonly isAutopilotEffective: () => boolean;
}): void {
  const { client, ghost, isTaskRunning, isAutopilotEffective } = input;
  const ts = client.state.threadState, tab = ts?.tabSuggestion;
  if (!ts || ts.askFinal || ts.riskAlert || !tab || !ghost || ts.muted || tab.sequence !== ts.sync?.sequence) return;
  if (!client.isProtocolV3() || isTaskRunning() || isAutopilotEffective() || ts.supervisionLevel === "l2") return;
  if (ts.sync?.state === "running" || ts.sync?.state === "waiting_user") return;
  const built = client.scopeNow(), sig = built.ok ? scopeSignatureOf(built.scope) : "";
  if (ghost.currentCandidate() || ghost.wasDismissed(tab.sequence, sig)) return;
  // showLive checks the editor and IME before rendering, keeping a new candidate suspended while typing.
  ghost.showLive(tab.text, client, isAutopilotEffective, { automatic: true, isTaskRunning });
}

/** Manual operations must wait for cancellation of an in-flight automatic analysis. */
export function createCancelBarrier(client: CompanionClient) {
  let cancelBarrier: Promise<"ok" | "timeout"> | null = null, stopCancel: (() => void) | null = null;
  const clearCancel = (): void => { stopCancel?.(); stopCancel = null; cancelBarrier = null; };
  const startCancel = (): void => {
    clearCancel();
    client.bumpCancelGeneration();
    const pending = new Promise<"ok" | "timeout">((resolve, reject) => {
      const timer = setTimeout(() => resolve("timeout"), 4000);
      (timer as { unref?: () => void }).unref?.();
      stopCancel = () => { clearTimeout(timer); resolve("timeout"); };
      void client.callRpc("companion:cancel", {}, { op: "cancel" }).then(() => resolve("ok"), reject);
    });
    cancelBarrier = pending;
    const release = () => { if (cancelBarrier === pending) clearCancel(); };
    void pending.then(release, release);
  };
  return { start: startCancel, clear: clearCancel, wait: () => cancelBarrier };
}
