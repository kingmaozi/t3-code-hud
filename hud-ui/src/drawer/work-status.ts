import { esc, formatRuntimeMs, hubThemes, storageGet, storageSet } from "./helpers";
import type {
  DrawerRuntime,
  HubLang,
  TsrRouterLike,
  WorkStatusBucket,
  WorkStatusFilter,
  WorkStatusItem,
  WorkStatusSnapshot,
} from "./types";

type Rec = Record<string, unknown>;

export interface WorkStatusClassifyContext {
  readonly currentEnvironmentId?: string;
  readonly currentThreadId?: string;
  readonly isCurrentRoute?: boolean;
  readonly nowMs?: number;
}

export interface WorkStatusRenderModel {
  readonly items: readonly WorkStatusItem[];
  readonly filter: WorkStatusFilter;
  readonly collapsed: boolean;
  readonly lang: HubLang;
  readonly theme?: string;
  readonly nowMs?: number;
}

export interface WorkStatusModule {
  start: () => void;
  mount: () => boolean;
  refresh: (force?: boolean) => void;
  scheduleRefresh: (force?: boolean) => void;
  syncTheme: () => void;
  handleClick: (event: Event) => void;
  destroy: () => void;
}

export interface WorkStatusDeps {
  readonly findRouter?: () => TsrRouterLike | null;
}

const WS_POLL_MS = 1500;
const WS_BFS_MAX = 12000;
const WS_UP_MAX = 400;
const WS_CACHE_MS = 350;
const WS_COLLAPSED_KEY = "t3-hub-work-status-collapsed-v1";
const WS_TICK_MS = 1000;
const WS_BUCKET_ORDER: Readonly<Record<WorkStatusBucket, number>> = { failed: 0, waiting: 1, working: 2, unread: 3 };
const WS_SUB_ICON =
  '<svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m12 2 9 5-9 5-9-5 9-5Z"/><path d="m3 12 9 5 9-5"/><path d="m3 17 9 5 9-5"/></svg>';
const WS_CHEVRON_ICON =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7"/></svg>';

function asRec(value: unknown): Rec | null {
  return value && typeof value === "object" ? (value as Rec) : null;
}

function str(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function num(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  return Number.isFinite(n) ? n : 0;
}

const MIN_VALID_EPOCH_MS = 946684800000;

function parseMs(value: unknown): number {
  if (typeof value === "number") return Number.isFinite(value) && value > 0 ? value : 0;
  if (typeof value !== "string") return 0;
  const trimmed = value.trim();
  if (!trimmed) return 0;
  if (/^[+-]?\d+(?:\.\d+)?$/.test(trimmed)) {
    const n = Number(trimmed);
    return Number.isFinite(n) && n >= MIN_VALID_EPOCH_MS ? n : 0;
  }
  const t = Date.parse(trimmed);
  return Number.isFinite(t) && t >= MIN_VALID_EPOCH_MS ? t : 0;
}

function parseEpochMs(value: unknown): number {
  const ms = parseMs(value);
  return ms >= MIN_VALID_EPOCH_MS ? ms : 0;
}

function threadIdOf(t: Rec): string {
  return str(t.id) || str(t.threadId);
}

function runStatusOf(t: Rec): string {
  const lr = asRec(t.latestRun);
  return str(t.runStatus) || str(t.status) || str(t.state) || str(lr?.runStatus) || str(lr?.status) || str(lr?.state);
}

function latestRunStatusOf(t: Rec): string {
  const lr = asRec(t.latestRun);
  return str(lr?.status) || str(lr?.state) || str(lr?.runStatus);
}

function runningSubagentCountOf(t: Rec): number {
  const lr = asRec(t.latestRun);
  const raw = num(t.runningSubagentCount) || num(lr?.runningSubagentCount);
  return Math.max(0, Math.floor(raw));
}

function hasPendingBackground(t: Rec): boolean {
  const lr = asRec(t.latestRun);
  const bg = t.pendingBackgroundTasks ?? lr?.pendingBackgroundTasks;
  return Array.isArray(bg) && bg.length > 0;
}

function isFailedStatus(status: string): boolean {
  const s = status.toLowerCase();
  return s === "failed" || s === "error";
}

function isActiveRuntimeStatus(status: string): boolean {
  const s = status.toLowerCase();
  return s === "running" || s === "working" || s === "in_progress" || s === "streaming";
}

function isFinishedRunStatus(status: string): boolean {
  const s = status.toLowerCase();
  return s === "completed" || s === "failed" || s === "error" || s === "cancelled" || s === "aborted" || s === "stopped";
}

type TerminalSource = "runtime" | "latestRun";

function resolveTerminalSource(t: Rec): TerminalSource {
  const lr = asRec(t.latestRun);
  const runtime = asRec(t.runtime);
  const lrs = latestRunStatusOf(t).toLowerCase();
  const rs = runStatusOf(t).toLowerCase();
  const runtimeStatus = str(runtime?.status).toLowerCase();
  const runtimeFailed = isFailedStatus(runtimeStatus);
  if (!runtimeFailed) return "latestRun";
  const lrEventMs =
    parseMs(lr?.completedAt) || parseMs(lr?.updatedAt) || parseMs(lr?.startedAt) || parseMs(t.completedAt);
  // 仅真实终态 latestRun（或一份真实终态 runStatus）或带有效时间戳的
  // latestRun 才配压过带时间戳的 runtime failed；"idle" 一类无时间戳
  // 占位状态不得把真实 runtime 失败吞掉。
  const lrHasTerminal = isFinishedRunStatus(lrs) || isFinishedRunStatus(rs) || lrEventMs > 0;
  if (!lrHasTerminal) return "runtime";
  const rtEventMs = parseMs(runtime?.updatedAt);
  if (lrEventMs > 0 && rtEventMs > 0) {
    return rtEventMs > lrEventMs ? "runtime" : "latestRun";
  }
  return "latestRun";
}

function currentTaskRuntimeStartedMs(t: Rec, isCurrent: boolean): number {
  if (!isCurrent) return 0;
  try {
    let detail: Rec | null = null;
    try {
      detail = asRec((window as unknown as Rec)?.__t3HudLastTaskRuntime);
    } catch {
      detail = null;
    }
    if (!detail) detail = asRec((globalThis as unknown as Rec)?.__t3HudLastTaskRuntime);
    if (!detail || detail.ok === false) return 0;
    const detailInstance = str(detail.instanceId);
    if (detailInstance) {
      let activeInstance = "";
      try {
        activeInstance = str((window as unknown as Rec)?.__t3HudActiveInstanceId);
      } catch {
        activeInstance = "";
      }
      if (activeInstance && detailInstance !== activeInstance) return 0;
    }
    const detailThreadId = str(detail.threadId);
    if (!detailThreadId || detailThreadId !== threadIdOf(t)) return 0;
    const detailEnv = str(detail.environmentId);
    const threadEnv = str(t.environmentId);
    if (detailEnv && threadEnv && detailEnv !== threadEnv) return 0;
    const tr = asRec(detail.taskRuntime);
    if (!tr || tr.isRunning !== true) return 0;
    return parseEpochMs(tr.startedAtMs);
  } catch {
    return 0;
  }
}

function elapsedSinceMsOf(t: Rec, bucket: WorkStatusBucket, needsInput: boolean, isCurrent = false): number {
  if (bucket !== "working" && bucket !== "waiting") return 0;
  // 当前会话先与聊天框上方 runtime 胶囊（#t3-hub-runtime-pill）共用
  // window.__t3HudLastTaskRuntime.taskRuntime.startedAtMs，保证同秒同步；
  // 其余 working/waiting（含远端跨隧道）优先线程自身的
  // latestUserAuthoredMessageAt——本机实测它与 startedAtMs 毫秒级一致。
  const currentStartedMs = currentTaskRuntimeStartedMs(t, isCurrent);
  if (currentStartedMs > 0) return currentStartedMs;
  const latestUserMs = parseEpochMs(t.latestUserAuthoredMessageAt);
  const lr = asRec(t.latestRun);
  const runtime = asRec(t.runtime);
  const lrs = latestRunStatusOf(t);
  const lrActive = !isFinishedRunStatus(lrs);
  if (bucket === "waiting") {
    if (needsInput) {
      return (
        latestUserMs ||
        parseEpochMs(t.pendingUserInputAt) ||
        parseEpochMs(runtime?.activityStartedAt) ||
        parseEpochMs(t.waitingSince) ||
        parseEpochMs(t.runStartedAt) ||
        (lrActive ? parseEpochMs(lr?.waitingSince) || parseEpochMs(lr?.startedAt) || parseEpochMs(lr?.startedMs) : 0) ||
        parseEpochMs(t.updatedAt) ||
        parseEpochMs(t.startedAt) ||
        parseEpochMs(t.startedMs) ||
        0
      );
    }
    const waitingForSub = runningSubagentCountOf(t) > 0 || hasPendingBackground(t);
    return (
      latestUserMs ||
      parseEpochMs(runtime?.activityStartedAt) ||
      parseEpochMs(t.waitingSince) ||
      parseEpochMs(t.runStartedAt) ||
      (lrActive ? parseEpochMs(lr?.waitingSince) || parseEpochMs(lr?.startedAt) || parseEpochMs(lr?.startedMs) : 0) ||
      (waitingForSub ? parseEpochMs(lr?.completedAt) || parseEpochMs(runtime?.updatedAt) : 0) ||
      parseEpochMs(t.updatedAt) ||
      parseEpochMs(t.startedAt) ||
      parseEpochMs(t.startedMs) ||
      0
    );
  }
  return (
    latestUserMs ||
    parseEpochMs(runtime?.activityStartedAt) ||
    parseEpochMs(t.runStartedAt) ||
    (lrActive ? parseEpochMs(lr?.startedAt) || parseEpochMs(lr?.requestedAt) || parseEpochMs(lr?.createdAt) || parseEpochMs(lr?.startedMs) : 0) ||
    parseEpochMs(t.pendingUserInputAt) ||
    parseEpochMs(t.updatedAt) ||
    parseEpochMs(t.startedAt) ||
    parseEpochMs(t.startedMs) ||
    0
  );
}

function errorTextOf(t: Rec): string {
  const lr = asRec(t.latestRun);
  const runtime = asRec(t.runtime);
  if (resolveTerminalSource(t) === "runtime") {
    return str(runtime?.lastError);
  }
  const runtimeStatus = str(runtime?.status).toLowerCase();
  return str(lr?.error) || (isFailedStatus(runtimeStatus) ? str(runtime?.lastError) : "");
}

export function classifyWorkStatusThread(
  t: Rec,
  ctx: WorkStatusClassifyContext = {},
): { readonly bucket: WorkStatusBucket; readonly needsInput: boolean } | null {
  if (t.deletedAt || t.archivedAt || t.delegatedFrom) return null;
  const lineage = asRec(t.lineage);
  if (lineage?.parentThreadId) {
    const rel = str(lineage.relationshipToParent).toLowerCase();
    const isFork = rel === "fork" || (Boolean(t.forkedFrom) && rel !== "subagent");
    if (!isFork) return null;
  }
  const threadId = threadIdOf(t);
  if (!threadId) return null;
  const environmentId = str(t.environmentId);
  const isCurrent =
    ctx.isCurrentRoute ??
    Boolean(
      ctx.currentThreadId &&
        threadId === ctx.currentThreadId &&
        (!ctx.currentEnvironmentId || !environmentId || environmentId === ctx.currentEnvironmentId),
    );
  const rs = runStatusOf(t);
  const lrs = latestRunStatusOf(t);
  const lrForCompleted = asRec(t.latestRun);
  const runtimeRec = asRec(t.runtime);
  const runtimeStatus = str(runtimeRec?.status).toLowerCase();
  const nowMs = ctx.nowMs ?? Date.now();
  const snoozed = parseMs(t.snoozedUntil) > nowMs;
  const needsInput = Boolean(t.hasPendingApprovals || t.hasPendingUserInput || t.pendingSubagentRequest || t.hasActionableProposedPlan);
  const ownRunning =
    t.isOwnRunning === true ||
    t.remoteWorking === true ||
    rs === "running" ||
    rs === "starting" ||
    rs === "queued" ||
    lrs === "running" ||
    lrs === "queued" ||
    isActiveRuntimeStatus(runtimeStatus);
  const waitingBySubagents = runningSubagentCountOf(t) > 0 && !ownRunning;
  if (
    needsInput ||
    Boolean(t.blockedOnThreadWait) ||
    hasPendingBackground(t) ||
    rs === "waiting" ||
    rs === "waiting_for_children" ||
    waitingBySubagents
  ) {
    return { bucket: "waiting", needsInput };
  }
  if (ownRunning) {
    return { bucket: "working", needsInput: false };
  }
  const terminalSource = resolveTerminalSource(t);
  const isFailed =
    terminalSource === "runtime" ? isFailedStatus(runtimeStatus) : isFailedStatus(lrs) || isFailedStatus(rs);
  const visitedMs = parseMs(t.lastVisitedAt);
  if (isFailed) {
    const failedMs =
      terminalSource === "runtime"
        ? parseMs(runtimeRec?.updatedAt)
        : parseMs(lrForCompleted?.completedAt) || parseMs(lrForCompleted?.updatedAt) || parseMs(t.updatedAt);
    if (!t.settledAt && !snoozed && (isCurrent || visitedMs === 0 || (failedMs > 0 && failedMs > visitedMs))) {
      return { bucket: "failed", needsInput: false };
    }
    return null;
  }
  const completedAt = lrForCompleted?.completedAt ?? t.completedAt ?? null;
  const completedMs = parseMs(completedAt) || parseMs(t.completedAt);
  const completedUnread =
    completedMs > 0
      ? completedMs > visitedMs
      : lrs === "completed" && (visitedMs === 0 || parseMs(lrForCompleted?.updatedAt ?? t.updatedAt) > visitedMs);
  if (!isCurrent && !t.settledAt && !snoozed && completedUnread) {
    return { bucket: "unread", needsInput: false };
  }
  return null;
}

export function buildWorkStatusItems(
  snapshot: WorkStatusSnapshot,
  ctx: WorkStatusClassifyContext = {},
): WorkStatusItem[] {
  const projectLabels = new Map<string, string>();
  for (const p of snapshot.projects) {
    const env = str(p.environmentId);
    const pid = str(p.id) || str(p.projectId);
    const title = str(p.title) || str(p.name);
    if (pid && title) {
      projectLabels.set(`${env}:${pid}`, title);
      if (!env) projectLabels.set(`:${pid}`, title);
    }
  }
  const classified: Array<{ t: Rec; bucket: WorkStatusBucket; needsInput: boolean }> = [];
  const envSet = new Set<string>();
  for (const raw of snapshot.threads) {
    const t = asRec(raw);
    if (!t) continue;
    const result = classifyWorkStatusThread(t, ctx);
    if (!result) continue;
    classified.push({ t, ...result });
    const env = str(t.environmentId);
    if (env) envSet.add(env);
  }
  const byKey = new Map<string, WorkStatusItem>();
  for (const { t, bucket, needsInput } of classified) {
    const threadId = threadIdOf(t);
    const environmentId = str(t.environmentId);
    const key = `${environmentId}:${threadId}`;
    if (byKey.has(key)) continue;
    const projectId = str(t.projectId) || str(t.project_id);
    const projectLabel =
      projectLabels.get(`${environmentId}:${projectId}`) || projectLabels.get(`:${projectId}`) || str(t.__wsProjectLabel) || "";
    const environmentLabel =
      snapshot.environmentLabels.get(environmentId) || str(t.__wsEnvLabel) || str(t.environmentLabel) || "";
    const isCurrent =
      ctx.isCurrentRoute ??
      Boolean(
        ctx.currentThreadId &&
          threadId === ctx.currentThreadId &&
          (!ctx.currentEnvironmentId || !environmentId || environmentId === ctx.currentEnvironmentId),
      );
    const lr = asRec(t.latestRun);
    const runtime = asRec(t.runtime);
    const sortMs =
      parseMs(t.updatedAt) ||
      parseMs(lr?.updatedAt) ||
      parseMs(lr?.completedAt) ||
      parseMs(t.completedAt) ||
      parseMs(t.lastActivityAt) ||
      parseMs(runtime?.updatedAt);
    byKey.set(key, {
      environmentId,
      threadId,
      title: str(t.title) || str(t.name) || str(t.__wsTitle),
      bucket,
      needsInput,
      projectLabel,
      environmentLabel,
      showEnvironmentLabel: Boolean(
        environmentLabel && (envSet.size > 1 || (ctx.currentEnvironmentId && environmentId !== ctx.currentEnvironmentId)),
      ),
      runningSubagents: runningSubagentCountOf(t),
      sortMs,
      isCurrent,
      elapsedSinceMs: elapsedSinceMsOf(t, bucket, needsInput, isCurrent),
      errorText: bucket === "failed" ? errorTextOf(t) : "",
    });
  }
  return [...byKey.values()].sort((a, b) => {
    const byBucket = WS_BUCKET_ORDER[a.bucket] - WS_BUCKET_ORDER[b.bucket];
    if (byBucket !== 0) return byBucket;
    if (a.sortMs !== b.sortMs) return b.sortMs - a.sortMs;
    return a.threadId < b.threadId ? -1 : a.threadId > b.threadId ? 1 : 0;
  });
}

function isThreadLike(value: unknown): boolean {
  const rec = asRec(value);
  return Boolean(rec && ("latestRun" in rec || "isOwnRunning" in rec || "runtime" in rec) && "environmentId" in rec && "projectId" in rec);
}

function isProjectLike(value: unknown): boolean {
  const rec = asRec(value);
  return Boolean(rec && "workspaceRoot" in rec && "environmentId" in rec && "title" in rec);
}

function isRouterLike(value: unknown): boolean {
  const rec = asRec(value);
  return Boolean(rec && typeof rec.navigate === "function" && rec.state);
}

function fiberKeyOf(host: Rec): string | null {
  const keys = Object.keys(host);
  return keys.find((k) => k.startsWith("__reactContainer")) || keys.find((k) => k.startsWith("__reactFiber")) || null;
}

function fiberOfElement(el: unknown): Rec | null {
  const host = asRec(el);
  if (!host) return null;
  try {
    const key = fiberKeyOf(host);
    return key ? asRec(host[key]) : null;
  } catch {
    return null;
  }
}

function committedRootFromFiber(entry: Rec): Rec | null {
  const directCurrent = asRec(asRec(entry.stateNode)?.current) || asRec(entry.current);
  if (directCurrent) return directCurrent;
  const seen = new Set<unknown>();
  let cur: Rec = entry;
  for (let i = 0; i < WS_UP_MAX && !seen.has(cur); i++) {
    seen.add(cur);
    const committed = asRec(asRec(cur.stateNode)?.current);
    if (committed) return committed;
    const parent = asRec(cur.return);
    if (!parent) return cur;
    cur = parent;
  }
  return asRec(asRec(cur.stateNode)?.current) || (!cur.return ? cur : null);
}

function committedRootFiber(doc: Document): Rec | null {
  try {
    const rootHost = doc.getElementById?.("root") || doc.querySelector?.("#root");
    const rootEntry = rootHost ? fiberOfElement(rootHost) : null;
    if (rootEntry) {
      const committed = committedRootFromFiber(rootEntry);
      if (committed) return committed;
    }
    const sidebar = doc.querySelector?.('[data-sidebar="sidebar"]');
    const sidebarEntry = sidebar ? fiberOfElement(sidebar) : null;
    return sidebarEntry ? committedRootFromFiber(sidebarEntry) : null;
  } catch {
    return null;
  }
}

export function extractWorkStatusSnapshot(doc: Document = document): WorkStatusSnapshot {
  const threadByKey = new Map<string, Rec>();
  const projectByKey = new Map<string, Rec>();
  const environmentLabels = new Map<string, string>();
  let router: unknown = null;

  // Committed arrays carry run data while row props can supply labels and
  // partial run fields. Fill gaps without mutating host records or replacing
  // explicit false/zero with a less authoritative value from a DOM row.
  const mergeFields = (existing: Rec, extra: Rec): Rec => ({
    ...extra,
    ...Object.fromEntries(Object.entries(existing).filter(([, v]) => v != null && v !== "")),
  });
  const collectThread = (thread: Rec, props?: Rec): void => {
    const tid = threadIdOf(thread);
    if (!tid) return;
    const env = str(thread.environmentId) || str(props?.environmentId);
    const key = `${env}:${tid}`;
    const prev = threadByKey.get(key);
    const next = props ? {
      ...thread, environmentId: env,
      __wsProjectLabel: str(props.projectDisplayName),
      __wsEnvLabel: str(props.environmentLabel),
    } : thread;
    if (prev === next) return;
    if (!prev) {
      threadByKey.set(key, next);
      return;
    }
    const merged = mergeFields(prev, next);
    const oldRun = asRec(prev.latestRun);
    const newRun = asRec(next.latestRun);
    if (oldRun && newRun) merged.latestRun = mergeFields(oldRun, newRun);
    const oldRuntime = asRec(prev.runtime);
    const newRuntime = asRec(next.runtime);
    if (oldRuntime && newRuntime) merged.runtime = mergeFields(oldRuntime, newRuntime);
    threadByKey.set(key, merged);
  };
  const collectRow = (props: Rec | null): void => {
    const thread = asRec(props?.thread);
    if (props && thread) collectThread(thread, props);
  };

  const inspectValue = (value: unknown): void => {
    try {
      if (Array.isArray(value)) {
        if (value.length > 0 && value.slice(0, 3).some(isThreadLike)) {
          for (const item of value) {
            const rec = asRec(item);
            if (!rec || !isThreadLike(rec)) continue;
            collectThread(rec);
          }
        } else if (value.length > 0 && value.slice(0, 3).some(isProjectLike)) {
          for (const item of value) {
            const rec = asRec(item);
            if (!rec || !isProjectLike(rec)) continue;
            const pid = str(rec.id) || str(rec.projectId);
            if (!pid) continue;
            const key = `${str(rec.environmentId)}:${pid}`;
            if (!projectByKey.has(key)) projectByKey.set(key, rec);
          }
        }
        return;
      }
      if (Object.prototype.toString.call(value) === "[object Map]") {
        for (const [k, v] of (value as Map<unknown, unknown>).entries()) {
          const rec = asRec(v);
          if (!rec) continue;
          if ("serverConfig" in rec || "entry" in rec) {
            const cfg = asRec(rec.serverConfig);
            const entry = asRec(rec.entry);
            const envObj = asRec(cfg?.environment);
            const label = str(envObj?.label) || str(entry?.label) || str(cfg?.label) || "";
            if (typeof k === "string" && k && (!environmentLabels.has(k) || (!environmentLabels.get(k) && label))) {
              environmentLabels.set(k, label);
            }
          }
        }
        return;
      }
      if (!router && isRouterLike(value)) router = value;
    } catch {
      // ignore hostile getters in native props
    }
  };

  const inspectRecord = (raw: unknown): void => {
    const rec = asRec(raw);
    if (!rec) return;
    if (!router && isRouterLike(rec)) router = rec;
    try {
      for (const v of Object.values(rec)) inspectValue(v);
    } catch {
      // ignore hostile getters in native props
    }
  };

  const inspectFiber = (fiber: Rec): void => {
    const props = asRec(fiber.memoizedProps);
    if ((asRec(props?.popout)?.threadRef as unknown) && props?.popout) return;
    collectRow(props);
    inspectRecord(fiber.memoizedProps);
    inspectRecord(fiber.pendingProps);
    let hook: unknown = fiber.memoizedState;
    const seenHooks = new Set<unknown>();
    for (let i = 0; i < 24 && hook && typeof hook === "object" && !seenHooks.has(hook); i++) {
      seenHooks.add(hook);
      const h = asRec(hook);
      if (!h) break;
      inspectValue(h.memoizedState);
      inspectRecord(h.memoizedState);
      hook = h.next;
    }
  };

  const seen = new Set<unknown>();
  try {
    const top = committedRootFiber(doc);
    if (top) {
      const queue: Rec[] = [top];
      for (let head = 0; head < queue.length && seen.size < WS_BFS_MAX; head++) {
        const fiber = queue[head];
        if (!fiber || seen.has(fiber)) continue;
        seen.add(fiber);
        inspectFiber(fiber);
        const child = asRec(fiber.child);
        const sibling = asRec(fiber.sibling);
        const props = asRec(fiber.memoizedProps);
        const isPopout = Boolean(props?.popout && asRec(props.popout)?.threadRef);
        if (child && !isPopout) queue.push(child);
        if (sibling) queue.push(sibling);
      }
    }
  } catch {
    // fall through to DOM fallback below
  }

  const hasFiberThreads = threadByKey.size > 0;
  try {
    const rows = doc.querySelectorAll?.('[data-testid="sidebar-row-folder"], [data-sidebar-row]') || [];
    rows.forEach((row) => {
      const fiber = fiberOfElement(row);
      // React can leave the DOM expando pointing at the previous alternate.
      // Both cases below already contributed their committed row above.
      if (!fiber || seen.has(fiber) || seen.has(fiber.alternate)) return;
      collectRow(asRec(fiber.memoizedProps) || asRec(fiber.pendingProps));
    });
  } catch {
    // Keep the committed tree snapshot if the sidebar is being unmounted.
  }

  const threads = [...threadByKey.values()];
  const projects = [...projectByKey.values()];
  return { threads, projects, environmentLabels, router, source: hasFiberThreads ? "fiber" : threads.length ? "fallback" : "none" };
}

export function navigateToWorkStatusThread(
  environmentId: string,
  threadId: string,
  router: unknown,
  doc: Document = document,
  loc: Location = location,
): boolean {
  let navigated = false;
  const fallbackHash = (): void => {
    try {
      loc.hash = `#/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
    } catch {
      // ignore locked location in tests/hosts
    }
  };
  try {
    const rec = asRec(router);
    if (rec && typeof rec.navigate === "function" && rec.state) {
      const result = (rec.navigate as (opts: unknown) => unknown)({
        to: "/$environmentId/$threadId",
        params: { environmentId, threadId },
      });
      navigated = true;
      if (result && typeof (result as { catch?: unknown }).catch === "function") {
        (result as Promise<unknown>).catch(() => fallbackHash());
      }
    }
  } catch {
    navigated = false;
  }
  if (!navigated) fallbackHash();
  try {
    const key = `${environmentId}:${threadId}`;
    const css = (globalThis as { CSS?: { escape?: (s: string) => string } }).CSS;
    const escaped =
      css && typeof css.escape === "function" ? css.escape(key) : key.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
    const row = doc.querySelector?.(`[data-sidebar-row="${escaped}"]`);
    const el = row as (HTMLElement & { scrollIntoView?: (opts?: unknown) => void }) | null;
    el?.scrollIntoView?.({ block: "nearest", behavior: "smooth" });
  } catch {
    // sidebar sync is best-effort
  }
  return navigated;
}

function formatWsTime(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number): string => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function computeWorkStatusSig(model: WorkStatusRenderModel): string {
  const parts: string[] = [model.filter, model.collapsed ? "1" : "0", model.lang, model.theme || ""];
  for (const item of model.items) {
    parts.push(
      [item.environmentId, item.threadId, item.bucket, item.needsInput ? "1" : "0", item.title, item.projectLabel, item.environmentLabel, item.showEnvironmentLabel ? "1" : "0", String(item.runningSubagents), String(item.sortMs), item.isCurrent ? "1" : "0", String(item.elapsedSinceMs ?? 0), item.errorText || ""].join("\u0000"),
    );
  }
  return parts.join("\u0001");
}

export function renderWorkStatusHtml(model: WorkStatusRenderModel): string {
  const { items, filter, collapsed, lang } = model;
  const nowMs = model.nowMs ?? Date.now();
  const zh = lang !== "en";
  const counts: Record<WorkStatusBucket, number> = { failed: 0, waiting: 0, working: 0, unread: 0 };
  for (const item of items) counts[item.bucket]++;
  const pill = (value: WorkStatusFilter, label: string, count: number): string =>
    `<button type="button" class="hub-ws-pill${filter === value ? " is-active" : ""}" data-ws-filter="${value}" aria-pressed="${filter === value}"><span>${esc(label)}</span><span class="hub-ws-num">${esc(count)}</span></button>`;
  const head =
    `<div class="hub-ws-head"><span class="hub-ws-title">${esc(zh ? "工作状态" : "Work Status")}</span>` +
    `<span class="hub-ws-total" aria-label="${esc(zh ? "活跃会话" : "Active sessions")}">${esc(items.length)}</span>` +
    `<button type="button" class="hub-ws-collapse" data-ws-action="toggle-collapse" aria-expanded="${!collapsed}" aria-label="${esc(zh ? "折叠工作状态" : "Collapse work status")}">${WS_CHEVRON_ICON}</button></div>`;
  if (collapsed) return head;
  // 「工作中」胶囊合并 waiting + working 两桶：计数相加、过滤同时渲染，
  // 行内仍保留 waiting 黄点（等待中/待确认）与 working 蓝点（工作中）的区分。
  const visible =
    filter === "all"
      ? items.slice()
      : filter === "working"
        ? items.filter((i) => i.bucket === "working" || i.bucket === "waiting")
        : items.filter((i) => i.bucket === filter);
  const pills =
    `<div class="hub-ws-pills" role="group" aria-label="${esc(zh ? "筛选会话状态" : "Filter by session status")}">` +
    pill("all", zh ? "全部" : "All", items.length) +
    pill("working", zh ? "工作中" : "Working", counts.waiting + counts.working) +
    pill("unread", zh ? "已完成" : "Done", counts.unread) +
    pill("failed", zh ? "失败" : "Failed", counts.failed) +
    `</div>`;
  if (!visible.length) {
    return `${head}${pills}<div class="hub-ws-empty">${esc(zh ? "当前无失败、工作中或已完成会话" : "No failed, active, or completed sessions")}</div>`;
  }
  const rows = visible
    .map((item) => {
      const statusLabel =
        item.bucket === "failed"
          ? zh
            ? "失败"
            : "Failed"
          : item.bucket === "waiting"
            ? item.needsInput
              ? zh
                ? "待确认"
                : "Needs input"
              : zh
                ? "等待中"
                : "Waiting"
            : item.bucket === "working"
              ? zh
                ? "工作中"
                : "Working"
              : zh
                ? "已完成"
                : "Done";
      const time = formatWsTime(item.sortMs);
      const elapsedSinceMs = item.elapsedSinceMs ?? 0;
      const useElapsed = (item.bucket === "working" || item.bucket === "waiting") && elapsedSinceMs > 0;
      const elapsedTitle = formatWsTime(elapsedSinceMs);
      const timeHtml = useElapsed
        ? `<span class="hub-ws-time is-elapsed" data-ws-since="${esc(elapsedSinceMs)}" data-ws-elapsed-since="${esc(elapsedSinceMs)}"${elapsedTitle ? ` title="${esc(elapsedTitle)}"` : ""}>${esc(formatRuntimeMs(Math.max(0, nowMs - elapsedSinceMs)))}</span>`
        : time
          ? `<span class="hub-ws-time">${esc(time)}</span>`
          : "";
      const rowTitleAttr = item.bucket === "failed" && item.errorText ? ` title="${esc(item.errorText)}"` : "";
      const title = item.title || (zh ? "未命名会话" : "Untitled session");
      const subs =
        item.runningSubagents > 0
          ? `<span class="hub-ws-subs" aria-label="${esc(zh ? "子代理" : "Subagents")}">${WS_SUB_ICON}<span>${esc(item.runningSubagents)}</span></span>`
          : "";
      const subline =
        `<span class="hub-ws-subline">` +
        (item.projectLabel ? `<span class="hub-ws-project">${esc(item.projectLabel)}</span>` : "") +
        (item.showEnvironmentLabel && item.environmentLabel ? `<span class="hub-ws-env">${esc(item.environmentLabel)}</span>` : "") +
        subs +
        `</span>`;
      return (
        `<button type="button" class="hub-ws-row${item.isCurrent ? " is-current" : ""} is-${item.bucket}" data-ws-env="${esc(item.environmentId)}" data-ws-thread="${esc(item.threadId)}"${item.isCurrent ? ' aria-current="true"' : ""}${rowTitleAttr}>` +
        `<span class="hub-ws-dot is-${item.bucket}" aria-hidden="true"></span>` +
        `<span class="hub-ws-main"><span class="hub-ws-rowline"><span class="hub-ws-rowtitle">${esc(title)}</span>` +
        `<span class="hub-ws-status">${esc(statusLabel)}</span>` +
        timeHtml +
        `</span>${subline}</span></button>`
      );
    })
    .join("");
  return `${head}${pills}<div class="hub-ws-list" role="list">${rows}</div>`;
}

export function createWorkStatus(rt: DrawerRuntime, deps: WorkStatusDeps = {}): WorkStatusModule {
  let panel: HTMLElement | null = null;
  let started = false;
  let destroyed = false;
  let pollId: ReturnType<typeof setInterval> | null = null;
  let tickId: ReturnType<typeof setInterval> | null = null;
  let rafId = 0;
  let rafFallback: ReturnType<typeof setTimeout> | null = null;
  let lastSig = "";
  let lastLang: string = "";
  let filter: WorkStatusFilter = "all";
  let collapsed = false;
  try {
    collapsed = storageGet(WS_COLLAPSED_KEY) === "1";
  } catch {
    collapsed = false;
  }
  let cacheRoot: object | null = null;
  let cacheRef: WeakRef<object> | null = null;
  let cacheAt = 0;
  let cacheSnap: WorkStatusSnapshot | null = null;
  const listeners: Array<{ target: EventTarget; event: string; handler: EventListener }> = [];

  function listen(target: EventTarget | null | undefined, event: string, handler: EventListener): void {
    if (!target || typeof target.addEventListener !== "function") return;
    target.addEventListener(event, handler);
    listeners.push({ target, event, handler });
  }

  function stopElapsedTicker(): void {
    if (tickId != null) {
      clearInterval(tickId);
      tickId = null;
    }
  }

  function tickElapsed(): void {
    if (destroyed || !panel || !panel.isConnected || collapsed || document.hidden) {
      stopElapsedTicker();
      return;
    }
    let nodes: HTMLElement[] = [];
    try {
      nodes = [...panel.querySelectorAll("[data-ws-since]")] as HTMLElement[];
    } catch {
      return;
    }
    if (!nodes.length) {
      stopElapsedTicker();
      return;
    }
    const now = Date.now();
    for (const node of nodes) {
      const raw = node.getAttribute?.("data-ws-since") || node.getAttribute?.("data-ws-elapsed-since") || node.dataset?.wsSince || "";
      const since = Number(raw);
      if (since > 0) node.textContent = formatRuntimeMs(Math.max(0, now - since));
    }
  }

  function syncElapsedTicker(): void {
    if (destroyed || !panel || !panel.isConnected || collapsed || document.hidden) {
      stopElapsedTicker();
      return;
    }
    let hasElapsed = false;
    try {
      hasElapsed = panel.querySelectorAll("[data-ws-since]").length > 0;
    } catch {
      hasElapsed = false;
    }
    if (hasElapsed) {
      if (tickId == null) {
        tickElapsed();
        tickId = setInterval(tickElapsed, WS_TICK_MS);
      }
    } else {
      stopElapsedTicker();
    }
  }

  function syncTheme(): void {
    if (!panel) return;
    const spec = hubThemes[rt.state.theme] || hubThemes.white;
    const vars: Record<string, string> = {
      "hub-bg": spec.bg,
      "hub-bg-subtle": spec.subtle,
      "hub-border": spec.border,
      "hub-ink": spec.ink,
      "hub-secondary": spec.secondary,
      "hub-muted": spec.muted,
      "hub-active": spec.accent,
      "hub-on-active": spec.onActive,
    };
    panel.dataset.theme = rt.state.theme;
    panel.classList.toggle("is-dark", Boolean(rt.state.dark));
    for (const [k, v] of Object.entries(vars)) panel.style.setProperty(`--${k}`, v);
    panel.style.colorScheme = rt.state.dark ? "dark" : "light";
  }

  function isVisibleAnchor(el: Element): boolean {
    const node = el as HTMLElement;
    if (node.hidden) return false;
    try {
      const rects = typeof node.getClientRects === "function" ? node.getClientRects() : null;
      if (rects && rects.length === 0) return false;
    } catch {
      // lenient: presence in the detail column is the primary signal
    }
    return true;
  }

  function mount(): boolean {
    if (destroyed || rt.disposed) return false;
    try {
      if (typeof popoutRouter !== "undefined" && popoutRouter) return false;
    } catch {
      // popoutRouter is injected by the bundle wrapper; absence means main window
    }
    const doc = document;
    let anchors: Element[] = [];
    try {
      anchors = [...(doc.querySelectorAll?.("[data-thread-details-block-id], [data-thread-details-block]") || [])];
    } catch {
      return false;
    }
    const visible = anchors.filter((el) => el !== (panel as unknown) && !(panel && panel.contains(el)) && isVisibleAnchor(el));
    const last = visible[visible.length - 1];
    if (!last) {
      if (panel && panel.isConnected) panel.remove();
      return false;
    }
    let wrap: Element = last;
    try {
      wrap = last.closest?.("[data-thread-details-block-id]") || last;
    } catch {
      wrap = last;
    }
    if (panel && panel.isConnected && panel.previousElementSibling === wrap) {
      rt.workStatusPanel = panel;
      return true;
    }
    if (!panel) {
      panel = doc.createElement("section");
      panel.id = "t3-hub-work-status";
      panel.classList.add("hub-ws-panel");
      panel.setAttribute("role", "complementary");
      panel.addEventListener("click", handleClick as EventListener);
      syncTheme();
    }
    try {
      (wrap as HTMLElement).after(panel);
    } catch {
      return false;
    }
    rt.workStatusPanel = panel;
    return Boolean(panel.isConnected);
  }

  function snapshotNow(force: boolean): WorkStatusSnapshot {
    const doc = document;
    let top: Rec | null = null;
    try {
      top = committedRootFiber(doc);
    } catch {
      top = null;
    }
    if (!force && top && cacheSnap && Date.now() - cacheAt < WS_CACHE_MS) {
      const cachedRoot = cacheRef ? cacheRef.deref() : cacheRoot;
      if (cachedRoot === top) return cacheSnap;
    }
    const snap = extractWorkStatusSnapshot(doc);
    cacheSnap = snap;
    cacheAt = Date.now();
    try {
      cacheRef = top && typeof WeakRef === "function" ? new WeakRef(top) : null;
    } catch {
      cacheRef = null;
    }
    cacheRoot = cacheRef ? null : top;
    return snap;
  }

  function pickRouter(snapshot: WorkStatusSnapshot | null): unknown {
    try {
      const found = deps.findRouter?.();
      if (found && typeof (found as Rec).navigate === "function" && (found as Rec).state) return found;
    } catch {
      // fall through to snapshot/global router
    }
    if (snapshot && isRouterLike(snapshot.router)) return snapshot.router;
    try {
      const globalRouter = (window as unknown as Rec)?.__TSR_ROUTER__;
      if (isRouterLike(globalRouter)) return globalRouter;
    } catch {
      // ignore
    }
    return snapshot?.router ?? null;
  }

  function refresh(force = false): void {
    if (destroyed || rt.disposed) return;
    if (!mount()) {
      lastSig = "";
      stopElapsedTicker();
      return;
    }
    if (!panel) return;
    const snapshot = snapshotNow(force);
    const currentEnvironmentId = rt.routeEnvironmentId?.() || "";
    const currentThreadId = rt.currentThreadId?.() || "";
    const items = buildWorkStatusItems(snapshot, { currentEnvironmentId, currentThreadId });
    const model: WorkStatusRenderModel = {
      items,
      filter,
      collapsed,
      lang: rt.state.lang,
      theme: `${rt.state.theme}:${rt.state.dark ? "d" : "l"}`,
      nowMs: Date.now(),
    };
    const sig = computeWorkStatusSig(model);
    if (!force && sig === lastSig && panel.isConnected) {
      syncElapsedTicker();
      return;
    }
    lastSig = sig;
    if (lastLang !== rt.state.lang) {
      lastLang = rt.state.lang;
      panel.setAttribute("aria-label", rt.state.lang === "en" ? "Work Status" : "工作状态");
    }
    panel.innerHTML = renderWorkStatusHtml(model);
    syncElapsedTicker();
  }

  function scheduleRefresh(force = false): void {
    if (destroyed || rt.disposed || rafId || rafFallback != null) return;
    const run = (): void => {
      rafId = 0;
      rafFallback = null;
      refresh(force);
    };
    try {
      if (typeof requestAnimationFrame === "function") {
        rafId = requestAnimationFrame(run);
        return;
      }
    } catch {
      // fall through to timer
    }
    rafFallback = setTimeout(run, 16);
  }

  function handleClick(event: Event): void {
    if (destroyed) return;
    const rawTarget = (event as { target?: unknown })?.target;
    const target = rawTarget as Element | null | undefined;
    if (!target || typeof target.closest !== "function") return;
    let toggle: Element | null = null;
    let pillEl: Element | null = null;
    let row: Element | null = null;
    try {
      toggle = target.closest('[data-ws-action="toggle-collapse"]');
      if (!toggle) pillEl = target.closest("[data-ws-filter]");
      if (!toggle && !pillEl) row = target.closest("[data-ws-thread]");
    } catch {
      return;
    }
    if (toggle) {
      collapsed = !collapsed;
      storageSet(WS_COLLAPSED_KEY, collapsed ? "1" : "0");
      refresh(true);
      return;
    }
    if (pillEl) {
      const value = pillEl.getAttribute("data-ws-filter") || "";
      if (value === "all" || value === "failed" || value === "working" || value === "unread") {
        filter = value;
        refresh(true);
      }
      return;
    }
    if (row) {
      const threadId = row.getAttribute("data-ws-thread") || "";
      const environmentId = row.getAttribute("data-ws-env") || "";
      if (!threadId) return;
      let snapshot: WorkStatusSnapshot | null = null;
      try {
        snapshot = snapshotNow(false);
      } catch {
        snapshot = null;
      }
      navigateToWorkStatusThread(environmentId, threadId, pickRouter(snapshot), document, location);
    }
  }

  function start(): void {
    if (started || destroyed) return;
    started = true;
    try {
      mount();
      refresh(true);
    } catch {
      // silent when the right detail column is unavailable
    }
    pollId = setInterval(() => {
      if (destroyed || rt.disposed || document.hidden) return;
      if (!panel || !panel.isConnected) return;
      scheduleRefresh();
    }, WS_POLL_MS);
    listen(window, "t3-hub-sse-event", ((e: Event) => {
      if ((e as CustomEvent<{ event?: string }>)?.detail?.event === "telemetry:changed") scheduleRefresh();
    }) as EventListener);
    listen(window, "hashchange", (() => scheduleRefresh()) as EventListener);
    listen(window, "popstate", (() => scheduleRefresh()) as EventListener);
    listen(document, "visibilitychange", (() => {
      if (document.hidden) stopElapsedTicker();
      else scheduleRefresh();
    }) as EventListener);
  }

  function destroy(): void {
    if (destroyed) return;
    destroyed = true;
    stopElapsedTicker();
    if (pollId != null) clearInterval(pollId);
    pollId = null;
    try {
      if (rafId && typeof cancelAnimationFrame === "function") cancelAnimationFrame(rafId);
    } catch {
      // ignore
    }
    rafId = 0;
    if (rafFallback != null) clearTimeout(rafFallback);
    rafFallback = null;
    for (const { target, event, handler } of listeners.splice(0)) {
      try {
        target.removeEventListener(event, handler);
      } catch {
        // ignore
      }
    }
    try {
      panel?.removeEventListener?.("click", handleClick as EventListener);
    } catch {
      // ignore
    }
    try {
      panel?.remove();
    } catch {
      // ignore
    }
    if (rt.workStatusPanel === panel) rt.workStatusPanel = null;
    panel = null;
    lastSig = "";
    cacheSnap = null;
    cacheRef = null;
    cacheRoot = null;
  }

  return { start, mount, refresh, scheduleRefresh, syncTheme, handleClick, destroy };
}
