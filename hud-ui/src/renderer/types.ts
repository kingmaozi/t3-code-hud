import type {
  HubRpcAction,
  HubRpcActionMap,
  HudBoardSnapshot,
  HudCacheMetrics,
  HudCostBreakdown,
  HudExternalQuotaResponse,
  HudFallbackModelRateRule,
  HudGitBranchDiffSummary,
  HudGitCommitDetailResponse,
  HudGitCommitNode,
  HudGitDiffFile,
  HudGitDiffInsight,
  HudGitDiffStatBucket,
  HudGitDiffStats,
  HudGitFileCategory,
  HudGitGraphResponse,
  HudGitInsightLocation,
  HudGitParentConnection,
  HudGitRef,
  HudGitWorkingTreeStatus,
  HudModelRatesResponse,
  HudPlanStep,
  HudQuotaUsageLimits,
  HudQuotaWindow,
  HudSingleProviderQuota,
  HudSpeedMetrics,
  HudTaskRuntime,
  HudThreadStatsResponse,
  HudTokenUsage,
  HudUpdateCheckResponse,
} from "../generated/protocol";

export type {
  HubRpcAction,
  HubRpcActionMap,
  HudBoardSnapshot,
  HudCacheMetrics,
  HudCostBreakdown,
  HudExternalQuotaResponse,
  HudFallbackModelRateRule,
  HudGitBranchDiffSummary,
  HudGitCommitDetailResponse,
  HudGitCommitNode,
  HudGitDiffFile,
  HudGitDiffInsight,
  HudGitDiffStatBucket,
  HudGitDiffStats,
  HudGitFileCategory,
  HudGitGraphResponse,
  HudGitInsightLocation,
  HudGitParentConnection,
  HudGitRef,
  HudGitWorkingTreeStatus,
  HudModelRatesResponse,
  HudPlanStep,
  HudQuotaUsageLimits,
  HudQuotaWindow,
  HudSingleProviderQuota,
  HudSpeedMetrics,
  HudTaskRuntime,
  HudThreadStatsResponse,
  HudTokenUsage,
  HudUpdateCheckResponse,
};

export type HudLang = "zh" | "en";

export interface HudConfigState {
  defaultLang: HudLang;
  userLang?: HudLang | "auto" | null;
}

export interface HudConfigResponse {
  ok?: boolean;
  defaultLang?: string;
  userLang?: HudLang | "auto" | null;
  langUpdatedAt?: number;
  fallbackModelRateRules?: HudFallbackModelRateRule[];
}

export type RendererTaskRuntime = HudTaskRuntime;

export interface RendererTokenUsage extends Partial<HudTokenUsage> {
  input: number;
  uncached: number;
  uncachedInput?: number;
  cached?: number;
  cachedInput?: number;
  cacheWrite: number;
  cacheWriteInput?: number;
  output: number;
  reasoning: number;
  mainTotal: number;
  subagentTokens: number;
  total: number;
  contextUsed: number | null;
  contextCleared: boolean;
  contextUpdatedMs: number | null;
  contextMax: number | null;
  contextMaxSource: string | null;
}

export interface RendererThreadStats extends Omit<HudThreadStatsResponse,
  "taskRuntime" | "tokens" | "projectTitle" | "source" | "context" | "subagents" | "speed" | "cache" | "cost" |
  "isRemote" | "descendantChildThreadIds"> {
  projectTitle?: string | null;
  source?: string;
  context?: HudThreadStatsResponse["context"];
  subagents?: HudThreadStatsResponse["subagents"] | ProjectionSubagentSummary[];
  taskRuntime?: RendererTaskRuntime | null;
  tokens: RendererTokenUsage;
  speed: Partial<HudSpeedMetrics> & Pick<HudSpeedMetrics, "tokPerSec" | "byModel" | "lastDecodeTps" | "currentTurnEstimateTps" | "e2eTokPerSec" | "durationSec">;
  cache: Partial<HudCacheMetrics> & Pick<HudCacheMetrics, "cachedTokens" | "mainCachedTokens" | "withSubagentsCachedTokens" | "cacheWriteTokens" | "displayRate" | "turnRate" | "lastTurnRate" | "lastCallRate" | "sessionRate" | "mainSessionRate" | "withSubagentsSessionRate" | "savedUsd">;
  cost: Partial<HudCostBreakdown> & Pick<HudCostBreakdown, "sessionUsd" | "subagentUsd" | "subagentCount" | "withSubagentsUsd" | "estimated">;
  isRemote?: boolean;
  isDraftThread?: boolean;
  driver?: string | null;
  descendantChildThreadIds?: string[];
  routeReset?: boolean;
}

export type StatsSnapshot =
  | RendererThreadStats
  | {
      ok: false;
      routeReset?: boolean;
      nonThreadRoute?: string;
      isDraftThread?: boolean;
      error?: string;
      threadId?: string | null;
      provider?: string | null;
      model?: string | null;
      environmentId?: string;
      isRunning?: boolean;
      stepCount?: number;
      turnCount?: number;
      taskRuntime?: RendererTaskRuntime | null;
      tokens?: Partial<RendererTokenUsage>;
      cache?: Partial<HudCacheMetrics>;
      speed?: Partial<HudSpeedMetrics>;
      cost?: Partial<HudCostBreakdown>;
      isRemote?: boolean;
      telemetrySource?: string;
      descendantChildThreadIds?: string[];
      driver?: string | null;
      activeTurnIds?: string[];
      activeTurnId?: string | null;
      runningWithoutActiveTurn?: boolean;
    };

export interface RendererGitGraph extends HudGitGraphResponse {
  environmentId?: string;
  isRemoteGit?: boolean;
  remoteOnly?: boolean;
  remoteCwd?: string;
  partialHistory?: boolean;
  historyScope?: string;
  firstParentOnly?: boolean;
  githubRepo?: string | null;
  threadId?: string | null;
  branch?: string | null;
}

export interface RendererCommitDetail extends Omit<HudGitCommitDetailResponse, "files" | "insights" | "diff" | "patch"> {
  files?: Array<Partial<HudGitDiffFile> & { path: string }>;
  insights?: HudGitDiffInsight[];
  diff?: string;
  patch?: string;
  kind?: string;
  remoteUnanalyzed?: boolean;
}

export interface RendererQuotaWindow extends Omit<HudQuotaWindow, "resetsAt" | "windowDurationMins"> {
  resetsAt?: string | null;
  windowDurationMins?: number | null;
  checkedAt?: string | number | null;
}

export interface RendererQuotaUsageLimits extends Omit<HudQuotaUsageLimits, "checkedAt" | "windows"> {
  checkedAt?: string | number | null;
  windows: RendererQuotaWindow[];
}

export interface RendererSingleProviderQuota extends Omit<HudSingleProviderQuota, "usageLimits" | "displayName"> {
  providerInstanceId?: string;
  displayName?: string;
  checkedAt?: string | number | null;
  usageLimits: RendererQuotaUsageLimits;
}

export interface RendererExternalQuotaResponse extends Omit<HudExternalQuotaResponse, "providers" | "t3EnvironmentId" | "agyManualOnly" | "agyCooldownUntil"> {
  providers?: RendererSingleProviderQuota[];
  t3EnvironmentId?: string;
  agyManualOnly?: boolean;
  agyCooldownUntil?: number | string | null;
  pending?: boolean;
  code?: string;
  error?: string;
}

export interface AgyManualError {
  code: string | null;
  message: string;
}

export interface AgyManualState {
  canProbe: boolean;
  cooldownUntil: number | null;
  latched: boolean;
  probing: boolean;
  lastError: AgyManualError | null;
}

export interface HudUpdateState {
  busy?: boolean;
  availableVersion?: string | null;
  installedVersion?: string;
  stagedVersion?: string;
  recoverable?: boolean;
  message?: string;
}

export interface HudUpdateRpcResult extends Partial<HudUpdateCheckResponse> {
  ok: boolean;
  stagedVersion?: string;
}

export interface FallbackCwdInfo {
  cwd: string | null;
  environmentId: string;
}

export interface ProjectionTurnUsage {
  inputTokens?: number;
  cachedInputTokens?: number;
  cacheCreationTokens?: number;
  outputTokens?: number;
  reasoningTokens?: number;
  usageStatus?: string;
  models?: string[];
}

export interface ProjectionTurnSummary {
  id: string | null;
  providerTurnId: string | null;
  nativeTurnId: string | null;
  status: string | null;
  driver: string | null;
  startedMs: number | null;
  startedAt?: string | number | null;
  lastItemMs: number | null;
  itemEstimateTps: number | null;
  itemOutputTokens: number;
  completedMs: number | null;
  completedAt?: string | number | null;
  model?: string | null;
  usage: ProjectionTurnUsage | null;
  streamDecode: { streamSec: number; visFraction: number | null } | null;
}

export interface ProjectionSubagentSummary {
  driver?: string;
  provider?: string;
  providerInstanceId?: string;
  model?: string;
  childThreadId?: string | null;
  runId: string | null;
  run_id?: string | null;
  status: string | null;
  startedAt: string | number | null;
  started_at?: string | number | null;
  completedAt: string | number | null;
  completed_at?: string | number | null;
}

export interface ProjectionContextUsage {
  usedTokens: number;
  updatedAt?: string | number | { epochMilliseconds: number } | null;
  maxTokens?: number;
  driver?: string;
  provider?: string;
  providerInstanceId?: string;
}

export type ToolIntervalEntry = [number, number] | [number, number, string, string | null];

export interface ProjectionPayload {
  sampledAtMs?: number;
  environmentId: string;
  threadId: string;
  title: string;
  projectTitle?: string | null;
  provider: string;
  model: string;
  branch: string | null;
  repoPath: string | null;
  isServerThread: boolean;
  isRunning: boolean;
  subagentCount: number;
  subagents?: ProjectionSubagentSummary[];
  activeSubagentCount?: number;
  taskStartedAtMs?: number | null;
  taskRunId?: string | null;
  contextUsage: ProjectionContextUsage | null;
  contextCleared: boolean;
  contextUpdatedMs: number | null;
  toolIntervals: ToolIntervalEntry[];
  turns: ProjectionTurnSummary[];
  gitCwd: string | null;
}

export interface LiveUsageState {
  providers?: RendererSingleProviderQuota[];
  sources?: unknown[];
  usageLimitSources?: unknown[];
  contextWindow?: ProjectionContextUsage | null;
  providerInstanceId?: string;
  provider?: string;
  model?: string;
}

export interface LiveT3State {
  usage: LiveUsageState | null;
  contextWindow: ProjectionContextUsage | null;
  selectedModel: string | null;
  selectedProvider: string | null;
  environmentId: string | null;
}

export interface TurnSpeedState {
  route: string;
  active: boolean;
  awaitingFreshSample: boolean;
  baselineStepCount: number | null;
  lastIdleStepCount: number | null;
  baselineMessageId: string;
  baselineCaptured: boolean;
  baselineProvider: string;
}

export interface TurnSpeedView {
  kind: "estimated" | "turn" | "waiting" | "none";
  value: number | null;
  routeChanged: boolean;
  started: boolean;
}

export interface SessionSpeedState {
  route: string;
  threadId: string;
  provider: string;
  kind: "unknown" | "new" | "average" | "last";
  value: number | null;
}

export interface AssistantStreamSnapshot {
  messageId: string;
  turnId: string | null;
  text: string;
  unboundedNoUser: boolean;
  hasUserAnchor: boolean;
}

export interface StreamSamplerState {
  samples: Array<{ t: number; tok: number }>;
  messageId: string;
  provider: string;
  lastGrowthAt: number;
  liveTps: number | null;
}

export interface QuotaWindowItem {
  id: string;
  kind: string;
  windowDurationMins?: number | null;
  label: string;
  remainingPct: number;
  tone: "plenty" | "ok" | "mid" | "err";
  resetsAtMs: number | null;
  remainingTimePct: number | null;
  paceRatio: number | null;
  reset: string;
  burnShort: string | null;
  justReset: boolean;
}

export interface QuotaRingProviderItem {
  instanceId: string;
  providerInstanceId?: string;
  driver: string;
  logoKey: string;
  name: string;
  monthly?: QuotaWindowItem | null;
  weekly: QuotaWindowItem | null;
  fiveHour: QuotaWindowItem | null;
  manualPlaceholder?: boolean;
  manualProbeEligible?: boolean;
  checkedAt?: string | number | null;
  cooldownUntil?: number | null;
  probing?: boolean;
  manualError?: AgyManualError | null;
}

export interface ComputedQuotaAndContext {
  primaryMonthly?: QuotaWindowItem | null;
  primaryWeekly: QuotaWindowItem | null;
  primaryFiveHour: QuotaWindowItem | null;
  providerQuotas: QuotaRingProviderItem[];
  activeQuotaRingId?: string;
  runningQuotaRingIds?: string[];
  currentWindows: QuotaWindowItem[];
  otherWindows: QuotaWindowItem[];
  ctxUsed: number | null;
  ctxMax: number | null;
  ctxMaxSource: string;
  ctxPct: number | null;
  activeModelRaw: string;
  activeProviderRaw: string;
}

export interface NormalizedSubagentBoard {
  threadId: string;
  steps: Array<{ id: string; text: string; status: "completed" | "in-progress" | "pending" }>;
  planMarkdown: string;
  completed: number;
  total: number;
  done: boolean;
}

export interface HudRectLike {
  left: number;
  right: number;
  top: number;
  bottom: number;
  width: number;
  height: number;
}

export interface HudBoxLayout {
  left: number;
  top: number;
  width: number;
  compact?: boolean;
  quotaOnly?: boolean;
  maxVisibleRings?: number;
}

export interface HudRpcConfig {
  url: string;
  token: string;
}

export interface HudWsRpcState {
  claim?: () => () => void;
  version: number;
  snapshot: () => { version: number; openSockets: number; environments: string[] };
}

export interface RendererGlobalAugment {
  __t3HudWsRpcState?: HudWsRpcState;
  __t3HudWsRpcInstalled?: boolean;
  __t3HudInitialized?: boolean;
  __t3HudCleanup?: () => void;
  __t3HudFallbackModelRateRules?: HudFallbackModelRateRule[];
  __t3HudOverrideRpc?: HudRpcConfig;
  __t3HudHttpConfig?: HudRpcConfig;
  __t3HubSidecarBridge?: HudRpcConfig;
}

declare global {
  interface Window extends RendererGlobalAugment {
    __t3HudBridge?: Record<string, ((...args: unknown[]) => Promise<unknown>) | undefined>;
    __t3HudActiveInstanceId?: string | null;
  }
  // eslint-disable-next-line no-var
  var __t3HudFallbackModelRateRules: HudFallbackModelRateRule[] | undefined;
}
