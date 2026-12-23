// Test fixtures only. The caller evaluates the built IIFE in an isolated Node VM.
import type { makeDocument as newDocument, makeFakeEditor as newEditor, MiniEl as ElementDouble } from "./contract-dom";
type Dom = { makeDocument: typeof newDocument; makeFakeEditor: typeof newEditor; MiniEl: typeof ElementDouble };

function escapeHtml(v: unknown) {
  return String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] ?? c);
}

export const ROUTE = {
  routeKind: "local_proxy",
  billingNote: "按代理账单 <script>alert(1)</script> 计费",
  baseUrl: "http://127.0.0.1:3425",
  blockApiKeyFallback: true,
};
export const SETTINGS = {
  backend: "muse-code", modelId: "muse-ember-1.1", effort: "max",
  blockApiKeyFallback: true, enforceContributorOff: true, timeoutSecs: 35,
  skin: "muse-3d", livelyMotion: true, mutedThreads: [],
  redaction: { secrets: true, personal: true, kinds: {}, customWords: [], customRules: [], allowWords: [], blockKinds: [] },
  supervision: { l2AutoSendExperimental: false, maxRounds: 2 },
  advisor: { enabled: true, autoEscalate: true, cooldownMins: 15, maxAutoPerThread: 20, dirtyFilesThreshold: 8, turnsHygieneThreshold: 10, stalledTurnsThreshold: 6, projectTurnsThreshold: 20, projectSessionsThreshold: 4 },
};
export const BRIEF = {
  schemaVersion: 1, updatedAtMs: 1700000000000,
  confirmedRules: [
    { id: "rule-1", text: "千万别动老数据", kind: "prohibition", polarity: "forbid" },
    { id: "rule-2", text: "报表页要清爽", kind: "goal", polarity: "require" },
  ],
  openGaps: [{ id: "gap-1", text: "导出按钮还没测通", kind: "gap", polarity: "allow" }],
  advisorNotes: [{ summary: "上次外援说先补自测", driftDetected: false, memoryHygieneNeeded: false, createdAtMs: 1700000000000 }],
  workspaceSnapshot: { branch: "feat/x", headShort: "abc123", dirtyFiles: 3, planTitle: "收尾计划", planCompleted: 2, planTotal: 5, siblingThreads: 2, recentCommits: ["abc123 修复"], tree: ["src/a.ts"], planSteps: [] },
  lastAdvisorProjectTurns: 12, lastAdvisorProjectSessions: 3,
};
export const ADVICE = { summary: "没有跑偏，先补自测再收尾", driftDetected: false, memoryHygieneNeeded: true, nextSuggestion: "补齐自测并说明结果", draftPrompt: "请补齐自测并说明结果" };
export const BRIEF_MARKDOWN = "# 项目交接单\n- 千万别动老数据\n- 导出按钮还没测通";
export const MODELS = [
  { backend: "muse-code", modelId: "muse-ember-1.1", effort: "max", default: true },
  { backend: "muse-code", modelId: "muse-ember-1.0", effort: "max", default: false },
  { backend: "muse-code", modelId: "muse-wonder-1.0", effort: "max", default: false },
  { backend: "muse-code", modelId: "muse-spark-1.3", effort: "max", default: false },
  { backend: "claude-code", modelId: "muse/muse-ember-1.1[1m]", effort: "max", default: false },
  { backend: "claude-code", modelId: "claude-sonnet-5-5", effort: "max", default: false },
  { backend: "claude-code", modelId: "claude-opus-5-5", effort: "max", default: false },
  { backend: "claude-code", modelId: "claude-haiku-5-5", effort: "high", default: false },
  { backend: "codex", modelId: "gpt-6.3-astra", effort: "max", default: false },
  { backend: "codex", modelId: "gpt-6.2-astra", effort: "max", default: false },
  { backend: "codex", modelId: "gpt-6.2-sol", effort: "high", default: false },
];
export const CLAIM_EVIL = {
  id: "c1", kind: "prohibition", polarity: "forbid",
  text: "<script>alert(1)</script> never push main <img src=x onerror=alert(1)>",
  status: "anchored", sourceMessageId: "m1", sourceSpan: [0, 5], revision: 1,
  evidenceIds: [], scopeKey: {}, sourceVersion: 1, sourceHash: "h", actor: "human",
  supersedesId: null, expiresAtMs: null,
};
export const FINAL_MISSING = {
  type: "Final", schema_version: 3, verdict: "missing_items",
  text: "还差自测 <img src=x onerror=alert(1)> 没跑",
  refs: ["m1"],
  decision_kind: "fix_gap",
  suggested_reply: "请补齐并自测 <b>现在</b>",
  execution_intent: null,
  primary_action: { draft_prompt: "请补齐并自测 <b>现在</b>" },
};

export function defaultRpc(action: string, payload: { config?: Partial<typeof SETTINGS>; [key: string]: unknown } = {}) {
  const p: Record<string, unknown> = payload || {};
  switch (action) {
    case "companion:config:get": return { ok: true, config: SETTINGS };
    case "companion:config:set": {
      const patch = payload.config || {};
      return { ok: true, config: { ...SETTINGS, ...patch, redaction: { ...SETTINGS.redaction, ...patch.redaction }, supervision: { ...SETTINGS.supervision, ...patch.supervision } } };
    }
    case "companion:models:list": return { ok: true, models: MODELS };
    case "companion:status": return { ok: true, pid: 42, backend: "muse-code", modelId: "muse-ember-1.1", route: ROUTE, memoryEnabled: false, protocolVersion: 3, schemaVersion: 3, features: { privateMemory: true, grill: true, executionPermit: true, promptEnrich: true } };
    case "companion:thread:state": return { ok: true, sync: { sequence: 5, changed: 1, blocked: 0, state: "idle" }, analyzedThrough: 5, revision: 3, supervising: false, rounds: 0, muted: false, protocolVersion: 3, sessionRevision: 3, generation: 0, modelOverride: null, strategySummary: null, grill: null, pendingL2: null, authGeneration: 0 };
    case "companion:thread:reportRemoteProjection": return { ok: true, sync: { sequence: 7, changed: 1, blocked: 0, state: "candidate_done" }, analyzedThrough: 0, revision: 3, supervising: false, rounds: 0, muted: false, protocolVersion: 3, sessionRevision: 3, generation: 0, modelOverride: null, strategySummary: null, grill: null, pendingL2: null, authGeneration: 0 };
    case "companion:ledger:list": return { ok: true, revision: 3, claims: [CLAIM_EVIL, { ...CLAIM_EVIL, id: "c2", kind: "goal", polarity: "require", actor: "agent_callback", status: "inferred", text: "普通约定" }] };
    case "companion:redaction:stats": return { ok: true, messages: 4, blocked: 1 };
    case "companion:analyze": return { ok: true, analysis: FINAL_MISSING, revision: 3, sessionRevision: 3, rounds: 1 };
    case "companion:rewrite": return { ok: true, analysis: { ...FINAL_MISSING, text: "改写好了" }, revision: 3, sessionRevision: 3, rounds: 1 };
    case "companion:cancel": return { ok: true, cancelled: true };
    case "companion:evidence:read": return { ok: true, messages: [{ messageId: "m1", redactedText: "原话 <script>x</script> 在这里", role: "user", seq: 1, version: 1 }], truncated: false };
    case "companion:ledger:confirm": return { ok: true, revision: 4 };
    case "companion:ledger:forget": return { ok: true, revision: 4 };
    case "companion:supervise:start": return { ok: true, supervising: true, maxRounds: 2, l2AutoSendExperimental: false };
    case "companion:supervise:stop": return { ok: true, supervising: false, maxRounds: 2, l2AutoSendExperimental: false };
    case "companion:tab:predict": return { ok: true, tabSuggestion: null, skipped: "mock" };
    case "companion:redaction:test": return { ok: true, outcome: { Masked: { text: "a***@example.com", kinds: ["EMAIL"] } } };
    case "companion:probe": return { ok: true, elapsedMs: 12, usage: { inputTokens: 10, cachedTokens: 3, outputTokens: 2 }, route: ROUTE };
    case "companion:brief:get":
      return { ok: true, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    case "companion:brief:refresh":
    case "companion:brief:setMode":
    case "companion:brief:promote":
    case "companion:brief:dismiss":
      return { ok: false, code: "PROTOCOL_RETIRED" };
    case "companion:advisor:status": return { ok: true, available: true, enabled: true, autoEscalate: true, reason: "" };
    case "companion:advisor:run": return { ok: true, advice: ADVICE, brief: BRIEF, markdown: BRIEF_MARKDOWN };
    case "companion:strategy:get": return { ok: true, revision: 2, mode: "stable", items: [], preferences: {}, ephemeral: false };
    case "companion:strategy:apply": {
      if (p["op"] === "packHandoff") {
        const rev = typeof p["baseRevision"] === "number" ? p["baseRevision"] : 2;
        const ids = Array.isArray(p["ids"]) ? p["ids"].filter((id): id is string => typeof id === "string" && id.length > 0) : [];
        if (!ids.length) return { ok: false, code: "INVALID_PARAMS" };
        return { ok: true, revision: rev, handoffPackage: ids.join("\n") };
      }
      return { ok: true, revision: typeof p["baseRevision"] === "number" ? p["baseRevision"] + 1 : 3, mode: typeof p["mode"] === "string" ? p["mode"] : "stable", items: [], preferences: {}, ephemeral: false };
    }
    case "companion:session:apply": return { ok: true, sessionRevision: typeof p["baseRevision"] === "number" ? p["baseRevision"] + 1 : 1, modelOverride: p["modelId"] ? { backend: String(p["backend"] ?? "muse-code"), modelId: String(p["modelId"]), effort: String(p["effort"] ?? "max") } : (p["modelOverride"] ?? null), pendingL2: null, rounds: 0, grill: null };
    case "companion:grill:apply": return { ok: true, sessionRevision: typeof p["baseRevision"] === "number" ? p["baseRevision"] + 1 : 1, modelOverride: null, pendingL2: null, rounds: 0, grill: p["value"] ?? null };
    default: return action.startsWith("companion:brief:") ? { ok: false, code: "PROTOCOL_RETIRED" } : { ok: true };
  }
}

type Rec = Record<string, unknown>;
type EventHandler = (detail: unknown) => void;
type Handler = (action: string, payload: Rec) => unknown;
export function makeHarness({ makeDocument, makeFakeEditor, MiniEl }: Dom, run: (sandbox: Rec) => void, { context, rpcHandler }: {context?: Rec; rpcHandler?: Handler} = {}) {
  const document = makeDocument();
  const winListeners: Record<string, EventHandler[]> = {};
  const window = {
    document,
    location: { pathname: "/chat/thread-1" },
    addEventListener(ev: string, cb: EventHandler) { (winListeners[ev] = winListeners[ev] || []).push(cb); },
    removeEventListener(ev: string, cb: EventHandler) { if (winListeners[ev]) winListeners[ev] = winListeners[ev].filter((f) => f !== cb); },
    navigator: {},
  };
  Object.assign(window, { window });
  const sandbox = {
    window, document,
    console,
    location: window.location,
    setTimeout, clearTimeout, setInterval, clearInterval,
    requestAnimationFrame: (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0),
    cancelAnimationFrame: (id: number) => clearTimeout(id),
    MutationObserver: class { observe() {} disconnect() {  } },
    ResizeObserver: class { observe() {} disconnect() {  } unobserve() {} },
  };
  run(Object.assign(sandbox, { globalThis: sandbox }));

  const calls: Rec[] = [];
  const toasts: string[] = [];
  const copied: string[] = [];
  const styles: string[] = [];
  const drawerApps: Record<string, object> = {};
  const settingsTabs: Record<string, object> = {};
  const eventHandlers: Record<string, EventHandler[]> = {};
  let actions: object | null = null;
  let disposed = false;
  const titleSlot = document.createElement("span");

  const ctx = {
    pluginId: "t3-hub-companion",
    titleSlot,
    initial: null,
    isTestHarness: true,
    root: null,
    content: null,
    settingsPanel: null,
    injectStyle(css: string) { styles.push(css); return document.createElement("style"); },
    registerDrawerApp(app: {id: string}) { drawerApps[app.id] = app; return () => {}; },
    registerSettingsTab(tab: {id: string}) { settingsTabs[tab.id] = tab; return () => {}; },
    registerActions(handlers: object) { actions = handlers; return () => {}; },
    openDrawer() {},
    closeDrawer() {},
    refreshTitleControls: () => true,
    refreshChrome() {},
    refreshSettings() {},
    openSettings() {},
    closeSettings() {},
    hubRpc: async (action: string, payload: Rec) => { calls.push({ action, payload }); return (rpcHandler || defaultRpc)(action, payload || {}); },
    request: async (action: string, payload: Rec) => { calls.push({ action, payload }); return (rpcHandler || defaultRpc)(action, payload || {}); },
    state: {
      tab: "companion", open: true, hubSettingsOpen: false, lang: "zh", theme: "white", dark: false,
      context: context || { threadId: "t1", projectRoot: "/tmp/proj", environmentId: "local" },
      projectRoot: "/tmp/proj", threadId: "t1", pluginLoadErrors: {},
    },
    cache: {}, errors: {}, drafts: {},
    tr: (zh: string) => zh,
    esc: escapeHtml,
    escIdentity: (v: unknown) => escapeHtml(String(v ?? "").trim()),
    icon: () => "",
    spinner: () => "",
    toast: (m: string) => toasts.push(String(m)),
    busy: async (_k: string, _el: object, work: () => void) => { await work(); },
    button: (action: string, label: string, opts: Rec = {}) => `<button type="button" class="hub-btn${opts.primary ? " hub-primary" : ""}${opts.small ? " hub-small" : ""}" data-action="${escapeHtml(action)}" ${opts.attrs || ""}${opts.disabled ? " disabled" : ""}>${escapeHtml(label)}</button>`,
    empty: (t: string) => `<div>${escapeHtml(t)}</div>`,
    loading: () => "<div>loading</div>",
    inlineError: (e: Error) => `<div>${escapeHtml(e?.message || String(e))}</div>`,
    items: (v: unknown) => (Array.isArray(v) ? v : []),
    redact: (v: unknown) => String(v ?? ""),
    errorText: (e: Error) => (e && e.message ? e.message : String(e ?? "")),
    copyText: async (t: string) => { copied.push(t); },
    projectTitle: () => "proj",
    projectWriteReady: () => true,
    storageGet: () => null,
    storageSet() {},
    routeKey: () => "local/t1",
    currentThreadId: () => "t1",
    boardMismatch: () => false,
    projectContextReady: () => true,
    contextIdentityToken: () => "tok",
    getContextVersion: () => 1,
    isDisposed: () => disposed,
    on: (ev: string, fn: EventHandler) => { (eventHandlers[ev] = eventHandlers[ev] || []).push(fn); return () => {}; },
    later: (fn: () => void, delay: number) => setTimeout(fn, delay),
    cancelTimer: (id: number) => clearTimeout(id),
    listen: (target: EventTarget, ev: string, cb: EventListener) => { target?.addEventListener?.(ev, cb); return () => target?.removeEventListener?.(ev, cb); },
  };

  return {
    window, document, ctx, calls, toasts, copied, styles, drawerApps, settingsTabs, eventHandlers, winListeners,
    fireWindow(ev: string, detail: unknown) {
      for (const cb of winListeners[ev] || []) cb({ type: ev, detail });
    },
    get actions() { return actions; },
    hooks: Reflect.get(window, "__t3HubCompanionHooks"),
    pendingFactory: Reflect.get(window, "__t3HubPendingPlugins")?.["t3-hub-companion"],
    setDisposed: (v: boolean) => { disposed = v; },
    mountComposer({ editorOpts }: {editorOpts?: Parameters<typeof makeFakeEditor>[0]} = {}) {
      const fake = makeFakeEditor(editorOpts || {});
      fake.editorEl.ownerDocument = document;
      fake.editorEl.setAttribute("data-testid", "composer-editor");
      fake.editorEl.editor = fake.editor;
      const shell = new MiniEl("div", document);
      shell.setAttribute("data-slot", "composer-shell");
      shell._rect = { width: 600, height: 80, top: 500, right: 900, bottom: 580, left: 300, x: 300, y: 500 };
      shell.appendChild(fake.editorEl);
      document.body.appendChild(shell);
      return { ...fake, shell };
    },
  };
}


const SCOPED_PREFIXES = ["companion:thread:", "companion:ledger:", "companion:analyze", "companion:rewrite", "companion:evidence:", "companion:redaction:stats", "companion:supervise:", "companion:brief:", "companion:advisor:run"];
export function scopedCallsAfter(h: {calls: {action: string}[]}, mark: number) {
  return h.calls.slice(mark).filter((c) => SCOPED_PREFIXES.some((p) => c.action.startsWith(p)));
}

export function fakeRemotePayload(threadId = "t1", sequence = 7) {
  return {
    threadId, sequence, full: true, waitingUser: false, interrupted: false, running: false, activeSubagent: false,
    messages: [{
      messageId: "m1", role: "user", text: "远端原话", createdAt: 1700000000000, version: 1,
      attachments: [{ name: "a.png", mimeType: "image/png", data: "safe-token-fixture" }],
    }],
  };
}

export function createSessionRpc({ legacy = false } = {}) {
  let rev = 3, auth = 0, sup = false, pendingL2: Rec | null = null;
  return Object.assign((action: string, p: Rec = {}) => {
    const result = defaultRpc(action, p);
    if (action === "companion:thread:state") {
      return { ...result, sessionRevision: rev, authGeneration: auth, supervising: sup, pendingL2 };
    }
    if (action === "companion:supervise:start" || action === "companion:supervise:stop") {
      const next = action.endsWith(":start");
      if (sup !== next) { sup = next; rev++; auth++; }
      return legacy ? result : { ...result, sessionRevision: rev, authGeneration: auth };
    }
    if (action === "companion:session:apply" || action === "companion:grill:apply") {
      if (p["baseRevision"] !== rev) return { ok: false, code: "REVISION_CONFLICT" };
      if (p["op"] === "claimL2Attempt") {
        if (!sup || p["authGeneration"] !== auth) return { ok: false, code: "INVALID_PARAMS" };
        pendingL2 = { attemptId: p["attemptId"], sourceSequence: p["sourceSequence"], draftDigest: p["draftDigest"], state: "claimed" };
      }
      if (p["op"] === "reportL2Attempt" && pendingL2) pendingL2["state"] = p["state"];
      return { ...result, sessionRevision: ++rev, pendingL2 };
    }
    return result;
  }, { restart() { sup = false; } });
}
