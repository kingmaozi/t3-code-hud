import { CLOSE_ICON, GIT_GRAPH_ICON, REFRESH_ICON } from "./backend-rpc";
import { __fwd } from "./forward";
import { escapeHtml, t } from "./i18n-format";
import { getRouteHint } from "./router-hint";
import { createHudSessionSpeedState, createHudStreamSampler, createHudTurnSpeedState } from "./speed-streamer";
import { HUD_CSS_CORE } from "./styles-core";
import { HUD_CSS_POPOVERS } from "./styles-popovers";
import { HUD_CSS_GIT } from "./styles-git";
import type {
  AgyManualState,
  HudUpdateState,
  ProjectionPayload,
  RendererCommitDetail,
  RendererGitGraph,
  RendererSingleProviderQuota,
  SessionSpeedState,
  StatsSnapshot,
  StreamSamplerState,
  TurnSpeedState,
} from "./types";

// Inject stock-themed styles matching T3 Code's original light & dark CSS variables
export const styleEl = document.createElement("style");
styleEl.id = "t3-hud-styles";
styleEl.textContent = [HUD_CSS_CORE, HUD_CSS_POPOVERS, HUD_CSS_GIT].join("\n");
document.head.appendChild(styleEl);

export const root = document.createElement("div");
root.id = "t3-hud-root";
// Circumference for r=5.2 circle: 2 * pi * 5.2 = 32.67
export const RING_CIRC = 32.67;

root.innerHTML = `
    <div id="t3-hud-topbar" class="is-hidden">
      <button class="t3-hud-metric" data-hud-hover="stats" data-hud-stats-trigger type="button" aria-controls="t3-hud-popover" title="${escapeHtml(t("hudStatsDetails"))}">
        <span id="t3-hud-dot" class="t3-hud-dot"></span>
        <span class="val"><span id="t3-hud-speed-label"></span><span id="t3-hud-speed">-- tok/s</span></span>
      </button>
      <span class="t3-hud-sep"></span>
      <div id="t3-hud-cache-item" class="t3-hud-metric" data-hud-metric="cache" data-hud-hover="stats">
        <span class="lbl" id="t3-hud-cache-lbl">缓存</span>
        <span id="t3-hud-cache" class="val">--%</span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="tokens" data-hud-hover="stats">
        <span class="t3-hud-tok-wrap">
          <svg class="t3-hud-tok-icon" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/></svg>
          <span id="t3-hud-tokens" class="val">0 tok</span>
        </span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cost" data-hud-hover="stats">
        <span id="t3-hud-cost" class="val">$0.00</span>
      </div>
    </div>
    <div id="t3-hud-header-tools" class="is-hidden" data-t3-hud-header-tools>
      <button id="t3-hud-git-btn" type="button" title="打开/关闭 Git 图谱悬浮窗 (Option+G)" aria-controls="t3-hud-git-drawer" aria-expanded="false">
        ${GIT_GRAPH_ICON}
        <span id="t3-hud-branch" class="t3-hud-branch-text">Git 图谱</span>
        <span id="t3-hud-dirty" class="t3-hud-dirty-dot" style="display:none"></span>
      </button>
      <span id="t3-hud-quota-rings"></span>
    </div>
    <button id="t3-hud-context-control" class="is-hidden" type="button" data-hud-hover="context" aria-label="上下文容量：未知">
      <svg class="t3-hud-ring-svg" viewBox="0 0 14 14" aria-hidden="true">
        <circle cx="7" cy="7" r="5.2" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 16%, transparent)" stroke-width="2.1" />
        <circle id="t3-hud-ring-arc" cx="7" cy="7" r="5.2" fill="none" stroke="var(--hud-fg)" stroke-width="2.1" stroke-linecap="round" stroke-dasharray="${RING_CIRC}" stroke-dashoffset="${RING_CIRC}" />
      </svg>
    </button>

    <div id="t3-hud-sub-bar" class="is-hidden" role="status" aria-label="子智能体统计">
      <div class="t3-hud-metric" data-hud-metric="speed">
        <span id="t3-hud-sub-dot" class="t3-hud-dot"></span>
        <span class="val"><span id="t3-hud-sub-speed">-- tok/s</span></span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cache">
        <span class="lbl" id="t3-hud-sub-cache-lbl">缓存</span>
        <span id="t3-hud-sub-cache" class="val">--%</span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="tokens">
        <span class="t3-hud-tok-wrap">
          <svg class="t3-hud-tok-icon" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/></svg>
          <span id="t3-hud-sub-tokens" class="val">0 tok</span>
        </span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cost">
        <span id="t3-hud-sub-cost" class="val">$0.00</span>
      </div>
    </div>
    <div id="t3-hud-sub-plan-dock" hidden>
      <button id="t3-hud-sub-plan-handle" type="button" hidden aria-haspopup="true" aria-controls="t3-hud-sub-plan-board" aria-expanded="false"></button>
    </div>
    <div id="t3-hud-sub-plan-board" hidden role="region"></div>

    <div id="t3-hud-popover"></div>
    <div id="t3-git-stat-popover" role="tooltip" aria-hidden="true"></div>

    <aside id="t3-hud-git-drawer" class="closed" aria-label="Git 图谱" aria-hidden="true">
      <div class="t3-git-hdr" id="t3-git-drag-handle">
        <div class="t3-git-hdr-left">
          ${GIT_GRAPH_ICON}
          <span class="t3-git-repo" id="t3-git-repo-title">Git 图谱</span>
          <span class="t3-git-repo-state">
            <span class="t3-git-branch-pill" id="t3-git-branch-pill">HEAD</span>
            <span id="t3-git-worktree-status" class="t3-git-status-badge"></span>
          </span>
          <input id="t3-git-search-input" class="t3-git-search" type="search" placeholder="筛选提交..." aria-label="筛选提交..." />
        </div>
        <div class="t3-git-hdr-actions">
          <button class="t3-lang-switch" id="t3-git-lang" type="button" title="Switch language">EN</button>
          <button class="t3-git-icon-btn" id="t3-git-refresh" type="button" title="刷新图谱" aria-label="刷新图谱">${REFRESH_ICON}</button>
          <button class="t3-git-icon-btn" id="t3-git-close" type="button" title="关闭 (Esc)" aria-label="关闭 (Esc)">${CLOSE_ICON}</button>
        </div>
      </div>
      <div class="t3-git-branch-diff-bar hidden" id="t3-git-branch-diff-bar"></div>
      <div class="t3-git-list" id="t3-git-list" role="table" aria-label="Git 图谱">
        <div class="t3-empty-msg">正在加载 Git 图谱...</div>
      </div>
      <div id="t3-hud-commit-pane" class="hidden">
        <div class="t3-commit-hdr">
          <div style="min-width:0;flex:1">
            <div class="t3-commit-msg" id="t3-commit-msg"></div>
            <div style="color:var(--hud-muted);font-size:10.5px;margin-top:2px" id="t3-commit-meta"></div>
          </div>
          <button class="t3-git-icon-btn" id="t3-commit-close" type="button" title="收起详情" aria-label="收起详情">${CLOSE_ICON}</button>
        </div>
        <div class="t3-commit-body" id="t3-commit-body"></div>
      </div>
    </aside>
  `;
document.body.appendChild(root);

export const hudThemes: Record<string, readonly [string, string, string, string, string, string]> = {
  white: ["#ffffff", "#f8fafc", "#e2e8f0", "#0f172a", "#475569", "#2563eb"],
  dark: ["#14161a", "#1e2128", "#2e333d", "#f8fafc", "#94a3b8", "#60a5fa"],
  sky: ["#f4f9ff", "#eaf3ff", "#bfdbfe", "#0c4a6e", "#0369a1", "#0284c7"],
  emerald: ["#f2fdf7", "#e6faef", "#a7f3d0", "#064e3b", "#047857", "#059669"],
  violet: ["#faf7ff", "#f3e8ff", "#ddd6fe", "#3b0764", "#6d28d9", "#7c3aed"],
};

export function syncHudTheme(event?: Event): void {
  const customDetail = (event as CustomEvent<{ theme?: string }> | undefined)?.detail;
  let theme: string | null | undefined = customDetail?.theme;
  if (!theme) {
    try {
      theme = localStorage.getItem("t3-hub-theme");
    } catch {
      // ignore
    }
  }
  if (!theme || !Object.hasOwn(hudThemes, theme)) theme = "white";
  const tuple = hudThemes[theme]!;
  const [bg, surface, border, ink, muted, accent] = tuple;
  const variables: Record<string, string> = {
    "hud-bg": bg,
    "hud-bg-solid": bg,
    "hud-surface": surface,
    "hud-border": border,
    "hud-fg": ink,
    "hud-muted": muted,
    "hud-accent": accent,
    "hud-hover": theme === "dark" ? "#ffffff0f" : "#0f172a08",
    "hud-shadow": theme === "dark" ? "0 14px 40px #00000066" : "0 8px 30px #0f172a14,0 1px 3px #0f172a08",
  };
  for (const [key, value] of Object.entries(variables)) root.style.setProperty(`--${key}`, value);
  for (const color of ["emerald", "blue", "cyan", "violet"]) root.style.setProperty(`--hud-${color}`, accent);
  root.dataset.theme = theme;
  root.style.colorScheme = theme === "dark" ? "dark" : "light";
}
syncHudTheme();
window.addEventListener("t3-hub-theme-change", syncHudTheme);
window.addEventListener("t3-hud-update-state", __fwd.onExternalHudUpdateState);
window.addEventListener("storage", syncHudTheme);
document.querySelectorAll(".t3-hud-details-section").forEach((el) => el.remove());

export const topbar = document.getElementById("t3-hud-topbar")!;
export const dotEl = document.getElementById("t3-hud-dot")!;
export const speedEl = document.getElementById("t3-hud-speed")!;
export const speedLabelEl = document.getElementById("t3-hud-speed-label")!;
export const cacheEl = document.getElementById("t3-hud-cache")!;
export const cacheLblEl = document.getElementById("t3-hud-cache-lbl")!;
export const tokensEl = document.getElementById("t3-hud-tokens")!;
export const costEl = document.getElementById("t3-hud-cost")!;
export const subBar = document.getElementById("t3-hud-sub-bar")!;
export const subDotEl = document.getElementById("t3-hud-sub-dot")!;
export const subSpeedEl = document.getElementById("t3-hud-sub-speed")!;
export const subCacheLblEl = document.getElementById("t3-hud-sub-cache-lbl")!;
export const subCacheEl = document.getElementById("t3-hud-sub-cache")!;
export const subTokensEl = document.getElementById("t3-hud-sub-tokens")!;
export const subCostEl = document.getElementById("t3-hud-sub-cost")!;
export const subPlanDock = document.getElementById("t3-hud-sub-plan-dock")!;
export const subPlanHandle = document.getElementById("t3-hud-sub-plan-handle") as HTMLButtonElement;
export const subPlanBoard = document.getElementById("t3-hud-sub-plan-board")!;
export const headerTools = document.getElementById("t3-hud-header-tools")!;
export const quotaRings = document.getElementById("t3-hud-quota-rings")!;
export const contextControl = document.getElementById("t3-hud-context-control") as HTMLButtonElement;
export const ringArcEl = document.getElementById("t3-hud-ring-arc")!;
export const branchBtnText = document.getElementById("t3-hud-branch")!;
export const dirtyBadge = document.getElementById("t3-hud-dirty")!;
export const gitBtn = document.getElementById("t3-hud-git-btn") as HTMLButtonElement;
export const popover = document.getElementById("t3-hud-popover")!;
export const statsTrigger = root.querySelector("[data-hud-stats-trigger]") as HTMLButtonElement;
export const gitLangBtn = document.getElementById("t3-git-lang") as HTMLButtonElement | null;

export const drawer = document.getElementById("t3-hud-git-drawer")!;
export const branchDiffBarEl = document.getElementById("t3-git-branch-diff-bar")!;
export const gitStatPopoverEl = document.getElementById("t3-git-stat-popover")!;
export const repoTitleEl = document.getElementById("t3-git-repo-title")!;
export const branchPillEl = document.getElementById("t3-git-branch-pill")!;
export const statusBadgeEl = document.getElementById("t3-git-worktree-status")!;
export const gitListEl = document.getElementById("t3-git-list")!;
export const searchInput = document.getElementById("t3-git-search-input") as HTMLInputElement;
export const commitPane = document.getElementById("t3-hud-commit-pane")!;
export const commitMsgEl = document.getElementById("t3-commit-msg")!;
export const commitMetaEl = document.getElementById("t3-commit-meta")!;
export const commitBodyEl = document.getElementById("t3-commit-body")!;

export const BRANCH_DIFF_SELECTION_KEY = "__t3_branch_diff__";
export let currentPathHint = getRouteHint();
export let latestStats: StatsSnapshot | null = null;
export let lastRemotePayload: ProjectionPayload | null = null;
export let liveStreamTps: number | null = null;
export let turnSpeedState: TurnSpeedState = createHudTurnSpeedState(currentPathHint);
export let sessionSpeedState: SessionSpeedState = createHudSessionSpeedState();
export let latestGraph: RendererGitGraph | null = null;
export let drawerOpen = false;
export let selectedCommitHash: string | null = null;
export let selectedCommitDetail: RendererCommitDetail | null = null;
export let activeStatPopoverTrigger: Element | null = null;
export let activeDetailJumpKey: string | null = null;
export let detailReqSeq = 0;
export let branchDiffReqSeq = 0;
export let lastLoadedGraphThreadId: string | null = null;
export let customDrawerPos: { left: number; top: number } | null = null;
export let spacedComposerStack: HTMLElement | null = null;
export let currentPopoverMode: string = "stats";
export let currentPopoverProvider: string | null = null;
export let popoverHideTimer: ReturnType<typeof setTimeout> | undefined;
export let hudUpdateState: HudUpdateState = {};
export let externalQuotaProviders: RendererSingleProviderQuota[] = [];
export let hudLocalQuotaEnvironmentId = "";
export let externalQuotaFetchedAt = 0;
export let externalQuotaInFlight: { environmentId: string; hasNativeAgy: boolean } | null = null;
export let externalQuotaNeedsRecheck = false;
export let externalQuotaPendingTimer: ReturnType<typeof setTimeout> | null = null;
export let externalQuotaPendingRetries = 0;
export let agyManualState: AgyManualState = { canProbe: false, cooldownUntil: null, latched: false, probing: false, lastError: null };
export let agyManualProbeSeq = 0;
export let agyManualPendingTimer: ReturnType<typeof setTimeout> | null = null;
export let agyManualPendingRetries = 0;
export let lastExternalQuotaEnvId = "";
export let lastLocalHasNativeAgy = false;
export let externalQuotaSkippedLocalAgy = false;
export const remoteExternalQuotaByEnv = new Map<string, { observedAt: number; providers: RendererSingleProviderQuota[] }>();
export const remoteExternalQuotaInFlight = new Set<string>();
export const remoteExternalQuotaLastFetchAt = new Map<string, number>();
export const REMOTE_EXTERNAL_QUOTA_POLL_MS = 60_000;
export const EXTERNAL_QUOTA_PENDING_MAX_RETRIES = 3;
export const EXTERNAL_QUOTA_PENDING_DELAY_MS = 6_000;
export const AGY_MANUAL_PENDING_MAX_RETRIES = 4;
export const AGY_MANUAL_PENDING_DELAY_MS = 4_000;

export let streamSampler: StreamSamplerState = createHudStreamSampler();
export let lastIdleMessageId = "";
export let lastIdleTextLen = 0;

export function __set_streamSampler(v: StreamSamplerState): void { streamSampler = v; }
export function __set_lastIdleMessageId(v: string): void { lastIdleMessageId = v; }
export function __set_lastIdleTextLen(v: number): void { lastIdleTextLen = v; }
export function __set_currentPathHint(v: string): void { currentPathHint = v; }
export function __set_latestStats(v: StatsSnapshot | null): void { latestStats = v; }
export function __set_lastRemotePayload(v: ProjectionPayload | null): void { lastRemotePayload = v; }
export function __set_liveStreamTps(v: number | null): void { liveStreamTps = v; }
export function __set_latestGraph(v: RendererGitGraph | null): void { latestGraph = v; }
export function __set_drawerOpen(v: boolean): void { drawerOpen = v; }
export function __set_selectedCommitHash(v: string | null): void { selectedCommitHash = v; }
export function __set_selectedCommitDetail(v: RendererCommitDetail | null): void { selectedCommitDetail = v; }
export function __set_activeStatPopoverTrigger(v: Element | null): void { activeStatPopoverTrigger = v; }
export function __set_activeDetailJumpKey(v: string | null): void { activeDetailJumpKey = v; }
export function __set_detailReqSeq(v: number): void { detailReqSeq = v; }
export function __set_branchDiffReqSeq(v: number): void { branchDiffReqSeq = v; }
export function __set_lastLoadedGraphThreadId(v: string | null): void { lastLoadedGraphThreadId = v; }
export function __set_customDrawerPos(v: { left: number; top: number } | null): void { customDrawerPos = v; }
export function __set_spacedComposerStack(v: HTMLElement | null): void { spacedComposerStack = v; }
export function __set_currentPopoverMode(v: string): void { currentPopoverMode = v; }
export function __set_currentPopoverProvider(v: string | null): void { currentPopoverProvider = v; }
export function __set_popoverHideTimer(v: ReturnType<typeof setTimeout> | undefined): void { popoverHideTimer = v; }
export function __set_hudUpdateState(v: HudUpdateState): void { hudUpdateState = v; }
export function __set_externalQuotaProviders(v: RendererSingleProviderQuota[]): void { externalQuotaProviders = v; }
export function __set_hudLocalQuotaEnvironmentId(v: string): void { hudLocalQuotaEnvironmentId = v; }
export function __set_externalQuotaFetchedAt(v: number): void { externalQuotaFetchedAt = v; }
export function __set_externalQuotaInFlight(v: { environmentId: string; hasNativeAgy: boolean } | null): void { externalQuotaInFlight = v; }
export function __set_externalQuotaNeedsRecheck(v: boolean): void { externalQuotaNeedsRecheck = v; }
export function __set_externalQuotaPendingTimer(v: ReturnType<typeof setTimeout> | null): void { externalQuotaPendingTimer = v; }
export function __set_externalQuotaPendingRetries(v: number): void { externalQuotaPendingRetries = v; }
export function __set_agyManualProbeSeq(v: number): void { agyManualProbeSeq = v; }
export function __set_agyManualPendingTimer(v: ReturnType<typeof setTimeout> | null): void { agyManualPendingTimer = v; }
export function __set_agyManualPendingRetries(v: number): void { agyManualPendingRetries = v; }
export function __set_lastExternalQuotaEnvId(v: string): void { lastExternalQuotaEnvId = v; }
export function __set_lastLocalHasNativeAgy(v: boolean): void { lastLocalHasNativeAgy = v; }
export function __set_externalQuotaSkippedLocalAgy(v: boolean): void { externalQuotaSkippedLocalAgy = v; }
