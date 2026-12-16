import { callBackend } from "./backend-rpc";
import { __fwd } from "./forward";
import type { HudConfigResponse, HudConfigState, HudLang } from "./types";

export function formatCompactTokens(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "--";
  if (n >= 1e9) return (n / 1e9).toFixed(n >= 10e9 ? 1 : 2) + "B";
  if (n >= 1e6) return (n / 1e6).toFixed(n >= 100e6 ? 0 : n >= 10e6 ? 1 : 2) + "M";
  if (n >= 1e3) return (n / 1e3).toFixed(n >= 100e3 ? 0 : 1) + "k";
  return String(Math.round(n));
}

export function formatWanTokens(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "--";
  if (n >= 1e8) return (n / 1e8).toFixed(2).replace(/\.?0+$/, "") + "亿";
  if (n >= 10000) {
    const wan = n / 10000;
    return (wan >= 100 ? Math.round(wan) : wan.toFixed(1).replace(/\.0$/, "")) + "万";
  }
  return Math.round(n).toLocaleString("en-US");
}

export function formatUsd(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return "$0.00";
  if (v === 0) return "$0.00";
  if (v < 0.01) return "$" + v.toFixed(4);
  if (v < 1) return "$" + v.toFixed(3);
  return "$" + v.toFixed(2);
}

export function escapeHtml(s: unknown): string {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/*! @marker // Bilingual i18n (zh / en) with auto-detection */
export const I18N: Record<HudLang, Record<string, string>> = {
  zh: {
    cache: "缓存",
    sub: "子",
    weekLeft: "周余",
    graph: "图谱",
    newSession: "新会话",
    waitingForOutput: "等待输出...",
    contextCapacity: "上下文容量",
    contextMaxLabel: "模型/上报容量",
    contextMaxSourceLabel: "容量来源",
    contextSourceReported: "T3 / ACP 上报",
    contextSourceLocalCatalog: "本地模型目录",
    contextSourceEstimated: "模型族估算",
    contextSourceUnknown: "未知",
    avgCacheHitRate: "含子代理累计缓存命中率",
    agyNote: "自动压缩阈值：未知（HUD 未取得可靠上报）",
    newSessionTitle: "新会话 / 待发消息",
    newSessionDesc: "发送首条消息后将实时显示该会话的速度、累计缓存命中率、会话 Token 与等效费用。",
    currentEngineQuota: "当前引擎额度剩余",
    resetIn: "重置倒计时",
    otherEngineQuota: "其他引擎额度速览",
    hudStatsDetails: "HUD 统计详情",
    hudVersion: "HUD 版本",
    hudSettings: "设置",
    hudSettingsTitle: "打开 T3 Hub 设置",
    hudUpdateCheck: "检查更新",
    hudUpdateChecking: "正在检查更新…",
    hudUpdateCurrent: "已是最新版本",
    hudUpdateAvailable: "有可用更新",
    hudUpdateApply: "更新至 {version}",
    hudUpdateApplying: "正在安装更新…",
    hudUpdateDone: "已更新至 {version}",
    hudUpdateStaged: "已下载并暂存 {version} 全量包，将在 T3 空闲时自动升级，无需手动操作。",
    hudUpdateInterrupted: "上次更新中断。",
    hudUpdateRecover: "恢复上次更新",
    hudUpdateRecovering: "正在恢复更新…",
    hudUpdateRecovered: "已恢复上次更新。",
    hudUpdateUnsupported: "此版本暂无可用热更新包。",
    hudUpdateReleases: "查看发布页",
    hudUpdateCheckFailed: "无法检查更新，请稍后再试。",
    hudUpdateConnectionFailed: "无法连接更新服务，请稍后再试。",
    hudUpdateFailed: "更新失败，请重新检查后再试。",
    hudUpdateUnconfirmed: "更新结果暂未确认，请重新检查已安装版本。",
    hudUpdateBusy: "另一个更新正在进行，请稍后检查。",
    hudUpdateChanged: "可用版本已变更，请重新检查更新。",
    hudUpdateInvalid: "更新包未通过验证，请重新检查更新。",
    hudUpdateUnavailable: "暂时无法更新 HUD，请稍后重试。",
    remaining: "剩余",
    engineModel: "引擎 / 模型",
    streamSpeed: "流式估算速度",
    approxSpeedPrefix: "≈",
    turnSpeedPrefix: "本轮",
    avgSpeed: "均速",
    avgDecodeSpeed: "会话均速",
    lastTurnSpeed: "末轮速度",
    e2eSpeed: "端到端速度 (含首字预填充)",
    turnCacheRate: "本轮缓存命中率",
    cacheSessionShort: "累计缓存",
    cacheSessionTitle: "本轮缓存用量暂缺；当前显示本会话累计命中率",
    cacheUnknownTitle: "暂无缓存数据",
    turnCacheUnavailableNote: "本轮缓存数据暂不可用；顶部显示会话累计命中率（如有）",
    lastCallCacheRate: "最近模型调用（原生记录）",
    mainSessionCacheRate: "主会话累计",
    inclusiveSessionCacheRate: "含子代理累计",
    cacheSaved: "缓存节省费用",
    contextRatio: "模型/上报容量占比",
    totalTokensWithSub: "本会话总 Token (含子智能体)",
    mainSubPrefix: "↳ 主会话 / 子智能体",
    inpCacheRead: "↳ 输入 / 缓存读取",
    outReasoning: "↳ 输出 / 思考推理",
    mainSessionCost: "主会话等效费用",
    subagents: "子智能体",
    totalCost: "单会话总计",
    unknownModel: "未知模型",
    untitled: "未命名会话",
    currentSession: "当前会话",
    rounds: "轮",
    est: " (估)",
    gitGraph: "Git 图谱",
    workingClean: "工作区干净",
    noCommits: "仓库暂无提交记录",
    noMatch: "没有匹配的提交记录",
    loadingGraph: "正在加载 Git 图谱...",
    loadingDetail: "加载提交详情中...",
    noMessage: "(无提交说明)",
    filesCount: "个文件",
    readFail: "读取详情失败",
    overlay: "打开/关闭 Git 图谱悬浮窗 (Option+G)",
    refreshGraph: "刷新图谱",
    filterCommits: "筛选提交...",
    graphColumn: "图",
    descriptionColumn: "描述",
    dateColumn: "日期",
    authorColumn: "作者",
    commitColumn: "提交",
    cleanStatus: "干净",
    switchLanguage: "切换语言",
    close: "关闭 (Esc)",
    collapse: "收起详情",
    uncommitted: "未提交",
    modified: "改",
    newFiles: "新",
    remoteWorkspace: "当前会话运行在远程服务器，本地无法直接读取远端 Git 仓库",
    diffCode: "代码",
    diffTest: "测试",
    diffTotal: "总计",
    branchChanges: "改动",
    worktreeChanges: "工作区改动",
    compareVs: "对比",
    clickToInspect: "点击体检",
    codeHealth: "代码体检",
    insightOverDefensive: "过度防御",
    insightOptimizable: "可优化",
    insightClean: "未检出明显过度防御或冗余信号",
    insightUnavailable: "补丁未加载或已截断，代码体检不可用",
    insightHits: "项",
    loadingBranchDiff: "加载改动体检中...",
  },
  en: {
    cache: "Cache",
    sub: "sub",
    weekLeft: "Wk",
    graph: "Graph",
    newSession: "New",
    waitingForOutput: "Waiting for output...",
    contextCapacity: "Context Capacity",
    contextMaxLabel: "Model / reported capacity",
    contextMaxSourceLabel: "Source",
    contextSourceReported: "T3 / ACP reported",
    contextSourceLocalCatalog: "Local model catalog",
    contextSourceEstimated: "Model-family estimate",
    contextSourceUnknown: "Unknown",
    avgCacheHitRate: "Cumulative cache hit rate (incl. subagents)",
    agyNote: "Auto-compaction threshold: unknown (no reliable HUD report)",
    newSessionTitle: "New session / awaiting message",
    newSessionDesc: "After the first message, speed, cache hit rate, session tokens and cost will show live.",
    currentEngineQuota: "Current engine quota",
    resetIn: "Resets in",
    otherEngineQuota: "Other engines at a glance",
    hudStatsDetails: "HUD statistics details",
    hudVersion: "HUD version",
    hudSettings: "Settings",
    hudSettingsTitle: "Open T3 Hub Settings",
    hudUpdateCheck: "Check for updates",
    hudUpdateChecking: "Checking for updates…",
    hudUpdateCurrent: "Up to date",
    hudUpdateAvailable: "Update available",
    hudUpdateApply: "Update to {version}",
    hudUpdateApplying: "Installing update…",
    hudUpdateDone: "Updated to {version}",
    hudUpdateStaged: "The full {version} package is downloaded and staged. It will install automatically when T3 is idle. No action is needed.",
    hudUpdateInterrupted: "The previous update was interrupted.",
    hudUpdateRecover: "Recover interrupted update",
    hudUpdateRecovering: "Recovering update…",
    hudUpdateRecovered: "The interrupted update was recovered.",
    hudUpdateUnsupported: "This release has no compatible update package.",
    hudUpdateReleases: "View releases",
    hudUpdateCheckFailed: "Could not check for updates. Try again later.",
    hudUpdateConnectionFailed: "Could not reach the update service. Try again later.",
    hudUpdateFailed: "Update failed. Check for updates again before retrying.",
    hudUpdateUnconfirmed: "Update result unconfirmed. Check the installed version again.",
    hudUpdateBusy: "Another update is in progress. Check again shortly.",
    hudUpdateChanged: "The available version changed. Check for updates again.",
    hudUpdateInvalid: "The update package could not be verified. Check for updates again.",
    hudUpdateUnavailable: "HUD updates are currently unavailable. Try again later.",
    remaining: "Left",
    engineModel: "Engine / Model",
    streamSpeed: "Estimated live speed",
    approxSpeedPrefix: "≈",
    turnSpeedPrefix: "Turn",
    avgSpeed: "Avg",
    avgDecodeSpeed: "Avg Decode Speed",
    lastTurnSpeed: "Last Turn Speed",
    e2eSpeed: "End-to-end (incl. prefill)",
    turnCacheRate: "This-turn cache hit rate",
    cacheSessionShort: "Session cache",
    cacheSessionTitle: "Current-turn cache usage is unavailable; showing this chat's cumulative rate",
    cacheUnknownTitle: "No cache data",
    turnCacheUnavailableNote: "Current-turn cache data is unavailable; the top bar shows the cumulative rate when available",
    lastCallCacheRate: "Latest model call (native record)",
    mainSessionCacheRate: "Main session total",
    inclusiveSessionCacheRate: "Total incl. subagents",
    cacheSaved: "Saved via cache",
    contextRatio: "Model / reported capacity usage",
    totalTokensWithSub: "Total tokens (incl. subagents)",
    mainSubPrefix: "↳ Main / subagents",
    inpCacheRead: "↳ Input / cache read",
    outReasoning: "↳ Output / reasoning",
    mainSessionCost: "Main session cost",
    subagents: "Subagents",
    totalCost: "Session total",
    unknownModel: "Unknown model",
    untitled: "Untitled",
    currentSession: "Current session",
    rounds: "turns",
    est: " (est.)",
    gitGraph: "Git Graph",
    workingClean: "Working tree clean",
    noCommits: "No commits yet",
    noMatch: "No matching commits",
    loadingGraph: "Loading Git Graph...",
    loadingDetail: "Loading commit detail...",
    noMessage: "(no message)",
    filesCount: "files",
    readFail: "Failed to load detail",
    overlay: "Toggle Git Graph window (Option+G)",
    refreshGraph: "Refresh graph",
    filterCommits: "Filter commits...",
    graphColumn: "Graph",
    descriptionColumn: "Description",
    dateColumn: "Date",
    authorColumn: "Author",
    commitColumn: "Commit",
    cleanStatus: "Clean",
    switchLanguage: "Switch language",
    close: "Close (Esc)",
    collapse: "Collapse details",
    uncommitted: "Uncommitted",
    modified: "mod",
    newFiles: "new",
    remoteWorkspace: "This thread runs on a remote server; its Git repo is not mounted locally",
    diffCode: "Code",
    diffTest: "Tests",
    diffTotal: "Total",
    branchChanges: "Changes",
    worktreeChanges: "Working tree",
    compareVs: "vs",
    clickToInspect: "Inspect",
    codeHealth: "Code Health",
    insightOverDefensive: "Over-defensive",
    insightOptimizable: "Optimizable",
    insightClean: "No obvious over-defensive or redundant patterns",
    insightUnavailable: "Patch unavailable or truncated — code health check skipped",
    insightHits: "hits",
    loadingBranchDiff: "Loading diff insights...",
  },
};

export let hudLang: HudLang | null = null;
export let hudConfig: HudConfigState = { defaultLang: "zh" };

export function __set_hudLang(v: HudLang | null): void {
  hudLang = v;
}

export function t(key: string): string {
  const dict = I18N[hudLang || "zh"] || I18N.zh;
  return dict[key] || key;
}

export function detectLangFromDom(): HudLang | null {
  try {
    const docLang = (document.documentElement.lang || "").toLowerCase();
    if (docLang.startsWith("zh")) return "zh";
    if (docLang.startsWith("en")) return "en";
    const bodyText = document.body ? document.body.innerText || "" : "";
    const zhMarkers = ["想问什么", "本地工作副本", "新会话", "设置", "累计缓存", "图谱"];
    const enMarkers = ["Ask anything", "Local working copy", "New thread", "Settings"];
    let zhHits = 0;
    let enHits = 0;
    for (const m of zhMarkers) if (bodyText.includes(m)) zhHits++;
    for (const m of enMarkers) if (bodyText.includes(m)) enHits++;
    try {
      const textarea = document.querySelector('[data-slot="composer-shell"] textarea') as HTMLTextAreaElement | null;
      const ph = textarea?.placeholder || "";
      if (zhMarkers.some((m) => ph.includes(m))) zhHits += 2;
      if (enMarkers.some((m) => ph.includes(m))) enHits += 2;
    } catch {
      // ignore
    }
    if (zhHits > 0 && zhHits > enHits) return "zh";
    if (enHits > 0 && enHits > zhHits) return "en";
  } catch {
    // ignore
  }
  return null;
}

export function resolveLang(): HudLang {
  try {
    const ls = localStorage.getItem("t3-hud-lang");
    if (ls === "zh" || ls === "en") return ls;
  } catch {
    // ignore
  }
  if (hudConfig && (hudConfig.userLang === "zh" || hudConfig.userLang === "en")) {
    return hudConfig.userLang;
  }
  const domLang = detectLangFromDom();
  if (domLang) return domLang;
  if (hudConfig && (hudConfig.defaultLang === "en" || hudConfig.defaultLang === "zh")) {
    return hudConfig.defaultLang;
  }
  return "zh";
}

export async function switchLang(target: HudLang | "auto"): Promise<void> {
  try {
    const nowTs = Date.now();
    if (target === "auto") {
      localStorage.removeItem("t3-hud-lang");
      localStorage.setItem("t3-hud-lang-ts", String(nowTs));
      await callBackend("setConfig", { userLang: "auto", langUpdatedAt: nowTs });
      hudConfig.userLang = "auto";
    } else {
      localStorage.setItem("t3-hud-lang", target);
      localStorage.setItem("t3-hud-lang-ts", String(nowTs));
      await callBackend("setConfig", { userLang: target, langUpdatedAt: nowTs });
      hudConfig.userLang = target;
    }
  } catch {
    // ignore
  }
  hudLang = resolveLang();
  __fwd.applyLangToDom();
  __fwd.hideGitStatPopover();
  if (__fwd.latestStats) __fwd.renderTopbarStats(__fwd.latestStats);
  if (__fwd.drawerOpen) __fwd.renderGitGraphList();
  if (__fwd.selectedCommitDetail) __fwd.renderCommitDetail(__fwd.selectedCommitDetail);
  if (__fwd.popover.classList.contains("visible")) {
    if (__fwd.currentPopoverMode === "context") __fwd.renderContextRingPopover();
    else __fwd.renderStatsPopover();
    __fwd.updateLangSwitchButtons();
  }
}

export async function syncConfigLang(): Promise<void> {
  try {
    const cfg = await callBackend<(HudConfigResponse & { t3EnvironmentId?: string }) | null>("getConfig");
    if (!cfg || !cfg.ok) return;
    if (typeof cfg.t3EnvironmentId === "string" && cfg.t3EnvironmentId) __fwd.hudLocalQuotaEnvironmentId = cfg.t3EnvironmentId;
    if (Array.isArray(cfg.fallbackModelRateRules) && cfg.fallbackModelRateRules.length) {
      window.__t3HudFallbackModelRateRules = cfg.fallbackModelRateRules;
    }
    hudConfig = { defaultLang: cfg.defaultLang === "en" ? "en" : "zh", userLang: cfg.userLang };
    const remoteTs = Number(cfg.langUpdatedAt);
    if (!Number.isFinite(remoteTs) || remoteTs <= 0) return;
    const localTs = Number(localStorage.getItem("t3-hud-lang-ts")) || 0;
    if (remoteTs <= localTs) return;
    localStorage.setItem("t3-hud-lang-ts", String(remoteTs));
    if (cfg.userLang === "zh" || cfg.userLang === "en") {
      localStorage.setItem("t3-hud-lang", cfg.userLang);
    } else if (cfg.userLang === null || cfg.userLang === "auto") {
      localStorage.removeItem("t3-hud-lang");
    }
    hudLang = resolveLang();
    __fwd.applyLangToDom();
  } catch {
    // ignore
  }
}

export function langSwitchLabel(): string {
  return hudLang === "zh" ? "EN" : "中文";
}

export function langSwitchTarget(): HudLang {
  return hudLang === "zh" ? "en" : "zh";
}
