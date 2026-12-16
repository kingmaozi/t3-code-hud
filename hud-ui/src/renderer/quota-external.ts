import {
  __set_agyManualPendingRetries,
  __set_agyManualPendingTimer,
  __set_agyManualProbeSeq,
  __set_externalQuotaFetchedAt,
  __set_externalQuotaInFlight,
  __set_externalQuotaNeedsRecheck,
  __set_externalQuotaPendingRetries,
  __set_externalQuotaPendingTimer,
  __set_externalQuotaProviders,
  __set_externalQuotaSkippedLocalAgy,
  __set_hudLocalQuotaEnvironmentId,
  __set_lastExternalQuotaEnvId,
  __set_lastLocalHasNativeAgy,
  AGY_MANUAL_PENDING_DELAY_MS,
  AGY_MANUAL_PENDING_MAX_RETRIES,
  agyManualPendingRetries,
  agyManualPendingTimer,
  agyManualProbeSeq,
  agyManualState,
  currentPopoverMode,
  currentPopoverProvider,
  EXTERNAL_QUOTA_PENDING_DELAY_MS,
  EXTERNAL_QUOTA_PENDING_MAX_RETRIES,
  externalQuotaFetchedAt,
  externalQuotaInFlight,
  externalQuotaNeedsRecheck,
  externalQuotaPendingRetries,
  externalQuotaPendingTimer,
  externalQuotaProviders,
  externalQuotaSkippedLocalAgy,
  hudLocalQuotaEnvironmentId,
  lastExternalQuotaEnvId,
  lastLocalHasNativeAgy,
  latestStats,
  popover,
  remoteExternalQuotaByEnv,
} from "./dom-shell";
import { __fwd } from "./forward";
import { hudLang } from "./i18n-format";
import type {
  LiveT3State,
  RendererExternalQuotaResponse,
  RendererQuotaWindow,
  RendererSingleProviderQuota,
} from "./types";
import { disposed } from "./ws-rpc";

const QUOTA_SNAPSHOT_TTL_MS = 30 * 60_000;

export function clearExternalQuotaPendingTimer(): void {
  if (externalQuotaPendingTimer) {
    if (typeof clearTimeout === "function") clearTimeout(externalQuotaPendingTimer);
    __set_externalQuotaPendingTimer(null);
  }
}

export function clearAgyManualPendingTimer(): void {
  if (agyManualPendingTimer) {
    if (typeof clearTimeout === "function") clearTimeout(agyManualPendingTimer);
    __set_agyManualPendingTimer(null);
  }
}

export function invalidateAgyManualProbe(): void {
  if (typeof agyManualProbeSeq === "number") __set_agyManualProbeSeq(agyManualProbeSeq + 1);
  clearAgyManualPendingTimer();
  __set_agyManualPendingRetries(0);
  if (typeof agyManualState === "object" && agyManualState) {
    agyManualState.probing = false;
  }
}

export function isCurrentAgyManualProbe(seq: number, targetEnvId: string): boolean {
  if (disposed || document?.hidden) return false;
  if (seq !== agyManualProbeSeq) return false;
  if (!isConfirmedLocalQuotaEnv(targetEnvId)) return false;
  const obs = readExternalQuotaObservation();
  if (obs.hasNativeAgy) return false;
  const liveEnvId = String(obs.environmentId || "").trim().toLowerCase();
  return liveEnvId === targetEnvId.toLowerCase();
}

export function syncAgyManualStateFromResponse(res: RendererExternalQuotaResponse | null | undefined): void {
  if (!res || typeof res !== "object" || typeof agyManualState !== "object" || !agyManualState) return;
  if (res.agySkippedRemote === true || res.agySkippedNative === true) return;
  const isManualProtocol = res.agyManualOnly === true;
  if (typeof res.agyCanProbe === "boolean") {
    agyManualState.canProbe = res.agyCanProbe;
  } else if (isManualProtocol) {
    agyManualState.canProbe = false;
  }
  if (res.agyCooldownUntil !== undefined) {
    if (res.agyCooldownUntil === null || res.agyCooldownUntil === "") {
      agyManualState.cooldownUntil = null;
    } else if (typeof res.agyCooldownUntil === "number" && Number.isFinite(res.agyCooldownUntil)) {
      agyManualState.cooldownUntil = res.agyCooldownUntil;
    } else if (typeof res.agyCooldownUntil === "string" && res.agyCooldownUntil.trim()) {
      const parsedCooldown = Date.parse(res.agyCooldownUntil);
      agyManualState.cooldownUntil = Number.isFinite(parsedCooldown) ? parsedCooldown : null;
    } else {
      agyManualState.cooldownUntil = null;
    }
  } else if (isManualProtocol || typeof res.agyCanProbe === "boolean") {
    agyManualState.cooldownUntil = null;
  }
  if (typeof res.agyLatched === "boolean") {
    agyManualState.latched = res.agyLatched;
  } else if (isManualProtocol) {
    agyManualState.latched = false;
  }
}

export function isConfirmedLocalQuotaEnv(envId: unknown): boolean {
  return (
    typeof envId === "string" &&
    envId.length > 0 &&
    typeof hudLocalQuotaEnvironmentId === "string" &&
    hudLocalQuotaEnvironmentId.length > 0 &&
    envId.toLowerCase() === hudLocalQuotaEnvironmentId.toLowerCase()
  );
}

export function parseRemoteQuotaMirror(
  contents: unknown,
  expectedEnvironmentId: unknown,
  now = Date.now(),
): RendererSingleProviderQuota[] {
  if (typeof contents !== "string" || !contents.trim() || contents.length > 65536) return [];
  if (typeof expectedEnvironmentId !== "string" || !expectedEnvironmentId.trim()) return [];
  let data: Record<string, unknown>;
  try {
    data = JSON.parse(contents) as Record<string, unknown>;
  } catch {
    return [];
  }
  if (!data || typeof data !== "object" || Array.isArray(data)) return [];
  if (data.schemaVersion !== 1 || data.source !== "hub-quota-mirror") return [];
  if (typeof data.environmentId !== "string" || !data.environmentId.trim()) return [];
  if (data.environmentId.toLowerCase() !== expectedEnvironmentId.toLowerCase()) return [];
  const ttlMs = QUOTA_SNAPSHOT_TTL_MS;
  const maxFutureSkewMs = 5 * 60_000;
  const parseTs = (value: unknown): number | null => {
    if (typeof value === "number") return Number.isFinite(value) ? value : null;
    if (typeof value === "string" && value.trim()) {
      const ms = Date.parse(value);
      return Number.isFinite(ms) ? ms : null;
    }
    return null;
  };
  const updatedMs = parseTs(data.updatedAt);
  if (updatedMs == null || updatedMs > now + maxFutureSkewMs || now - updatedMs >= ttlMs) return [];
  if (!Array.isArray(data.providers) || !data.providers.length) return [];
  const stripControl = (s: string): string => {
    let out = "";
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      out += c <= 0x1f || c === 0x7f ? " " : s[i];
    }
    return out;
  };
  const providers: RendererSingleProviderQuota[] = [];
  for (const rawProvider of (data.providers as Record<string, unknown>[]).slice(0, 8)) {
    if (!rawProvider || typeof rawProvider !== "object" || Array.isArray(rawProvider)) continue;
    const driver = typeof rawProvider.driver === "string" ? rawProvider.driver.trim().toLowerCase() : "";
    if (driver !== "antigravity") continue;
    const rawLimits = rawProvider.usageLimits as Record<string, unknown> | undefined;
    if (!rawLimits || typeof rawLimits !== "object" || Array.isArray(rawLimits) || !Array.isArray(rawLimits.windows) || !rawLimits.windows.length) {
      continue;
    }
    const rawCheckedAt = rawLimits.checkedAt !== undefined ? rawLimits.checkedAt : rawProvider.checkedAt;
    let checkedMs: number | null = null;
    if (rawCheckedAt != null) {
      checkedMs = parseTs(rawCheckedAt);
      if (checkedMs == null || checkedMs > now + maxFutureSkewMs || now - checkedMs >= ttlMs) continue;
    }
    const sanitizeText = (value: unknown, maxLen: number): string =>
      typeof value === "string" ? stripControl(value).trim().slice(0, maxLen) : "";
    const windows: RendererQuotaWindow[] = [];
    for (const rawWin of (rawLimits.windows as Record<string, unknown>[]).slice(0, 16)) {
      if (!rawWin || typeof rawWin !== "object" || Array.isArray(rawWin)) continue;
      if (typeof rawWin.usedPercent !== "number" || !Number.isFinite(rawWin.usedPercent) || rawWin.usedPercent < 0 || rawWin.usedPercent > 100) {
        continue;
      }
      let resetsAt: string | null = null;
      if (typeof rawWin.resetsAt === "string" && rawWin.resetsAt.trim()) {
        const parsedReset = Date.parse(rawWin.resetsAt);
        if (Number.isFinite(parsedReset)) resetsAt = rawWin.resetsAt.trim().slice(0, 64);
      } else if (typeof rawWin.resetsAt === "number" && Number.isFinite(rawWin.resetsAt)) {
        resetsAt = new Date(rawWin.resetsAt).toISOString();
      }
      const windowDurationMins =
        typeof rawWin.windowDurationMins === "number" &&
        Number.isFinite(rawWin.windowDurationMins) &&
        rawWin.windowDurationMins > 0 &&
        rawWin.windowDurationMins <= 525600
          ? rawWin.windowDurationMins
          : null;
      windows.push({
        id: sanitizeText(rawWin.id, 120),
        kind: sanitizeText(rawWin.kind, 64),
        label: sanitizeText(rawWin.label, 160),
        usedPercent: rawWin.usedPercent,
        resetsAt,
        windowDurationMins,
      });
    }
    if (!windows.length) continue;
    const instanceId =
      sanitizeText(rawProvider.instanceId, 120) ||
      sanitizeText(rawProvider.providerInstanceId, 120) ||
      "antigravity";
    const displayName = sanitizeText(rawProvider.displayName, 120) || "AGY";
    providers.push({
      instanceId,
      driver: "antigravity",
      displayName,
      usageLimits: {
        checkedAt: checkedMs ?? updatedMs,
        windows,
      },
    });
  }
  return providers;
}

export function getValidRemoteExternalQuotas(environmentId: unknown, now = Date.now()): RendererSingleProviderQuota[] {
  const ttlMs = QUOTA_SNAPSHOT_TTL_MS;
  for (const [envKey, entry] of remoteExternalQuotaByEnv) {
    if (!entry || !Number.isFinite(entry.observedAt) || now - entry.observedAt >= ttlMs) {
      remoteExternalQuotaByEnv.delete(envKey);
    }
  }
  const envId = typeof environmentId === "string" ? environmentId.trim() : "";
  const localEnvId = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim() : "";
  if (!envId || !localEnvId || envId.toLowerCase() === localEnvId.toLowerCase()) return [];
  const cached = remoteExternalQuotaByEnv.get(envId.toLowerCase());
  return Array.isArray(cached?.providers) ? cached.providers : [];
}

export function refreshRemoteExternalQuotas(): void {
  // Remote quota mirror polling (.t3-hub/quota/snapshot.json via projects.readFile) is disabled;
  // remote environments render T3 native Fiber quota data only.
  return;
}

export function hasNativeAgyQuotaWindows(liveState: LiveT3State | null = null): boolean {
  try {
    const state = liveState || __fwd.readLiveT3State();
    const envId = typeof state?.environmentId === "string" ? state.environmentId : "";
    if (!envId || (hudLocalQuotaEnvironmentId && !isConfirmedLocalQuotaEnv(envId))) return false;
    const live = state?.usage;
    const providers = Array.isArray(live?.providers) ? live.providers : [];
    const sources = __fwd.hudUsageSources(live);
    const merged = __fwd.mergeUsageLimitProviders(providers, sources);
    return merged.some(
      (p) => String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0,
    );
  } catch {
    return false;
  }
}

export function readExternalQuotaObservation(): { environmentId: string; hasNativeAgy: boolean } {
  const state = ((): LiveT3State | null => {
    try {
      return __fwd.readLiveT3State();
    } catch {
      return null;
    }
  })();
  return {
    environmentId: typeof state?.environmentId === "string" ? state.environmentId : "",
    hasNativeAgy: Boolean(state) && hasNativeAgyQuotaWindows(state),
  };
}

export function quotaObservationChanged(
  before: { environmentId: string; hasNativeAgy: boolean },
  after: { environmentId: string; hasNativeAgy: boolean },
): boolean {
  return before.environmentId !== after.environmentId || before.hasNativeAgy !== after.hasNativeAgy;
}

export function refreshExternalQuotas(force = false, fromPendingFollowUp = false, fromEnvironmentRecheck = false, fromQuotaPush = false): void {
  if (disposed || document.hidden) return;
  const observation = readExternalQuotaObservation();
  const { environmentId: currentEnvId, hasNativeAgy } = observation;
  const hasKnownLocalEnv = typeof hudLocalQuotaEnvironmentId === "string" && hudLocalQuotaEnvironmentId.length > 0;
  const isRemote = Boolean(currentEnvId && hasKnownLocalEnv && currentEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
  if (isRemote) {
    if (currentEnvId) __set_lastExternalQuotaEnvId(currentEnvId);
    clearExternalQuotaPendingTimer();
    __set_externalQuotaPendingRetries(0);
    invalidateAgyManualProbe();
    refreshRemoteExternalQuotas();
    return;
  }
  if (externalQuotaInFlight) {
    if (fromQuotaPush || quotaObservationChanged(externalQuotaInFlight, observation)) __set_externalQuotaNeedsRecheck(true);
    return;
  }
  const isLocal = isConfirmedLocalQuotaEnv(currentEnvId);
  const switchedBackToLocal = Boolean(isLocal && lastExternalQuotaEnvId && lastExternalQuotaEnvId.toLowerCase() !== currentEnvId.toLowerCase());
  const localNativeAgyChanged = isLocal && lastLocalHasNativeAgy !== hasNativeAgy;
  const needsInitialLocalAgy = isLocal && externalQuotaSkippedLocalAgy;
  if (currentEnvId) __set_lastExternalQuotaEnvId(currentEnvId);

  const now = Date.now();
  const bypassThrottle = force || fromPendingFollowUp || fromEnvironmentRecheck || fromQuotaPush || switchedBackToLocal || localNativeAgyChanged || needsInitialLocalAgy;
  if (!bypassThrottle && now - externalQuotaFetchedAt < 115_000) return;
  if (typeof window.__t3HubRpc !== "function") return;
  if (!fromPendingFollowUp) {
    __set_externalQuotaPendingRetries(0);
    clearExternalQuotaPendingTimer();
  }
  if (isLocal) __set_lastLocalHasNativeAgy(hasNativeAgy);
  __set_externalQuotaInFlight(observation);
  const rpcPayload: Record<string, unknown> = {};
  if (force) rpcPayload.force = true;
  else if (fromQuotaPush) rpcPayload.force = false;
  if (currentEnvId) rpcPayload.environmentId = currentEnvId;
  if (!hasKnownLocalEnv && !currentEnvId) {
    rpcPayload.skipLocalAgy = true;
  }
  if (hasNativeAgy) {
    rpcPayload.observedEnvId = currentEnvId;
    rpcPayload.hasNativeAgyQuota = true;
  }
  const sentSkipLocalAgy = rpcPayload.skipLocalAgy === true;
  void window.__t3HubRpc("quota:external", rpcPayload)
    .then((raw) => {
      const res = raw as RendererExternalQuotaResponse | null;
      if (disposed) return;
      __set_externalQuotaFetchedAt(Date.now());
      let activeIsRemote = false;
      if (res && res.ok && Array.isArray(res.providers)) {
        // The quota reader only reports UUIDs. An empty result cannot replace a confirmed Connect alias.
        if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId.trim()) {
          if (hudLocalQuotaEnvironmentId && res.t3EnvironmentId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase()) {
            __set_externalQuotaProviders(externalQuotaProviders.filter((p) => String(p?.driver || "").toLowerCase() !== "antigravity"));
          }
          __set_hudLocalQuotaEnvironmentId(res.t3EnvironmentId);
        }
        if (isConfirmedLocalQuotaEnv(currentEnvId)) __set_lastLocalHasNativeAgy(hasNativeAgy);
        const isRemoteNow = Boolean(currentEnvId && hudLocalQuotaEnvironmentId && currentEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
        const latestEnvId = readExternalQuotaObservation().environmentId || currentEnvId;
        activeIsRemote = Boolean(latestEnvId && hudLocalQuotaEnvironmentId && latestEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
        const isAgy = (p: RendererSingleProviderQuota): boolean => String(p?.driver || "").toLowerCase() === "antigravity";
        if (sentSkipLocalAgy) {
          __set_externalQuotaSkippedLocalAgy(true);
          if (isConfirmedLocalQuotaEnv(latestEnvId)) {
            __set_externalQuotaNeedsRecheck(true);
          }
        } else if (isConfirmedLocalQuotaEnv(currentEnvId)) {
          __set_externalQuotaSkippedLocalAgy(false);
        }
        if (!isRemoteNow && !sentSkipLocalAgy) {
          syncAgyManualStateFromResponse(res);
        }
        if (!(isRemoteNow && res.providers.length === 0)) {
          const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || sentSkipLocalAgy || (isRemoteNow && !res.providers.some(isAgy));
          __set_externalQuotaProviders(preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers);
        }
        if (latestStats) __fwd.renderTopbarStats(latestStats);
        else {
          const quota = __fwd.computeQuotaAndContext(null);
          __fwd.renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
          __fwd.scheduleLayoutSync();
          if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
            __fwd.renderQuotaRingPopover(currentPopoverProvider);
          }
        }
      }
      if (!activeIsRemote && res?.pending === true && !disposed && externalQuotaPendingRetries < EXTERNAL_QUOTA_PENDING_MAX_RETRIES) {
        __set_externalQuotaPendingRetries(externalQuotaPendingRetries + 1);
        clearExternalQuotaPendingTimer();
        __set_externalQuotaPendingTimer(
          setTimeout(() => {
            __set_externalQuotaPendingTimer(null);
            refreshExternalQuotas(false, true);
          }, EXTERNAL_QUOTA_PENDING_DELAY_MS),
        );
      } else {
        clearExternalQuotaPendingTimer();
        __set_externalQuotaPendingRetries(0);
      }
    })
    .catch(() => {
      __set_externalQuotaFetchedAt(Date.now());
      clearExternalQuotaPendingTimer();
      __set_externalQuotaPendingRetries(0);
    })
    .finally(() => {
      __set_externalQuotaInFlight(null);
      const current = readExternalQuotaObservation();
      const recheck = externalQuotaNeedsRecheck || quotaObservationChanged(observation, current);
      __set_externalQuotaNeedsRecheck(false);
      if (!disposed && recheck && isConfirmedLocalQuotaEnv(current.environmentId)) {
        refreshExternalQuotas(false, false, true);
      }
    });
}

export function scheduleAgyManualPendingPoll(seq: number, targetEnvId: string, baselineAgySig = "[]"): void {
  if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
    if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
    return;
  }
  const maxRetries = AGY_MANUAL_PENDING_MAX_RETRIES;
  const delayMs = AGY_MANUAL_PENDING_DELAY_MS;
  const rerenderAll = (): void => {
    if (latestStats) {
      __fwd.renderTopbarStats(latestStats);
    } else {
      const quota = __fwd.computeQuotaAndContext(null);
      __fwd.renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
      __fwd.scheduleLayoutSync();
      if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
        __fwd.renderQuotaRingPopover(currentPopoverProvider);
      }
    }
  };
  if (agyManualPendingRetries >= maxRetries) {
    clearAgyManualPendingTimer();
    __set_agyManualPendingRetries(0);
    agyManualState.probing = false;
    rerenderAll();
    return;
  }
  __set_agyManualPendingRetries(agyManualPendingRetries + 1);
  clearAgyManualPendingTimer();
  __set_agyManualPendingTimer(
    setTimeout(() => {
      __set_agyManualPendingTimer(null);
      if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
        if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
        return;
      }
      if (typeof window.__t3HubRpc !== "function") return;
      const readOnlyPayload = { environmentId: targetEnvId };
      void window.__t3HubRpc("quota:external", readOnlyPayload)
        .then((raw) => {
          const res = raw as RendererExternalQuotaResponse | null;
          if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
            if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
            return;
          }
          __set_externalQuotaFetchedAt(Date.now());
          if (!res || res.ok !== true) {
            const rawCode = typeof res?.code === "string" && res.code.trim() ? res.code.trim() : null;
            const rawMsg =
              typeof res?.error === "string" && res.error.trim()
                ? res.error.trim()
                : hudLang === "zh"
                  ? "手动查询失败，请稍后重试"
                  : "Manual quota check failed. Please retry.";
            agyManualState.lastError = { code: rawCode, message: rawMsg };
            clearAgyManualPendingTimer();
            __set_agyManualPendingRetries(0);
            agyManualState.probing = false;
            rerenderAll();
            return;
          }
          const isAgy = (p: RendererSingleProviderQuota): boolean => String(p?.driver || "").toLowerCase() === "antigravity";
          if (Array.isArray(res.providers)) {
            if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId) {
              __set_hudLocalQuotaEnvironmentId(res.t3EnvironmentId);
            }
            syncAgyManualStateFromResponse(res);
            const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || (res.pending === true && !res.providers.some(isAgy));
            __set_externalQuotaProviders(preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers);
          }
          const nextAgySig = JSON.stringify((Array.isArray(res.providers) ? res.providers : []).filter(isAgy));
          const gotNewData = Boolean(nextAgySig && nextAgySig !== "[]" && nextAgySig !== baselineAgySig);
          if (res.pending === true && !gotNewData && agyManualPendingRetries < maxRetries) {
            rerenderAll();
            scheduleAgyManualPendingPoll(seq, targetEnvId, baselineAgySig);
          } else {
            agyManualState.lastError = null;
            clearAgyManualPendingTimer();
            __set_agyManualPendingRetries(0);
            agyManualState.probing = false;
            rerenderAll();
          }
        })
        .catch((err: unknown) => {
          if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
            if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
            return;
          }
          const errObj = err as { code?: unknown; message?: unknown } | null;
          const rawCode = typeof errObj?.code === "string" && errObj.code.trim() ? errObj.code.trim() : null;
          const rawMsg =
            typeof errObj?.message === "string" && errObj.message.trim()
              ? errObj.message.trim()
              : typeof err === "string" && err.trim()
                ? err.trim()
                : hudLang === "zh"
                  ? "手动查询失败，请稍后重试"
                  : "Manual quota check failed. Please retry.";
          agyManualState.lastError = { code: rawCode, message: rawMsg };
          clearAgyManualPendingTimer();
          __set_agyManualPendingRetries(0);
          agyManualState.probing = false;
          rerenderAll();
        });
    }, delayMs),
  );
}

export function triggerManualAgyQuotaProbe(): void {
  if (disposed || document?.hidden) return;
  if (typeof window === "undefined" || typeof window.__t3HubRpc !== "function") return;
  if (typeof agyManualState !== "object" || !agyManualState) return;
  const observation = readExternalQuotaObservation();
  const currentEnvId = typeof observation.environmentId === "string" ? observation.environmentId.trim() : "";
  if (!isConfirmedLocalQuotaEnv(currentEnvId)) return;
  if (observation.hasNativeAgy) return;
  if (agyManualState.probing) return;
  const now = Date.now();
  if (typeof agyManualState.cooldownUntil === "number" && Number.isFinite(agyManualState.cooldownUntil) && now < agyManualState.cooldownUntil) {
    return;
  }

  const seq = agyManualProbeSeq + 1;
  __set_agyManualProbeSeq(seq);
  const targetEnvId = currentEnvId;
  const isAgy = (p: RendererSingleProviderQuota): boolean => String(p?.driver || "").toLowerCase() === "antigravity";
  const baselineAgySig = JSON.stringify(Array.isArray(externalQuotaProviders) ? externalQuotaProviders.filter(isAgy) : []);
  const rerenderPopover = (): void => {
    if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
      __fwd.renderQuotaRingPopover(currentPopoverProvider);
    }
  };
  const rerenderAll = (): void => {
    if (latestStats) {
      __fwd.renderTopbarStats(latestStats);
    } else {
      const quota = __fwd.computeQuotaAndContext(null);
      __fwd.renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
      __fwd.scheduleLayoutSync();
      rerenderPopover();
    }
  };

  clearAgyManualPendingTimer();
  __set_agyManualPendingRetries(0);
  agyManualState.lastError = null;
  agyManualState.probing = true;
  rerenderPopover();

  const maxRetries = AGY_MANUAL_PENDING_MAX_RETRIES;
  void window.__t3HubRpc("quota:external", { environmentId: targetEnvId, manualAgyProbe: true })
    .then((raw) => {
      const res = raw as RendererExternalQuotaResponse | null;
      if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
        if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
        return;
      }
      __set_externalQuotaFetchedAt(Date.now());
      if (!res || res.ok !== true) {
        const rawCode = typeof res?.code === "string" && res.code.trim() ? res.code.trim() : null;
        const rawMsg =
          typeof res?.error === "string" && res.error.trim()
            ? res.error.trim()
            : hudLang === "zh"
              ? "手动查询失败，请稍后重试"
              : "Manual quota check failed. Please retry.";
        agyManualState.lastError = { code: rawCode, message: rawMsg };
        clearAgyManualPendingTimer();
        __set_agyManualPendingRetries(0);
        agyManualState.probing = false;
        rerenderAll();
        return;
      }
      if (Array.isArray(res.providers)) {
        if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId) {
          __set_hudLocalQuotaEnvironmentId(res.t3EnvironmentId);
        }
        syncAgyManualStateFromResponse(res);
        const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || (res.pending === true && !res.providers.some(isAgy));
        __set_externalQuotaProviders(preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers);
      }
      const nextAgySig = JSON.stringify((Array.isArray(res.providers) ? res.providers : []).filter(isAgy));
      const gotNewData = Boolean(nextAgySig && nextAgySig !== "[]" && nextAgySig !== baselineAgySig);
      if (res.pending === true && !gotNewData && maxRetries > 0) {
        rerenderAll();
        scheduleAgyManualPendingPoll(seq, targetEnvId, baselineAgySig);
      } else {
        agyManualState.lastError = null;
        clearAgyManualPendingTimer();
        __set_agyManualPendingRetries(0);
        agyManualState.probing = false;
        rerenderAll();
      }
    })
    .catch((err: unknown) => {
      if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
        if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
        return;
      }
      const errObj = err as { code?: unknown; message?: unknown } | null;
      const rawCode = typeof errObj?.code === "string" && errObj.code.trim() ? errObj.code.trim() : null;
      const rawMsg =
        typeof errObj?.message === "string" && errObj.message.trim()
          ? errObj.message.trim()
          : typeof err === "string" && err.trim()
            ? err.trim()
            : hudLang === "zh"
              ? "手动查询失败，请稍后重试"
              : "Manual quota check failed. Please retry.";
      agyManualState.lastError = { code: rawCode, message: rawMsg };
      clearAgyManualPendingTimer();
      __set_agyManualPendingRetries(0);
      agyManualState.probing = false;
      rerenderAll();
    });
}
