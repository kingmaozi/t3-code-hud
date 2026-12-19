import type { AutopilotEvalInput } from "./autopilot";
import { codedError, rec, type CompanionClient } from "./companion-client";
import { narrowSessionMeta } from "./protocol-v3";
import { isLiveTarget } from "./scope";

export function executionTemplate(intent: unknown): string | null {
  switch (intent) {
    case "request_existing_verification": return "请补充运行与本次改动对应的既有验证并贴出真实结果。";
    case "fill_missing_result": return "请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。";
    case "recheck_public_acceptance": return "请按本会话已公开的验收项逐条复核并贴出实测结论。";
    default: return null;
  }
}

export function createL2Permit(client: CompanionClient, visible: () => boolean) {
  const { state } = client;
  const authorizationChanged = (input: AutopilotEvalInput): boolean => {
    const generation = state.threadState?.authGeneration;
    return generation === undefined || generation < 0 || generation !== input.authGeneration;
  };
  const valid = (input: AutopilotEvalInput, attemptId?: string): boolean => {
    const ts = state.threadState, target = client.loadedScope(), settings = state.settings;
    if (!client.isProtocolV3() || input.schemaVersion !== 3 || state.lastFinal?.schema_version !== 3
        || state.lastFinal.execution_intent !== input.executionIntent || !visible() || !target || target.remote
        || !isLiveTarget(client, target) || !ts || !ts.supervising || ts.supervisionLevel === "l1" || ts.supervisionLevel === "off"
        || ts.muted || client.isConfigSaving()
        || !settings?.supervision.l2AutoSendExperimental
        || !ts.sync || ts.sync.sequence <= 0 || ts.sync.sequence !== input.sourceSequence
        || ts.sync.state === "running" || ts.sync.state === "waiting_user" || authorizationChanged(input)) return false;
    const template = executionTemplate(input.executionIntent);
    if (!template || typeof input.executionDraft !== "string" || !input.executionDraft || input.executionDraft !== template) return false;
    const pending = rec(ts.pendingL2);
    if (!attemptId) {
      if (ts.rounds >= settings.supervision.maxRounds) return false;
      return ts.pendingL2 === null
        || (pending["state"] === "confirmed"
            && typeof pending["sourceSequence"] === "number"
            && Number.isFinite(pending["sourceSequence"])
            && pending["sourceSequence"] < input.sourceSequence);
    }
    return pending["attemptId"] === attemptId && pending["state"] === "claimed";
  };

  const claim = async (input: AutopilotEvalInput, current: () => boolean) => {
    const target = client.loadedScope(), text = executionTemplate(input.executionIntent);
    if (!target || !text) throw new Error("missing_candidate");
    const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
    const draftDigest = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, "0")).join("");
    const attemptId = crypto.randomUUID();
    const baseRevision = state.threadState?.sessionRevision;
    if (baseRevision === undefined || !current() || !valid(input)) throw codedError("STALE_CANDIDATE", "stale_candidate");
    const result = await client.callRpc("companion:session:apply", {
      op: "claimL2Attempt", protocolVersion: 3, baseRevision, attemptId, draftDigest,
      sourceSequence: input.sourceSequence, authGeneration: input.authGeneration,
    }, { target, liveBase: true });
    const pending = rec(result["pendingL2"]);
    if (typeof result["sessionRevision"] !== "number" || result["sessionRevision"] <= baseRevision
        || pending["attemptId"] !== attemptId || pending["state"] !== "claimed"
        || pending["draftDigest"] !== draftDigest || pending["sourceSequence"] !== input.sourceSequence) throw new Error("invalid_claim");
    return { attemptId, target };
  };

  const report = async ({ attemptId, target }: Awaited<ReturnType<typeof claim>>, sent: boolean) => {
    const baseRevision = state.threadState?.sessionRevision;
    if (baseRevision === undefined || !isLiveTarget(client, target)) throw new Error("stale_attempt");
    const result = await client.callRpc("companion:session:apply", {
      op: "reportL2Attempt", baseRevision, attemptId, state: sent ? "confirmed" : "sent_unknown",
    }, { target, liveBase: true });
    const nextRev = result["sessionRevision"];
    if (typeof nextRev !== "number" || nextRev <= baseRevision) throw new Error("invalid_report");
    const ts = state.threadState, rounds = result["rounds"];
    if (isLiveTarget(client, target) && ts && nextRev >= ts.sessionRevision && typeof rounds === "number" && Number.isFinite(rounds)) {
      const next = { ...ts, rounds, pendingL2: result["pendingL2"] ?? ts.pendingL2, sessionRevision: nextRev };
      state.threadState = next;
      state.sessionMeta = narrowSessionMeta(next);
    }
  };
  return { valid, authorizationChanged, claim, report };
}
