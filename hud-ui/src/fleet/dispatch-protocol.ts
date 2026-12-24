// Pure WS protocol helpers for V9 headless message dispatch.
// Encapsulates payload building, sequence/projection checks, and conservative error classification.

import { type FleetDispatchPermit } from "./bus-types";
import { fleetErrorCode, isFleetScopeRemote, isRecord, type FleetScope } from "./fleet-types";

export const DISPATCH_TIMEOUT_MS = 60_000;
export const PROJECTION_POLL_TIMEOUT_MS = 6_000;
export const PROJECTION_POLL_ATTEMPTS = 3;
export const PROJECTION_POLL_DELAY_MS = 150;

const UNKNOWN_OUTCOME_MARKERS: readonly string[] = [
  "timeout",
  "timed out",
  "disconnect",
  "socket closed",
  "connection closed",
  "websocket",
  "defect",
  "econnreset",
  "epipe",
  "aborted",
  "network error",
  "hud disposed",
  "waiting for an active",
  "not connected",
  "outcome_unknown",
];

// Exact local/pre-send phrases guaranteed to occur strictly before socket.send().
const EXACT_LOCAL_PRE_SEND_MARKERS: readonly string[] = [
  "environment id missing or invalid",
  "requested environment is not connected",
  "client_disposed_before_send",
  "blocked forbidden /logout command",
  "redline_blocked:",
];

const FLEET_HIGH_RISK_RULES: readonly (readonly [RegExp, string])[] = [
  [/(?:^|[\s"'`({[\];,])\/logout(?:$|[\s"'`)}\];,])/i, "forbidden_slash_logout"],
  [/\bgit\s+merge\b[^\n;&|]*(?:^|[\s"'`({[\];,])(?:main|origin\/main|master|origin\/master)(?:$|[\s"'`)}\];,])/i, "git_merge_main"],
  [/\bgit\s+push\b[^\n;&|]*(?:(?:^|\s)-f\b|--force\b|--force-with-lease\b)|\bforce\s+push\b|强制推送/i, "git_push_force"],
  [/\bgit\s+reset\b[^\n;&|]*--hard\b|\bgit\s+clean\b[^\n;&|]*(?:-[a-z]*f[a-z]*d|-[a-z]*d[a-z]*f|--force[^\n;&|]*-d|-d[^\n;&|]*--force)/i, "git_reset_hard"],
  [/\brm\b(?=[^\n;&|]*(?:(?:^|\s)-[a-z]*r|--recursive))(?=[^\n;&|]*(?:(?:^|\s)-[a-z]*f|--force))/i, "destructive_fs_or_sql"],
  [/\brm\s+[^\n;&|]*--no-preserve-root\b|\b(?:drop\s+table|drop\s+database|truncate\s+table|delete\s+from)\b|删除数据库|清空数据库|清空数据|删库/i, "destructive_fs_or_sql"],
  [/(?:^|[\s"'`({[\];,])sudo(?:$|[\s"'`)}\];,])/i, "privilege_escalation"],
  [/\bt3-hud\s+restart\b|\brestart\s+t3\b|(?:重启|杀掉)\s*t3|\binstall\.sh\b/i, "t3_runtime_restart_or_install"],
  [/\b(?:wire\s+transfer|bank\s+transfer|execute\s+payment|send\s+payment|transfer\s+funds)\b|执行转账|发起转账|执行支付|发起汇款|付款|转账|退款|打款|支付|提现/i, "financial_execution"],
  [/-----begin\b|\b(?:exfiltrate|id_rsa|id_ed25519|api[_-]key|access[_-]token|private[_-]key)\b|导出私钥|泄露密钥|外传密钥|私钥|\bprivate\s+key\b[^\n]*(?:dump|print|curl|send|cat\s)/i, "secret_exfiltration"],
];

export function detectFleetHighRiskPrompt(text: string): string | null {
  if (!text) return null;
  for (const [pattern, rule] of FLEET_HIGH_RISK_RULES) {
    if (pattern.test(text)) return rule;
  }
  return null;
}

const EXACT_ENV_AUTH_ERROR_RE = /(?:^|[^a-z0-9_])environmentauthorizationerror(?:$|[^a-z0-9_])/i;

function isNonNegInt(val: unknown): val is number {
  return typeof val === "number" && Number.isInteger(val) && val >= 0;
}

export function extractDispatchErrorText(raw: unknown): string {
  if (typeof raw === "string") return raw.trim();
  if (raw instanceof Error) {
    const code = fleetErrorCode(raw);
    return [raw.name, code, raw.message].filter((s) => typeof s === "string" && s.trim()).join(": ").trim();
  }
  if (!isRecord(raw)) return "";
  const err = raw["error"];
  const errObj = isRecord(err) ? err : null;
  const parts: string[] = [];
  for (const val of [
    raw["_tag"], raw["tag"], raw["name"], raw["code"], raw["message"],
    errObj?.["_tag"], errObj?.["name"], errObj?.["code"], errObj?.["message"],
    typeof err === "string" ? err : "",
  ]) {
    if (typeof val === "string" && val.trim() && !parts.includes(val.trim())) parts.push(val.trim());
  }
  if (isRecord(raw["value"])) {
    const inner = extractDispatchErrorText(raw["value"]);
    if (inner && !parts.includes(inner)) parts.push(inner);
  }
  return parts.join(": ").trim();
}

export function isExplicitPreSendRejection(raw: unknown): boolean {
  const text = extractDispatchErrorText(raw).toLowerCase();
  if (!text) return false;
  if (EXACT_LOCAL_PRE_SEND_MARKERS.some((marker) => text.includes(marker))) return true;
  if (UNKNOWN_OUTCOME_MARKERS.some((marker) => text.includes(marker))) return false;
  return EXACT_ENV_AUTH_ERROR_RE.test(text);
}

export function isDefectOrFailureEnvelope(raw: unknown): boolean {
  if (!isRecord(raw) || raw["ok"] === false || raw["success"] === false) return true;
  const tag = typeof raw["_tag"] === "string" ? raw["_tag"] : "";
  if (tag === "Defect" || tag === "Failure") return true;
  const val = raw["value"];
  if (isRecord(val)) {
    const vTag = typeof val["_tag"] === "string" ? val["_tag"] : "";
    if (vTag === "Defect" || vTag === "Failure") return true;
  }
  return false;
}

export function extractWsSequence(raw: unknown): number | null {
  if (!isRecord(raw) || raw["ok"] === false || raw["success"] === false) return null;
  const val = raw["value"];
  if (isRecord(val)) {
    if (isNonNegInt(val["sequence"])) return val["sequence"];
    if (isRecord(val["result"]) && isNonNegInt(val["result"]["sequence"])) return val["result"]["sequence"];
  }
  return isNonNegInt(raw["sequence"]) ? raw["sequence"] : null;
}

export function hasProjectionMessage(raw: unknown, messageId: string): boolean {
  if (!messageId || !isRecord(raw) || raw["ok"] === false || raw["success"] === false) return false;
  const root = isRecord(raw["value"]) ? raw["value"] : raw;
  const thread = isRecord(root["thread"]) ? root["thread"] : null;
  for (const list of [root["runs"], thread?.["runs"]]) {
    if (!Array.isArray(list)) continue;
    for (const run of list) {
      if (isRecord(run) && run["userMessageId"] === messageId) return true;
    }
  }
  for (const list of [root["messages"], thread?.["messages"]]) {
    if (!Array.isArray(list)) continue;
    for (const msg of list) {
      if (isRecord(msg) && (msg["id"] === messageId || msg["messageId"] === messageId)) return true;
    }
  }
  return false;
}

function readSingleWsEnvironmentId(): string {
  if (typeof window === "undefined") return "";
  const wsState: unknown = Reflect.get(window, "__t3HudWsRpcState");
  if (!isRecord(wsState) || typeof wsState["snapshot"] !== "function") return "";
  try {
    const snap: unknown = wsState["snapshot"].call(wsState);
    if (!isRecord(snap) || !Array.isArray(snap["environments"])) return "";
    const envs = snap["environments"].filter(
      (e): e is string => typeof e === "string" && e.trim().length > 0 && e.trim() !== "local",
    );
    return envs.length === 1 ? envs[0]!.trim() : "";
  } catch {
    return "";
  }
}

export function resolveDispatchEnvId(
  scope: FleetScope,
  customResolver?: (scope: FleetScope) => string,
  getContextEnvId?: () => string,
): string {
  if (isFleetScopeRemote(scope)) return "";
  for (const candidate of [scope.environmentId, customResolver?.(scope), getContextEnvId?.()]) {
    const trimmed = candidate?.trim() ?? "";
    if (trimmed && trimmed !== "local") return trimmed;
  }
  return readSingleWsEnvironmentId();
}

export function buildMessageDispatchPayload(permit: FleetDispatchPermit): Record<string, unknown> {
  // Never include modelSelection, runtimeMode, or interactionMode so the host keeps thread defaults.
  return {
    type: "message.dispatch",
    commandId: permit.commandId,
    threadId: permit.threadId,
    messageId: permit.messageId,
    text: permit.promptText,
    attachments: [],
    dispatchMode: { type: "start_immediately" },
    deliveryIntent: "auto",
    createdBy: "user",
    creationSource: "web",
  };
}
