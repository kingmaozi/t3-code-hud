// V3 companion wire contracts and runtime narrowers.
// Self-contained leaf module: zero local imports.

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}
function str(v: unknown): string { return typeof v === "string" ? v : ""; }
function num(v: unknown): number { return typeof v === "number" && Number.isFinite(v) ? v : 0; }
function nonEmptyStr(v: unknown): string | null { return typeof v === "string" && v ? v : null; }
function narrowStringArray(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
}

export type CompanionDecisionKind =
  | "fix_gap" | "verify_risk" | "correct_drift" | "ask_decision" | "propose_next_scope" | "ready_to_close";
const DECISION_KINDS: readonly CompanionDecisionKind[] = [
  "fix_gap", "verify_risk", "correct_drift", "ask_decision", "propose_next_scope", "ready_to_close",
];
export function narrowDecisionKind(v: unknown): CompanionDecisionKind | null {
  return typeof v === "string" && (DECISION_KINDS as readonly string[]).includes(v) ? (v as CompanionDecisionKind) : null;
}
export type CompanionCtoMode = "milestone" | "explore";
export function narrowCtoMode(v: unknown): CompanionCtoMode | null {
  return v === "milestone" || v === "explore" ? v : null;
}
export interface CompanionAdvisorHint {
  readonly available: boolean; readonly triggerReason: string | null; readonly cooldownRemainingSecs: number;
  readonly autoRunsUsed: number; readonly maxAutoPerThread: number; readonly threadTurns: number;
  readonly projectTurns: number; readonly projectSessions: number;
  readonly advisorRunning?: boolean; readonly nextAdvisorTurnsRemaining?: number;
}
export function narrowAdvisorHint(value: unknown): CompanionAdvisorHint | null {
  if (!isRecord(value)) return null;
  const trigger = str(value["triggerReason"]);
  const nextRaw = value["nextAdvisorTurnsRemaining"];
  const nextAdvisorTurnsRemaining = typeof nextRaw === "number" && Number.isFinite(nextRaw) ? Math.max(0, Math.round(nextRaw)) : undefined;
  return {
    available: value["available"] === true, triggerReason: trigger || null, cooldownRemainingSecs: num(value["cooldownRemainingSecs"]),
    autoRunsUsed: num(value["autoRunsUsed"]), maxAutoPerThread: num(value["maxAutoPerThread"]) || 20,
    threadTurns: num(value["threadTurns"]), projectTurns: num(value["projectTurns"]), projectSessions: num(value["projectSessions"]),
    advisorRunning: value["advisorRunning"] === true,
    ...(nextAdvisorTurnsRemaining !== undefined ? { nextAdvisorTurnsRemaining } : {}),
  };
}

export const COMPANION_V3_ACTIONS = [
  "companion:strategy:get", "companion:strategy:apply", "companion:session:apply", "companion:grill:apply",
] as const;
export type CompanionV3Action = (typeof COMPANION_V3_ACTIONS)[number];

export type CompanionVerdictV3 = "complete" | "missing_items" | "insufficient_evidence" | "waiting_user";
const VERDICTS_V3: readonly CompanionVerdictV3[] = ["complete", "missing_items", "insufficient_evidence", "waiting_user"];

export type CompanionExecutionIntent = "request_existing_verification" | "fill_missing_result" | "recheck_public_acceptance";
const EXECUTION_INTENTS: readonly CompanionExecutionIntent[] = [
  "request_existing_verification", "fill_missing_result", "recheck_public_acceptance",
];

export interface CompanionUsageLike { readonly inputTokens: number; readonly cachedTokens: number; readonly outputTokens: number; }
export interface CompanionRouteLike {
  readonly routeKind: string; readonly billingNote: string;
  readonly baseUrl?: string | null; readonly blockApiKeyFallback?: boolean;
}
function narrowUsageLike(value: unknown): CompanionUsageLike | null {
  if (!isRecord(value)) return null;
  return { inputTokens: num(value["inputTokens"]), cachedTokens: num(value["cachedTokens"]), outputTokens: num(value["outputTokens"]) };
}
function narrowRouteLike(value: unknown): CompanionRouteLike | null {
  if (!isRecord(value)) return null;
  const routeKind = str(value["routeKind"]);
  if (!routeKind) return null;
  return {
    routeKind, billingNote: str(value["billingNote"]),
    baseUrl: typeof value["baseUrl"] === "string" ? value["baseUrl"] : null,
    blockApiKeyFallback: typeof value["blockApiKeyFallback"] === "boolean" ? value["blockApiKeyFallback"] : undefined,
  };
}

export interface CompanionFinalV3 {
  readonly type: "Final"; readonly schema_version: unknown; readonly verdict: CompanionVerdictV3;
  readonly text: string; readonly refs: readonly string[]; readonly decision_kind?: CompanionDecisionKind | null;
  readonly suggested_reply: string | null; readonly execution_intent: CompanionExecutionIntent | null;
  readonly primary_action: { readonly draft_prompt: string } | null; readonly hop?: number;
  readonly usage?: readonly CompanionUsageLike[];
}
export type CompanionFinal = CompanionFinalV3;

export function narrowFinalV3(value: unknown): CompanionFinalV3 | null {
  if (!isRecord(value)) return null;
  const verdict = value["verdict"];
  if (typeof verdict !== "string" || !(VERDICTS_V3 as readonly string[]).includes(verdict)) return null;
  const srRaw = value["suggested_reply"];
  const suggestedReply = typeof srRaw === "string" && srRaw.trim() ? srRaw : null;
  const eiRaw = value["execution_intent"];
  const executionIntent: CompanionExecutionIntent | null =
    value["schema_version"] === 3 && typeof eiRaw === "string" && (EXECUTION_INTENTS as readonly string[]).includes(eiRaw)
      ? (eiRaw as CompanionExecutionIntent) : null;
  const pa = isRecord(value["primary_action"]) ? value["primary_action"] : null;
  const draft = pa ? str(pa["draft_prompt"]) : "";
  const usage = Array.isArray(value["usage"])
    ? value["usage"].map(narrowUsageLike).filter((u): u is CompanionUsageLike => u !== null) : undefined;
  const decisionKind = narrowDecisionKind(value["decision_kind"]);
  return {
    type: "Final", schema_version: value["schema_version"], verdict: verdict as CompanionVerdictV3,
    text: str(value["text"]), refs: narrowStringArray(value["refs"]),
    ...(decisionKind ? { decision_kind: decisionKind } : {}),
    suggested_reply: suggestedReply, execution_intent: executionIntent,
    primary_action: draft ? { draft_prompt: draft } : null,
    ...(typeof value["hop"] === "number" ? { hop: value["hop"] } : {}),
    ...(usage && usage.length ? { usage } : {}),
  };
}
export const narrowFinal = narrowFinalV3;

export interface CompanionStatusV3 {
  readonly pid: number | null; readonly backend: string; readonly modelId: string;
  readonly route: CompanionRouteLike | null; readonly memoryEnabled: boolean;
  readonly protocolVersion: number; readonly schemaVersion: number;
  readonly features: { readonly privateMemory: boolean; readonly grill: boolean; readonly executionPermit: boolean; readonly promptEnrich?: boolean };
}
export type CompanionStatus = CompanionStatusV3;

export function narrowStatus(value: unknown): CompanionStatusV3 | null {
  if (!isRecord(value)) return null;
  const feat = isRecord(value["features"]) ? value["features"] : {};
  return {
    pid: typeof value["pid"] === "number" ? value["pid"] : null,
    backend: str(value["backend"]), modelId: str(value["modelId"]), route: narrowRouteLike(value["route"]),
    memoryEnabled: value["memoryEnabled"] === true, protocolVersion: num(value["protocolVersion"]), schemaVersion: num(value["schemaVersion"]),
    features: { privateMemory: feat["privateMemory"] === true, grill: feat["grill"] === true, executionPermit: feat["executionPermit"] === true, promptEnrich: feat["promptEnrich"] === true },
  };
}

export interface CompanionModelOverride { readonly backend?: string; readonly modelId: string; readonly effort?: string; }
export function narrowModelOverride(value: unknown): CompanionModelOverride | null {
  if (!isRecord(value)) return null;
  const modelId = str(value["modelId"]).trim();
  if (!modelId) return null;
  const backend = str(value["backend"]).trim(), effort = str(value["effort"]).trim();
  return { ...(backend ? { backend } : {}), modelId, ...(effort ? { effort } : {}) };
}

// Rust ledger enums (types.rs): snake_case wire values, mirrored exactly.
export type CompanionClaimKind = "goal" | "done_when" | "correction" | "prohibition" | "open_question" | "gap";
export type CompanionPolarity = "allow" | "forbid" | "require";
export type CompanionActor = "human" | "agent_callback" | "companion_auto" | "system";
export type CompanionClaimStatus = "anchored" | "confirmed" | "inferred" | "revoked";
export const CLAIM_KINDS: readonly CompanionClaimKind[] = ["goal", "done_when", "correction", "prohibition", "open_question", "gap"];
export const CLAIM_POLARITIES: readonly CompanionPolarity[] = ["allow", "forbid", "require"];
export const CLAIM_ACTORS: readonly CompanionActor[] = ["human", "agent_callback", "companion_auto", "system"];
export const CLAIM_STATUSES: readonly CompanionClaimStatus[] = ["anchored", "confirmed", "inferred", "revoked"];
export function isClaimKind(v: string): v is CompanionClaimKind { return (CLAIM_KINDS as readonly string[]).includes(v); }
export function isClaimPolarity(v: string): v is CompanionPolarity { return (CLAIM_POLARITIES as readonly string[]).includes(v); }
export function isClaimActor(v: string): v is CompanionActor { return (CLAIM_ACTORS as readonly string[]).includes(v); }
export function isClaimStatus(v: string): v is CompanionClaimStatus { return (CLAIM_STATUSES as readonly string[]).includes(v); }

export interface CompanionClaim {
  readonly id: string; readonly scopeKey: Record<string, unknown>; readonly kind: CompanionClaimKind;
  readonly polarity: CompanionPolarity; readonly text: string; readonly sourceMessageId: string;
  readonly sourceVersion: number; readonly sourceSpan: readonly [number, number]; readonly sourceHash: string;
  readonly actor: CompanionActor; readonly status: string; readonly supersedesId: string | null;
  readonly expiresAtMs: number | null; readonly evidenceIds: readonly string[]; readonly revision: number;
}
export function narrowClaim(value: unknown): CompanionClaim | null {
  if (!isRecord(value)) return null;
  const id = str(value["id"]), text = str(value["text"]);
  if (!id || !text) return null;
  const span = Array.isArray(value["sourceSpan"]) ? value["sourceSpan"] : [];
  const kindRaw = str(value["kind"]), polarityRaw = str(value["polarity"]), actorRaw = str(value["actor"]), statusRaw = str(value["status"]);
  return {
    id, scopeKey: isRecord(value["scopeKey"]) ? value["scopeKey"] : {},
    // Unknown wire values degrade to the least-privileged enum member (never human/anchored).
    kind: isClaimKind(kindRaw) ? kindRaw : "gap", polarity: isClaimPolarity(polarityRaw) ? polarityRaw : "allow",
    text, sourceMessageId: str(value["sourceMessageId"]), sourceVersion: num(value["sourceVersion"]),
    sourceSpan: [num(span[0]), num(span[1])], sourceHash: str(value["sourceHash"]),
    actor: isClaimActor(actorRaw) ? actorRaw : "system", status: isClaimStatus(statusRaw) ? statusRaw : "inferred",
    supersedesId: typeof value["supersedesId"] === "string" ? value["supersedesId"] : null,
    expiresAtMs: typeof value["expiresAtMs"] === "number" ? value["expiresAtMs"] : null,
    evidenceIds: narrowStringArray(value["evidenceIds"]), revision: num(value["revision"]),
  };
}
export function narrowClaims(value: unknown): CompanionClaim[] {
  const list = isRecord(value) && Array.isArray(value["claims"]) ? value["claims"] : Array.isArray(value) ? value : [];
  return list.map(narrowClaim).filter((c): c is CompanionClaim => c !== null);
}

export interface CompanionMessage {
  readonly seq: number; readonly messageId: string; readonly version: number; readonly contentHash: string;
  readonly role: string; readonly actor: string; readonly streaming: boolean;
  readonly createdAtMs: number; readonly redactedText: string; readonly attachmentsMetaJson: string;
}
export function narrowMessage(value: unknown): CompanionMessage | null {
  if (!isRecord(value)) return null;
  const messageId = str(value["messageId"]);
  if (!messageId) return null;
  return {
    seq: num(value["seq"]), messageId, version: num(value["version"]), contentHash: str(value["contentHash"]),
    role: str(value["role"]), actor: str(value["actor"]), streaming: value["streaming"] === true,
    createdAtMs: num(value["createdAtMs"]), redactedText: str(value["redactedText"]) || str(value["text"]),
    attachmentsMetaJson: str(value["attachmentsMetaJson"]),
  };
}
export function narrowMessages(value: unknown): CompanionMessage[] {
  const list = isRecord(value) && Array.isArray(value["messages"]) ? value["messages"] : Array.isArray(value) ? value : [];
  return list.map(narrowMessage).filter((m): m is CompanionMessage => m !== null);
}

export interface CompanionSyncReport { readonly sequence: number; readonly changed: number; readonly blocked: number; readonly state: string; }
export interface CompanionWorkspaceSummary {
  readonly branch: string | null; readonly headShort: string | null; readonly dirtyFiles: number;
  readonly planTitle: string | null; readonly planCompleted: number; readonly planTotal: number; readonly siblingThreads: number;
}
export function narrowWorkspaceSummary(value: unknown): CompanionWorkspaceSummary | null {
  if (!isRecord(value)) return null;
  const optStr = (v: unknown): string | null => (typeof v === "string" ? v : null);
  return {
    branch: optStr(value["branch"]), headShort: optStr(value["headShort"]), dirtyFiles: num(value["dirtyFiles"]),
    planTitle: optStr(value["planTitle"]), planCompleted: num(value["planCompleted"]), planTotal: num(value["planTotal"]),
    siblingThreads: num(value["siblingThreads"]),
  };
}

// ---- Grill & Working State (aligns with backend grill.rs camelCase wire) --

export type CompanionGrillStep = "idle" | "reframe" | "question" | "review" | "approved" | "package_ready";
const GRILL_STEPS: readonly CompanionGrillStep[] = ["idle", "reframe", "question", "review", "approved", "package_ready"];
export interface CompanionGrillTerm { readonly raw: string; readonly formal: string; }
export interface CompanionGrillReframe { readonly summary: string; readonly terms: readonly CompanionGrillTerm[]; readonly goal: string; }
export interface CompanionGrillOption { readonly id: string; readonly label: string; readonly tradeOff: string; readonly recommended: boolean; }
export interface CompanionGrillQuestion {
  readonly id: string; readonly index: number; readonly total: number; readonly question: string;
  readonly options: readonly CompanionGrillOption[]; readonly allowCustom: boolean;
}
export interface CompanionGrillDecision {
  readonly questionId: string; readonly question: string; readonly choiceId: string | null;
  readonly label: string; readonly customText: string | null;
}
export interface CompanionGrillSpec {
  readonly goal: string; readonly invariants: readonly string[]; readonly nonGoals: readonly string[];
  readonly contract: string; readonly acceptance: readonly string[]; readonly digest: string;
}
export interface CompanionGrillState {
  readonly step: CompanionGrillStep; readonly grillRevision: number; readonly reframe: CompanionGrillReframe | null;
  readonly currentQuestion: CompanionGrillQuestion | null; readonly decisions: readonly CompanionGrillDecision[];
  readonly spec: CompanionGrillSpec | null; readonly approvalId: string | null; readonly approvedSpecDigest: string | null;
  readonly approvedRevision: number | null; readonly handoffPackage: string | null;
}
function narrowGrillReframe(v: unknown): CompanionGrillReframe | null {
  if (!isRecord(v)) return null;
  const summary = str(v["summary"]), goal = str(v["goal"]);
  if (!summary && !goal) return null;
  const terms: CompanionGrillTerm[] = [];
  if (Array.isArray(v["terms"])) {
    for (const t of v["terms"]) {
      if (!isRecord(t)) continue;
      const raw = str(t["raw"]), formal = str(t["formal"]);
      if (raw && formal) terms.push({ raw, formal });
    }
  }
  return { summary, terms, goal };
}
function narrowGrillQuestion(v: unknown): CompanionGrillQuestion | null {
  if (!isRecord(v)) return null;
  const id = str(v["id"]), question = str(v["question"]);
  if (!id || !question) return null;
  const pos = (x: unknown): number => (typeof x === "number" && Number.isFinite(x) && x >= 1 ? Math.trunc(x) : 1);
  const options: CompanionGrillOption[] = [];
  if (Array.isArray(v["options"])) {
    for (const o of v["options"]) {
      if (!isRecord(o)) continue;
      const oid = str(o["id"]), label = str(o["label"]);
      if (oid && label) options.push({ id: oid, label, tradeOff: str(o["tradeOff"]), recommended: o["recommended"] === true });
    }
  }
  return { id, index: pos(v["index"]), total: pos(v["total"]), question, options, allowCustom: v["allowCustom"] !== false };
}
function narrowGrillDecisions(v: unknown): readonly CompanionGrillDecision[] {
  if (!Array.isArray(v)) return [];
  const out: CompanionGrillDecision[] = [];
  for (const d of v) {
    if (!isRecord(d)) continue;
    const questionId = str(d["questionId"]), label = str(d["label"]);
    if (!questionId || !label) continue;
    out.push({ questionId, question: str(d["question"]), choiceId: nonEmptyStr(d["choiceId"]), label, customText: nonEmptyStr(d["customText"]) });
  }
  return out;
}
function narrowGrillSpec(v: unknown): CompanionGrillSpec | null {
  if (!isRecord(v)) return null;
  const goal = str(v["goal"]);
  if (!goal) return null;
  return {
    goal, invariants: narrowStringArray(v["invariants"]), nonGoals: narrowStringArray(v["nonGoals"]),
    contract: str(v["contract"]), acceptance: narrowStringArray(v["acceptance"]), digest: str(v["digest"]),
  };
}
export function narrowGrillState(value: unknown): CompanionGrillState {
  if (!isRecord(value)) {
    return {
      step: "idle", grillRevision: 0, reframe: null, currentQuestion: null, decisions: [],
      spec: null, approvalId: null, approvedSpecDigest: null, approvedRevision: null, handoffPackage: null,
    };
  }
  const stepRaw = value["step"];
  const step: CompanionGrillStep = typeof stepRaw === "string" && (GRILL_STEPS as readonly string[]).includes(stepRaw)
    ? (stepRaw as CompanionGrillStep) : "idle";
  const revRaw = value["grillRevision"];
  const grillRevision = typeof revRaw === "number" && Number.isFinite(revRaw) && revRaw >= 0 ? Math.trunc(revRaw) : 0;
  const appRev = value["approvedRevision"];
  return {
    step, grillRevision, reframe: narrowGrillReframe(value["reframe"]),
    currentQuestion: narrowGrillQuestion(value["currentQuestion"]), decisions: narrowGrillDecisions(value["decisions"]),
    spec: narrowGrillSpec(value["spec"]), approvalId: nonEmptyStr(value["approvalId"]),
    approvedSpecDigest: nonEmptyStr(value["approvedSpecDigest"]),
    approvedRevision: typeof appRev === "number" && Number.isFinite(appRev) ? appRev : null,
    handoffPackage: nonEmptyStr(value["handoffPackage"]),
  };
}

export interface CompanionWorkingState {
  readonly goal: string; readonly decisions: string; readonly constraints: string;
  readonly openQuestion: string; readonly nextStep: string;
}
export function narrowWorkingState(value: unknown): CompanionWorkingState {
  if (!isRecord(value)) return { goal: "", decisions: "", constraints: "", openQuestion: "", nextStep: "" };
  return {
    goal: str(value["goal"]), decisions: str(value["decisions"]), constraints: str(value["constraints"]),
    openQuestion: str(value["openQuestion"]), nextStep: str(value["nextStep"]),
  };
}
export function narrowLockedConstraints(value: unknown): readonly string[] {
  if (!Array.isArray(value)) return [];
  const out: string[] = [];
  for (const item of value) {
    if (out.length >= 20) break;
    if (typeof item === "string") { if (item.trim()) out.push(item); }
    else if (isRecord(item) && typeof item["text"] === "string" && item["text"].trim()) out.push(item["text"]);
  }
  return out;
}

export interface CompanionThreadStateV3 {
  readonly sync: CompanionSyncReport | null; readonly analyzedThrough: number; readonly revision: number;
  readonly supervising: boolean; readonly supervisionLevel?: "off" | "l1" | "l2"; readonly manualStopped?: boolean; readonly rounds: number; readonly muted: boolean;
  readonly workspaceSummary: CompanionWorkspaceSummary | null; readonly advisorHint: CompanionAdvisorHint | null;
  readonly ctoMode: CompanionCtoMode | null; readonly lastMessageAtMs: number | null; readonly protocolVersion: number;
  readonly sessionRevision: number; readonly generation: number; readonly modelOverride: CompanionModelOverride | null;
  readonly strategySummary: Record<string, unknown> | null; readonly grill: CompanionGrillState;
  readonly workingState: CompanionWorkingState; readonly lockedConstraints: readonly string[]; readonly tabSuggestion: { readonly sequence: number; readonly text: string; readonly directions?: readonly { readonly tag: string; readonly tone: "green" | "amber" | "blue" | "purple"; readonly label: string; readonly prompt: string }[] } | null;
  readonly pendingL2: unknown | null; readonly authGeneration: number; readonly observations: readonly CompanionObservationRecord[];
}
export type CompanionThreadState = CompanionThreadStateV3;

export function narrowThreadState(value: unknown): CompanionThreadStateV3 | null {
  if (!isRecord(value)) return null;
  const syncRaw = isRecord(value["sync"]) ? value["sync"] : null;
  const lvl = value["supervisionLevel"], ms = value["manualStopped"];
  return {
    sync: syncRaw ? { sequence: num(syncRaw["sequence"]), changed: num(syncRaw["changed"]), blocked: num(syncRaw["blocked"]), state: str(syncRaw["state"]) } : null,
    analyzedThrough: num(value["analyzedThrough"]), revision: num(value["revision"]), supervising: value["supervising"] === true,
    ...(lvl === "off" || lvl === "l1" || lvl === "l2" ? { supervisionLevel: lvl } : {}), ...(typeof ms === "boolean" ? { manualStopped: ms } : {}),
    rounds: num(value["rounds"]), muted: value["muted"] === true, workspaceSummary: narrowWorkspaceSummary(value["workspaceSummary"]),
    advisorHint: narrowAdvisorHint(value["advisorHint"]), ctoMode: narrowCtoMode(value["ctoMode"]),
    lastMessageAtMs: typeof value["lastMessageAtMs"] === "number" && Number.isFinite(value["lastMessageAtMs"]) && value["lastMessageAtMs"] > 0 ? value["lastMessageAtMs"] : null,
    protocolVersion: num(value["protocolVersion"]), sessionRevision: num(value["sessionRevision"]), generation: num(value["generation"]),
    modelOverride: narrowModelOverride(value["modelOverride"]),
    strategySummary: isRecord(value["strategySummary"]) ? value["strategySummary"] : null,
    grill: narrowGrillState(value["grill"]), workingState: narrowWorkingState(value["workingState"]),
    lockedConstraints: narrowLockedConstraints(value["lockedConstraints"]),
    tabSuggestion: ((r: unknown) => { if (!isRecord(r)) return null; const sequence = num(r["sequence"]), text = str(r["text"]), directions = Array.isArray(r["directions"]) ? (() => { const tags = ["推进", "优化", "探讨", "土豆姐"] as const, tones = ["green", "amber", "blue", "purple"] as const, seen = new Set<string>(), out: { readonly tag: string; readonly tone: "green" | "amber" | "blue" | "purple"; readonly label: string; readonly prompt: string }[] = []; for (const x of r["directions"]) { if (out.length >= 4 || !isRecord(x)) continue; const label = str(x["label"]).trim(), prompt = str(x["prompt"]).trim(); if (!label || !prompt || seen.has(prompt)) continue; seen.add(prompt); const tv = x["tone"], tone = tv === "green" || tv === "amber" || tv === "blue" || tv === "purple" ? tv : tones[out.length]!; out.push({ tag: str(x["tag"]).trim() || tags[out.length]!, tone, label, prompt }); } return out; })() : []; return sequence > 0 && (text.trim() || directions.length) ? { sequence, text, ...(directions.length ? { directions } : {}) } : null; })(value["tabSuggestion"]),
    pendingL2: value["pendingL2"] ?? null, authGeneration: num(value["authGeneration"]), observations: narrowObservations(value["observations"]),
  };
}

export type CompanionStrategyItemKind = "goal" | "redline" | "preference" | "spec";
const STRATEGY_ITEM_KINDS: readonly CompanionStrategyItemKind[] = ["goal", "redline", "preference", "spec"];
const STRATEGY_ITEM_SOURCES: readonly string[] = ["manual", "legacy_confirmed", "grill_approved"];
export interface CompanionStrategyItem { readonly id: string; readonly kind: CompanionStrategyItemKind; readonly text: string; readonly source: string; }
export interface CompanionStrategyCard {
  readonly revision: number; readonly mode: "stable" | "active"; readonly items: readonly CompanionStrategyItem[];
  readonly preferences: Record<string, unknown>; readonly ephemeral: boolean;
}
export function narrowStrategyCard(value: unknown): CompanionStrategyCard {
  if (!isRecord(value)) return { revision: 0, mode: "stable", items: [], preferences: {}, ephemeral: false };
  const itemsRaw = Array.isArray(value["items"]) ? value["items"] : [];
  const items: CompanionStrategyItem[] = [];
  for (const item of itemsRaw) {
    if (!isRecord(item)) continue;
    const id = str(item["id"]), text = str(item["text"]), kind = item["kind"];
    if (!id || !text || typeof kind !== "string" || !(STRATEGY_ITEM_KINDS as readonly string[]).includes(kind)) continue;
    const sourceRaw = str(item["source"]);
    items.push({ id, kind: kind as CompanionStrategyItemKind, text, source: STRATEGY_ITEM_SOURCES.includes(sourceRaw) ? sourceRaw : "manual" });
  }
  return {
    revision: num(value["revision"]), mode: value["mode"] === "active" ? "active" : "stable",
    items, preferences: isRecord(value["preferences"]) ? value["preferences"] : {}, ephemeral: value["ephemeral"] === true,
  };
}

export interface CompanionSessionMeta {
  readonly sessionRevision: number; readonly modelOverride: CompanionModelOverride | null;
  readonly pendingL2: unknown | null; readonly rounds: number; readonly grill: CompanionGrillState;
}
export function narrowSessionMeta(value: unknown): CompanionSessionMeta {
  if (!isRecord(value)) return { sessionRevision: 0, modelOverride: null, pendingL2: null, rounds: 0, grill: narrowGrillState(null) };
  return {
    sessionRevision: num(value["sessionRevision"]), modelOverride: narrowModelOverride(value["modelOverride"]),
    pendingL2: value["pendingL2"] ?? null, rounds: num(value["rounds"]), grill: narrowGrillState(value["grill"]),
  };
}

export function isProtocolV3(statusProtocolVersion: number, threadProtocolVersion: number): boolean {
  return statusProtocolVersion === 3 && threadProtocolVersion === 3;
}
export interface CompanionAnalyzeExtraInput {
  readonly mode?: string; readonly text?: string; readonly automatic?: boolean; readonly protocolVersion?: number;
  readonly requestId?: string | null; readonly intent?: string | null; readonly baseRevision?: number | null; readonly diffs?: unknown;
}
export function buildAnalyzeExtra(input: CompanionAnalyzeExtraInput): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (input.mode !== undefined) out["mode"] = input.mode;
  if (input.text !== undefined) out["text"] = input.text;
  if (input.automatic !== undefined) out["automatic"] = input.automatic;
  if (input.protocolVersion === 3) out["protocolVersion"] = 3;
  if (input.requestId !== undefined && input.requestId !== null) out["requestId"] = input.requestId;
  if (input.intent !== undefined && input.intent !== null) out["intent"] = input.intent;
  if (input.baseRevision !== undefined && input.baseRevision !== null) out["baseRevision"] = input.baseRevision;
  if (input.diffs !== undefined && input.diffs !== null) out["diffs"] = input.diffs;
  return out;
}

export function stableStringify(value: unknown): string {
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

export const SYMPTOM_KINDS = ["redline_conflict", "scope_bloat", "missing_verification", "repeat_mistake", "root_cause_bypass", "jargon_or_vague", "active_explore"] as const;
export type CompanionSymptomKind = (typeof SYMPTOM_KINDS)[number];
export const COMPANION_ARMORY_INTENTS = ["armory:first", "armory:100x", "armory:cut50", "armory:hunt", "armory:redteam", "armory:immune"] as const;
function isSymptomKind(v: unknown): v is CompanionSymptomKind { return typeof v === "string" && (SYMPTOM_KINDS as readonly string[]).includes(v); }
function isArmoryIntent(v: unknown): v is string { return typeof v === "string" && (COMPANION_ARMORY_INTENTS as readonly string[]).includes(v); }
export interface CompanionObservationRecord {
  readonly kind: string; readonly fingerprint: string; readonly hitCount: number; readonly firstSequence: number;
  readonly lastSequence: number; readonly shownAtMs: number; readonly suppressedUntilMs: number; readonly status: string; readonly evidenceIds: readonly string[];
}
export function narrowObservationRecord(v: unknown): CompanionObservationRecord | null {
  if (!isRecord(v)) return null;
  const kind = str(v["kind"]), fingerprint = str(v["fingerprint"]);
  if (!kind || !fingerprint) return null;
  return { kind, fingerprint, hitCount: num(v["hitCount"]), firstSequence: num(v["firstSequence"]), lastSequence: num(v["lastSequence"]), shownAtMs: num(v["shownAtMs"]), suppressedUntilMs: num(v["suppressedUntilMs"]), status: str(v["status"]), evidenceIds: narrowStringArray(v["evidenceIds"]) };
}
export function narrowObservations(v: unknown): CompanionObservationRecord[] {
  const list = isRecord(v) && Array.isArray(v["observations"]) ? v["observations"] : Array.isArray(v) ? v : [];
  return list.map(narrowObservationRecord).filter((o): o is CompanionObservationRecord => o !== null && o.status !== "internal" && o.kind !== "advisor_baseline").slice(0, 50);
}
export interface CompanionSupervisionPreferences {
  readonly sensitivity: "low" | "normal" | "high"; readonly tabLength: "short" | "medium" | "long"; readonly enabledSymptoms: Record<CompanionSymptomKind, boolean>;
}
export function narrowSupervisionPreferences(v: unknown): CompanionSupervisionPreferences {
  const r = isRecord(v) ? v : {}, raw = isRecord(r["enabledSymptoms"]) ? r["enabledSymptoms"] : {}, s = r["sensitivity"], t = r["tabLength"];
  const enabledSymptoms: Record<CompanionSymptomKind, boolean> = { redline_conflict: true, scope_bloat: true, missing_verification: true, repeat_mistake: true, root_cause_bypass: true, jargon_or_vague: true, active_explore: true };
  for (const k of SYMPTOM_KINDS) { const b = raw[k]; if (typeof b === "boolean") enabledSymptoms[k] = b; }
  return { sensitivity: s === "low" || s === "normal" || s === "high" ? s : "normal", tabLength: t === "short" || t === "medium" || t === "long" ? t : "medium", enabledSymptoms };
}
export interface CompanionAdjudicatedSymptom {
  readonly kind: CompanionSymptomKind; readonly priority: number; readonly reason: string; readonly fingerprint: string;
  readonly hitCount: number; readonly repeatEscalation: boolean; readonly recommendedArmory: string | null; readonly evidenceIds: readonly string[];
}
export interface CompanionArmoryNudge { readonly intent: string; readonly label: string; readonly reason: string; readonly milestoneKey: string; }
export interface CompanionSupervisionOutcome {
  readonly mode: string; readonly symptom: CompanionAdjudicatedSymptom | null; readonly armoryNudge: CompanionArmoryNudge | null;
  readonly softHint: string | null; readonly droppedCount: number; readonly repeatEscalation: boolean;
}
export function narrowSupervisionOutcome(v: unknown): CompanionSupervisionOutcome | null {
  if (!isRecord(v)) return null;
  const sRaw = isRecord(v["symptom"]) ? v["symptom"] : null;
  const sKind = sRaw?.["kind"], sArmory = sRaw?.["recommendedArmory"];
  const symptom: CompanionAdjudicatedSymptom | null = sRaw && isSymptomKind(sKind) ? {
    kind: sKind, priority: num(sRaw["priority"]), reason: str(sRaw["reason"]), fingerprint: str(sRaw["fingerprint"]),
    hitCount: num(sRaw["hitCount"]), repeatEscalation: sRaw["repeatEscalation"] === true,
    recommendedArmory: isArmoryIntent(sArmory) ? sArmory : null, evidenceIds: narrowStringArray(sRaw["evidenceIds"]),
  } : null;
  const nRaw = isRecord(v["armoryNudge"]) ? v["armoryNudge"] : null;
  const nIntent = nRaw?.["intent"], nLabel = nRaw ? str(nRaw["label"]) : "";
  const armoryNudge: CompanionArmoryNudge | null = nRaw && isArmoryIntent(nIntent) ? {
    intent: nIntent, label: nLabel.trim() ? nLabel : nIntent, reason: str(nRaw["reason"]), milestoneKey: str(nRaw["milestoneKey"]),
  } : null;
  return { mode: str(v["mode"]), symptom, armoryNudge, softHint: nonEmptyStr(v["softHint"]), droppedCount: num(v["droppedCount"]), repeatEscalation: v["repeatEscalation"] === true || symptom?.repeatEscalation === true };
}
export function narrowExecutionDraft(v: unknown): string | null { return typeof v === "string" ? (v || null) : isRecord(v) ? nonEmptyStr(v["executionDraft"]) : null; }
