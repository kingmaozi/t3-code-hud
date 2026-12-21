// External responses are narrowed at runtime; nothing here trusts payloads.
import { botSkillIdOf } from "./armory-menu";
import type { CompanionRiskAlert } from "./wiki-panel";
import { COMPANION_V3_ACTIONS, narrowCtoMode, narrowThreadState as narrowThreadV3, type CompanionThreadStateV3, type CompanionFinalV3, type CompanionCtoMode } from "./protocol-v3";
export {
  CLAIM_KINDS, CLAIM_POLARITIES, CLAIM_ACTORS, CLAIM_STATUSES, SYMPTOM_KINDS, COMPANION_ARMORY_INTENTS,
  isClaimKind, isClaimPolarity, isClaimActor, isClaimStatus,
  narrowFinalV3, narrowFinalV3 as narrowFinal, narrowStatus,
  narrowWorkspaceSummary, narrowClaim, narrowClaims, narrowMessage, narrowMessages,
  narrowModelOverride, narrowStrategyCard, narrowSessionMeta,
  narrowDecisionKind, narrowCtoMode, narrowAdvisorHint,
  narrowGrillState, narrowWorkingState, narrowLockedConstraints,
  narrowObservations, narrowSupervisionPreferences, narrowSupervisionOutcome, narrowExecutionDraft,
  isProtocolV3, buildAnalyzeExtra, COMPANION_V3_ACTIONS,
} from "./protocol-v3";
export type {
  CompanionVerdictV3, CompanionFinalV3, CompanionStatus, CompanionStatusV3,
  CompanionThreadStateV3, CompanionClaimKind, CompanionPolarity,
  CompanionActor, CompanionClaimStatus, CompanionClaim, CompanionMessage, CompanionSyncReport,
  CompanionWorkspaceSummary, CompanionStrategyCard, CompanionStrategyItem, CompanionSessionMeta,
  CompanionModelOverride, CompanionExecutionIntent, CompanionV3Action, CompanionRouteLike,
  CompanionUsageLike, CompanionAnalyzeExtraInput,
  CompanionDecisionKind, CompanionCtoMode, CompanionAdvisorHint,
  CompanionGrillState, CompanionGrillStep, CompanionGrillReframe, CompanionGrillTerm,
  CompanionGrillQuestion, CompanionGrillOption, CompanionGrillDecision, CompanionGrillSpec,
  CompanionWorkingState, CompanionObservationRecord, CompanionSupervisionPreferences,
  CompanionSupervisionOutcome, CompanionAdjudicatedSymptom, CompanionArmoryNudge, CompanionSymptomKind,
} from "./protocol-v3";
export type CompanionBackend = "muse-code" | "codex" | "claude-code";
export type CompanionFinal = CompanionFinalV3 & { readonly discussionSequence?: number };
export type CompanionThreadState = CompanionThreadStateV3 & { readonly askFinal?: unknown; readonly riskAlert?: CompanionRiskAlert | null };
export function narrowThreadState(value: unknown): CompanionThreadState | null {
  const ts = narrowThreadV3(value);
  if (!ts || !isRecord(value)) return ts;
  const askFinal = value["lastFinal"] ?? value["final"] ?? (value["discussion"] ? { discussion: value["discussion"] } : null);
  return isRecord(askFinal) && (isRecord(askFinal["discussion"]) || askFinal["verdict"] === "waiting_user" || askFinal["decision_kind"] === "ask_decision") ? { ...ts, askFinal } : ts;
}
export type CompanionSkin = "muse-3d" | "claude-pixel";
export type CompanionEffort = "low" | "medium" | "high" | "xhigh" | "max";
export type CompanionVerdict = "complete" | "missing_items" | "insufficient_evidence" | "waiting_user";
export type CompanionRedactionKind = "EMAIL" | "PHONE" | "ID_CARD" | "BANK_CARD" | "PERSON_NAME" | "PRIVATE_IP";
export type CompanionRuleAction = "Mask" | "Allow" | "Block";
export type CompanionCustomRule =
  | { readonly Prefix: { readonly prefix: string; readonly action: CompanionRuleAction } }
  | { readonly Regex: { readonly pattern: string; readonly action: CompanionRuleAction } };

export const BACKEND_OPTIONS: readonly (readonly [CompanionBackend, string])[] = [
  ["muse-code", "Muse Code"], ["codex", "Codex"], ["claude-code", "Claude Code"],
];
export function narrowBackend(v: unknown): CompanionBackend | null {
  return v === "muse-code" || v === "codex" || v === "claude-code" ? v : null;
}
export const HANDOFF_ACTIONS = [
  "companion:brief:get", "companion:advisor:status", "companion:advisor:run",
  "companion:chat:history", "companion:chat:clear",
] as const;
export const COMPANION_ACTIONS = [
  "companion:wiki:get", "companion:wiki:dismissAlert", "companion:wiki:compile", "companion:wiki:boundarySet",
  "companion:status", "companion:models:list", "companion:config:get", "companion:config:set",
  "companion:redaction:test", "companion:probe", "companion:thread:state", "companion:thread:reportRemoteProjection",
  "companion:analyze", "companion:rewrite", "companion:cancel", "companion:ledger:list", "companion:ledger:confirm",
  "companion:ledger:forget", "companion:evidence:read", "companion:redaction:stats",
  "companion:supervise:start", "companion:supervise:stop", ...HANDOFF_ACTIONS, ...COMPANION_V3_ACTIONS,
] as const;
export type CompanionAction = (typeof COMPANION_ACTIONS)[number];

export const REDACTION_KINDS: readonly CompanionRedactionKind[] = ["EMAIL", "PHONE", "ID_CARD", "BANK_CARD", "PERSON_NAME", "PRIVATE_IP"];

export interface CompanionRedactionSettings {
  readonly secrets: boolean;
  readonly personal: boolean;
  readonly kinds: Partial<Record<CompanionRedactionKind, boolean>>;
  readonly customWords: readonly string[];
  readonly customRules: readonly CompanionCustomRule[];
  readonly allowWords: readonly string[];
  readonly blockKinds: readonly string[];
}

export interface CompanionAdvisorSettings {
  readonly enabled: boolean; readonly autoEscalate: boolean; readonly cooldownMins: number;
  readonly maxAutoPerThread: number; readonly dirtyFilesThreshold: number; readonly turnsHygieneThreshold: number;
  readonly stalledTurnsThreshold: number; readonly projectTurnsThreshold: number; readonly projectSessionsThreshold: number;
}
export const DEFAULT_ADVISOR_SETTINGS: CompanionAdvisorSettings = {
  enabled: true, autoEscalate: true, cooldownMins: 15, maxAutoPerThread: 20, dirtyFilesThreshold: 8,
  turnsHygieneThreshold: 10, stalledTurnsThreshold: 6, projectTurnsThreshold: 20, projectSessionsThreshold: 4,
};
export const ADVISOR_LIMITS = {
  cooldownMins: [1, 240], maxAutoPerThread: [1, 50], dirtyFilesThreshold: [1, 200], turnsHygieneThreshold: [4, 200],
  stalledTurnsThreshold: [3, 50], projectTurnsThreshold: [6, 500], projectSessionsThreshold: [2, 50],
} as const;
export type CompanionAdvisorLimitKey = keyof typeof ADVISOR_LIMITS;
export function clampAdvisorInt(key: CompanionAdvisorLimitKey, value: number): number {
  const d = DEFAULT_ADVISOR_SETTINGS[key]; const [lo, hi] = ADVISOR_LIMITS[key];
  return Number.isFinite(value) ? Math.min(hi, Math.max(lo, Math.round(value))) : d;
}

export interface CompanionBotSkillsSettings { readonly enabled: boolean; readonly disabled: readonly string[]; }
export interface CompanionSettings {
  readonly backend: CompanionBackend; readonly modelId: string; readonly effort: CompanionEffort;
  readonly blockApiKeyFallback: boolean; readonly enforceContributorOff: boolean; readonly timeoutSecs: number;
  readonly skin: CompanionSkin; readonly livelyMotion: boolean; readonly mutedThreads: readonly string[];
  readonly redaction: CompanionRedactionSettings;
  readonly supervision: { readonly autoPopupOnAsk: boolean; readonly l2AutoSendExperimental: boolean; readonly maxRounds: number };
  readonly advisor: CompanionAdvisorSettings;
  readonly botSkills: CompanionBotSkillsSettings;
}

export const DEFAULT_COMPANION_SETTINGS: CompanionSettings = {
  backend: "muse-code", modelId: "muse-ember-1.1", effort: "max",
  blockApiKeyFallback: true, enforceContributorOff: true, timeoutSecs: 60,
  skin: "muse-3d", livelyMotion: true, mutedThreads: [],
  redaction: { secrets: true, personal: true, kinds: {}, customWords: [], customRules: [], allowWords: [], blockKinds: [] },
  supervision: { autoPopupOnAsk: true, l2AutoSendExperimental: false, maxRounds: 5 }, advisor: DEFAULT_ADVISOR_SETTINGS,
  botSkills: { enabled: true, disabled: [] },
};

export interface CompanionModelPreset {
  readonly backend: CompanionBackend; readonly modelId: string; readonly effort: CompanionEffort; readonly default: boolean;
}

export interface CompanionRoute {
  readonly routeKind: string; readonly billingNote: string;
  readonly baseUrl?: string | null; readonly blockApiKeyFallback?: boolean;
}

export interface CompanionUsage { readonly inputTokens: number; readonly cachedTokens: number; readonly outputTokens: number; }

export type CompanionRedactionOutcome =
  | { readonly Masked: { readonly text: string; readonly kinds: readonly string[] } }
  | { readonly Blocked: { readonly kinds: readonly string[] } };

export interface CompanionProbeResult {
  readonly elapsedMs: number;
  readonly usage: CompanionUsage | null;
  readonly route: CompanionRoute | null;
}

// ---- scope ---------------------------------------------------------------

export interface CompanionScopeInput {
  readonly threadId?: string; readonly localContextPending?: boolean;
  readonly remote?: boolean;
  readonly isRemote?: boolean;
  readonly routeEnvId?: string;
  readonly environmentId?: string;
  readonly projectId?: string;
  readonly worktreeId?: string;
  readonly projectRoot?: string;
  readonly projectSlug?: string;
}

export type CompanionScopeResult =
  | { readonly ok: true; readonly remote: boolean; readonly scope: Record<string, string> }
  | { readonly ok: false; readonly remote: boolean; readonly reason: string };
function nonEmpty(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }
export function normalizeThreadId(v: unknown): string { const s = nonEmpty(v); return !s || s === "__NEW__" || s.startsWith("__ROUTE_") ? "" : s; }
const NON_ENV_ROUTE_SEGMENTS: ReadonlySet<string> = new Set(["threads", "_chat", "chat", "projects", "project", "workspaces", "workspace", "draft", "new", "_t3_env_", "settings", "preferences", "login", "auth", "onboarding", "usage", "pair"]);

/** Environment ID from a /_t3_env_/<env>/... hint, else a native /<env>/<thread> hint. */
export function extractRouteEnvId(raw: string): string {
  const src = String(raw || "");
  const scoped = src.match(/_t3_env_\/([^/?#|\s]+)/i);
  if (scoped && scoped[1]) {
    try { return decodeURIComponent(scoped[1]).trim(); } catch { return scoped[1].trim(); }
  }
  const hint = src.split("|").at(-1) || "";
  const clean = hint.split(/[?#]/, 1)[0] || "";
  const native = clean.match(/^\/?([^/]+)\/[^/]+\/?$/);
  const seg = native?.[1] ? (() => { try { return decodeURIComponent(native[1]).trim(); } catch { return native[1].trim(); } })() : "";
  if (!seg || seg === "local" || NON_ENV_ROUTE_SEGMENTS.has(seg.toLowerCase())) return "";
  return seg;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export function sameEnvironment(a: string, b: string): boolean {
  return a === b || (UUID.test(a) && a.toLowerCase() === b.toLowerCase());
}

export function isRemoteScopeInput(input: CompanionScopeInput): boolean {
  if (input.isRemote === true || input.remote === true) return true;
  const routeEnv = nonEmpty(input.routeEnvId);
  if (routeEnv && (!sameEnvironment(routeEnv, nonEmpty(input.environmentId)) ||
      (input.remote !== false && !nonEmpty(input.projectRoot)))) return true;
  if (input.remote !== undefined) return input.remote;
  if (input.isRemote !== undefined) return input.isRemote;
  const env = nonEmpty(input.environmentId);
  return Boolean(env) && env !== "local" && !nonEmpty(input.projectRoot);
}

/**
 * Build scope S. Remote payloads contain exactly the four non-empty IDs and
 * never carry projectRoot / fallbackCwd keys (not even null/undefined).
 * Local payloads only include identifiers that are actually present.
 */
export function buildCompanionScope(input: CompanionScopeInput): CompanionScopeResult {
  const remote = isRemoteScopeInput(input);
  const threadId = normalizeThreadId(input.threadId);
  if (remote) {
    const routeEnv = nonEmpty(input.routeEnvId);
    const explicitEnv = nonEmpty(input.environmentId);
    if (routeEnv && explicitEnv && !sameEnvironment(routeEnv, explicitEnv)) {
      return { ok: false, remote: true, reason: "route_env_mismatch" };
    }
    const environmentId = explicitEnv || routeEnv;
    const projectId = nonEmpty(input.projectId);
    const worktreeId = nonEmpty(input.worktreeId);
    if (!environmentId || environmentId === "local" || !projectId || !worktreeId || !threadId) {
      return { ok: false, remote: true, reason: "remote_scope_incomplete" };
    }
    return { ok: true, remote: true, scope: { environmentId, projectId, worktreeId, threadId } };
  }
  if (!threadId) return { ok: false, remote: false, reason: "thread_missing" }; if (input.localContextPending) return { ok: false, remote: false, reason: "local_context_pending" };
  const scope: Record<string, string> = { threadId };
  const optional: Array<readonly [string, string | undefined]> = [
    ["environmentId", input.environmentId],
    ["projectId", input.projectId],
    ["projectRoot", input.projectRoot],
    ["worktreeId", input.worktreeId],
    ["projectSlug", input.projectSlug],
  ];
  for (const [key, value] of optional) {
    const v = nonEmpty(value);
    if (v) scope[key] = v;
  }
  return { ok: true, remote: false, scope };
}

/** Remove local-only keys so a remote payload can never leak them. */
export function sanitizeCompanionPayload(payload: Record<string, unknown>, remote: boolean): Record<string, unknown> {
  const out: Record<string, unknown> = { ...payload };
  delete out["fallbackCwd"];
  if (remote) delete out["projectRoot"];
  return out;
}

// ---- runtime narrowing ----------------------------------------------------

export function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}
function str(v: unknown): string { return typeof v === "string" ? v : ""; }
function num(v: unknown): number { return typeof v === "number" && Number.isFinite(v) ? v : 0; }
function boolOr(v: unknown, fallback: boolean): boolean { return typeof v === "boolean" ? v : fallback; }
export function narrowStringArray(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
}

const EFFORTS: readonly CompanionEffort[] = ["low", "medium", "high", "xhigh", "max"];
export function narrowEffort(v: unknown, fallback: CompanionEffort): CompanionEffort {
  return typeof v === "string" && (EFFORTS as readonly string[]).includes(v) ? (v as CompanionEffort) : fallback;
}

export function narrowCustomRule(v: unknown): CompanionCustomRule | null {
  if (!isRecord(v)) return null;
  const actionOf = (a: unknown): CompanionRuleAction | null =>
    a === "Mask" || a === "Allow" || a === "Block" ? a : null;
  if (isRecord(v["Prefix"])) {
    const prefix = str(v["Prefix"]["prefix"]);
    const action = actionOf(v["Prefix"]["action"]);
    return prefix && action ? { Prefix: { prefix, action } } : null;
  }
  if (isRecord(v["Regex"])) {
    const pattern = str(v["Regex"]["pattern"]);
    const action = actionOf(v["Regex"]["action"]);
    return pattern && action ? { Regex: { pattern, action } } : null;
  }
  return null;
}

export function narrowBotSkillsSettings(value: unknown): CompanionBotSkillsSettings {
  const r = isRecord(value) ? value : {}, d = DEFAULT_COMPANION_SETTINGS.botSkills;
  const disabled = narrowStringArray(r["disabled"]).map(botSkillIdOf).filter(Boolean);
  return { enabled: boolOr(r["enabled"], d.enabled), disabled: [...new Set(disabled)] };
}
export function narrowSettings(value: unknown): CompanionSettings {
  const d = DEFAULT_COMPANION_SETTINGS;
  if (!isRecord(value)) return d;
  const red = isRecord(value["redaction"]) ? value["redaction"] : {};
  const kinds: Partial<Record<CompanionRedactionKind, boolean>> = {};
  if (isRecord(red["kinds"])) {
    for (const k of REDACTION_KINDS) {
      const kv = red["kinds"][k];
      if (typeof kv === "boolean") kinds[k] = kv;
    }
  }
  const sup = isRecord(value["supervision"]) ? value["supervision"] : {};
  const rules = Array.isArray(red["customRules"])
    ? red["customRules"].map(narrowCustomRule).filter((r): r is CompanionCustomRule => r !== null).slice(0, 32)
    : [];
  const timeoutRaw = num(value["timeoutSecs"]) || d.timeoutSecs;
  return {
    backend: narrowBackend(value["backend"]) ?? "muse-code",
    modelId: str(value["modelId"]) || d.modelId,
    effort: narrowEffort(value["effort"], d.effort),
    blockApiKeyFallback: boolOr(value["blockApiKeyFallback"], d.blockApiKeyFallback),
    enforceContributorOff: boolOr(value["enforceContributorOff"], d.enforceContributorOff),
    timeoutSecs: Math.min(90, Math.max(1, Math.round(timeoutRaw))),
    skin: value["skin"] === "claude-pixel" ? "claude-pixel" : "muse-3d",
    livelyMotion: boolOr(value["livelyMotion"], d.livelyMotion),
    mutedThreads: narrowStringArray(value["mutedThreads"]),
    redaction: {
      secrets: true,
      personal: boolOr(red["personal"], d.redaction.personal),
      kinds,
      customWords: narrowStringArray(red["customWords"]),
      customRules: rules,
      allowWords: narrowStringArray(red["allowWords"]),
      blockKinds: narrowStringArray(red["blockKinds"]),
    },
    supervision: {
      autoPopupOnAsk: boolOr(sup["autoPopupOnAsk"], true),
      l2AutoSendExperimental: boolOr(sup["l2AutoSendExperimental"], d.supervision.l2AutoSendExperimental),
      maxRounds: Math.max(1, Math.round(num(sup["maxRounds"]) || d.supervision.maxRounds)),
    }, advisor: narrowAdvisorSettings(value["advisor"]),
    botSkills: narrowBotSkillsSettings(value["botSkills"]),
  };
}

export function narrowModelPresets(value: unknown): CompanionModelPreset[] {
  const list = isRecord(value) && Array.isArray(value["models"]) ? value["models"] : Array.isArray(value) ? value : [];
  const out: CompanionModelPreset[] = [];
  for (const item of list) {
    if (!isRecord(item)) continue;
    const backend = narrowBackend(item["backend"]);
    const modelId = str(item["modelId"]);
    if (!backend || !modelId) continue;
    out.push({ backend, modelId, effort: narrowEffort(item["effort"], "max"), default: item["default"] === true });
  }
  return out;
}

export function narrowRoute(value: unknown): CompanionRoute | null {
  if (!isRecord(value)) return null;
  const routeKind = str(value["routeKind"]);
  if (!routeKind) return null;
  const baseUrl = value["baseUrl"];
  return {
    routeKind,
    billingNote: str(value["billingNote"]),
    baseUrl: typeof baseUrl === "string" ? baseUrl : null,
    blockApiKeyFallback: typeof value["blockApiKeyFallback"] === "boolean" ? value["blockApiKeyFallback"] : undefined,
  };
}

export function narrowUsage(value: unknown): CompanionUsage | null {
  if (!isRecord(value)) return null;
  return { inputTokens: num(value["inputTokens"]), cachedTokens: num(value["cachedTokens"]), outputTokens: num(value["outputTokens"]) };
}

export function narrowRedactionOutcome(value: unknown): CompanionRedactionOutcome | null {
  const outer = isRecord(value) && isRecord(value["outcome"]) ? value["outcome"] : value;
  if (!isRecord(outer)) return null;
  if (isRecord(outer["Masked"])) {
    return { Masked: { text: str(outer["Masked"]["text"]), kinds: narrowStringArray(outer["Masked"]["kinds"]) } };
  }
  if (isRecord(outer["Blocked"])) {
    return { Blocked: { kinds: narrowStringArray(outer["Blocked"]["kinds"]) } };
  }
  return null;
}

export function narrowProbeResult(value: unknown): CompanionProbeResult | null {
  if (!isRecord(value)) return null;
  return { elapsedMs: num(value["elapsedMs"]), usage: narrowUsage(value["usage"]), route: narrowRoute(value["route"]) };
}

export interface CompanionErrorInfo {
  readonly code: string;
  readonly message: string;
}

export function parseCompanionError(value: unknown): CompanionErrorInfo {
  if (isRecord(value)) {
    const errObj = isRecord(value["error"]) ? value["error"] : null;
    const code = str(errObj?.["code"]) || str(value["code"]) || "COMPANION_UNAVAILABLE";
    const message = str(errObj?.["message"]) || (typeof value["error"] === "string" ? value["error"] : "") || str(value["message"]);
    return { code, message };
  }
  return { code: "COMPANION_UNAVAILABLE", message: value instanceof Error ? value.message : String(value ?? "") };
}

export function companionErrorCode(error: unknown): string {
  if (error && typeof error === "object") {
    const code = (error as { code?: unknown }).code;
    if (typeof code === "string" && code) return code;
  }
  return parseCompanionError(error).code;
}

// ---- handoff brief & advisor ----------------------------------------------

export function humanizeAdvisorTrigger(trigger: string | null | undefined, tr: (zh: string, en: string) => string): string {
  switch (trigger ?? "") {
    case "": return "";
    case "consecutive_missing": return tr("连续遗漏，已借脑诊断", "Consecutive gaps — advisor diagnosed");
    case "large_diff_drift": return tr("改动偏大，已借脑防偏航", "Large diff — advisor checked for drift");
    case "stalled_progress": return tr("多轮未推进，已借脑排查", "Stalled progress — advisor checked");
    case "memory_hygiene_due": return tr("对话较长，已自动整理记忆", "Long thread — memory hygiene reviewed");
    case "project_turns_due": return tr("阶段复盘，已借脑梳理", "Milestone review — advisor reviewed");
    case "project_bootstrap": return tr("首次项目基线梳理", "Initial project baseline review");
    case "manual": return tr("手动借脑梳理", "Manual advisor review");
    default: return tr("已借脑梳理", "Advisor reviewed");
  }
}
export interface CompanionAdvisorStatus {
  readonly available: boolean; readonly enabled: boolean; readonly autoEscalate: boolean; readonly reason: string;
}
export interface CompanionAdvisorAdvice {
  readonly summary: string; readonly driftDetected: boolean; readonly memoryHygieneNeeded: boolean;
  readonly nextSuggestion: string | null; readonly draftPrompt: string | null;
}
export interface CompanionBriefRule { readonly id: string; readonly text: string; readonly kind: string; readonly polarity: string; }
export interface CompanionBriefGap { readonly id: string; readonly text: string; readonly kind: string; readonly polarity: string; }
export interface CompanionAdvisorNote {
  readonly summary: string; readonly driftDetected: boolean; readonly memoryHygieneNeeded: boolean;
  readonly createdAtMs: number; readonly trigger?: string;
}
export interface CompanionBriefSnapshot {
  readonly branch: string | null; readonly headShort: string | null; readonly dirtyFiles: number;
  readonly planTitle: string | null; readonly planCompleted: number; readonly planTotal: number;
  readonly siblingThreads: number; readonly recentCommits: readonly string[]; readonly tree: readonly string[];
}
export interface CompanionBrief {
  readonly schemaVersion: number; readonly updatedAtMs: number;
  readonly confirmedRules: readonly CompanionBriefRule[]; readonly openGaps: readonly CompanionBriefGap[];
  readonly advisorNotes: readonly CompanionAdvisorNote[]; readonly workspaceSnapshot: CompanionBriefSnapshot | null;
  readonly lastAdvisorProjectTurns: number; readonly lastAdvisorProjectSessions: number;
  readonly ctoMode: CompanionCtoMode;
}
export const EMPTY_BRIEF: CompanionBrief = {
  schemaVersion: 1, updatedAtMs: 0, confirmedRules: [], openGaps: [], advisorNotes: [], workspaceSnapshot: null,
  lastAdvisorProjectTurns: 0, lastAdvisorProjectSessions: 0, ctoMode: "milestone",
};
export interface CompanionAskTurn { readonly role: "user" | "assistant"; readonly text: string; }

export function narrowAdvisorSettings(value: unknown): CompanionAdvisorSettings {
  const d = DEFAULT_ADVISOR_SETTINGS; const r = isRecord(value) ? value : {};
  const int = (key: CompanionAdvisorLimitKey): number => clampAdvisorInt(key, num(r[key]) || d[key]);
  return {
    enabled: boolOr(r["enabled"], d.enabled), autoEscalate: boolOr(r["autoEscalate"], d.autoEscalate),
    cooldownMins: int("cooldownMins"), maxAutoPerThread: int("maxAutoPerThread"), dirtyFilesThreshold: int("dirtyFilesThreshold"),
    turnsHygieneThreshold: int("turnsHygieneThreshold"), stalledTurnsThreshold: int("stalledTurnsThreshold"),
    projectTurnsThreshold: int("projectTurnsThreshold"), projectSessionsThreshold: int("projectSessionsThreshold"),
  };
}
export function narrowAdvisorStatus(value: unknown): CompanionAdvisorStatus | null {
  if (!isRecord(value)) return null;
  return { available: value["available"] === true, enabled: boolOr(value["enabled"], true), autoEscalate: boolOr(value["autoEscalate"], true), reason: str(value["reason"]) };
}
export function narrowAdvisorAdvice(value: unknown): CompanionAdvisorAdvice | null {
  if (!isRecord(value)) return null;
  const opt = (v: unknown): string | null => (typeof v === "string" && v ? v : null);
  const summary = str(value["summary"]); if (!summary) return null;
  return {
    summary, driftDetected: value["driftDetected"] === true, memoryHygieneNeeded: value["memoryHygieneNeeded"] === true,
    nextSuggestion: opt(value["nextSuggestion"]), draftPrompt: opt(value["draftPrompt"]) ?? opt(value["draft_prompt"]),
  };
}
function briefItem(v: unknown): CompanionBriefRule | null {
  if (!isRecord(v)) return null; const id = str(v["id"]); const text = str(v["text"]); if (!id || !text) return null;
  return { id, text, kind: str(v["kind"]) || "goal", polarity: str(v["polarity"]) || "require" };
}
export function narrowProjectBrief(value: unknown): CompanionBrief {
  if (!isRecord(value)) return EMPTY_BRIEF;
  const rules = (Array.isArray(value["confirmedRules"]) ? value["confirmedRules"] : []).map(briefItem).filter((x): x is CompanionBriefRule => x !== null).slice(0, 40);
  const gaps = (Array.isArray(value["openGaps"]) ? value["openGaps"] : []).map(briefItem).filter((x): x is CompanionBriefRule => x !== null).slice(0, 20);
  const notesRaw = Array.isArray(value["advisorNotes"]) ? value["advisorNotes"] : [];
  const notes: CompanionAdvisorNote[] = notesRaw.filter(isRecord).map((r) => {
    const trigger = str(r["trigger"]);
    return {
      summary: str(r["summary"]), driftDetected: r["driftDetected"] === true, memoryHygieneNeeded: r["memoryHygieneNeeded"] === true,
      createdAtMs: num(r["createdAtMs"]), ...(trigger ? { trigger } : {}),
    };
  }).filter((x) => Boolean(x.summary)).slice(0, 3);
  const snapRaw = isRecord(value["workspaceSnapshot"]) ? value["workspaceSnapshot"] : null;
  const snapshot: CompanionBriefSnapshot | null = snapRaw ? {
    branch: typeof snapRaw["branch"] === "string" ? snapRaw["branch"] : null,
    headShort: typeof snapRaw["headShort"] === "string" ? snapRaw["headShort"] : null, dirtyFiles: num(snapRaw["dirtyFiles"]),
    planTitle: typeof snapRaw["planTitle"] === "string" ? snapRaw["planTitle"] : null,
    planCompleted: num(snapRaw["planCompleted"]), planTotal: num(snapRaw["planTotal"]), siblingThreads: num(snapRaw["siblingThreads"]),
    recentCommits: narrowStringArray(snapRaw["recentCommits"]), tree: narrowStringArray(snapRaw["tree"]),
  } : null;
  return {
    schemaVersion: num(value["schemaVersion"]) || 1, updatedAtMs: num(value["updatedAtMs"]), confirmedRules: rules, openGaps: gaps,
    advisorNotes: notes, workspaceSnapshot: snapshot,
    lastAdvisorProjectTurns: num(value["lastAdvisorProjectTurns"]), lastAdvisorProjectSessions: num(value["lastAdvisorProjectSessions"]),
    ctoMode: narrowCtoMode(value["ctoMode"]) ?? "milestone",
  };
}
export function narrowAskHistory(value: unknown): CompanionAskTurn[] {
  if (!Array.isArray(value)) return [];
  const out: CompanionAskTurn[] = [];
  for (const item of value) {
    if (!isRecord(item)) continue; const role = item["role"]; const text = str(item["text"]);
    if ((role === "user" || role === "assistant") && text) out.push({ role, text });
  }
  return out.slice(-6);
}
