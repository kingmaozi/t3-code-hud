// M7 handoff brief + Gemini.app advisor contracts (API.md M7).
// Split from types.ts (499 lines) — every value is runtime-narrowed here.
import type { CompanionBackend } from "./types";

export const BACKEND_OPTIONS: readonly (readonly [CompanionBackend, string])[] = [
  ["muse-code", "Muse Code"],
  ["codex", "Codex"],
  ["claude-code", "Claude Code"],
];
export function narrowBackend(v: unknown): CompanionBackend | null {
  return v === "muse-code" || v === "codex" || v === "claude-code" ? v : null;
}

export const HANDOFF_ACTIONS = [
  "companion:brief:get", "companion:brief:refresh", "companion:brief:promote", "companion:brief:dismiss",
  "companion:brief:setMode", "companion:advisor:status", "companion:advisor:run",
  "companion:chat:history", "companion:chat:clear",
] as const;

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
export interface CompanionAdvisorHint {
  readonly available: boolean; readonly triggerReason: string | null; readonly cooldownRemainingSecs: number;
  readonly autoRunsUsed: number; readonly maxAutoPerThread: number; readonly threadTurns: number;
  readonly projectTurns: number; readonly projectSessions: number;
  readonly advisorRunning?: boolean; readonly nextAdvisorTurnsRemaining?: number;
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

function isRec(v: unknown): v is Record<string, unknown> { return Boolean(v) && typeof v === "object" && !Array.isArray(v); }
function s(v: unknown): string { return typeof v === "string" ? v : ""; }
function n(v: unknown): number { return typeof v === "number" && Number.isFinite(v) ? v : 0; }
function b(v: unknown, fb: boolean): boolean { return typeof v === "boolean" ? v : fb; }
function strArr(v: unknown): string[] { return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []; }

export function narrowAdvisorSettings(value: unknown): CompanionAdvisorSettings {
  const d = DEFAULT_ADVISOR_SETTINGS; const r = isRec(value) ? value : {};
  const int = (key: CompanionAdvisorLimitKey): number => clampAdvisorInt(key, n(r[key]) || d[key]);
  return {
    enabled: b(r["enabled"], d.enabled), autoEscalate: b(r["autoEscalate"], d.autoEscalate),
    cooldownMins: int("cooldownMins"), maxAutoPerThread: int("maxAutoPerThread"), dirtyFilesThreshold: int("dirtyFilesThreshold"),
    turnsHygieneThreshold: int("turnsHygieneThreshold"), stalledTurnsThreshold: int("stalledTurnsThreshold"),
    projectTurnsThreshold: int("projectTurnsThreshold"), projectSessionsThreshold: int("projectSessionsThreshold"),
  };
}
export function narrowAdvisorHint(value: unknown): CompanionAdvisorHint | null {
  if (!isRec(value)) return null;
  const trigger = s(value["triggerReason"]);
  const nextRaw = value["nextAdvisorTurnsRemaining"];
  const nextAdvisorTurnsRemaining = typeof nextRaw === "number" && Number.isFinite(nextRaw) ? Math.max(0, Math.round(nextRaw)) : undefined;
  return {
    available: value["available"] === true, triggerReason: trigger || null, cooldownRemainingSecs: n(value["cooldownRemainingSecs"]),
    autoRunsUsed: n(value["autoRunsUsed"]), maxAutoPerThread: n(value["maxAutoPerThread"]) || 20,
    threadTurns: n(value["threadTurns"]), projectTurns: n(value["projectTurns"]), projectSessions: n(value["projectSessions"]),
    advisorRunning: value["advisorRunning"] === true,
    ...(nextAdvisorTurnsRemaining !== undefined ? { nextAdvisorTurnsRemaining } : {}),
  };
}
export function narrowAdvisorStatus(value: unknown): CompanionAdvisorStatus | null {
  if (!isRec(value)) return null;
  return { available: value["available"] === true, enabled: b(value["enabled"], true), autoEscalate: b(value["autoEscalate"], true), reason: s(value["reason"]) };
}
export function narrowAdvisorAdvice(value: unknown): CompanionAdvisorAdvice | null {
  if (!isRec(value)) return null;
  const opt = (v: unknown): string | null => (typeof v === "string" && v ? v : null);
  const summary = s(value["summary"]); if (!summary) return null;
  return {
    summary, driftDetected: value["driftDetected"] === true, memoryHygieneNeeded: value["memoryHygieneNeeded"] === true,
    nextSuggestion: opt(value["nextSuggestion"]), draftPrompt: opt(value["draftPrompt"]) ?? opt(value["draft_prompt"]),
  };
}
function briefItem(v: unknown): CompanionBriefRule | null {
  if (!isRec(v)) return null; const id = s(v["id"]); const text = s(v["text"]); if (!id || !text) return null;
  return { id, text, kind: s(v["kind"]) || "goal", polarity: s(v["polarity"]) || "require" };
}
export function narrowProjectBrief(value: unknown): CompanionBrief {
  if (!isRec(value)) return EMPTY_BRIEF;
  const rules = (Array.isArray(value["confirmedRules"]) ? value["confirmedRules"] : []).map(briefItem).filter((x): x is CompanionBriefRule => x !== null).slice(0, 40);
  const gaps = (Array.isArray(value["openGaps"]) ? value["openGaps"] : []).map(briefItem).filter((x): x is CompanionBriefRule => x !== null).slice(0, 20);
  const notesRaw = Array.isArray(value["advisorNotes"]) ? value["advisorNotes"] : [];
  const notes: CompanionAdvisorNote[] = notesRaw.filter(isRec).map((r) => {
    const trigger = s(r["trigger"]);
    return {
      summary: s(r["summary"]), driftDetected: r["driftDetected"] === true, memoryHygieneNeeded: r["memoryHygieneNeeded"] === true,
      createdAtMs: n(r["createdAtMs"]), ...(trigger ? { trigger } : {}),
    };
  }).filter((x) => Boolean(x.summary)).slice(0, 3);
  const snapRaw = isRec(value["workspaceSnapshot"]) ? value["workspaceSnapshot"] : null;
  const snapshot: CompanionBriefSnapshot | null = snapRaw ? {
    branch: typeof snapRaw["branch"] === "string" ? snapRaw["branch"] : null,
    headShort: typeof snapRaw["headShort"] === "string" ? snapRaw["headShort"] : null, dirtyFiles: n(snapRaw["dirtyFiles"]),
    planTitle: typeof snapRaw["planTitle"] === "string" ? snapRaw["planTitle"] : null,
    planCompleted: n(snapRaw["planCompleted"]), planTotal: n(snapRaw["planTotal"]), siblingThreads: n(snapRaw["siblingThreads"]),
    recentCommits: strArr(snapRaw["recentCommits"]), tree: strArr(snapRaw["tree"]),
  } : null;
  return {
    schemaVersion: n(value["schemaVersion"]) || 1, updatedAtMs: n(value["updatedAtMs"]), confirmedRules: rules, openGaps: gaps,
    advisorNotes: notes, workspaceSnapshot: snapshot,
    lastAdvisorProjectTurns: n(value["lastAdvisorProjectTurns"]), lastAdvisorProjectSessions: n(value["lastAdvisorProjectSessions"]),
    ctoMode: narrowCtoMode(value["ctoMode"]) ?? "milestone",
  };
}
export function narrowAskHistory(value: unknown): CompanionAskTurn[] {
  if (!Array.isArray(value)) return [];
  const out: CompanionAskTurn[] = [];
  for (const item of value) {
    if (!isRec(item)) continue; const role = item["role"]; const text = s(item["text"]);
    if ((role === "user" || role === "assistant") && text) out.push({ role, text });
  }
  return out.slice(-6);
}
