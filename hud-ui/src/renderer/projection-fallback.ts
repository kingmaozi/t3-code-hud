import type {
  HudFallbackModelRateRule,
  ProjectionPayload,
  ProjectionSubagentSummary,
  ProjectionTurnSummary,
  StatsSnapshot,
} from "./types";

export interface ModelRateTuple {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

export function fallbackModelRate(model: string | null | undefined): ModelRateTuple {
  const DEFAULT_RATE: ModelRateTuple = { input: 5.4 / 1e6, output: 27 / 1e6, cacheRead: 0.54 / 1e6, cacheWrite: 5.4 / 1e6 };
  const raw = typeof model === "string" ? model.trim().toLowerCase() : "";
  const bracket = raw.indexOf("[");
  const m = (bracket !== -1 ? raw.slice(0, bracket) : raw).trim();
  const slash = m.lastIndexOf("/");
  const bare = slash !== -1 ? m.slice(slash + 1) : m;
  const validNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0;
  const toSafeRate = (r: HudFallbackModelRateRule | null | undefined): ModelRateTuple | null =>
    r && validNum(r.input) && validNum(r.output) && validNum(r.cacheRead) && validNum(r.cacheWrite)
      ? { input: r.input, output: r.output, cacheRead: r.cacheRead, cacheWrite: r.cacheWrite }
      : null;
  const rules: HudFallbackModelRateRule[] | null =
    typeof window !== "undefined" && Array.isArray(window.__t3HudFallbackModelRateRules)
      ? window.__t3HudFallbackModelRateRules
      : typeof globalThis !== "undefined" && Array.isArray(globalThis.__t3HudFallbackModelRateRules)
        ? globalThis.__t3HudFallbackModelRateRules
        : null;
  if (rules && rules.length) {
    if (m) {
      for (const rule of rules) {
        if (!rule || typeof rule !== "object") continue;
        const exactHit = Array.isArray(rule.exact) && rule.exact.some((k) => typeof k === "string" && k && (m === k || bare === k));
        const patternHit = Array.isArray(rule.patterns) && rule.patterns.some((p) => typeof p === "string" && p && m.includes(p));
        if (exactHit || patternHit) {
          const safe = toSafeRate(rule);
          if (safe) return safe;
        }
      }
    }
    return { ...DEFAULT_RATE };
  }
  if (m === "local" || bare === "local" || m.includes("mlx-vector-only") || m.includes("local/")) {
    return { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
  }
  if (m.includes("muse-ember")) return { input: 0.1 / 1e6, output: 0.5 / 1e6, cacheRead: 0.004 / 1e6, cacheWrite: 0.1 / 1e6 };
  if (m.includes("muse-wonder")) return { ...DEFAULT_RATE };
  if (m.includes("deepseek-v4.1-flash") || m.includes("deepseek-flash")) return { input: 0.15 / 1e6, output: 0.6 / 1e6, cacheRead: 0.015 / 1e6, cacheWrite: 0.15 / 1e6 };
  if (m.includes("gpt-6.1-terra")) return { input: 1.0 / 1e6, output: 5.0 / 1e6, cacheRead: 0.05 / 1e6, cacheWrite: 1.0 / 1e6 };
  if (m === "sol" || bare === "sol" || m.includes("gemini-4-neon") || m.includes("gpt-6.2-sol") || m.includes("gpt-6.1-sol") || m.includes("gpt-6") || m.includes("carbon") || m.includes("argon")) {
    return { input: 2.0 / 1e6, output: 10.0 / 1e6, cacheRead: 0.1 / 1e6, cacheWrite: 2.0 / 1e6 };
  }
  if (m.includes("hydrogen")) return { input: 1.5 / 1e6, output: 7.5 / 1e6, cacheRead: 0.075 / 1e6, cacheWrite: 1.5 / 1e6 };
  if (m.includes("opus")) return { input: 5.0 / 1e6, output: 25.0 / 1e6, cacheRead: 0.5 / 1e6, cacheWrite: 6.25 / 1e6 };
  if (m.includes("sonnet")) return { input: 3.0 / 1e6, output: 15.0 / 1e6, cacheRead: 0.3 / 1e6, cacheWrite: 3.75 / 1e6 };
  if (m.includes("haiku")) return { input: 0.8 / 1e6, output: 4.0 / 1e6, cacheRead: 0.08 / 1e6, cacheWrite: 1.0 / 1e6 };
  if (m === "pi" || bare === "pi" || m.includes("magpie")) return { input: 0.8 / 1e6, output: 4.0 / 1e6, cacheRead: 0.08 / 1e6, cacheWrite: 0.8 / 1e6 };
  return { ...DEFAULT_RATE };
}

export function buildLocalProjectionFallback(remotePayload: ProjectionPayload | null | undefined): StatsSnapshot {
  const payload = remotePayload && typeof remotePayload === "object" ? remotePayload : null;
  if (!payload) return { ok: false, error: "Invalid remote payload" };
  const turns = Array.isArray(payload.turns) ? payload.turns : [];
  const rawToolIntervals = Array.isArray(payload.toolIntervals) ? payload.toolIntervals : [];
  const firstTurn = turns[0];
  const isLegacySingleFixture =
    payload.sampledAtMs == null &&
    turns.length === 1 &&
    Boolean(firstTurn && typeof firstTurn === "object") &&
    !("id" in firstTurn!) &&
    !("providerTurnId" in firstTurn!) &&
    !("nativeTurnId" in firstTurn!);
  const subtractWait = (startMs: number, endMs: number, turnId: string | null, turnDriver: string | null): number => {
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs <= startMs) return 0;
    const hasTid = turnId != null && String(turnId) !== "";
    const allowLegacySingle = !hasTid && isLegacySingleFixture && turnDriver && turnDriver !== "unknown" && (!payload.provider || String(turnDriver) === String(payload.provider));
    if (!hasTid && !allowLegacySingle) return Math.max(0, endMs - startMs) / 1000;
    const intervals: Array<[number, number]> = [];
    for (const iv of rawToolIntervals) {
      if (!Array.isArray(iv) || !Number.isFinite(iv[0]) || !Number.isFinite(iv[1]) || iv[1] <= iv[0]) continue;
      if (hasTid) {
        if (iv.length < 3 || iv[2] == null || String(iv[2]) === "") continue;
        if (String(iv[2]) !== String(turnId)) continue;
        if (iv.length >= 4 && iv[3] != null && String(iv[3]) !== "") {
          if (turnDriver && turnDriver !== "unknown" && String(iv[3]) !== String(turnDriver)) continue;
        }
      } else if (iv.length !== 2) {
        continue;
      }
      intervals.push([iv[0], iv[1]]);
    }
    intervals.sort((a, b) => a[0] - b[0]);
    const merged: Array<[number, number]> = [];
    for (const [s, e] of intervals) {
      const last = merged[merged.length - 1];
      if (last && s <= last[1]) {
        if (e > last[1]) last[1] = e;
      } else {
        merged.push([s, e]);
      }
    }
    let waitMs = 0;
    for (const [s, e] of merged) {
      const os = Math.max(startMs, s);
      const oe = Math.min(endMs, e);
      if (oe > os) waitMs += oe - os;
    }
    return Math.max(0, endMs - startMs - waitMs) / 1000;
  };
  let sumUncached = 0;
  let sumCached = 0;
  let sumCacheWrite = 0;
  let sumOutput = 0;
  let sumReasoning = 0;
  let sumUsd = 0;
  let sumSavedUsd = 0;
  let pricedTurns = 0;
  let netOutSum = 0;
  let netSecSum = 0;
  let wallOutSum = 0;
  let wallSecSum = 0;
  let lastTurnTps: number | null = null;
  let lastTurnNetSec: number | null = null;
  let decodeTokSum = 0;
  let decodeSecSum = 0;
  let lastTurnDecodeTps: number | null = null;
  let lastStreamSec: number | null = null;
  let lastPromptTotal: number | null = null;
  let turnCacheRate: number | null = null;
  let lastTurnDriver: string | null = null;
  let lastTurnModel: string | null = null;
  const byModel: Record<string, { tok: number; sec: number }> = {};
  const decodeByModel: Record<string, { tok: number; sec: number }> = {};
  const resolveLocalTurnDriver = (t: ProjectionTurnSummary): string => {
    if (t && Object.prototype.hasOwnProperty.call(t, "driver")) {
      return t.driver ? String(t.driver) : "unknown";
    }
    return payload.provider || "unknown";
  };
  for (const t of turns) {
    const u = t?.usage;
    turnCacheRate = null;
    lastTurnTps = null;
    lastTurnNetSec = null;
    lastTurnDecodeTps = null;
    lastStreamSec = null;
    lastTurnDriver = resolveLocalTurnDriver(t);
    lastTurnModel = u?.models?.[0] || t?.model || payload.model || null;
    if (!u || typeof u.inputTokens !== "number" || u.usageStatus === "unavailable") {
      continue;
    }
    lastTurnTps = null;
    lastTurnNetSec = null;
    lastTurnDecodeTps = null;
    lastStreamSec = null;
    const driver = resolveLocalTurnDriver(t);
    let inp = Math.max(0, u.inputTokens || 0);
    const cr = Math.max(0, u.cachedInputTokens || 0);
    const cw = Math.max(0, u.cacheCreationTokens || 0);
    if (driver === "antigravity" && inp >= cr * 2) inp = inp - cr;
    if (inp > 0 && Number.isFinite(u.cachedInputTokens)) turnCacheRate = Math.min(inp, cr) / inp;
    const unc = Math.max(0, inp - cr - cw);
    const out = Math.max(0, u.outputTokens || 0);
    const reas = Math.min(out, Math.max(0, u.reasoningTokens || 0));
    const turnModel = (Array.isArray(u.models) && u.models[0]) || payload.model || null;
    const r = fallbackModelRate(turnModel || driver);
    sumUsd += unc * r.input + cr * r.cacheRead + cw * r.cacheWrite + out * r.output;
    sumSavedUsd += cr * Math.max(0, r.input - r.cacheRead);
    sumUncached += unc;
    sumCached += cr;
    sumCacheWrite += cw;
    sumOutput += out;
    sumReasoning += reas;
    pricedTurns++;
    lastPromptTotal = inp + out;
    lastTurnDriver = driver;
    lastTurnModel = turnModel;
    if (t.startedMs != null && t.completedMs != null && Number.isFinite(t.startedMs) && Number.isFinite(t.completedMs) && t.completedMs > t.startedMs && out > 0) {
      wallOutSum += out;
      wallSecSum += (t.completedMs - t.startedMs) / 1000;
    }
    const visOut = Math.max(0, out - reas);
    const sd = t?.streamDecode;
    if (sd && Number.isFinite(sd.streamSec) && sd.streamSec >= 0.18 && sd.visFraction != null && Number.isFinite(sd.visFraction) && sd.visFraction > 0) {
      const streamTok = Math.round(visOut * Math.min(1, sd.visFraction));
      if (streamTok >= 12 && streamTok / sd.streamSec < 900) {
        decodeTokSum += streamTok;
        decodeSecSum += sd.streamSec;
        lastTurnDecodeTps = streamTok / sd.streamSec;
        lastStreamSec = sd.streamSec;
        if (turnModel) {
          const cur = (decodeByModel[turnModel] ||= { tok: 0, sec: 0 });
          cur.tok += streamTok;
          cur.sec += sd.streamSec;
        }
      }
    }
    if (t.startedMs != null && t.completedMs != null && Number.isFinite(t.startedMs) && Number.isFinite(t.completedMs) && t.completedMs > t.startedMs + 50 && out >= 15) {
      const netSec = subtractWait(t.startedMs, t.completedMs, t.id ?? t.providerTurnId ?? null, driver);
      if (netSec > 0.05) {
        netOutSum += out;
        netSecSum += netSec;
        lastTurnTps = out / netSec;
        lastTurnNetSec = netSec;
        if (turnModel) {
          const cur = (byModel[turnModel] ||= { tok: 0, sec: 0 });
          cur.tok += out;
          cur.sec += netSec;
        }
      }
    }
  }
  let promptTotal = sumUncached + sumCached + sumCacheWrite;
  let uncachedOut = sumUncached;
  let outputOut = sumOutput;
  let totalUsd = sumUsd;
  let totalSavedUsd = sumSavedUsd;
  let estimated = false;
  const sessionCacheRate = promptTotal > 0 ? sumCached / promptTotal : null;
  const providerSwitched = Boolean(payload.provider && lastTurnDriver && payload.provider !== lastTurnDriver);
  const effDriver = providerSwitched ? payload.provider : lastTurnDriver || payload.provider || "unknown";
  const effModel = providerSwitched ? payload.model || null : lastTurnModel || payload.model || null;
  const effectiveLastPrompt = providerSwitched ? null : lastPromptTotal;
  const effectiveTurnCacheRate = providerSwitched ? null : turnCacheRate;
  let contextUsed = payload.contextUsage?.usedTokens ?? (payload.contextCleared ? null : effectiveLastPrompt);
  if (effDriver === "antigravity" && payload.contextUsage && payload.contextUsage.usedTokens > 0) {
    const agyCacheRatio = effectiveTurnCacheRate ?? sessionCacheRate ?? 0;
    const deduped =
      agyCacheRatio > 0.01
        ? Math.round(payload.contextUsage.usedTokens / (1 + Math.min(1, agyCacheRatio)))
        : payload.contextUsage.usedTokens;
    contextUsed = deduped;
    if (!payload.isRunning && effectiveLastPrompt != null && deduped > effectiveLastPrompt * 2.5) {
      contextUsed = effectiveLastPrompt;
    }
  }
  let contextMax =
    payload.contextUsage?.maxTokens != null && Number.isFinite(payload.contextUsage.maxTokens) && payload.contextUsage.maxTokens > 0
      ? payload.contextUsage.maxTokens
      : null;
  let contextMaxSource: string | null = contextMax != null ? "reported" : null;
  if (contextMax == null && effDriver === "antigravity") {
    contextMax = /opus|sonnet|haiku|claude/i.test(String(effModel || "")) ? 1000000 : 1048576;
    contextMaxSource = "estimated";
  }
  if (contextMax == null && effDriver === "muse") {
    contextMax = 1007997;
    contextMaxSource = "estimated";
  }
  if (contextMax == null && effDriver === "acpRegistry_devin" && /swe-2/i.test(String(effModel || ""))) {
    contextMax = 262000;
    contextMaxSource = "estimated";
  }
  if (pricedTurns === 0 && contextUsed != null && Number.isFinite(contextUsed) && contextUsed > 0) {
    promptTotal = contextUsed;
    uncachedOut = contextUsed;
    outputOut = 0;
    const lr = fallbackModelRate(effModel || effDriver);
    totalUsd = contextUsed * lr.input;
    totalSavedUsd = 0;
    estimated = true;
  }
  const hasDecode = decodeSecSum > 0;
  const tokPerSec = hasDecode ? decodeTokSum / decodeSecSum : netSecSum > 0.2 ? netOutSum / netSecSum : null;
  const e2eTokPerSec = wallSecSum > 0.2 && wallOutSum > 0 ? wallOutSum / wallSecSum : tokPerSec;
  const byModelSpeed = Object.fromEntries(
    Object.entries(hasDecode ? decodeByModel : byModel)
      .filter(([, v]) => v.sec > 0.1)
      .map(([k, v]) => [k, Math.round((v.tok / v.sec) * 10) / 10]),
  );
  const lastDecodeTps = providerSwitched ? null : lastTurnDecodeTps ?? lastTurnTps;
  const lastDurationSec = providerSwitched ? null : lastStreamSec ?? lastTurnNetSec;
  const isLocalTurnActive = (last: ProjectionTurnSummary | null, selectedProvider: string | null): boolean => {
    if (!last) return false;
    const s = String(last.status || "").toLowerCase();
    if (s === "completed" || s === "interrupted" || s === "failed" || s === "error" || s === "cancelled" || s === "canceled") return false;
    if (s === "running" || s === "pending" || s === "starting" || s === "in_progress") {
      const d = last.driver || null;
      if (d != null && selectedProvider != null && String(d) !== String(selectedProvider)) return false;
      return true;
    }
    const completedMs = last.completedMs ?? last.completedAt ?? null;
    const startedMs = last.startedMs ?? last.startedAt ?? null;
    if (completedMs != null && startedMs != null && Number(completedMs) > Number(startedMs)) return false;
    if (completedMs != null && startedMs == null) return false;
    return false;
  };
  const localLatest = turns[turns.length - 1] || null;
  const localSelectedProvider = payload.provider || effDriver;
  const localActive = isLocalTurnActive(localLatest, localSelectedProvider);
  const localRunningWithoutActive = Boolean(payload.isRunning && !localActive);
  const localActiveTurnIds =
    Boolean(payload.isRunning) && !localRunningWithoutActive && localActive && localLatest
      ? Array.from(
          new Set(
            [localLatest.id, localLatest.providerTurnId, localLatest.nativeTurnId]
              .filter((v): v is string => v != null && String(v) !== "")
              .map(String),
          ),
        )
      : [];
  const localEstimateTps = ((): number | null => {
    if (!payload.isRunning || turns.length === 0) return null;
    if (localRunningWithoutActive || providerSwitched) return null;
    const last = turns[turns.length - 1];
    const drv = last?.driver || payload.provider || null;
    if (drv && drv !== effDriver) return null;
    const direct = [lastTurnDecodeTps, last?.itemEstimateTps].find(
      (rate): rate is number => typeof rate === "number" && Number.isFinite(rate) && rate > 0 && rate <= 1500,
    );
    if (direct != null) return Math.round(direct * 10) / 10;
    const out = Number(last?.usage?.outputTokens ?? last?.itemOutputTokens);
    if (!Number.isFinite(out) || out <= 0) return null;
    const sMs = last?.startedMs;
    const eMs = last?.completedMs ?? last?.lastItemMs ?? payload.sampledAtMs ?? Date.now();
    if (sMs == null || eMs == null || !Number.isFinite(sMs) || !Number.isFinite(eMs) || eMs <= sMs + 50) return null;
    const net = subtractWait(sMs, eMs, last?.id ?? last?.providerTurnId ?? null, drv || effDriver);
    if (!(net > 0.05)) return null;
    const raw = out / net;
    return Number.isFinite(raw) && raw > 0 && raw <= 1500 ? Math.round(raw * 10) / 10 : null;
  })();
  const rawSubs: ProjectionSubagentSummary[] = Array.isArray(payload.subagents) ? payload.subagents : [];
  const validChildId = (id: unknown): id is string => {
    if (typeof id !== "string" || !id || id !== id.trim() || id === "." || id === ".." || id === payload.threadId) return false;
    for (let i = 0; i < id.length; i++) {
      const code = id.charCodeAt(i);
      if (code < 32 || code === 127 || code === 0xfffd) return false;
    }
    return true;
  };
  const descendantChildThreadIds = [...new Set(rawSubs.map(s => s?.childThreadId).filter(validChildId))];
  const localTaskRuntime = (() => {
    const mainRunning = Boolean(payload.isRunning);
    const parseTs = (v: unknown): number | null => {
      if (v == null || v === "") return null;
      if (typeof v === "number") return Number.isFinite(v) ? v : null;
      const ms = Date.parse(String(v));
      return Number.isFinite(ms) ? ms : null;
    };
    const rawTaskRunId = payload.taskRunId ?? null;
    const taskRunId = rawTaskRunId != null && String(rawTaskRunId).trim() !== "" ? String(rawTaskRunId).trim() : null;
    let startedAtMs = parseTs(payload.taskStartedAtMs);
    if (startedAtMs == null) {
      for (const t of turns) {
        const sMs = parseTs(t?.startedMs ?? t?.startedAt);
        if (sMs != null && (startedAtMs == null || sMs > startedAtMs)) startedAtMs = sMs;
      }
    }
    const isSubInTask = (sub: ProjectionSubagentSummary): boolean => {
      const rawSubRunId = sub?.runId ?? sub?.run_id ?? null;
      const subRunId = rawSubRunId != null && String(rawSubRunId).trim() !== "" ? String(rawSubRunId).trim() : null;
      if (taskRunId && subRunId && subRunId !== taskRunId) return false;
      if (startedAtMs != null) {
        const sMs = parseTs(sub?.started_at ?? sub?.startedAt);
        if (sMs != null && sMs < startedAtMs - 2000) return false;
      }
      return true;
    };
    let activeSubagentCount = 0;
    for (const sub of rawSubs) {
      if (!sub || !isSubInTask(sub)) continue;
      const st = typeof sub.status === "string" ? sub.status.trim().toLowerCase() : "";
      const doneRaw = sub.completed_at ?? sub.completedAt ?? null;
      const hasCompleted = doneRaw != null && String(doneRaw).trim() !== "";
      if (st === "running" && !hasCompleted) activeSubagentCount++;
    }
    if (rawSubs.length === 0 && Number.isFinite(Number(payload.activeSubagentCount))) {
      activeSubagentCount = Math.max(0, Math.floor(Number(payload.activeSubagentCount)));
    }
    const isRunning = Boolean(mainRunning || activeSubagentCount > 0);
    let completedAtMs: number | null = null;
    if (!isRunning && startedAtMs != null) {
      const threshold = startedAtMs - 2000;
      let maxCompleted: number | null = null;
      for (const t of turns) {
        const sMs = parseTs(t?.startedMs ?? t?.startedAt);
        const cMs = parseTs(t?.completedMs ?? t?.completedAt);
        if (sMs != null && sMs >= threshold && cMs != null && cMs >= startedAtMs) {
          if (maxCompleted == null || cMs > maxCompleted) maxCompleted = cMs;
        }
      }
      for (const sub of rawSubs) {
        if (!sub || !isSubInTask(sub)) continue;
        const sMs = parseTs(sub.started_at ?? sub.startedAt);
        const cMs = parseTs(sub.completed_at ?? sub.completedAt);
        if (sMs != null && sMs >= threshold && cMs != null && cMs >= startedAtMs) {
          if (maxCompleted == null || cMs > maxCompleted) maxCompleted = cMs;
        }
      }
      completedAtMs = maxCompleted;
    }
    const nowMs = payload.sampledAtMs != null && Number.isFinite(payload.sampledAtMs) ? payload.sampledAtMs : Date.now();
    let elapsedMs: number | null = null;
    if (startedAtMs != null) {
      if (isRunning) elapsedMs = Math.max(0, nowMs - startedAtMs);
      else if (completedAtMs != null) elapsedMs = Math.max(0, completedAtMs - startedAtMs);
    }
    return { isRunning, mainRunning, activeSubagentCount, startedAtMs, completedAtMs, elapsedMs };
  })();
  return {
    ok: true,
    telemetrySource: "remote-projection",
    environmentId: payload.environmentId,
    subagents: rawSubs,
    descendantChildThreadIds,
    isRemote: true,
    threadId: String(payload.threadId || ""),
    projectId: null,
    title: String(payload.title || ""),
    provider: effDriver,
    model: effModel,
    projectTitle: payload.projectTitle || null,
    repoPath: payload.repoPath || null,
    branch: payload.branch || null,
    isRunning: Boolean(payload.isRunning),
    taskRuntime: localTaskRuntime,
    activeTurnIds: localActiveTurnIds,
    turnCount: turns.length,
    stepCount: pricedTurns,
    speed: {
      tokPerSec: tokPerSec != null ? Math.round(tokPerSec * 10) / 10 : null,
      byModel: byModelSpeed,
      lastDecodeTps: localRunningWithoutActive ? null : lastDecodeTps != null ? Math.round(lastDecodeTps * 10) / 10 : null,
      currentTurnEstimateTps: localEstimateTps,
      e2eTokPerSec: e2eTokPerSec != null ? Math.round(e2eTokPerSec * 10) / 10 : null,
      durationSec: localRunningWithoutActive ? null : lastDurationSec != null ? Math.round(lastDurationSec * 10) / 10 : null,
    },
    tokens: {
      input: promptTotal,
      uncached: uncachedOut,
      uncachedInput: uncachedOut,
      cached: sumCached,
      cachedInput: sumCached,
      cacheRead: sumCached,
      cacheWrite: sumCacheWrite,
      cacheWriteInput: sumCacheWrite,
      output: outputOut,
      reasoning: sumReasoning,
      mainTotal: promptTotal + outputOut,
      subagentTokens: 0,
      total: promptTotal + outputOut,
      contextUsed: contextUsed ?? null,
      contextCleared: payload.contextCleared,
      contextUpdatedMs: payload.contextUpdatedMs,
      contextMax: contextMax ?? null,
      contextMaxSource,
    },
    cache: {
      cachedTokens: sumCached,
      mainCachedTokens: sumCached,
      withSubagentsCachedTokens: sumCached,
      cacheWriteTokens: sumCacheWrite,
      sessionRate: sessionCacheRate,
      mainSessionRate: sessionCacheRate,
      withSubagentsSessionRate: sessionCacheRate,
      turnRate: localRunningWithoutActive ? null : effectiveTurnCacheRate,
      lastTurnRate: localRunningWithoutActive ? null : effectiveTurnCacheRate,
      lastCallRate: null,
      displayRate: effectiveTurnCacheRate ?? sessionCacheRate,
      savedUsd: totalSavedUsd,
    },
    cost: {
      sessionUsd: totalUsd,
      subagentUsd: 0,
      withSubagentsUsd: totalUsd,
      subagentCount: Math.max(0, Number(payload.subagentCount) || 0),
      estimated,
    },
  };
}
