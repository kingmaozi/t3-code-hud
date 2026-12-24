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

export function isMonthlyWindow(
  w: { id?: string | null; kind?: string | null; label?: string | null; windowDurationMins?: number | null } | null | undefined,
): boolean {
  if (!w) return false;
  const kind = String(w.kind || "").trim().toLowerCase();
  if (kind === "monthly") return true;
  if (kind === "fivehour" || kind === "five_hour" || kind === "5h" || kind === "daily" || kind === "weekly" || kind === "session") {
    return false;
  }
  if (typeof w.windowDurationMins === "number" && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0) {
    return w.windowDurationMins >= 28 * 1440;
  }
  return /monthly|month|月/i.test(`${w.id || ""} ${w.label || ""}`);
}

function parseQuotaResetMs(raw: unknown): number | null {
  if (typeof raw === "number") {
    if (!Number.isFinite(raw) || raw <= 0) return null;
    return raw < 1e12 ? raw * 1000 : raw;
  }
  if (typeof raw === "string" && raw.trim()) {
    const parsed = Date.parse(raw.trim());
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

function quotaWindowDurationMins(w: {
  id?: string | null;
  kind?: string | null;
  label?: string | null;
  windowDurationMins?: number | null;
}): number {
  const reported = w.windowDurationMins;
  if (typeof reported === "number" && Number.isFinite(reported) && reported > 0) return reported;
  if (isMonthlyWindow(w)) return 43200;
  const kind = String(w.kind || "").toLowerCase();
  if (kind === "weekly" || /weekly|周/i.test(`${w.id || ""} ${w.label || ""}`)) return 10080;
  if (kind === "daily") return 1440;
  return 300;
}

export function resolveQuotaRingIdsForProvider(
  rawProvider: string | null | undefined,
  rawModel: string | null | undefined,
  providerQuotas: QuotaRingProviderItem[],
): string[] {
  const quotas = Array.isArray(providerQuotas) ? providerQuotas : [];
  if (!quotas.length) return [];
  const providerRaw = String(rawProvider || "").trim().toLowerCase();
  const modelRaw = String(rawModel || "").trim().toLowerCase();
  const findId = (pred: (q: QuotaRingProviderItem) => boolean): string | null => {
    const hit = quotas.find(pred);
    return hit ? hit.instanceId : null;
  };
  const fields = (q: QuotaRingProviderItem): string =>
    `${q.instanceId || ""} ${q.providerInstanceId || ""} ${q.driver || ""} ${q.logoKey || ""}`.toLowerCase();
  // Model-prefix routing wins over the host provider (Claude Code may run
  // opencode-go/* or muse/* models behind a claude/claudeagent host).
  if (/(?:^|\/)opencode-go(?:\/|$)/.test(modelRaw) || modelRaw.startsWith("opencode-go")) {
    const hit =
      findId((q) => String(q.instanceId || "").toLowerCase() === "opencode-go") ||
      findId((q) => fields(q).includes("opencode-go")) ||
      findId((q) => fields(q).includes("opencode"));
    if (hit) return [hit];
  }
  if (modelRaw.startsWith("muse/") || /(?:^|\/)muse(?:\/|$)/.test(modelRaw)) {
    const hit =
      findId((q) => String(q.instanceId || "").toLowerCase() === "muse") ||
      findId((q) => fields(q).split(/[\s:_-]+/).includes("muse"));
    if (hit) return [hit];
  }
  const isThirdPartyModel = /opus|sonnet|haiku|claude|gpt|o1\b|o3\b|o4\b/i.test(modelRaw);
  const isGeminiModel = /gemini/i.test(modelRaw);
  const isAgyProvider = providerRaw === "antigravity" || providerRaw.startsWith("antigravity");
  if (isAgyProvider || (!providerRaw && (isThirdPartyModel || isGeminiModel))) {
    const geminiRing = findId((q) => String(q.instanceId || "").toLowerCase().endsWith(":gemini"));
    const claudeRing = findId((q) => String(q.instanceId || "").toLowerCase().endsWith(":claude"));
    const baseRing = findId(
      (q) =>
        String(q.providerInstanceId || "").toLowerCase() === "antigravity" &&
        !String(q.instanceId || "").toLowerCase().includes(":"),
    );
    const manualRing = findId((q) => String(q.instanceId || "").toLowerCase() === "antigravity:manual");
    if (isThirdPartyModel) {
      if (claudeRing) return [claudeRing];
      // An unsplit antigravity ring is the Gemini pool; a manual placeholder
      // is pool-agnostic and may still light up.
      if (baseRing && quotas.find((q) => q.instanceId === baseRing)?.driver === "antigravity-claude") return [baseRing];
      if (manualRing && !geminiRing && !claudeRing) return [manualRing];
      return [];
    }
    if (isGeminiModel) {
      if (geminiRing) return [geminiRing];
      if (baseRing) return [baseRing];
      if (manualRing) return [manualRing];
      return [];
    }
    if (isAgyProvider) {
      if (baseRing) return [baseRing];
      if (manualRing && !geminiRing && !claudeRing) return [manualRing];
      // Model unknown: mirror the active-ring default (Gemini pool first).
      const fallback = geminiRing || claudeRing || manualRing;
      return fallback ? [fallback] : [];
    }
  }
  if (providerRaw) {
    const exact =
      findId((q) => String(q.instanceId || "").toLowerCase() === providerRaw) ||
      findId((q) => String(q.providerInstanceId || "").toLowerCase() === providerRaw) ||
      findId((q) => String(q.driver || "").toLowerCase() === providerRaw) ||
      findId((q) => String(q.logoKey || "").toLowerCase() === providerRaw);
    if (exact) return [exact];
    const normalized = providerRaw.replace(/^acpregistry[_:-]?/, "");
    if (normalized !== providerRaw) {
      const hit =
        findId((q) => fields(q).includes(normalized)) || findId((q) => fields(q).includes(providerRaw));
      if (hit) return [hit];
    }
    if (providerRaw.includes("devin")) {
      const hit = findId((q) => fields(q).includes("devin"));
      if (hit) return [hit];
    }
    if (providerRaw.includes("opencode-go")) {
      const hit =
        findId((q) => String(q.instanceId || "").toLowerCase() === "opencode-go") ||
        findId((q) => fields(q).includes("opencode-go")) ||
        findId((q) => fields(q).includes("opencode"));
      if (hit) return [hit];
    }
    if (providerRaw.includes("opencode")) {
      const hit = findId((q) => fields(q).includes("opencode"));
      if (hit) return [hit];
    }
    if (providerRaw === "openai") {
      const hit = findId((q) => fields(q).includes("codex") || fields(q).includes("openai"));
      if (hit) return [hit];
    }
    if (providerRaw === "claudeagent" || providerRaw === "claude") {
      const hit =
        findId((q) => String(q.instanceId || "").toLowerCase() === "claudeagent") ||
        findId((q) => String(q.instanceId || "").toLowerCase() === "claude") ||
        findId((q) => String(q.driver || "").toLowerCase() === providerRaw);
      if (hit) return [hit];
    }
    if (providerRaw.includes("muse")) {
      const hit = findId((q) => fields(q).includes("muse"));
      if (hit) return [hit];
    }
    if (providerRaw.includes("codex")) {
      const hit = findId((q) => fields(q).includes("codex"));
      if (hit) return [hit];
    }
  }
  // No usable provider: fall back to well-known model keywords only when a
  // matching ring actually exists.
  if (/(?:^|\/)codex(?:\/|$)/.test(modelRaw) || modelRaw.startsWith("codex")) {
    const hit = findId((q) => fields(q).includes("codex"));
    if (hit) return [hit];
  }
  if (modelRaw.includes("devin")) {
    const hit = findId((q) => fields(q).includes("devin"));
    if (hit) return [hit];
  }
  return [];
}

export function readRunningFiberProviders(targetEnvironmentId?: string | null): Array<{ provider: string; model: string }> {
  const out: Array<{ provider: string; model: string }> = [];
  const expectedEnv = targetEnvironmentId?.trim().toLowerCase();
  if (!expectedEnv) return out;
  try {
    const rootOf = (): Record<string, unknown> | null => {
      try {
        const getter = (globalThis as Record<string, unknown>)["getHudReactRoot"];
        if (typeof getter === "function") {
          const root = (getter as () => unknown)();
          if (root && typeof root === "object") return root as Record<string, unknown>;
        }
      } catch {
        // fall through to document root
      }
      const doc = (globalThis as Record<string, unknown>)["document"] as
        | { getElementById?: (id: string) => unknown; querySelector?: (sel: string) => unknown }
        | undefined;
      if (!doc) return null;
      const byId = typeof doc.getElementById === "function" ? doc.getElementById("root") : null;
      if (byId && typeof byId === "object") return byId as Record<string, unknown>;
      const bySel = typeof doc.querySelector === "function" ? doc.querySelector("#root") : null;
      return bySel && typeof bySel === "object" ? (bySel as Record<string, unknown>) : null;
    };
    const rootEl = rootOf();
    if (!rootEl) return out;
    const keys = Object.keys(rootEl);
    const fk = keys.find((k) => k.startsWith("__reactContainer")) || keys.find((k) => k.startsWith("__reactFiber"));
    if (!fk) return out;
    let entry = rootEl[fk] as Record<string, unknown> | null | undefined;
    const ancestors = new Set<unknown>();
    while (entry?.["return"] && !(entry["stateNode"] as Record<string, unknown> | undefined)?.["current"] && ancestors.size < 400 && !ancestors.has(entry)) {
      ancestors.add(entry);
      entry = entry["return"] as Record<string, unknown> | null | undefined;
    }
    if (entry?.["return"] && !(entry["stateNode"] as Record<string, unknown> | undefined)?.["current"]) {
      return out;
    }
    const committedRoot =
      (entry?.["stateNode"] as Record<string, unknown> | undefined)?.["current"] ||
      entry?.["current"] ||
      entry;
    const isRecord = (v: unknown): v is Record<string, unknown> => Boolean(v) && typeof v === "object";
    const statusIsRunning = (v: unknown): boolean =>
      typeof v === "string" && ["running", "starting", "in_progress", "in-progress"].includes(v.trim().toLowerCase());
    const strOf = (...vals: unknown[]): string => {
      for (const v of vals) {
        if (typeof v === "string" && v.trim()) return v.trim();
      }
      return "";
    };
    const isCompleteThread = (o: Record<string, unknown>): boolean => {
      const hasId = typeof o["id"] === "string" && o["id"].trim() !== "";
      const hasEnv = typeof o["environmentId"] === "string" && o["environmentId"].trim() !== "";
      const hasRunObj = isRecord(o["runtime"]) || isRecord(o["latestRun"]);
      return hasId && hasEnv && hasRunObj;
    };
    const inspectThread = (o: Record<string, unknown>): void => {
      if (!isCompleteThread(o)) return;
      if (o["deletedAt"] || o["archivedAt"] || o["deleted"] === true || o["archived"] === true) return;
      const threadEnv = String(o["environmentId"] || "").trim().toLowerCase();
      if (threadEnv !== expectedEnv) return;
      const runtime = isRecord(o["runtime"]) ? (o["runtime"] as Record<string, unknown>) : null;
      const latestRun = isRecord(o["latestRun"]) ? (o["latestRun"] as Record<string, unknown>) : null;
      const running =
        o["remoteWorking"] === true ||
        statusIsRunning(runtime?.["status"]) ||
        statusIsRunning(latestRun?.["status"]) ||
        statusIsRunning(o["runStatus"]);
      if (!running) return;
      const modelSelection = isRecord(o["modelSelection"]) ? (o["modelSelection"] as Record<string, unknown>) : null;
      const provider = strOf(
        modelSelection?.provider, modelSelection?.instanceId, o.providerInstanceId,
        modelSelection?.providerInstanceId, o.provider, o.driver, modelSelection?.driver,
      );
      const model = strOf(modelSelection?.model, o.model);
      if (!provider && !model) return;
      if (!out.some((t) => t.provider === provider && t.model === model)) out.push({ provider, model });
    };
    const inspectContainer = (value: unknown): void => {
      if (Array.isArray(value)) {
        for (const item of value) {
          if (isRecord(item)) inspectThread(item);
        }
        return;
      }
      if (isRecord(value)) inspectThread(value);
    };
    const seen = new Set<unknown>();
    const stack: unknown[] = committedRoot ? [committedRoot] : [];
    let visited = 0;
    while (stack.length && visited < 2500) {
      const node = stack.pop();
      if (!isRecord(node)) continue;
      if (seen.has(node)) continue;
      seen.add(node);
      visited++;
      if (node["sibling"]) stack.push(node["sibling"]);
      const props = isRecord(node["memoizedProps"]) ? (node["memoizedProps"] as Record<string, unknown>) : null;
      if (props) {
        const popout = isRecord(props["popout"]) ? (props["popout"] as Record<string, unknown>) : null;
        if (popout?.["threadRef"] || props["data-side-chat-pane"] != null) continue;
        inspectThread(props);
        try {
          for (const v of Object.values(props)) inspectContainer(v);
        } catch {
          // ignore hostile getters
        }
      }
      let hook: unknown = node["memoizedState"];
      const seenHooks = new Set<unknown>();
      for (let i = 0; i < 24 && isRecord(hook) && !seenHooks.has(hook); i++) {
        seenHooks.add(hook);
        const ms = hook["memoizedState"];
        inspectContainer(ms);
        if (isRecord(ms)) {
          try {
            for (const v of Object.values(ms)) inspectContainer(v);
          } catch {
            // ignore hostile getters
          }
        }
        hook = hook["next"];
      }
      if (node["child"]) stack.push(node["child"]);
    }
  } catch {
    return [];
  }
  return out;
}

export function collectRunningQuotaRingIds(
  stats: StatsSnapshot | null | undefined,
  activeProviderRaw: string,
  activeModelRaw: string,
  providerQuotas: QuotaRingProviderItem[],
  targetEnvironmentId?: string | null,
): string[] {
  const ids = new Set<string>();
  const addFor = (provider: string, model: string): void => {
    for (const id of resolveQuotaRingIdsForProvider(provider, model, providerQuotas)) ids.add(id);
  };
  const st = (stats || null) as Record<string, unknown> | null;
  const taskRuntime = st && typeof st["taskRuntime"] === "object" && st["taskRuntime"] !== null ? (st["taskRuntime"] as Record<string, unknown>) : null;
  const hasMainRunningFlag = typeof taskRuntime?.["mainRunning"] === "boolean";
  const mainRunning = hasMainRunningFlag
    ? taskRuntime!["mainRunning"] === true
    : Boolean(st?.["isRunning"] === true || taskRuntime?.["isRunning"] === true);
  const subs = Array.isArray(st?.["subagents"]) ? (st["subagents"] as Array<Record<string, unknown>>) : [];
  if (mainRunning) {
    addFor(activeProviderRaw, activeModelRaw);
    const statsProvider = typeof st?.["provider"] === "string" ? (st["provider"] as string) : "";
    const statsModel = typeof st?.["model"] === "string" ? (st["model"] as string) : "";
    if (statsProvider || statsModel) addFor(statsProvider || activeProviderRaw, statsModel || activeModelRaw);
  }
  for (const s of subs) {
    if (!s || typeof s !== "object") continue;
    const status = typeof s["status"] === "string" ? (s["status"] as string).trim().toLowerCase() : "";
    const completedAt = s["completedAt"] ?? s["completed_at"];
    const hasCompleted = completedAt != null && String(completedAt).trim() !== "";
    const running =
      s["isRunning"] === true ||
      (["running", "starting", "in_progress", "in-progress", "pending"].includes(status) && !hasCompleted);
    if (!running) continue;
    const modelSelection =
      s["modelSelection"] && typeof s["modelSelection"] === "object" ? (s["modelSelection"] as Record<string, unknown>) : null;
    const provider = strField(s, ["driver", "provider", "providerInstanceId", "instanceId"]) ||
      strField(modelSelection, ["provider", "instanceId", "providerInstanceId", "driver"]);
    const model = strField(s, ["model", "modelId", "selectedModel"]) || strField(modelSelection, ["model"]);
    if (provider || model) addFor(provider, model);
  }
  function strField(o: Record<string, unknown> | null, keys: string[]): string {
    if (!o) return "";
    for (const k of keys) {
      const v = o[k];
      if (typeof v === "string" && v.trim()) return v.trim();
    }
    return "";
  }
  for (const t of readRunningFiberProviders(targetEnvironmentId)) addFor(t.provider, t.model);
  return [...ids];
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
  now: number = Date.now(),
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
    if (/^(?:mo|month|monthly)$/.test(id) || String(win.kind || "").trim().toLowerCase() === "monthly") id = "monthly";
    if (/^(?:5h|5hour|fivehour)$/.test(id) || (id === "session" && duration === 300)) id = "5h";
    const standardDuration =
      id === "5h" ? 300 : id === "weekly" || win.kind === "weekly" ? 10080 : id === "monthly" ? 43200 : null;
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
    const isMuse = driverKey(provider) === "muse" || key === "muse";
    if (!isMuse) {
      if (!key || [...byInstance].some(([id, entry]) => entry.windows.size && (id === key || (key.includes("devin") && id.includes("devin"))))) {
        continue;
      }
      add(provider);
      continue;
    }
    if (!key) continue;
    const isSessionLike = (w: RendererQuotaWindow): boolean => {
      const kindLow = String(w.kind || "").trim().toLowerCase();
      const labelId = String(w.label || w.id || "");
      return (
        !isMonthlyWindow(w) &&
        kindLow !== "weekly" &&
        kindLow !== "daily" &&
        w.windowDurationMins !== 1440 &&
        !/weekly|周|daily|日额度/i.test(labelId)
      );
    };
    const extWindows = (Array.isArray(provider.usageLimits?.windows) ? provider.usageLimits.windows : []).filter(
      (win) => Number.isFinite(win?.usedPercent) && win.usedPercent >= 0 && win.usedPercent <= 100,
    );
    if (!extWindows.length) continue;
    const extCheckedAt = timestamp(provider.usageLimits?.checkedAt ?? provider.checkedAt) ?? 0;
    const existingEntry =
      byInstance.get(key) || [...byInstance.values()].find((entry) => driverKey(entry.provider) === "muse") || null;
    if (!existingEntry || !existingEntry.windows.size) {
      add(provider);
      continue;
    }
    let changed = false;
    for (const extWin of extWindows) {
      const extSampleTime = timestamp(extWin.checkedAt) ?? extCheckedAt;
      let match: [string, { window: RendererQuotaWindow; checkedAt: number }] | undefined;
      let sessionMatches: Array<[string, { window: RendererQuotaWindow; checkedAt: number }]> = [];
      if (isSessionLike(extWin)) {
        sessionMatches = [...existingEntry.windows.entries()]
          .filter(([, sample]) => isSessionLike(sample.window))
          .sort((a, b) => {
            if (b[1].checkedAt !== a[1].checkedAt) return b[1].checkedAt - a[1].checkedAt;
            return (b[1].window.windowDurationMins != null ? 1 : 0) - (a[1].window.windowDurationMins != null ? 1 : 0);
          });
        match = sessionMatches[0];
      } else {
        const targetKey = windowKey(extWin, "");
        const prevSample = existingEntry.windows.get(targetKey);
        if (prevSample) match = [targetKey, prevSample];
      }
      if (!match) {
        existingEntry.windows.set(windowKey(extWin, ""), { window: extWin, checkedAt: extSampleTime });
        changed = true;
        continue;
      }
      const [prevKey, prevSample] = match;
      const prevResetMs = parseQuotaResetMs(prevSample.window.resetsAt);
      const extResetMs = parseQuotaResetMs(extWin.resetsAt);
      const prevExpiredAndExtFresh = prevResetMs != null && prevResetMs < now - 60_000 && extResetMs != null && extResetMs > now;
      const isFresher = extSampleTime > prevSample.checkedAt || prevExpiredAndExtFresh;
      if (!isFresher) continue;
      const nativeDuration =
        prevSample.window.windowDurationMins != null
          ? prevSample.window.windowDurationMins
          : sessionMatches.find(([, sample]) => sample.window.windowDurationMins != null)?.[1].window.windowDurationMins;
      const mergedWin: RendererQuotaWindow =
        nativeDuration != null ? { ...extWin, windowDurationMins: nativeDuration } : extWin;
      const nextKey = windowKey(mergedWin, "");
      if (sessionMatches.length) {
        for (const [k] of sessionMatches) existingEntry.windows.delete(k);
      }
      if (prevKey !== nextKey) existingEntry.windows.delete(prevKey);
      existingEntry.windows.set(nextKey, { window: mergedWin, checkedAt: Math.max(extSampleTime, prevSample.checkedAt) });
      changed = true;
    }
    if (changed && existingEntry.provider) {
      if (extCheckedAt > existingEntry.checkedAt) existingEntry.checkedAt = extCheckedAt;
      const prevCheckedAt = existingEntry.provider.usageLimits?.checkedAt;
      existingEntry.provider = {
        ...existingEntry.provider,
        planName: existingEntry.provider.planName || provider.planName,
        usageLimits: {
          ...existingEntry.provider.usageLimits,
          checkedAt: timestamp(prevCheckedAt) != null && timestamp(prevCheckedAt)! >= extCheckedAt ? prevCheckedAt : extCheckedAt || prevCheckedAt,
          windows: existingEntry.provider.usageLimits.windows,
        },
      };
    }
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
  return mergeUsageLimitProviders(current, [], eligible, now);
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
      primaryMonthly: null,
      primaryWeekly: null,
      primaryFiveHour: null,
      providerQuotas: [],
      runningQuotaRingIds: [],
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

  const isWeeklyQuotaWindow = (
    w: { id?: string | null; kind?: string | null; label?: string | null; windowDurationMins?: number | null } | null | undefined,
  ): boolean => {
    if (!w || isMonthlyWindow(w)) return false;
    const kind = String(w.kind || "").trim().toLowerCase();
    if (kind === "weekly") return true;
    if (kind === "fivehour" || kind === "five_hour" || kind === "5h" || kind === "daily" || kind === "session") {
      return false;
    }
    if (typeof w.windowDurationMins === "number" && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0) {
      return w.windowDurationMins >= 7 * 1440;
    }
    return /(?:^|[\s_-])(?:weekly|week)(?:$|[\s_-])|每周|周额度|周限额|(?:^|[\s·(（])周(?!期)/i.test(
      `${w.id || ""} ${w.label || ""}`,
    );
  };

  const toWinItem = (w: RendererQuotaWindow | null | undefined, prefix = "", burnScope = ""): QuotaWindowItem | null => {
    if (!w || typeof w.usedPercent !== "number" || !Number.isFinite(w.usedPercent) || w.usedPercent < 0 || w.usedPercent > 100) return null;
    const rem = Math.round(100 - w.usedPercent);
    const resetsAtMs = parseQuotaResetMs(w.resetsAt);
    const durationMins = quotaWindowDurationMins(w);
    let remainingTimePct: number | null = null;
    let paceRatio: number | null = null;
    let tone: QuotaWindowItem["tone"] = rem >= 50 ? "ok" : rem >= 20 ? "mid" : "err";
    const nowMs = Date.now();
    // Stale reset timestamp (>60s in the past, e.g. epoch-seconds misread as 1970) degrades to static 3-tier tone.
    const hasFreshResetTime = resetsAtMs != null && resetsAtMs > nowMs - 60_000;
    if (resetsAtMs != null && hasFreshResetTime && Number.isFinite(durationMins) && durationMins > 0) {
      const rawTimePct = Math.max(0, Math.min(100, ((resetsAtMs - nowMs) / (durationMins * 60_000)) * 100));
      remainingTimePct = Math.round(rawTimePct);
      paceRatio = rawTimePct > 0 ? Math.round((rem / rawTimePct) * 100) / 100 : 0;
      const allowPlenty = isMonthlyWindow(w) || isWeeklyQuotaWindow(w);
      if (rem <= 0) {
        tone = "err";
      } else if (rawTimePct <= 0.5) {
        tone = allowPlenty ? "plenty" : "ok";
      } else {
        const ratio = rem / rawTimePct;
        tone = ratio >= 1.5 ? (allowPlenty ? "plenty" : "ok") : ratio >= 0.85 ? "ok" : ratio >= 0.5 ? "mid" : "err";
      }
    }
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
      resetsAtMs,
      remainingTimePct,
      paceRatio,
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

  const isWeeklyWindow = (w: QuotaWindowItem): boolean => isWeeklyQuotaWindow(w);
  const isAgyClaudeWindow = (w: QuotaWindowItem): boolean =>
    /claude|gpt|3p/i.test(String(w.label || "")) || /claude|gpt|3p/i.test(String(w.id || ""));
  const isAgyGeminiWindow = (w: QuotaWindowItem): boolean => /gemini/i.test(String(w.label || "")) || /gemini/i.test(String(w.id || ""));

  const isThirdPartyModel = /opus|sonnet|haiku|claude|gpt|o1\b|o3\b|o4\b/i.test(activeModelRaw);
  let primaryMonthly: QuotaWindowItem | null = null;
  const monthlyCandidates = currentWindows.filter(isMonthlyWindow);
  if (monthlyCandidates.length === 1) {
    primaryMonthly = monthlyCandidates[0] || null;
  } else if (monthlyCandidates.length > 1) {
    primaryMonthly =
      (isThirdPartyModel
        ? monthlyCandidates.find(isAgyClaudeWindow) || monthlyCandidates.find(isAgyGeminiWindow)
        : monthlyCandidates.find(isAgyGeminiWindow) || monthlyCandidates.find(isAgyClaudeWindow)) ||
      monthlyCandidates[0] ||
      null;
  }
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
      const gemMonthly = geminiPool.find(isMonthlyWindow) || null;
      const gemWeekly = geminiPool.find(isWeeklyWindow) || null;
      const gemFive = selectHudFiveHourWindow(geminiPool.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
      const claudeMonthly = claudePool.find(isMonthlyWindow) || null;
      const claudeWeekly = claudePool.find(isWeeklyWindow) || null;
      const claudeFive = selectHudFiveHourWindow(claudePool.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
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
      if (gemMonthly || gemWeekly || gemFive) {
        providerQuotas.push({
          instanceId: claudePool.length ? `${instanceId}:gemini` : instanceId,
          providerInstanceId: instanceId,
          driver: "antigravity",
          logoKey: "antigravity",
          name: claudePool.length ? `${pName} · Gemini` : pName,
          monthly: gemMonthly,
          weekly: gemWeekly,
          fiveHour: gemFive,
          ...agyManualMeta,
        });
      }
      if (claudeMonthly || claudeWeekly || claudeFive) {
        providerQuotas.push({
          instanceId: `${instanceId}:claude`,
          providerInstanceId: instanceId,
          driver: "antigravity-claude",
          logoKey: "antigravity-claude",
          name: `${pName} · Claude`,
          monthly: claudeMonthly,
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
      let monthly = p === activeProv ? primaryMonthly : windows.find(isMonthlyWindow) || null;
      let weekly = p === activeProv ? primaryWeekly : windows.find(isWeeklyWindow) || null;
      let fiveHour = selectHudFiveHourWindow(windows.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
      if (!fiveHour && logoKey === "devin") {
        fiveHour =
          windows.find(
            (w) => !isMonthlyWindow(w) && !isWeeklyWindow(w) && (String(w.kind || "").toLowerCase() === "daily" || w.windowDurationMins === 1440),
          ) || null;
      }
      if (!monthly && !weekly && !fiveHour && windows.length) {
        const isExplicitBudgetWindow = (w: QuotaWindowItem): boolean =>
          ["monthly", "daily", "credits", "acu"].includes(String(w.kind || "").toLowerCase()) ||
          /monthly|month|daily|acu|credit|月/i.test(`${w.id || ""} ${w.label || ""}`);
        const budgetWindows = windows
          .filter(isExplicitBudgetWindow)
          .filter((w) => !isMonthlyWindow(w))
          .sort((a, b) => (Number(b.windowDurationMins) || 0) - (Number(a.windowDurationMins) || 0));
        weekly = budgetWindows[0] || null;
        fiveHour = budgetWindows[1] || null;
      }
      if (monthly || weekly || fiveHour) {
        providerQuotas.push({ instanceId, driver, logoKey, name: pName, monthly, weekly, fiveHour });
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
      monthly: null,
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

  const runningQuotaRingIds = collectRunningQuotaRingIds(
    stats,
    activeProviderRaw,
    activeModelRaw,
    providerQuotas,
    environmentId === null ? null : quotaEnvironment,
  );

  return {
    primaryMonthly,
    primaryWeekly,
    primaryFiveHour: selectHudFiveHourWindow(currentWindows.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w))),
    providerQuotas,
    activeQuotaRingId,
    runningQuotaRingIds,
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
