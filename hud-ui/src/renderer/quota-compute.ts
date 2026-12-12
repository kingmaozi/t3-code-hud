import { formatResetShort, readLiveT3State } from "./context-live";
import { agyManualState, externalQuotaProviders, hudLocalQuotaEnvironmentId } from "./dom-shell";
import { escapeHtml, formatCompactTokens, formatWanTokens, hudLang } from "./i18n-format";
import { getValidRemoteExternalQuotas } from "./quota-external";
import { toEpochMs } from "./router-hint";
import type {
  ComputedQuotaAndContext,
  LiveUsageState,
  QuotaRingProviderItem,
  QuotaWindowItem,
  RendererQuotaWindow,
  RendererSingleProviderQuota,
  StatsSnapshot,
} from "./types";

export const quotaBurnSamples = new Map<string, Array<{ ts: number; usedPercent: number }>>();
export const QUOTA_BURN_WINDOW_MS = 60 * 60 * 1000;
export const QUOTA_BURN_MIN_SPAN_MS = 5 * 60 * 1000;

export function recordQuotaBurnEstimate(
  sampleKey: string,
  usedPercent: number,
  nowMs = Date.now(),
): { burnShort: string | null; justReset: boolean } {
  if (!sampleKey || typeof usedPercent !== "number" || !Number.isFinite(usedPercent)) return { burnShort: null, justReset: false };
  const clamped = Math.max(0, Math.min(100, usedPercent));
  let list = quotaBurnSamples.get(sampleKey);
  if (!Array.isArray(list)) {
    list = [];
    quotaBurnSamples.set(sampleKey, list);
  }
  const prev = list.length ? list[list.length - 1] : null;
  let justReset = false;
  if (prev && prev.usedPercent - clamped >= 40) {
    justReset = true;
    list.length = 0;
  }
  if (!prev || nowMs - prev.ts >= 30_000 || Math.abs(clamped - prev.usedPercent) >= 0.5) {
    list.push({ ts: nowMs, usedPercent: clamped });
  }
  const cutoff = nowMs - QUOTA_BURN_WINDOW_MS;
  while (list.length > 1 && list[0]!.ts < cutoff) list.shift();
  if (list.length > 24) list.splice(0, list.length - 24);
  if (list.length < 2) return { burnShort: null, justReset };
  const first = list[0]!;
  const last = list[list.length - 1]!;
  const spanMs = last.ts - first.ts;
  const deltaUsed = last.usedPercent - first.usedPercent;
  if (spanMs < QUOTA_BURN_MIN_SPAN_MS || deltaUsed < 0.5) return { burnShort: null, justReset };
  const remaining = Math.max(0, 100 - clamped);
  if (remaining <= 0) return { burnShort: "0m", justReset };
  const ratePerHour = deltaUsed / (spanMs / 3_600_000);
  if (!Number.isFinite(ratePerHour) || ratePerHour <= 0) return { burnShort: null, justReset };
  const hoursLeft = remaining / ratePerHour;
  let burnShort: string | null = null;
  if (hoursLeft < 0.25) burnShort = "<15m";
  else if (hoursLeft < 1) burnShort = `~${Math.max(15, Math.round(hoursLeft * 60))}m`;
  else if (hoursLeft < 48) burnShort = `~${hoursLeft.toFixed(1)}h`;
  else if (hoursLeft < 24 * 14) burnShort = `~${(hoursLeft / 24).toFixed(1)}d`;
  return { burnShort, justReset };
}

export function selectHudFiveHourWindow<T extends { id?: string; kind?: string; label?: string; windowDurationMins?: number | null }>(
  windows: T[],
): T | null {
  return (
    windows.find((w) => {
      if (w.windowDurationMins != null) return w.windowDurationMins === 300;
      return /(?:^|[^\d])(?:5\s*[-_ ]?\s*(?:h|hours?|小时)|five\s*[-_ ]?\s*hours?)(?:$|[^a-z])/i.test(`${w.kind || ""} ${w.id || ""} ${w.label || ""}`);
    }) || null
  );
}

interface MergedProviderBucket {
  provider?: RendererSingleProviderQuota;
  checkedAt: number;
  windows: Map<string, { window: RendererQuotaWindow; checkedAt: number }>;
}

export function mergeUsageLimitProviders(
  providers: RendererSingleProviderQuota[],
  sources: unknown[],
  externalProviders: RendererSingleProviderQuota[] = [],
): RendererSingleProviderQuota[] {
  const providerKey = (provider: Partial<RendererSingleProviderQuota> | null | undefined): string =>
    String(provider?.instanceId || provider?.providerInstanceId || provider?.driver || "").toLowerCase();
  const driverKey = (provider: { driver?: unknown } | null | undefined): string => String(provider?.driver || "").toLowerCase();
  const timestamp = (value: unknown): number | null => (value == null ? null : toEpochMs(value));
  const agyPool = (text: string): string => (/claude|gpt|3p/i.test(text) ? "Claude" : /gemini/i.test(text) ? "Gemini" : "");
  const windowKey = (win: RendererQuotaWindow, pool: string): string => {
    const duration = win.windowDurationMins;
    let id = String(win.id || win.label || win.kind || "").trim().toLowerCase();
    if (pool) id = id.replace(/^(?:gemini|gem|claude|gpt|3p)[\s_-]+/, "");
    id = id.replace(/[\s_-]+/g, "");
    if (/^(?:wk|week|weekly)$/.test(id)) id = "weekly";
    if (/^(?:5h|5hour|fivehour)$/.test(id) || (id === "session" && duration === 300)) id = "5h";
    const standardDuration = id === "5h" ? 300 : id === "weekly" || win.kind === "weekly" ? 10080 : null;
    return JSON.stringify([pool, id, duration === standardDuration ? null : (duration ?? null)]);
  };
  const byInstance = new Map<string, MergedProviderBucket>();
  const add = (provider: RendererSingleProviderQuota, accountPool = ""): void => {
    const key = providerKey(provider);
    if (!key) return;
    const windows = Array.isArray(provider.usageLimits?.windows)
      ? provider.usageLimits.windows.filter((win) => Number.isFinite(win?.usedPercent) && win.usedPercent >= 0 && win.usedPercent <= 100)
      : [];
    const checkedAt = timestamp(provider.usageLimits?.checkedAt ?? provider.checkedAt) ?? 0;
    const entry: MergedProviderBucket = byInstance.get(key) || { checkedAt: 0, windows: new Map() };
    if (!entry.provider || (windows.length && (!entry.windows.size || checkedAt > entry.checkedAt))) {
      const instanceId = provider.instanceId || provider.providerInstanceId || entry.provider?.instanceId || provider.driver;
      entry.provider = { ...entry.provider, ...provider, instanceId };
      entry.checkedAt = checkedAt;
    }
    byInstance.set(key, entry);

    const isAgy = driverKey(entry.provider) === "antigravity";
    for (const win of windows) {
      const windowPool = isAgy ? agyPool(`${win.id || ""} ${win.label || ""}`) : "";
      const pool = windowPool || accountPool;
      const id = windowKey(win, pool || (isAgy ? "Gemini" : ""));
      const previous = entry.windows.get(id);
      const sampleTime = timestamp(win.checkedAt) ?? checkedAt;
      if (previous && sampleTime <= previous.checkedAt) continue;

      let sample = win;
      if (!windowPool && accountPool) {
        sample = { ...sample, label: `${accountPool} · ${win.label || win.id || win.kind || "Quota"}` };
      }
      const priorDuration = previous?.window.windowDurationMins;
      if (sample.windowDurationMins == null && priorDuration != null) {
        sample = { ...sample, windowDurationMins: priorDuration };
      }
      entry.windows.set(id, { window: sample, checkedAt: sampleTime });
    }
  };
  for (const provider of providers) add(provider);
  const addAccount = (account: Record<string, unknown>, usageLimits: { windows?: RendererQuotaWindow[]; checkedAt?: unknown } | undefined, source: Record<string, unknown>): void => {
    if (!Array.isArray(usageLimits?.windows) || !usageLimits.windows.length) return;
    const instanceId = (account.providerInstanceId || account.instanceId) as string | undefined;
    const driver = driverKey(account);
    const existing =
      byInstance.get(String(instanceId || account.id || "").toLowerCase())?.provider ||
      (!instanceId && driver ? [...byInstance.values()].find((entry) => driverKey(entry.provider) === driver)?.provider : null);
    const resolvedDriver = String(existing?.driver || account.driver || instanceId || "");
    const accountPool =
      resolvedDriver.toLowerCase() === "antigravity"
        ? agyPool(String(account.label || "")) || agyPool(String(account.id || ""))
        : "";
    add(
      {
        instanceId: String(instanceId || existing?.instanceId || driver || account.id || ""),
        driver: resolvedDriver,
        displayName: existing?.displayName || (typeof account.displayName === "string" ? account.displayName : undefined) || (accountPool ? undefined : typeof account.label === "string" ? account.label : undefined),
        usageLimits: {
          ...usageLimits,
          windows: usageLimits.windows,
          checkedAt: (usageLimits.checkedAt ?? account.checkedAt ?? source.checkedAt) as string | number | null | undefined,
        },
      },
      accountPool,
    );
  };
  for (const rawSource of sources) {
    const source = rawSource && typeof rawSource === "object" ? (rawSource as Record<string, unknown>) : null;
    if (!source) continue;
    if (source.kind === "http" && Array.isArray(source.quotaAccounts)) {
      for (const account of source.quotaAccounts as Array<Record<string, unknown> | null>) {
        if (account) addAccount(account, { windows: account.windows as RendererQuotaWindow[] | undefined }, source);
      }
    }
    if (Array.isArray(source.accounts)) {
      for (const account of source.accounts as Array<Record<string, unknown> | null>) {
        if (account) addAccount(account, account.usageLimits as { windows?: RendererQuotaWindow[]; checkedAt?: unknown } | undefined, source);
      }
    }
  }
  for (const provider of externalProviders) {
    const key = providerKey(provider);
    if (!key || [...byInstance].some(([id, entry]) => entry.windows.size && (id === key || (key.includes("devin") && id.includes("devin"))))) {
      continue;
    }
    add(provider);
  }
  return [...byInstance.values()]
    .filter((entry): entry is Required<MergedProviderBucket> => Boolean(entry.provider) && entry.windows.size > 0)
    .map(({ provider, windows }) => ({
      ...provider,
      usageLimits: { ...provider.usageLimits, windows: [...windows.values()].map((sample) => sample.window) },
    }));
}

export const hudQuotaSnapshots = new Map<string, { observedAt: number; providers: RendererSingleProviderQuota[] }>();
export const HUD_QUOTA_SNAPSHOT_TTL_MS = 30 * 60_000;

export function hudUsageSources(usage: LiveUsageState | null | undefined): unknown[] {
  if (Array.isArray(usage?.sources) && usage.sources.length) return usage.sources;
  return Array.isArray(usage?.usageLimitSources) ? usage.usageLimitSources : [];
}

export function readHudQuotaProviders(
  usage: LiveUsageState | null | undefined,
  environmentId: string | null | undefined,
  localEnvironmentId: string,
  externalProviders: RendererSingleProviderQuota[],
  now = Date.now(),
  remoteExternalProviders: RendererSingleProviderQuota[] = [],
): RendererSingleProviderQuota[] {
  if (environmentId === null) return [];
  const providers = Array.isArray(usage?.providers) ? usage.providers : [];
  const sources = hudUsageSources(usage);
  if (environmentId === undefined) return mergeUsageLimitProviders(providers, sources, externalProviders);
  const local =
    !environmentId ||
    (typeof localEnvironmentId === "string" && localEnvironmentId.length > 0 && environmentId.toLowerCase() === localEnvironmentId.toLowerCase());
  const key = environmentId || localEnvironmentId || "";
  for (const [id, snapshot] of hudQuotaSnapshots) {
    if (now - snapshot.observedAt >= HUD_QUOTA_SNAPSHOT_TTL_MS) hudQuotaSnapshots.delete(id);
  }
  const unscoped = hudQuotaSnapshots.get("");
  if (localEnvironmentId && unscoped) {
    const scoped = hudQuotaSnapshots.get(localEnvironmentId);
    if (!scoped || unscoped.observedAt > scoped.observedAt) hudQuotaSnapshots.set(localEnvironmentId, unscoped);
    hudQuotaSnapshots.delete("");
  }
  const merged = mergeUsageLimitProviders(providers, sources);
  if (merged.length) hudQuotaSnapshots.set(key, { observedAt: now, providers: merged });
  const current = merged.length ? merged : hudQuotaSnapshots.get(key)?.providers || [];
  if (!local) {
    if (!Array.isArray(remoteExternalProviders) || !remoteExternalProviders.length) return current;
    const nativeHasAgy = current.some(
      (p) => String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0,
    );
    const eligibleRemote = nativeHasAgy
      ? remoteExternalProviders.filter((p) => String(p?.driver || "").toLowerCase() !== "antigravity")
      : remoteExternalProviders;
    return eligibleRemote.length ? mergeUsageLimitProviders(current, [], eligibleRemote) : current;
  }
  if (!Array.isArray(externalProviders) || !externalProviders.length) return current;
  const eligible = environmentId
    ? externalProviders
    : externalProviders.filter((provider) => String(provider?.driver || "").toLowerCase() !== "antigravity");
  return mergeUsageLimitProviders(current, [], eligible);
}

export function computeQuotaAndContext(stats: StatsSnapshot | null | undefined): ComputedQuotaAndContext {
  const { usage: live, contextWindow: liveCtx, selectedModel, selectedProvider, environmentId } = readLiveT3State();
  const rawLiveContext = live?.contextWindow ?? liveCtx ?? null;
  const activeProviderRaw = (selectedProvider || live?.providerInstanceId || stats?.provider || "").toLowerCase();
  const rawLiveCtxDrv = String(rawLiveContext?.driver || "").toLowerCase();
  const rawLiveCtxInst = String(rawLiveContext?.providerInstanceId || rawLiveContext?.provider || "").toLowerCase();
  const liveCtxProvider =
    (rawLiveCtxDrv === "acpregistry" && rawLiveCtxInst.startsWith("acpregistry_") ? rawLiveCtxInst : "") ||
    rawLiveCtxDrv ||
    rawLiveCtxInst ||
    (live?.contextWindow ? String(live?.providerInstanceId || live?.provider || "").toLowerCase() : "") ||
    "";
  const liveCtxMatches =
    !activeProviderRaw ||
    rawLiveCtxInst === activeProviderRaw ||
    (liveCtxProvider
      ? liveCtxProvider === activeProviderRaw ||
        (liveCtxProvider === "acpregistry" && activeProviderRaw.startsWith("acpregistry_")) ||
        (activeProviderRaw === "acpregistry" && liveCtxProvider.startsWith("acpregistry_"))
      : !selectedProvider);
  const liveContext = rawLiveContext && liveCtxMatches ? rawLiveContext : null;
  const activeModelRaw = (selectedModel || stats?.model || "").toLowerCase();

  const dedupeLiveAgy = (usedTokens: number, displayRate: number | null | undefined): number => {
    const rate = Number(displayRate);
    if (activeProviderRaw === "antigravity" && Number.isFinite(rate)) {
      if (rate > 0.01) return Math.round(usedTokens / (1 + Math.min(1, rate)));
    }
    return usedTokens;
  };
  let ctxUsed: number | null;
  let ctxMax: number | null;
  let ctxMaxSource: string | null = null;
  let ctxPct: number | null;
  const validLive = liveContext && Number.isSafeInteger(liveContext.usedTokens) && liveContext.usedTokens >= 0 ? liveContext : null;
  if (!stats || !stats.ok) {
    if (!stats?.nonThreadRoute && stats?.tokens?.contextUsed == null && !stats?.tokens?.contextCleared && validLive) {
      ctxUsed = dedupeLiveAgy(validLive.usedTokens, stats?.cache?.displayRate);
      ctxMax = stats?.tokens?.contextMax ?? validLive.maxTokens ?? null;
      ctxMaxSource = stats?.tokens?.contextMaxSource || (validLive.maxTokens && validLive.maxTokens > 0 ? "reported" : null);
      ctxPct = ctxUsed != null && ctxMax != null && ctxMax > 0 ? Math.max(0, Math.min(100, (ctxUsed / ctxMax) * 100)) : null;
    } else {
      ctxUsed = 0;
      ctxMax = stats?.tokens?.contextMax ?? null;
      ctxMaxSource = stats?.tokens?.contextMaxSource || null;
      ctxPct = 0;
    }
  } else {
    const tokens = stats.tokens;
    const liveStamp = validLive?.updatedAt != null ? toEpochMs(validLive.updatedAt) : null;
    const missing = tokens?.contextUsed == null && !tokens?.contextCleared;
    // Only the owner's usage feed may replace a projection. An undated clear
    // has no safe threshold for accepting a later live sample.
    const fresher = live?.contextWindow && liveStamp != null && Number.isFinite(liveStamp) &&
      liveStamp > (tokens?.contextUpdatedMs ?? -Infinity) && (!tokens?.contextCleared || tokens.contextUpdatedMs != null);
    const useLive = validLive && (missing || fresher);
    ctxUsed = useLive ? dedupeLiveAgy(validLive.usedTokens, stats.cache?.displayRate) : tokens?.contextUsed ?? null;
    const liveMax = useLive && validLive.maxTokens && validLive.maxTokens > 0 ? validLive.maxTokens : null;
    ctxMax = liveMax ?? tokens?.contextMax ?? liveContext?.maxTokens ?? null;
    ctxMaxSource = liveMax != null ? "reported" : tokens?.contextMaxSource || (liveContext?.maxTokens && liveContext.maxTokens > 0 ? "reported" : null);
    ctxPct = ctxUsed != null && ctxMax != null && ctxMax > 0 ? Math.max(0, Math.min(100, (ctxUsed / ctxMax) * 100)) : null;
  }

  const extProviders = typeof externalQuotaProviders !== "undefined" && Array.isArray(externalQuotaProviders) ? externalQuotaProviders : [];
  const localEnvironmentId = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId : "";
  const remoteExtProviders = typeof getValidRemoteExternalQuotas === "function" ? getValidRemoteExternalQuotas(environmentId) : [];
  const mergedProviders =
    typeof readHudQuotaProviders === "function"
      ? readHudQuotaProviders(live, environmentId, localEnvironmentId, extProviders, Date.now(), remoteExtProviders)
      : [];
  const isLocalForManualAgy =
    environmentId === undefined
      ? true
      : Boolean(
          typeof environmentId === "string" &&
            environmentId.length > 0 &&
            localEnvironmentId &&
            environmentId.toLowerCase() === localEnvironmentId.toLowerCase(),
        );
  const isAgyWithWindows = (p: RendererSingleProviderQuota | null | undefined): boolean =>
    String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0;
  let nativeHasAgy = false;
  if (typeof mergeUsageLimitProviders === "function") {
    const nativeDirect = mergeUsageLimitProviders(
      Array.isArray(live?.providers) ? live.providers : [],
      typeof hudUsageSources === "function" ? hudUsageSources(live) : [],
    );
    if (nativeDirect.some(isAgyWithWindows)) {
      nativeHasAgy = true;
    } else if (environmentId !== undefined && environmentId !== null && typeof hudQuotaSnapshots !== "undefined") {
      const snapKey = environmentId || localEnvironmentId || "";
      const cachedNative = hudQuotaSnapshots.get(snapKey)?.providers;
      if (Array.isArray(cachedNative) && cachedNative.some(isAgyWithWindows)) {
        nativeHasAgy = true;
      }
    }
  }
  const manualState =
    typeof agyManualState === "object" && agyManualState
      ? agyManualState
      : { canProbe: false, cooldownUntil: null, latched: false, probing: false, lastError: null };
  const shouldShowManualPlaceholder = Boolean(
    isLocalForManualAgy && !nativeHasAgy && manualState.canProbe === true && !mergedProviders.some(isAgyWithWindows),
  );

  if (!mergedProviders.length && !shouldShowManualPlaceholder) {
    return {
      primaryWeekly: null,
      primaryFiveHour: null,
      providerQuotas: [],
      currentWindows: [],
      otherWindows: [],
      ctxUsed,
      ctxMax,
      ctxMaxSource: ctxMaxSource || "unknown",
      ctxPct,
      activeModelRaw,
      activeProviderRaw,
    };
  }

  const activeProv =
    mergedProviders.find((p) => p.instanceId?.toLowerCase() === activeProviderRaw && p.usageLimits?.windows?.length) ||
    mergedProviders.find((p) => p.driver?.toLowerCase() === activeProviderRaw && p.usageLimits?.windows?.length) ||
    null;

  const toWinItem = (w: RendererQuotaWindow | null | undefined, prefix = "", burnScope = ""): QuotaWindowItem | null => {
    if (!w || typeof w.usedPercent !== "number" || !Number.isFinite(w.usedPercent) || w.usedPercent < 0 || w.usedPercent > 100) return null;
    const rem = Math.round(100 - w.usedPercent);
    const tone: "ok" | "mid" | "err" = rem >= 50 ? "ok" : rem >= 20 ? "mid" : "err";
    const reset = formatResetShort(w.resetsAt);
    const rawLbl = String(w.label || w.id || "Quota").replace(" (shared)", "");
    const burnInfo =
      typeof recordQuotaBurnEstimate === "function" && burnScope
        ? recordQuotaBurnEstimate(`${burnScope}:${w.id || ""}:${rawLbl}`, w.usedPercent)
        : { burnShort: null, justReset: false };
    return {
      id: String(w.id || ""),
      kind: w.kind,
      windowDurationMins: w.windowDurationMins,
      label: prefix ? `${prefix} · ${rawLbl}` : rawLbl,
      remainingPct: rem,
      tone,
      reset,
      burnShort: burnInfo.burnShort,
      justReset: burnInfo.justReset,
    };
  };

  const quotaEnvironment = environmentId || localEnvironmentId;
  const activeScopeKey = activeProv ? `${quotaEnvironment}:${String(activeProv.instanceId || activeProv.driver || "active").toLowerCase()}` : "";
  const currentWindows = (activeProv?.usageLimits?.windows || [])
    .map((w) => toWinItem(w, "", activeScopeKey))
    .filter((w): w is QuotaWindowItem => Boolean(w));

  const isWeeklyWindow = (w: QuotaWindowItem): boolean => w.kind === "weekly" || /weekly|周/i.test(String(w.label || ""));
  const isAgyClaudeWindow = (w: QuotaWindowItem): boolean =>
    /claude|gpt|3p/i.test(String(w.label || "")) || /claude|gpt|3p/i.test(String(w.id || ""));
  const isAgyGeminiWindow = (w: QuotaWindowItem): boolean => /gemini/i.test(String(w.label || "")) || /gemini/i.test(String(w.id || ""));

  const isThirdPartyModel = /opus|sonnet|haiku|claude|gpt|o1\b|o3\b|o4\b/i.test(activeModelRaw);
  let primaryWeekly: QuotaWindowItem | null = null;
  const weeklyCandidates = currentWindows.filter(isWeeklyWindow);
  if (weeklyCandidates.length === 1) {
    primaryWeekly = weeklyCandidates[0] || null;
  } else if (weeklyCandidates.length > 1) {
    if (isThirdPartyModel) {
      primaryWeekly = weeklyCandidates.find(isAgyClaudeWindow) || weeklyCandidates[0] || null;
    } else {
      primaryWeekly = weeklyCandidates.find(isAgyGeminiWindow) || weeklyCandidates[0] || null;
    }
  }

  const otherWindows: QuotaWindowItem[] = [];
  const providerQuotas: QuotaRingProviderItem[] = [];
  let activeQuotaRingId = "";
  const provDisplayName: Record<string, string> = {
    muse: "Muse",
    codex: "Codex",
    openai: "Codex",
    antigravity: "AGY",
    claudeagent: "Claude",
    claude: "Claude",
    opencode: "OpenCode",
    "opencode-go": "OpenCode Go",
    devin: "Devin",
    acpregistry_devin: "Devin",
  };
  const resolveLogoKey = (instanceId: string, driver: string): string => {
    const idLow = String(instanceId || "").toLowerCase();
    const drvLow = String(driver || "").toLowerCase();
    if (idLow.includes("opencode") || drvLow.includes("opencode")) return "opencode";
    if (idLow.includes("devin") || drvLow.includes("devin")) return "devin";
    return drvLow || idLow;
  };
  const resolveDisplayName = (instanceId: string, driver: string): string => {
    const idLow = String(instanceId || "").toLowerCase();
    const drvLow = String(driver || "").toLowerCase();
    if (provDisplayName[idLow]) return provDisplayName[idLow]!;
    if (idLow.includes("opencode-go") || idLow.includes("opencode_go")) return "OpenCode Go";
    if (idLow.includes("opencode") || drvLow === "opencode") return "OpenCode";
    if (idLow.includes("devin") || drvLow.includes("devin")) return "Devin";
    return provDisplayName[drvLow] || instanceId || "Provider";
  };
  for (const p of mergedProviders) {
    if (!p.usageLimits?.windows?.length) continue;
    const instanceId = String(p.instanceId || p.driver || "");
    const driver = String(p.driver || p.instanceId || "").toLowerCase();
    const pName = typeof p.displayName === "string" && p.displayName.trim() ? p.displayName.trim() : resolveDisplayName(instanceId, driver);
    const logoKey = resolveLogoKey(instanceId, driver);
    const scopeKey = `${quotaEnvironment}:${instanceId.toLowerCase() || driver}`;
    const windows =
      p === activeProv
        ? currentWindows
        : p.usageLimits.windows.map((w) => toWinItem(w, "", scopeKey)).filter((w): w is QuotaWindowItem => Boolean(w));
    if (driver === "antigravity") {
      const claudePool = windows.filter(isAgyClaudeWindow);
      const geminiPool = windows.filter((w) => isAgyGeminiWindow(w) || !isAgyClaudeWindow(w));
      const gemWeekly = geminiPool.find(isWeeklyWindow) || null;
      const gemFive = selectHudFiveHourWindow(geminiPool);
      const claudeWeekly = claudePool.find(isWeeklyWindow) || null;
      const claudeFive = selectHudFiveHourWindow(claudePool);
      const agyManualEligible = Boolean(isLocalForManualAgy && !nativeHasAgy);
      const agyCheckedAt = p.usageLimits?.checkedAt ?? p.checkedAt ?? null;
      const agyManualMeta = agyManualEligible
        ? {
            manualProbeEligible: true,
            checkedAt: agyCheckedAt,
            cooldownUntil: manualState.cooldownUntil ?? null,
            probing: Boolean(manualState.probing),
            manualError: manualState.lastError || null,
          }
        : { manualProbeEligible: false };
      if (gemWeekly || gemFive) {
        providerQuotas.push({
          instanceId: claudePool.length ? `${instanceId}:gemini` : instanceId,
          providerInstanceId: instanceId,
          driver: "antigravity",
          logoKey: "antigravity",
          name: claudePool.length ? `${pName} · Gemini` : pName,
          weekly: gemWeekly,
          fiveHour: gemFive,
          ...agyManualMeta,
        });
      }
      if (claudeWeekly || claudeFive) {
        providerQuotas.push({
          instanceId: `${instanceId}:claude`,
          providerInstanceId: instanceId,
          driver: "antigravity-claude",
          logoKey: "antigravity-claude",
          name: `${pName} · Claude`,
          weekly: claudeWeekly,
          fiveHour: claudeFive,
          ...agyManualMeta,
        });
      }
      if (p === activeProv) {
        const activeRings = providerQuotas.filter((quota) => quota.providerInstanceId === instanceId);
        activeQuotaRingId = (isThirdPartyModel ? activeRings.at(-1) : activeRings[0])?.instanceId || "";
      }
    } else {
      let weekly = p === activeProv ? primaryWeekly : windows.find(isWeeklyWindow) || null;
      let fiveHour = selectHudFiveHourWindow(windows);
      if (!fiveHour && logoKey === "devin") {
        fiveHour = windows.find((w) => String(w.kind || "").toLowerCase() === "daily" || w.windowDurationMins === 1440) || null;
      }
      if (!weekly && !fiveHour && windows.length) {
        const isExplicitBudgetWindow = (w: QuotaWindowItem): boolean =>
          ["monthly", "daily", "credits", "acu"].includes(String(w.kind || "").toLowerCase()) ||
          /monthly|month|daily|acu|credit|月/i.test(`${w.id || ""} ${w.label || ""}`);
        const budgetWindows = windows
          .filter(isExplicitBudgetWindow)
          .sort((a, b) => (Number(b.windowDurationMins) || 0) - (Number(a.windowDurationMins) || 0));
        weekly = budgetWindows[0] || null;
        fiveHour = budgetWindows[1] || null;
      }
      if (weekly || fiveHour) {
        providerQuotas.push({ instanceId, driver, logoKey, name: pName, weekly, fiveHour });
        if (p === activeProv) activeQuotaRingId = instanceId;
      }
    }
    if (p !== activeProv) {
      for (const w of p.usageLimits.windows) {
        const item = toWinItem(w, pName, scopeKey);
        if (item) otherWindows.push(item);
      }
    }
  }

  const hasAgyRing = providerQuotas.some((q) => q.driver === "antigravity" || q.driver === "antigravity-claude");
  if (!hasAgyRing && isLocalForManualAgy && !nativeHasAgy && manualState.canProbe === true) {
    providerQuotas.push({
      instanceId: "antigravity:manual",
      providerInstanceId: "antigravity",
      driver: "antigravity",
      logoKey: "antigravity",
      name: "AGY",
      weekly: null,
      fiveHour: null,
      manualPlaceholder: true,
      manualProbeEligible: true,
      checkedAt: null,
      cooldownUntil: manualState.cooldownUntil ?? null,
      probing: Boolean(manualState.probing),
      manualError: manualState.lastError || null,
    });
    if (!activeQuotaRingId && activeProviderRaw === "antigravity") {
      activeQuotaRingId = "antigravity:manual";
    }
  }

  return {
    primaryWeekly,
    primaryFiveHour: selectHudFiveHourWindow(currentWindows),
    providerQuotas,
    activeQuotaRingId,
    currentWindows,
    otherWindows,
    ctxUsed,
    ctxMax,
    ctxMaxSource: ctxMaxSource || "unknown",
    ctxPct,
    activeModelRaw,
    activeProviderRaw,
  };
}

export function renderQuotaRowsHtml(items: QuotaWindowItem[]): string {
  return items
    .map((q) => {
      const metaParts: string[] = [];
      if (q.justReset) metaParts.push(hudLang === "zh" ? "已重置" : "reset");
      else if (q.burnShort) metaParts.push(`${hudLang === "zh" ? "约" : ""}${q.burnShort}`);
      if (q.reset) metaParts.push(q.reset);
      const rstTxt = metaParts.length
        ? ` <span style="color:var(--hud-muted);font-weight:400;font-size:10px">(${escapeHtml(metaParts.join(" · "))})</span>`
        : "";
      return `
          <div class="t3-quota-row">
            <span class="t3-quota-lbl" title="${escapeHtml(q.label)}">${escapeHtml(q.label)}</span>
            <div class="t3-quota-track"><div class="t3-quota-fill ${q.tone}" style="width:${q.remainingPct}%"></div></div>
            <span class="t3-quota-val ${q.tone}">${q.remainingPct}%${rstTxt}</span>
          </div>
        `;
    })
    .join("");
}

export function formatContextPair(used: number | null | undefined, max: number | null | undefined): string {
  if (hudLang === "en") {
    const u = formatCompactTokens(used);
    const m = formatCompactTokens(max);
    return `${u} / ${m}`;
  }
  return `${formatWanTokens(used)} / ${formatWanTokens(max)}`;
}
