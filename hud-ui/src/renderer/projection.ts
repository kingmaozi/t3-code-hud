import { __fwd } from "./forward";
import { extractLastThreadIdFromHint, getRouteHint, toEpochMs } from "./router-hint";
import type {
  ProjectionContextUsage,
  ProjectionPayload,
  ProjectionTurnSummary,
  ProjectionTurnUsage,
  ToolIntervalEntry,
} from "./types";

type Rec = Record<string, unknown>;

// Keep the shell and pane DOM initialization after the route and projection readers.
declare module "./forward" {
  interface HudForwardTable {
    extractEnvironmentIdFromRouteHint: typeof import("./subagent-pane-dom").extractEnvironmentIdFromRouteHint;
    getHudReactRoot: typeof import("./window-scope").getHudReactRoot;
  }
}

interface UhPropsSnapshot {
  environmentId?: unknown;
  threadId?: unknown;
  isServerThread: boolean;
  gitCwd: string | null;
  isGitRepo: boolean;
  activeProjectName: string | null;
}

export function buildProjectionPayload(
  p: Rec,
  stEnvId?: unknown,
  uhProps?: UhPropsSnapshot | null,
): ProjectionPayload {
  const thread = (p.thread && typeof p.thread === "object" ? p.thread : null) as Rec | null;
  const modelSel = (thread?.modelSelection && typeof thread.modelSelection === "object" ? thread.modelSelection : null) as Rec | null;
  const ctxList = Array.isArray(p.providerThreads) ? (p.providerThreads as Rec[]) : [];
  const activeDriver = String(modelSel?.provider || modelSel?.instanceId || thread?.providerInstanceId || "");
  const normalizeProjDriver = (driver: unknown, providerOrInstance: unknown): string => {
    const d = String(driver || "").trim();
    const pId = String(providerOrInstance || "").trim();
    if (d === "acpRegistry" && pId.startsWith("acpRegistry_")) return pId;
    return d || pId;
  };
  const driversMatch = (a: unknown, b: unknown): boolean => {
    const la = String(a || "").trim().toLowerCase();
    const lb = String(b || "").trim().toLowerCase();
    if (!la || !lb) return false;
    if (la === lb) return true;
    return (la === "acpregistry" && lb.startsWith("acpregistry_")) || (lb === "acpregistry" && la.startsWith("acpregistry_"));
  };
  const activeId = thread?.activeProviderThreadId;
  const owner = activeId ? ctxList.find((pt) => pt?.id === activeId) : undefined;
  const threadDriver = (pt: Rec | undefined): string =>
    normalizeProjDriver(pt?.driver || (pt?.providerThreadRef as Rec | undefined)?.driver, pt?.providerInstanceId || pt?.provider);
  const validCount = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
  const contextStamp = (value: unknown): number | null => {
    const ms = toEpochMs(value);
    return Number.isFinite(ms) ? ms : null;
  };
  let contextUsage: ProjectionContextUsage | null = null;
  for (const pt of ctxList) {
    if (!pt || (activeId && pt.id !== activeId)) continue;
    const usage = pt.contextUsage as ProjectionContextUsage | undefined;
    if (usage && validCount(usage.usedTokens) && (!activeDriver || driversMatch(threadDriver(pt), activeDriver))) contextUsage = usage;
  }
  const isRunningStatus = (st: string): boolean => st === "running" || st === "starting" || st === "in_progress";
  const isActiveTurnStatus = (st: string): boolean => st === "running" || st === "pending" || st === "starting" || st === "in_progress";
  const providerSessions = Array.isArray(p.providerSessions) ? (p.providerSessions as Rec[]) : [];
  const providerTurns = Array.isArray(p.providerTurns) ? (p.providerTurns as Rec[]) : [];
  const runs = Array.isArray(p.runs) ? (p.runs as Rec[]) : [];
  const sessionDriverOf = (s: Rec | null | undefined): string => normalizeProjDriver(s?.driver, s?.providerInstanceId || s?.provider);
  const linkedSessionDriverOf = (pt: Rec | null | undefined): string => {
    const sid = pt?.providerSessionId ?? pt?.sessionId ?? null;
    if (sid == null || String(sid) === "") return "";
    const sess = providerSessions.find((s) => String(s?.id ?? s?.providerSessionId ?? "") === String(sid));
    return sess ? sessionDriverOf(sess) : "";
  };
  const turnDriverOf = (pt: Rec | null | undefined): string => {
    const nativeTurnRef = pt?.nativeTurnRef as Rec | undefined;
    return normalizeProjDriver(nativeTurnRef?.driver || pt?.driver, pt?.providerInstanceId || pt?.provider || linkedSessionDriverOf(pt));
  };
  const itemDriverOf = (it: Rec | null | undefined): string => {
    const drivers = new Set<string>();
    const add = (v: unknown): void => {
      if (v != null && String(v).trim() !== "") drivers.add(String(v).trim());
    };
    const ntr = it?.nativeTurnRef as Rec | undefined;
    const nir = it?.nativeItemRef as Rec | undefined;
    const pay = it?.payload as Rec | undefined;
    const payNtr = pay?.nativeTurnRef as Rec | undefined;
    const payNir = pay?.nativeItemRef as Rec | undefined;
    add(ntr?.driver);
    add(nir?.driver);
    add(payNtr?.driver);
    add(payNir?.driver);
    add(it?.driver);
    add(it?.provider);
    add(pay?.driver);
    add(pay?.provider);
    if (drivers.size === 0) return "";
    if (drivers.size > 1) return "__conflicting_driver__";
    return [...drivers][0] || "";
  };
  const recordStampMs = (rec: Rec | null | undefined): number | null => {
    for (const v of [rec?.updatedAt, rec?.completedAt, rec?.completedMs, rec?.startedAt, rec?.startedMs, rec?.createdAt]) {
      const ms = toEpochMs(v);
      if (ms != null) return ms;
    }
    return null;
  };
  const pickLatestRecord = (list: Rec[], filterFn?: (item: Rec) => boolean): Rec | null => {
    let best: Rec | null = null;
    let bestMs: number | null = null;
    for (const item of list) {
      if (!item || (filterFn && !filterFn(item))) continue;
      const ms = recordStampMs(item);
      if (!best || (ms != null && (bestMs == null || ms >= bestMs)) || (ms == null && bestMs == null)) {
        best = item;
        if (ms != null) bestMs = ms;
      }
    }
    return best;
  };
  const latestDriverSession = activeDriver
    ? pickLatestRecord(providerSessions, (s) => driversMatch(sessionDriverOf(s), activeDriver))
    : pickLatestRecord(providerSessions, Boolean);
  const latestDriverTurn = activeDriver
    ? pickLatestRecord(providerTurns, (pt) => driversMatch(turnDriverOf(pt), activeDriver))
    : pickLatestRecord(providerTurns, Boolean);
  const latestSessionRunning = ((): boolean => {
    if (!latestDriverSession || !isRunningStatus(String(latestDriverSession.status || ""))) return false;
    if (latestDriverTurn && !isActiveTurnStatus(String(latestDriverTurn.status || ""))) {
      const sMs = recordStampMs(latestDriverSession);
      const tDoneMs = toEpochMs(latestDriverTurn.completedAt ?? latestDriverTurn.completedMs) ?? recordStampMs(latestDriverTurn);
      if (sMs != null && tDoneMs != null && tDoneMs >= sMs) return false;
    }
    return true;
  })();
  const hasActiveDriverTurn = Boolean(activeDriver) && Boolean(latestDriverTurn && isActiveTurnStatus(String(latestDriverTurn.status || "")));
  const hasActiveDriverWork = Boolean(activeDriver) && (latestSessionRunning || hasActiveDriverTurn);
  const resolveRunDriver = (run: Rec): string => {
    const ntr = run?.nativeTurnRef as Rec | undefined;
    let rDrv = String(run?.driver || run?.provider || run?.providerInstanceId || ntr?.driver || "").trim();
    if (!rDrv) {
      const rTurnId = run?.providerTurnId ?? run?.turnId ?? run?.id ?? null;
      if (rTurnId != null && String(rTurnId) !== "") {
        const linked = providerTurns.find((pt) => String(pt?.id ?? pt?.providerTurnId ?? "") === String(rTurnId));
        if (linked) rDrv = turnDriverOf(linked);
      }
    }
    return rDrv;
  };
  const latestRelevantRun = activeDriver
    ? pickLatestRecord(runs, (r) => {
        const d = resolveRunDriver(r);
        return d ? driversMatch(d, activeDriver) : hasActiveDriverWork;
      })
    : pickLatestRecord(runs, Boolean);
  const latestRunRunning = Boolean(latestRelevantRun && isRunningStatus(String(latestRelevantRun.status || "")));
  const CONTENT_EXCLUDE = new Set(["root_turn", "assistant_message", "reasoning", "user_message", "checkpoint", "notification"]);
  const matchTid = (a: string, b: string): boolean => {
    if (!a || !b) return false;
    if (a === b) return true;
    const full = (v: string): string => {
      let cur = String(v || "");
      for (let k = 0; k < 4; k++) {
        try {
          const nxt = decodeURIComponent(cur);
          if (nxt === cur) break;
          cur = nxt;
        } catch {
          break;
        }
      }
      return cur;
    };
    return full(a) === full(b);
  };
  const itemKind = (it: Rec): string => String(it?.kind ?? it?.type ?? "");
  const itemTurnId = (it: Rec): unknown => it?.providerTurnId ?? it?.turnId ?? (it?.providerTurn as Rec | undefined)?.id ?? null;
  const itemStartedMs = (it: Rec): number | null => toEpochMs(it?.startedAt ?? it?.startedMs);
  const itemCompletedMs = (it: Rec): number | null => toEpochMs(it?.completedAt ?? it?.completedMs);
  const weightTextTokens = (raw: unknown): number => {
    if (!raw) return 0;
    const str = typeof raw === "string" ? raw : JSON.stringify(raw);
    let cjk = 0;
    let ascii = 0;
    let other = 0;
    for (let i = 0; i < str.length; i++) {
      const cp = str.charCodeAt(i);
      if (cp >= 0x4e00 && cp <= 0x9fff) cjk++;
      else if (cp <= 0x7f) ascii++;
      else other++;
    }
    return Math.round(cjk * 0.88 + ascii * 0.33 + other * 0.75);
  };
  const sampledAtMs = Number.isFinite(p?.sampledAtMs) ? (p.sampledAtMs as number) : Date.now();
  const threadRunning = latestRunRunning || latestSessionRunning || hasActiveDriverTurn;
  const toolObservedEnd = (it: Rec, turn: Rec | null | undefined): number | null => {
    const completedMs = itemCompletedMs(it);
    if (completedMs != null) return completedMs;
    const status = String(it.status || "").toLowerCase();
    if (status && !["running", "pending", "in_progress", "starting"].includes(status)) return null;
    const turnStatus = String(turn?.status || "");
    if (
      turn &&
      (toEpochMs(turn.completedAt ?? turn.completedMs) != null ||
        ["completed", "cancelled", "canceled", "failed", "error", "interrupted"].includes(turnStatus))
    ) {
      return null;
    }
    const running = turn ? ["running", "pending", "starting", "in_progress"].includes(turnStatus) || threadRunning : threadRunning;
    const s = itemStartedMs(it);
    if (!running || s == null) return null;
    const updated = toEpochMs(it.updatedAt);
    const obsMs = updated != null && updated > s ? Math.max(sampledAtMs, updated) : sampledAtMs;
    return obsMs > s && obsMs - s < 600000 ? obsMs : null;
  };
  const rawItems = (Array.isArray(p.turnItems) && (p.turnItems as Rec[])) || (Array.isArray(p.items) && (p.items as Rec[])) || null;
  // Keep billable turns intact. A rewind changes the current context only.
  const rolledBack = new Set(runs.filter((r) => r?.status === "rolled_back" && r.id != null).map((r) => r.id));
  const attempts = Array.isArray(p.attempts) ? (p.attempts as Rec[]) : [];
  const discarded = new Set(attempts.filter((a) => a?.id != null && rolledBack.has(a.runId)).map((a) => a.id));
  const ownerDriver = threadDriver(owner);
  let latestUsage: ProjectionContextUsage | null = null;
  let contextUpdatedMs: number | null = null;
  let discardedMs: number | null = null;
  let contextCleared = false;
  let siblingPrompt = false;
  for (const turn of providerTurns) {
    if (!turn || (turn.threadId && !matchTid(String(turn.threadId), String(thread?.id || "")))) continue;
    if (activeId && turn.providerThreadId !== activeId) {
      if (turn.providerThreadId && turn.turnTokenUsage) siblingPrompt = true;
      continue;
    }
    const driver = turnDriverOf(turn) || ownerDriver;
    if (activeDriver && (driver ? !driversMatch(driver, activeDriver) : !activeId)) continue;
    const usage = turn.tokenUsage as ProjectionContextUsage | undefined;
    const stamp = contextStamp(usage?.updatedAt);
    if (discarded.has(turn.runAttemptId)) {
      contextCleared = true;
      if (stamp != null) discardedMs = Math.max(discardedMs ?? -Infinity, stamp);
      continue;
    }
    if (usage && stamp != null && stamp >= (contextUpdatedMs ?? -Infinity) && validCount(usage.usedTokens)) {
      latestUsage = usage;
      contextUpdatedMs = stamp;
    }
  }
  if (latestUsage || contextCleared) contextUsage = latestUsage;
  else if (contextUsage) contextUpdatedMs = contextStamp(contextUsage.updatedAt ?? owner?.updatedAt);
  const contextMax = contextUsage?.maxTokens;
  for (const item of rawItems || []) {
    if (item?.type !== "compaction" || item.status !== "completed" || rolledBack.has(item.runId) ||
        discarded.has(item.runAttemptId) || (item.threadId && !matchTid(String(item.threadId), String(thread?.id || ""))) ||
        (activeId && item.providerThreadId && item.providerThreadId !== activeId)) continue;
    const driver = itemDriverOf(item);
    if (driver && activeDriver && !driversMatch(driver, activeDriver)) continue;
    const stamp = contextStamp(item.completedAt ?? item.updatedAt);
    if (stamp == null || stamp <= (contextUpdatedMs ?? -Infinity)) continue;
    contextUpdatedMs = stamp;
    contextUsage = validCount(item.afterTokenCount) ? { usedTokens: item.afterTokenCount, maxTokens: contextMax } : null;
    contextCleared = !contextUsage;
  }
  const nodeItems = rawItems || (Array.isArray(p.nodes) ? (p.nodes as Rec[]) : []);
  const toolIntervals: ToolIntervalEntry[] = [];
  for (const n of nodeItems) {
    if (!n) continue;
    if (n.threadId != null && !matchTid(String(n.threadId), String(thread?.id || ""))) continue;
    const nTurnId = itemTurnId(n);
    if (nTurnId == null || String(nTurnId) === "") continue;
    const itemDriver = itemDriverOf(n);
    if (itemDriver === "__conflicting_driver__") continue;
    if (itemDriver && activeDriver && itemDriver !== activeDriver) continue;
    if (!CONTENT_EXCLUDE.has(itemKind(n))) {
      const owner = providerTurns.find((pt) => String(pt?.id ?? pt?.providerTurnId ?? "") === String(nTurnId));
      if (!owner) continue;
      const ownerDriver = turnDriverOf(owner);
      if (ownerDriver && activeDriver && ownerDriver !== activeDriver) continue;
      if (!ownerDriver && activeDriver && modelSel?.provider) continue;
      if (itemDriver && ownerDriver && itemDriver !== ownerDriver) continue;
      const s = itemStartedMs(n);
      const e = toolObservedEnd(n, owner);
      const ownerId = String(owner?.id ?? owner?.providerTurnId ?? nTurnId);
      if (s != null && e != null && e > s) toolIntervals.push([s, e, ownerId, ownerDriver || itemDriver || null]);
    }
  }
  const turns: ProjectionTurnSummary[] = providerTurns.map((pt) => {
    const ptId = pt?.id ?? pt?.providerTurnId ?? null;
    const turnId = ptId == null ? null : String(ptId);
    const startedMs = toEpochMs(pt?.startedAt ?? pt?.startedMs);
    const resolvedTurnDriver = turnDriverOf(pt);
    const driver = resolvedTurnDriver || (!modelSel?.provider && !modelSel?.instanceId ? activeDriver || null : null);
    const effectiveItemGuardDriver = driver || activeDriver || null;
    let streamDecode: { streamSec: number; visFraction: number | null } | null = null;
    if (turnId) {
      let lastToolEndMs = -Infinity;
      let toolsInTurn = 0;
      let asstCount = 0;
      const assts: Array<{ s: number; e: number; it: Rec }> = [];
      const pTid = String(thread?.id || "");
      for (const it of nodeItems) {
        if (!it) continue;
        if (pTid && it.threadId != null && !matchTid(String(it.threadId), pTid)) continue;
        const itTurnId = itemTurnId(it);
        if (itTurnId == null || String(itTurnId) !== turnId) continue;
        const itDriver = itemDriverOf(it);
        if (itDriver === "__conflicting_driver__") continue;
        if (itDriver && effectiveItemGuardDriver && itDriver !== effectiveItemGuardDriver) continue;
        const k = itemKind(it);
        if (k === "assistant_message") {
          asstCount++;
          const s = itemStartedMs(it);
          const e = itemCompletedMs(it);
          if (s != null && e != null) assts.push({ s, e, it });
        } else if (!CONTENT_EXCLUDE.has(k)) {
          toolsInTurn++;
          const e = toolObservedEnd(it, pt);
          if (e != null && e > lastToolEndMs) lastToolEndMs = e;
        }
      }
      if (assts.length) {
        const floor = lastToolEndMs === -Infinity ? -Infinity : lastToolEndMs - 50;
        const cands = assts.filter((a) => a.s >= floor && a.e > a.s + 180);
        if (cands.length) {
          cands.sort((a, b) => a.e - b.e || a.s - b.s);
          const last = cands[cands.length - 1]!;
          const streamSec = (last.e - last.s) / 1000;
          if (streamSec >= 0.18) {
            let visFraction: number | null = null;
            const turnHasText = assts.some((a) => a.it?.text != null);
            if (turnHasText) {
              const lastWeight = weightTextTokens(last.it?.text);
              let allWeight = 0;
              for (const a of assts) allWeight += weightTextTokens(a.it?.text);
              let toolArgWeight = 0;
              for (const it of nodeItems) {
                if (!it) continue;
                if (pTid && it.threadId != null && !matchTid(String(it.threadId), pTid)) continue;
                const itTurnId = itemTurnId(it);
                if (itTurnId == null || String(itTurnId) !== turnId) continue;
                const itDriver = itemDriverOf(it);
                if (itDriver === "__conflicting_driver__") continue;
                if (itDriver && effectiveItemGuardDriver && itDriver !== effectiveItemGuardDriver) continue;
                if (!CONTENT_EXCLUDE.has(itemKind(it)) && itemKind(it) !== "assistant_message") {
                  toolArgWeight += weightTextTokens(it.input || it.pattern || it.arguments || "") + 18;
                }
              }
              if (toolsInTurn === 0) visFraction = 1;
              else if (allWeight + toolArgWeight > 0) visFraction = lastWeight / (allWeight + toolArgWeight);
            } else if (toolsInTurn === 0 && asstCount === 1) {
              visFraction = 1;
            }
            streamDecode = { streamSec, visFraction };
          }
        }
      }
    }
    let lastItemMs: number | null = null;
    let itemOutput = 0;
    const waits: Array<[number, number]> = [];
    for (const it of nodeItems) {
      if (!it || !turnId || String(itemTurnId(it) ?? "") !== turnId) continue;
      if (it.threadId != null && !matchTid(String(it.threadId), String(thread?.id || ""))) continue;
      const itemDriver = itemDriverOf(it);
      if (itemDriver === "__conflicting_driver__") continue;
      if (itemDriver && effectiveItemGuardDriver && itemDriver !== effectiveItemGuardDriver) continue;
      const itemStart = itemStartedMs(it);
      if (startedMs != null && itemStart != null && itemStart < startedMs) continue;
      const stamps = [itemCompletedMs(it), toEpochMs(it.updatedAt), itemStart].filter((v): v is number => Number.isFinite(v));
      const itUsage = it.usage as Rec | undefined;
      const explicit = Number(it.outputTokens ?? itUsage?.outputTokens ?? it.tokenCount);
      const contentOutput =
        explicit > 0 ? explicit : weightTextTokens(it.text || it.content || it.delta || "") || Math.max(0, Number(it.charCount) || 0) * 0.28;
      if (
        toEpochMs(pt?.completedAt ?? pt?.completedMs) == null &&
        itemCompletedMs(it) == null &&
        (contentOutput > 0 || ["running", "in_progress", "starting"].includes(String(it.status || "")) || itemStart != null)
      ) {
        const observed = toEpochMs(it.updatedAt) ?? sampledAtMs;
        if (itemStart == null || observed >= itemStart) stamps.push(observed);
      }
      if (stamps.length) lastItemMs = Math.max(lastItemMs ?? -Infinity, ...stamps);
      if (itemKind(it) === "assistant_message" || itemKind(it) === "reasoning") {
        itemOutput += contentOutput;
      } else if (!CONTENT_EXCLUDE.has(itemKind(it))) {
        const end = toolObservedEnd(it, pt);
        if (itemStart != null && end != null && end > itemStart) waits.push([itemStart, end]);
      }
    }
    let itemEstimateTps: number | null = null;
    const turnUsage = pt?.turnTokenUsage as ProjectionTurnUsage | null | undefined;
    const output = Number(turnUsage?.outputTokens) > 0 ? Number(turnUsage?.outputTokens) : itemOutput;
    if (startedMs != null && Number.isFinite(startedMs) && lastItemMs != null && lastItemMs > startedMs + 50 && output > 0) {
      let cursor = startedMs;
      let waitMs = 0;
      for (const [start, end] of waits.sort((a, b) => a[0] - b[0])) {
        const left = Math.max(startedMs, cursor, start);
        const right = Math.min(lastItemMs, end);
        if (right > left) waitMs += right - left;
        cursor = Math.max(cursor, right);
      }
      const netSec = (lastItemMs - startedMs - waitMs) / 1000;
      const rate = output / netSec;
      if (netSec > 0.05 && Number.isFinite(rate) && rate > 0 && rate <= 1500) itemEstimateTps = Math.round(rate * 10) / 10;
    }
    const nativeTurnRef = pt?.nativeTurnRef as Rec | undefined;
    return {
      id: turnId,
      providerTurnId: pt?.providerTurnId != null && String(pt.providerTurnId) !== "" ? String(pt.providerTurnId) : null,
      nativeTurnId: nativeTurnRef?.nativeId != null && String(nativeTurnRef.nativeId) !== "" ? String(nativeTurnRef.nativeId) : null,
      status: typeof pt?.status === "string" ? pt.status : null,
      driver,
      startedMs,
      lastItemMs,
      itemEstimateTps,
      itemOutputTokens: itemOutput,
      completedMs: toEpochMs(pt?.completedAt),
      usage: turnUsage || null,
      streamDecode,
    };
  });
  const rawSubagents = Array.isArray(p.subagents) ? (p.subagents as Rec[]) : [];
  const subagentField = (...values: unknown[]): string | undefined =>
    values.find((v): v is string => typeof v === "string" && v.trim() !== "");
  const subagents = rawSubagents.map((s) => {
    const rawSubRunId = s?.runId ?? s?.run_id ?? null;
    const selection = s?.modelSelection as Rec | undefined;
    const childThreadId = s?.childThreadId ?? s?.child_thread_id ?? s?.threadId;
    return {
      childThreadId: typeof childThreadId === "string" ? childThreadId : null,
      driver: subagentField(s?.driver, selection?.driver),
      provider: subagentField(s?.provider, selection?.provider),
      providerInstanceId: subagentField(s?.providerInstanceId, s?.instanceId, selection?.providerInstanceId, selection?.instanceId),
      model: subagentField(s?.model, s?.modelId, s?.selectedModel, selection?.model),
      runId: rawSubRunId != null && String(rawSubRunId).trim() !== "" ? String(rawSubRunId).trim() : null,
      status: typeof s?.status === "string" ? s.status : null,
      startedAt: (s?.startedAt ?? s?.started_at ?? null) as string | number | null,
      completedAt: (s?.completedAt ?? s?.completed_at ?? null) as string | number | null,
    };
  });
  const rawMessages =
    Array.isArray(p.messages) && p.messages.length
      ? (p.messages as Rec[])
      : Array.isArray(thread?.messages)
        ? (thread.messages as Rec[])
        : [];
  const humanMsgs: Array<{ createdMs: number; runId: string | null }> = [];
  for (const m of rawMessages) {
    if (!m || typeof m !== "object") continue;
    const pay = m.payload as Rec | undefined;
    const role = String(m.role ?? pay?.role ?? "").trim().toLowerCase();
    if (role !== "user") continue;
    const createdBy = m.createdBy ?? pay?.createdBy ?? null;
    if (createdBy === "agent") continue;
    const delegatedCompletion = m.delegatedCompletion ?? pay?.delegatedCompletion;
    if (delegatedCompletion != null && delegatedCompletion !== false) continue;
    const hasCreatedBy = createdBy != null && String(createdBy).trim() !== "";
    if (!hasCreatedBy) {
      const rawText = typeof m.text === "string" ? m.text : typeof pay?.text === "string" ? pay.text : typeof m.content === "string" ? m.content : "";
      if (rawText.trimStart().startsWith("Delegated task ")) continue;
    }
    const createdMs = toEpochMs(m.createdAt ?? m.created_at ?? m.timestamp ?? pay?.createdAt ?? pay?.created_at);
    if (createdMs == null || !Number.isFinite(createdMs)) continue;
    const rawRunId = m.runId ?? m.run_id ?? pay?.runId ?? pay?.run_id ?? null;
    const runId = rawRunId != null && String(rawRunId).trim() !== "" ? String(rawRunId).trim() : null;
    humanMsgs.push({ createdMs, runId });
  }
  let taskStartedAtMs: number | null = null;
  let taskRunId: string | null = null;
  if (humanMsgs.length > 0) {
    humanMsgs.sort((a, b) => b.createdMs - a.createdMs);
    const latestHuman = humanMsgs[0]!;
    taskRunId = latestHuman.runId || null;
    if (latestHuman.runId) {
      let earliest = latestHuman.createdMs;
      for (const hm of humanMsgs) {
        if (hm.runId === latestHuman.runId && hm.createdMs < earliest) earliest = hm.createdMs;
      }
      taskStartedAtMs = earliest;
    } else {
      taskStartedAtMs = latestHuman.createdMs;
    }
  }
  let activeSubagentCount = 0;
  for (const s of subagents) {
    const st = typeof s.status === "string" ? s.status.trim().toLowerCase() : "";
    const hasCompleted = s.completedAt != null && String(s.completedAt).trim() !== "";
    if (st !== "running" || hasCompleted) continue;
    if (taskRunId && s.runId && s.runId !== taskRunId) continue;
    if (taskStartedAtMs != null) {
      const sMs = toEpochMs(s.startedAt);
      if (sMs != null && sMs < taskStartedAtMs - 2000) continue;
    }
    activeSubagentCount++;
  }
  const tid = String(thread?.id || "");
  const projectionEnv = stEnvId || thread?.environmentId;
  const uhMatches = Boolean(uhProps && (!tid || String(uhProps.threadId) === tid) &&
    (!projectionEnv || uhProps.environmentId === projectionEnv));
  return {
    sampledAtMs,
    environmentId: String(projectionEnv || (uhMatches && uhProps ? uhProps.environmentId : "") || ""),
    threadId: tid || (uhMatches && uhProps ? String(uhProps.threadId || "") : ""),
    title: String(thread?.title || ""),
    provider: activeDriver,
    model: String(modelSel?.model || ""),
    branch: typeof thread?.branch === "string" ? thread.branch : null,
    repoPath: (uhMatches && uhProps?.gitCwd) || (typeof thread?.worktreePath === "string" ? thread.worktreePath : null),
    isServerThread: uhMatches && uhProps ? Boolean(uhProps.isServerThread) : true,
    isRunning: threadRunning,
    subagentCount: rawSubagents.length,
    subagents,
    activeSubagentCount,
    taskStartedAtMs,
    taskRunId,
    contextUsage,
    contextCleared: (contextCleared || siblingPrompt) && !contextUsage,
    // Even when an older turn survives, stale live data from the rewind must not win.
    contextUpdatedMs: discardedMs == null ? contextUpdatedMs : Math.max(contextUpdatedMs ?? -Infinity, discardedMs),
    toolIntervals,
    turns,
    gitCwd: (uhMatches && uhProps?.gitCwd) || (typeof thread?.worktreePath === "string" ? thread.worktreePath : null),
  };
}

export function readFiberThreadProjection(expectedThreadId?: string, inspect?: (projection: Rec, state: Rec) => void): ProjectionPayload | null {
  const route = (expectedThreadId || "").split(/[?#]/, 1)[0] || "";
  const parts = route.split("/").filter(Boolean);
  const scoped = parts[0] === "_t3_env_";
  if (scoped && parts.length !== 3) return null;
  const environment = __fwd.extractEnvironmentIdFromRouteHint(route);
  if (scoped || environment) {
    try {
      if (!environment || decodeURIComponent(parts[scoped ? 1 : 0] || "") !== environment) return null;
    } catch {
      return null;
    }
  }
  const expected = extractLastThreadIdFromHint(environment && !scoped ? "/_t3_env_/" + parts.join("/") : route);
  if (expected === "__NEW__" || expected === "__ROUTE_invalid__") return null;
  if (expectedThreadId && !expected) return null;
  const fullyDecode = (v: unknown): string => {
    let cur = String(v || "");
    for (let k = 0; k < 4; k++) {
      try {
        const next = decodeURIComponent(cur);
        if (next === cur) break;
        cur = next;
      } catch {
        break;
      }
    }
    return cur;
  };
  const safeDecodeOnce = (v: unknown): string => {
    try {
      return decodeURIComponent(String(v || ""));
    } catch {
      return String(v || "");
    }
  };
  const sameThreadId = (a: unknown, b: unknown): boolean => {
    const x = String(a || "");
    const y = String(b || "");
    if (x === y) return true;
    if (safeDecodeOnce(x) === safeDecodeOnce(y)) return true;
    return fullyDecode(x) === fullyDecode(y);
  };
  const fiberItemsOf = (st: Rec | null | undefined): Rec[] | null => {
    const proj = st?.projection as Rec | undefined;
    if (Array.isArray(st?.turnItems) && st.turnItems.length) return st.turnItems as Rec[];
    if (Array.isArray(proj?.turnItems) && proj.turnItems.length) return proj.turnItems as Rec[];
    if (Array.isArray(st?.items) && st.items.length) return st.items as Rec[];
    return null;
  };
  const withFiberItems = (proj: Rec, items: Rec[] | null): Rec => {
    if (!items) return proj;
    if (proj && (proj.turnItems || proj.items)) return proj;
    const shallow: Rec = {};
    for (const k of Object.keys(proj || {})) shallow[k] = proj[k];
    shallow.turnItems = items;
    return shallow;
  };
  let uhProps: UhPropsSnapshot | null = null;
  let matchedSt: Rec | null = null;
  let matchedItems: Rec[] | null = null;
  let fallbackSt: Rec | null = null;
  let fallbackItems: Rec[] | null = null;
  try {
    const rootEl = __fwd.getHudReactRoot() as Rec | null;
    if (!rootEl) return null;
    const fk = Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
    if (!fk) return null;
    const entry = rootEl[fk] as Rec | undefined;
    const stack: unknown[] = [(entry?.stateNode as Rec | undefined)?.current || entry?.current || entry];
    const seen = new Set<unknown>();
    let visited = 0;
    while (stack.length && visited < 20000) {
      const f = stack.pop() as Rec | null | undefined;
      if (!f || seen.has(f)) continue;
      seen.add(f);
      visited++;
      if (f.sibling) stack.push(f.sibling);
      const mp = f.memoizedProps as Rec | null | undefined;
      if ((mp?.popout as Rec | undefined)?.threadRef || mp?.["data-side-chat-pane"] != null) continue;
      if ((mp?.embedded || typeof mp?.isServerThread === "boolean") &&
          ((environment && mp.environmentId && mp.environmentId !== environment) ||
           (mp.threadId && (expected || mp.embedded) && !sameThreadId(mp.threadId, expected)))) continue;
      try {
        if (mp && typeof mp === "object" && "gitCwd" in mp && "isServerThread" in mp &&
            (!environment || mp.environmentId === environment)) {
          const candTid = String(mp.threadId || "");
          if (!uhProps || (expected && sameThreadId(candTid, expected))) {
            uhProps = {
              environmentId: mp.environmentId,
              threadId: mp.threadId,
              isServerThread: Boolean(mp.isServerThread),
              gitCwd: typeof mp.gitCwd === "string" ? mp.gitCwd : null,
              isGitRepo: Boolean(mp.isGitRepo),
              activeProjectName: typeof mp.activeProjectName === "string" ? mp.activeProjectName : null,
            };
          }
        }
      } catch {
        // ignore
      }
      try {
        let h = f.memoizedState as Rec | null | undefined;
        let d = 0;
        while (h && d < 40) {
          const st = h.memoizedState as Rec | null | undefined;
          const proj = st?.projection as Rec | undefined;
          if (st && typeof st === "object" && proj && Array.isArray(proj.providerTurns)) {
            const pThread = proj.thread as Rec | undefined;
            const pid = String(pThread?.id || "");
            const env = st.environmentId ?? pThread?.environmentId ?? mp?.environmentId;
            const matchesEnv = !environment || (env === environment &&
              (pThread?.environmentId == null || pThread.environmentId === environment) &&
              (mp?.environmentId == null || mp.environmentId === environment));
            if (!expected && !fallbackSt) {
              fallbackSt = st;
              fallbackItems = fiberItemsOf(st);
            }
            if (expected && matchesEnv && sameThreadId(pid, expected) && !matchedSt) {
              matchedSt = st;
              matchedItems = fiberItemsOf(st);
            }
          }
          h = h.next as Rec | null | undefined;
          d++;
        }
      } catch {
        // ignore
      }
      if (matchedSt && uhProps && (!expected || sameThreadId(String(uhProps.threadId || ""), expected))) break;
      if (f.child) stack.push(f.child);
    }
  } catch {
    // ignore
  }

  if (matchedSt) {
    const projection = withFiberItems(matchedSt.projection as Rec, matchedItems);
    // The prompt reader needs the original messages only locally, never on telemetry payloads.
    if (inspect) {
      inspect(projection, matchedSt);
      return null;
    }
    return buildProjectionPayload(projection, environment || matchedSt.environmentId, uhProps);
  }
  if (!expectedThreadId && fallbackSt) {
    return buildProjectionPayload(withFiberItems(fallbackSt.projection as Rec, fallbackItems), fallbackSt.environmentId, uhProps);
  }
  if (uhProps && (!expected || sameThreadId(String(uhProps.threadId || ""), expected))) {
    return {
      environmentId: String(uhProps.environmentId || ""),
      threadId: String(uhProps.threadId || ""),
      title: "",
      provider: "",
      model: "",
      branch: null,
      repoPath: uhProps.gitCwd || null,
      isServerThread: Boolean(uhProps.isServerThread),
      isRunning: false,
      subagentCount: 0,
      contextUsage: null,
      contextCleared: false,
      contextUpdatedMs: null,
      toolIntervals: [],
      turns: [],
      gitCwd: uhProps.gitCwd || null,
    };
  }
  return null;
}

export async function fetchRemoteThreadProjection(environmentId: string, threadId: string): Promise<Rec | null> {
  if (!environmentId || !threadId || threadId === "__NEW__" || threadId.startsWith("__ROUTE_") ||
      typeof window.__t3HudRemoteRpc !== "function") return null;
  try {
    const result = await window.__t3HudRemoteRpc(environmentId, "orchestration.getThreadProjection", { threadId }, 4500);
    const projection = result?.ok ? result.value : null;
    const thread = projection?.thread as Rec | undefined;
    if (!projection || thread?.id !== threadId ||
        (thread.environmentId != null && thread.environmentId !== environmentId) ||
        (projection.environmentId != null && projection.environmentId !== environmentId)) return null;
    return projection;
  } catch {
    return null;
  }
}

export function getHudRemoteProject(
  request: { environmentId?: string; threadId?: string } = {},
): { environmentId: string; threadId: string; projectRoot: string } | null {
  const wantedEnv = typeof request.environmentId === "string" ? request.environmentId : "";
  const wantedThread = typeof request.threadId === "string" ? request.threadId : "";
  if (!wantedEnv || !wantedThread) return null;
  const routeHint = getRouteHint();
  const route = String(routeHint || "").split(/[?#]/, 1)[0] || "";
  const parts = route.split("/").filter(Boolean);
  let envPart: string | null = null;
  const first = parts[0] || "";
  if (first === "_t3_env_" && parts.length === 3) envPart = parts[1] || null;
  else if (parts.length === 2 && __fwd.extractEnvironmentIdFromRouteHint(route)) envPart = first;
  if (!envPart) return null;
  let routeEnv: string;
  try {
    routeEnv = decodeURIComponent(envPart);
  } catch {
    return null;
  }
  const scopedRoute = parts.length === 2 ? "/_t3_env_/" + parts.join("/") : route;
  if (routeEnv !== wantedEnv || extractLastThreadIdFromHint(scopedRoute) !== wantedThread) return null;
  const hasControlChars = (s: string): boolean => {
    for (let i = 0; i < s.length; i++) {
      const code = s.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) return true;
    }
    return false;
  };
  try {
    const rootEl = __fwd.getHudReactRoot() as Rec | null;
    const key = rootEl && Object.keys(rootEl).find((name) => name.startsWith("__reactContainer") || name.startsWith("__reactFiber"));
    let entry = (key && rootEl ? rootEl[key] : null) as Rec | null;
    const ancestors = new Set<unknown>();
    while (entry?.return && !(entry.stateNode as Rec | undefined)?.current && ancestors.size < 400 && !ancestors.has(entry)) {
      ancestors.add(entry);
      entry = entry.return as Rec | null;
    }
    if (entry?.return && !(entry.stateNode as Rec | undefined)?.current) return null;
    const committed = (entry?.stateNode as Rec | undefined)?.current || entry?.current || entry;
    const stack: unknown[] = committed ? [committed] : [];
    const seen = new Set<unknown>();
    while (stack.length && seen.size < 20000) {
      const fiber = stack.pop() as Rec | null | undefined;
      if (!fiber || seen.has(fiber)) continue;
      seen.add(fiber);
      const props = fiber.memoizedProps as Rec | undefined;
      if (fiber.sibling) stack.push(fiber.sibling);
      if ((props?.popout as Rec | undefined)?.threadRef || props?.["data-side-chat-pane"] != null) continue;
      if ((props?.embedded || typeof props?.isServerThread === "boolean") &&
          ((props.environmentId && props.environmentId !== wantedEnv) || (props.threadId && props.threadId !== wantedThread))) continue;
      const cwd = props?.gitCwd;
      const absolute = typeof cwd === "string" && (cwd.startsWith("/") || /^[A-Za-z]:[\\/]/.test(cwd));
      const safe = absolute && !hasControlChars(cwd) && !cwd.split(/[\\/]+/).includes("..");
      if (props?.isServerThread === true && props.environmentId === wantedEnv && props.threadId === wantedThread && safe) {
        if (getRouteHint() !== routeHint) return null;
        return { environmentId: wantedEnv, threadId: wantedThread, projectRoot: cwd };
      }
      if (fiber.child) stack.push(fiber.child);
    }
  } catch {
    // ignore
  }
  return null;
}

if (typeof window !== "undefined") window.__t3HudRemoteProject = getHudRemoteProject;
