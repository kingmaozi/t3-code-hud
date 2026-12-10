import { callBackend, GIT_BRANCH_ICON, laneColor } from "./backend-rpc";
import {
  __set_activeDetailJumpKey,
  __set_activeStatPopoverTrigger,
  __set_branchDiffReqSeq,
  __set_detailReqSeq,
  __set_lastLoadedGraphThreadId,
  __set_latestGraph,
  __set_selectedCommitDetail,
  __set_selectedCommitHash,
  BRANCH_DIFF_SELECTION_KEY,
  branchBtnText,
  branchDiffBarEl,
  branchDiffReqSeq,
  branchPillEl,
  commitBodyEl,
  commitMetaEl,
  commitMsgEl,
  commitPane,
  detailReqSeq,
  dirtyBadge,
  drawer,
  drawerOpen,
  gitListEl,
  gitStatPopoverEl,
  lastRemotePayload,
  latestGraph,
  repoTitleEl,
  searchInput,
  selectedCommitHash,
  statusBadgeEl,
} from "./dom-shell";
import { __fwd } from "./forward";
import { escapeHtml, hudLang, t } from "./i18n-format";
import { getRouteHint } from "./router-hint";
import type {
  FallbackCwdInfo,
  HudGitCommitNode,
  HudGitDiffFile,
  HudGitDiffStatBucket,
  HudGitDiffStats,
  HudGitRef,
  RendererCommitDetail,
} from "./types";

export function graphLaneCount(maxLanes: number | null | undefined): number {
  return Math.max(1, Math.min(64, Math.floor(Number(maxLanes) || 1)));
}

export function graphColumnWidth(maxLanes: number | null | undefined): number {
  return Math.max(52, Math.min(130, graphLaneCount(maxLanes) * 16 + 28));
}

export function buildRowSvg(commit: HudGitCommitNode, maxLanes: number): string {
  const lanesShown = graphLaneCount(maxLanes);
  const width = graphColumnWidth(maxLanes) - 1;
  const laneStep = Math.min(16, (width - 28) / Math.max(1, lanesShown - 1));
  const laneIndex = (value: number): number => Math.max(0, Math.min(lanesShown - 1, Math.floor(Number(value) || 0)));
  const xFor = (value: number): number => 14 + laneIndex(value) * laneStep;
  const rowH = 38;
  const midY = rowH / 2;
  const lane = laneIndex(commit.lane);
  const cx = xFor(lane);
  let paths = "";

  for (const l of commit.passThroughLanes || []) {
    const x = xFor(l);
    paths += `<line x1="${x}" y1="0" x2="${x}" y2="${rowH}" stroke="${laneColor(laneIndex(l))}" stroke-width="1.6" stroke-opacity="0.6" />`;
  }
  for (const inLane of commit.incomingLanes || []) {
    const ix = xFor(inLane);
    const col = laneColor(laneIndex(inLane));
    paths +=
      ix === cx
        ? `<line x1="${cx}" y1="0" x2="${cx}" y2="${midY}" stroke="${col}" stroke-width="1.6" stroke-opacity="0.6" />`
        : `<path d="M ${ix} 0 C ${ix} 10, ${cx} 9, ${cx} ${midY}" fill="none" stroke="${col}" stroke-width="1.6" stroke-opacity="0.75" />`;
  }
  for (const conn of commit.parentConnections || []) {
    const tx = xFor(conn.toLane);
    const col = laneColor(conn.type === "branch-parent" ? laneIndex(conn.toLane) : lane);
    paths +=
      tx === cx
        ? `<line x1="${cx}" y1="${midY}" x2="${cx}" y2="${rowH}" stroke="${col}" stroke-width="1.6" stroke-opacity="0.6" />`
        : `<path d="M ${cx} ${midY} C ${cx} 29, ${tx} 28, ${tx} ${rowH}" fill="none" stroke="${col}" stroke-width="1.6" stroke-opacity="0.75" />`;
  }

  const isHead = (commit.refs || []).some((r) => r.isHead || r.kind === "head");
  const nodeSvg = isHead
    ? `<circle cx="${cx}" cy="${midY}" r="5.5" fill="var(--git-lane-bg)" stroke="#5d5d5d" stroke-width="1.5" /><circle cx="${cx}" cy="${midY}" r="2.6" fill="#5d5d5d" />`
    : `<circle cx="${cx}" cy="${midY}" r="3.2" fill="${laneColor(lane)}" />`;
  return `<svg width="${width}" height="${rowH}" viewBox="0 0 ${width} ${rowH}" style="display:block" aria-hidden="true">${paths}${nodeSvg}</svg>`;
}

export function displayCommitRefs(refs: HudGitRef[] | null | undefined): HudGitRef[] {
  const expanded: HudGitRef[] = [];
  for (const ref of refs || []) {
    const label = String(ref.label || "");
    if (ref.isHead || ref.kind === "head" || label.startsWith("HEAD -> ")) {
      expanded.push({ kind: "head", label: "HEAD", isHead: true });
      const branch = label.replace(/^HEAD\s*(?:->|→)\s*/, "");
      if (branch && branch !== "HEAD") expanded.push({ kind: "branch", label: branch, isHead: false });
    } else {
      const kind = ref.kind === "branch" || ref.kind === "remote" || ref.kind === "tag" ? ref.kind : "branch";
      expanded.push({ kind, label, isHead: false });
    }
  }
  const seen = new Set<string>();
  return expanded.filter((ref) => {
    if (!ref.label || seen.has(ref.label)) return false;
    seen.add(ref.label);
    return true;
  });
}

export function formatCommitDate(commit: Pick<HudGitCommitNode, "timestamp" | "relTime">): string {
  if (Number(commit.timestamp) > 0) {
    const date = new Date(Number(commit.timestamp) * 1000);
    if (Number.isFinite(date.getTime())) {
      const two = (n: number): string => String(n).padStart(2, "0");
      return `${two(date.getMonth() + 1)}/${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}`;
    }
  }
  return commit.relTime || "--";
}

export function isTestFilePath(filePath: unknown): boolean {
  let p = String(filePath || "").trim();
  if (p.length >= 2 && p.startsWith('"') && p.endsWith('"')) p = p.slice(1, -1);
  p = p.replace(/\\/g, "/");
  if (!p) return false;
  if (/\{[^{}]*? => ([^{}]*)\}/.test(p)) {
    p = p.replace(/\{[^{}]*? => ([^{}]*)\}/g, "$1");
  } else if (p.includes(" => ")) {
    p = p.slice(p.lastIndexOf(" => ") + 4);
  }
  p = p.replace(/\/+/g, "/").replace(/^\/+/, "");
  if (!p) return false;
  return (
    /(?:^|\/)(?:__tests__|__mocks__|__fixtures__|tests?|specs?|e2e|cypress|playwright)\//i.test(p) ||
    /(?:^|\/)(?:test|spec)\.[a-z0-9]+$/i.test(p) ||
    /(?:^|\/)test_[^/]+\.[a-z0-9]+$/i.test(p) ||
    /(?:\.|_|-)(?:test|spec|tests|specs|e2e)\.[a-z0-9]+$/i.test(p) ||
    /(?:Test|Tests|Spec|Specs)\.(?:java|kt|swift|cs|go|rb|php)$/i.test(p)
  );
}

export function normalizeDiffBucket(bucket: Partial<HudGitDiffStatBucket> | null | undefined): HudGitDiffStatBucket {
  return {
    added: Math.max(0, Number(bucket?.added) || 0),
    deleted: Math.max(0, Number(bucket?.deleted) || 0),
    files: Math.max(0, Number(bucket?.files) || 0),
  };
}

export function hasValidDiffStats(stats: Partial<HudGitDiffStats> | null | undefined): stats is HudGitDiffStats {
  return !!(
    stats &&
    typeof stats === "object" &&
    stats.total &&
    typeof stats.total === "object" &&
    (stats.total.added != null || stats.total.deleted != null || stats.total.files != null)
  );
}

export function computeDiffStatsFromFiles(
  files: Array<Partial<HudGitDiffFile> & { path?: string }> | null | undefined,
): HudGitDiffStats {
  const list = Array.isArray(files) ? files : [];
  const code: HudGitDiffStatBucket = { added: 0, deleted: 0, files: 0 };
  const test: HudGitDiffStatBucket = { added: 0, deleted: 0, files: 0 };
  for (const f of list) {
    if (!f || typeof f !== "object") continue;
    const isTest = f.category === "test" || (f.category !== "code" && isTestFilePath(f.path));
    const bucket = isTest ? test : code;
    bucket.added += Math.max(0, Number(f.added) || 0);
    bucket.deleted += Math.max(0, Number(f.deleted) || 0);
    bucket.files += 1;
  }
  return {
    code,
    test,
    total: {
      added: code.added + test.added,
      deleted: code.deleted + test.deleted,
      files: code.files + test.files,
    },
  };
}

export function resolveDiffStats(
  rawStats: Partial<HudGitDiffStats> | null | undefined,
  files: Array<Partial<HudGitDiffFile> & { path?: string }> | null | undefined,
): HudGitDiffStats | null {
  if (hasValidDiffStats(rawStats)) {
    return {
      code: normalizeDiffBucket(rawStats.code),
      test: normalizeDiffBucket(rawStats.test),
      total: normalizeDiffBucket(rawStats.total),
    };
  }
  if (Array.isArray(files) && files.length > 0) {
    return computeDiffStatsFromFiles(files);
  }
  return null;
}

export function computeGitStatPopoverPos(
  triggerRect: { left: number; width: number; top: number; bottom: number },
  popSize: { width?: number; height?: number } | null | undefined,
  viewport: { width?: number; height?: number } | null | undefined,
): { left: number; top: number; flipped: boolean } {
  const vw = Math.max(1, Number(viewport?.width) || 1024);
  const vh = Math.max(1, Number(viewport?.height) || 768);
  const pw = Math.max(0, Number(popSize?.width) || 200);
  const ph = Math.max(0, Number(popSize?.height) || 100);
  const gap = 6;
  const margin = 8;
  const rawLeft = triggerRect.left + (triggerRect.width - pw) / 2;
  const maxLeft = Math.max(margin, vw - pw - margin);
  const left = Math.min(maxLeft, Math.max(margin, Math.round(rawLeft)));
  let top = Math.round(triggerRect.bottom + gap);
  let flipped = false;
  if (top + ph > vh - margin) {
    const above = Math.round(triggerRect.top - ph - gap);
    if (above >= margin || triggerRect.top > vh - triggerRect.bottom) {
      top = Math.max(margin, above);
      flipped = true;
    } else {
      top = Math.max(margin, vh - ph - margin);
    }
  }
  return { left, top, flipped };
}

export function buildGitStatPopoverHtml(stats: Partial<HudGitDiffStats> | null | undefined): string {
  const resolved = resolveDiffStats(stats, null);
  if (!resolved) return "";
  const { code, test, total } = resolved;
  return `<div class="t3-git-stat-pop-grid">
      <span class="t3-git-stat-pop-lbl">${escapeHtml(t("diffCode"))}</span>
      <span class="t3-git-stat-pop-num t3-diff-add">+${code.added}</span>
      <span class="t3-git-stat-pop-num t3-diff-del">-${code.deleted}</span>
      <span class="t3-git-stat-pop-lbl">${escapeHtml(t("diffTest"))}</span>
      <span class="t3-git-stat-pop-num t3-diff-add">+${test.added}</span>
      <span class="t3-git-stat-pop-num t3-diff-del">-${test.deleted}</span>
      <div class="t3-git-stat-pop-sep"></div>
      <span class="t3-git-stat-pop-total-lbl">${escapeHtml(t("diffTotal"))}</span>
      <span class="t3-git-stat-pop-num t3-git-stat-pop-total-num t3-diff-add">+${total.added}</span>
      <span class="t3-git-stat-pop-num t3-git-stat-pop-total-num t3-diff-del">-${total.deleted}</span>
    </div>`;
}

export function hideGitStatPopover(): void {
  __set_activeStatPopoverTrigger(null);
  if (!gitStatPopoverEl) return;
  gitStatPopoverEl.classList.remove("visible");
  gitStatPopoverEl.setAttribute("aria-hidden", "true");
}

export function showGitStatPopover(triggerEl: Element | null, stats: Partial<HudGitDiffStats> | null | undefined): void {
  if (!gitStatPopoverEl || !triggerEl) return;
  const html = buildGitStatPopoverHtml(stats);
  if (!html) {
    hideGitStatPopover();
    return;
  }
  __set_activeStatPopoverTrigger(triggerEl);
  gitStatPopoverEl.innerHTML = html;
  gitStatPopoverEl.classList.add("visible");
  gitStatPopoverEl.setAttribute("aria-hidden", "false");
  const rect = triggerEl.getBoundingClientRect();
  const popRect = gitStatPopoverEl.getBoundingClientRect();
  const pos = computeGitStatPopoverPos(
    rect,
    { width: popRect.width || gitStatPopoverEl.offsetWidth || 200, height: popRect.height || gitStatPopoverEl.offsetHeight || 100 },
    { width: window.innerWidth, height: window.innerHeight },
  );
  gitStatPopoverEl.style.left = `${pos.left}px`;
  gitStatPopoverEl.style.top = `${pos.top}px`;
}

export function renderBranchDiffBar(): void {
  if (!branchDiffBarEl) return;
  const bd = latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly ? latestGraph.branchDiff : null;
  const stats = bd?.diffStats ? resolveDiffStats(bd.diffStats, null) : null;
  if (!bd || !stats || !String(bd.baseRef || "").trim()) {
    branchDiffBarEl.classList.add("hidden");
    branchDiffBarEl.innerHTML = "";
    return;
  }
  const isWorktree = bd.kind === "worktree";
  const label = isWorktree ? t("worktreeChanges") : t("branchChanges");
  const baseRef = String(bd.baseRef || "").trim();
  const baseHtml = baseRef
    ? `<span class="t3-git-branch-diff-base" title="${escapeHtml(baseRef)}">${escapeHtml(t("compareVs"))} ${escapeHtml(baseRef)}</span>`
    : "";
  const active = selectedCommitHash === BRANCH_DIFF_SELECTION_KEY && !commitPane.classList.contains("hidden");
  branchDiffBarEl.classList.remove("hidden");
  branchDiffBarEl.innerHTML = `
      <button type="button" class="t3-git-branch-diff-pill${active ? " active" : ""}" data-git-stat-trigger="branch-diff" aria-pressed="${active}">
        <span class="t3-git-branch-diff-sym" aria-hidden="true">±</span>
        <span class="t3-git-branch-diff-label">${escapeHtml(label)}</span>
        ${baseHtml}
        <span class="t3-git-branch-diff-nums">
          <span class="t3-diff-add">+${stats.total.added}</span>
          <span class="t3-diff-del">-${stats.total.deleted}</span>
        </span>
      </button>
      <span class="t3-git-branch-diff-hint">${escapeHtml(t("clickToInspect"))}</span>
    `;
}

export async function openBranchDiffDetail(): Promise<void> {
  if (
    !latestGraph?.ok ||
    latestGraph.isRemoteGit ||
    latestGraph.remoteOnly ||
    !String(latestGraph.branchDiff?.baseRef || "").trim()
  ) {
    return;
  }
  const bd = latestGraph.branchDiff;
  if (!bd || !bd.diffStats) return;
  hideGitStatPopover();
  if (selectedCommitHash === BRANCH_DIFF_SELECTION_KEY && !commitPane.classList.contains("hidden")) {
    clearCommitPaneDom();
    renderGitGraphList();
    return;
  }
  const reqSeq = detailReqSeq + 1;
  __set_detailReqSeq(reqSeq);
  const branchReqSeq = branchDiffReqSeq + 1;
  __set_branchDiffReqSeq(branchReqSeq);
  __set_selectedCommitHash(BRANCH_DIFF_SELECTION_KEY);
  __set_selectedCommitDetail(null);
  __set_activeDetailJumpKey(null);
  commitPane.classList.remove("hidden");
  renderGitGraphList();
  const isWorktree = bd.kind === "worktree";
  const baseRef = String(bd.baseRef || "").trim();
  commitMsgEl.textContent = t("loadingBranchDiff");
  commitMetaEl.textContent = baseRef ? `${t("compareVs")} ${baseRef}` : isWorktree ? t("worktreeChanges") : t("branchChanges");
  commitBodyEl.textContent = "";

  const hintSnap = getRouteHint();
  const fallbackSnap = typeof getFallbackCwd === "function" ? getFallbackCwd() : null;
  const envSnap = fallbackSnap?.environmentId || lastRemotePayload?.environmentId || "";
  const threadSnap = lastRemotePayload?.threadId || null;
  let res: RendererCommitDetail | null;
  try {
    res = await callBackend<RendererCommitDetail>("getGitGraph", "__HUB_RPC__", "git:branchDiffDetail", {
      threadHint: hintSnap,
      baseRef: bd.baseRef,
      fallbackCwd: fallbackSnap,
      ...(envSnap ? { environmentId: envSnap } : {}),
    });
  } catch (err) {
    const errMsg = err instanceof Error ? err.message : String(err || t("readFail"));
    res = { ok: false, error: errMsg };
  }
  const curFallback = typeof getFallbackCwd === "function" ? getFallbackCwd() : null;
  const curEnv = curFallback?.environmentId || lastRemotePayload?.environmentId || "";
  if (
    branchReqSeq !== branchDiffReqSeq ||
    reqSeq !== detailReqSeq ||
    selectedCommitHash !== BRANCH_DIFF_SELECTION_KEY ||
    !drawerOpen ||
    getRouteHint() !== hintSnap ||
    curEnv !== envSnap ||
    (lastRemotePayload?.threadId || null) !== threadSnap
  ) {
    return;
  }
  if (!res || !res.ok) {
    commitMsgEl.textContent = res?.error || t("readFail");
    return;
  }
  const detail: RendererCommitDetail = {
    ...res,
    isBranchDiff: true,
    kind: res.kind || bd.kind || "branch",
    baseRef: res.baseRef || bd.baseRef || "",
    diffStats: resolveDiffStats(res.diffStats, res.files) || resolveDiffStats(bd.diffStats, null) || undefined,
  };
  __set_selectedCommitDetail(detail);
  __fwd.renderCommitDetail(detail);
}

export function gitTableHeader(): string {
  return `<div class="t3-git-table-head" role="row">
      <div role="columnheader">${escapeHtml(t("graphColumn"))}</div>
      <div role="columnheader">${escapeHtml(t("descriptionColumn"))}</div>
      <div class="t3-git-date" role="columnheader">${escapeHtml(t("dateColumn"))}</div>
      <div class="t3-git-author" role="columnheader">${escapeHtml(t("authorColumn"))}</div>
      <div class="t3-git-sha" role="columnheader">${escapeHtml(t("commitColumn"))}</div>
    </div>`;
}

export function renderGitGraphList(): void {
  if (!latestGraph) return;
  hideGitStatPopover();
  repoTitleEl.textContent = t("gitGraph");
  const header = gitTableHeader();
  if (!latestGraph.ok) {
    renderBranchDiffBar();
    branchPillEl.textContent = "--";
    branchPillEl.title = "";
    statusBadgeEl.textContent = "";
    statusBadgeEl.title = "";
    dirtyBadge.style.display = "none";
    if (latestGraph.remoteOnly) {
      const remoteCwd = latestGraph.remoteCwd || "";
      const msg =
        hudLang === "en"
          ? `This thread runs on a remote server (${remoteCwd}); its Git repo is not mounted locally`
          : `当前会话运行在远程服务器 (${remoteCwd})，本地无法直接读取远端 Git 仓库`;
      gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(msg)}</div>`;
      return;
    }
    gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(latestGraph.error || t("noCommits"))}</div>`;
    return;
  }

  drawer.style.setProperty("--git-graph-width", `${graphColumnWidth(latestGraph.maxLanes)}px`);
  branchPillEl.textContent = latestGraph.projectTitle || latestGraph.currentBranch || "HEAD";
  branchPillEl.title = [latestGraph.repoPath, latestGraph.currentBranch].filter(Boolean).join(" · ");
  branchBtnText.textContent = t(window.innerWidth < 640 ? "graph" : "gitGraph");
  renderBranchDiffBar();

  const wt = latestGraph.workingTree;
  if (wt && !wt.clean) {
    statusBadgeEl.textContent = `${wt.total} ${t("uncommitted")}`;
    statusBadgeEl.title = `${t("uncommitted")}: ${wt.total} (${wt.modified} ${t("modified")} / ${wt.untracked} ${t("newFiles")})`;
    dirtyBadge.textContent = `*${wt.total}`;
    dirtyBadge.style.display = "inline-block";
  } else if (wt) {
    statusBadgeEl.textContent = t("cleanStatus");
    statusBadgeEl.title = t("workingClean");
    dirtyBadge.style.display = "none";
  } else {
    statusBadgeEl.textContent = "--";
    statusBadgeEl.title = "";
    dirtyBadge.style.display = "none";
  }
  __fwd.scheduleLayoutSync();

  const q = (searchInput.value || "").trim().toLowerCase();
  const commits = (latestGraph.commits || []).filter((c) => {
    if (!q) return true;
    return [c.subject, c.shortHash, c.hash, c.author, ...displayCommitRefs(c.refs).map((r) => r.label)].some((value) =>
      String(value || "").toLowerCase().includes(q),
    );
  });

  if (commits.length === 0) {
    gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(t(q ? "noMatch" : "noCommits"))}</div>`;
    return;
  }

  const historyText = latestGraph.partialHistory
    ? latestGraph.historyScope === "repo-activity"
      ? hudLang === "en"
        ? "Recent repository activity may include other branches; relationships are unknown."
        : "最近仓库活动可能包含其他分支；提交关系未知。"
      : hudLang === "en"
        ? "Showing available history; commit relationships may be unknown."
        : "显示当前可用历史；提交之间的关系可能未知。"
    : latestGraph.firstParentOnly
      ? hudLang === "en"
        ? "Remote history follows first parents; merge connections may be incomplete."
        : "远端提交历史；合并分支的连线可能不完整。"
      : "";
  const historyNotice = historyText ? `<div class="t3-empty-msg">${escapeHtml(historyText)}</div>` : "";
  const maxLanes = latestGraph.maxLanes;
  gitListEl.innerHTML =
    header +
    historyNotice +
    commits
      .map((c) => {
        const refs = displayCommitRefs(c.refs);
        const refsHtml = refs.length
          ? `<span class="t3-git-refs">${refs
              .map(
                (r) =>
                  `<span class="t3-git-ref ${r.kind}${r.label.length <= 18 ? " short" : ""}" title="${escapeHtml(r.label)}">${GIT_BRANCH_ICON}<span class="t3-git-ref-label">${escapeHtml(r.label)}</span></span>`,
              )
              .join("")}</span>`
          : "";
        const selected = c.hash === selectedCommitHash;
        const shortHash = String(c.shortHash || c.hash || "").slice(0, 7);
        const rowStats = resolveDiffStats(c.diffStats, null);
        const rowStatHtml =
          rowStats && (rowStats.total.added > 0 || rowStats.total.deleted > 0)
            ? `<span class="t3-git-row-stat" data-git-stat-trigger="commit" data-stat-hash="${escapeHtml(c.hash)}"><span class="t3-diff-add">+${rowStats.total.added}</span><span class="t3-diff-del">-${rowStats.total.deleted}</span></span>`
            : "";
        return `<div class="t3-git-row${selected ? " selected" : ""}" role="row" tabindex="0" aria-selected="${selected}" data-hash="${escapeHtml(c.hash)}">
        <div class="t3-git-graph-cell" role="cell">${q ? "" : buildRowSvg(c, maxLanes)}</div>
        <div class="t3-git-main-cell" role="cell">${refsHtml}<span class="t3-git-subj" title="${escapeHtml(c.subject)}">${escapeHtml(c.subject)}</span>${rowStatHtml}</div>
        <div class="t3-git-date" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.relTime)}">${escapeHtml(formatCommitDate(c))}</span></div>
        <div class="t3-git-author" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.author)}">${escapeHtml(c.author)}</span></div>
        <div class="t3-git-sha" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.hash)}">${escapeHtml(shortHash)}</span></div>
      </div>`;
      })
      .join("");
}

export function formatColoredPatch(patch: string | null | undefined): string {
  if (!patch) return "";
  const stripDiffPrefix = (raw: string, prefix: string): string => {
    let s = String(raw || "").trim();
    if (s.startsWith('"') && s.endsWith('"') && s.length >= 2) s = s.slice(1, -1);
    if (s.startsWith(prefix)) s = s.slice(prefix.length);
    return s;
  };
  interface PatchSection {
    file: string;
    lines: string[];
    sawDiffHeader: boolean;
    sawHunk: boolean;
  }
  const sections: PatchSection[] = [];
  let current: PatchSection | null = null;
  let newLine: number | null = null;
  let inHunk = false;
  let remainingOld = 0;
  let remainingNew = 0;
  const ensureSection = (file: string): PatchSection => {
    if (!current) {
      current = { file: file || "", lines: [], sawDiffHeader: false, sawHunk: false };
      sections.push(current);
    }
    return current;
  };
  for (const line of String(patch).split("\n")) {
    if (line.startsWith("diff --git ")) {
      const m = line.match(/^diff --git\s+(?:"a\/([^"]+)"|a\/(\S+))\s+(?:"b\/([^"]+)"|b\/(.+))$/);
      const initialFile = m ? m[3] || m[4] || m[1] || m[2] || "" : "";
      current = { file: initialFile, lines: [], sawDiffHeader: true, sawHunk: false };
      sections.push(current);
      newLine = null;
      inHunk = false;
      remainingOld = 0;
      remainingNew = 0;
      current.lines.push(`<div class="t3-patch-line t3-patch-meta">${escapeHtml(line)}</div>`);
      continue;
    }
    const insideHunk = inHunk && (remainingOld > 0 || remainingNew > 0);
    if (!insideHunk && line.startsWith("--- ")) {
      inHunk = false;
      remainingOld = 0;
      remainingNew = 0;
      const oldPath = stripDiffPrefix(line.slice(4), "a/");
      if (!current || (!current.sawDiffHeader && current.sawHunk)) {
        current = { file: oldPath && oldPath !== "/dev/null" ? oldPath : "", lines: [], sawDiffHeader: false, sawHunk: false };
        sections.push(current);
        newLine = null;
      } else if (!current.file && oldPath && oldPath !== "/dev/null") {
        current.file = oldPath;
      }
      current.lines.push(`<div class="t3-patch-line t3-patch-meta">${escapeHtml(line)}</div>`);
      continue;
    }
    const sec = ensureSection("");
    const esc = escapeHtml(line);
    if (!insideHunk && line.startsWith("+++ ")) {
      inHunk = false;
      remainingOld = 0;
      remainingNew = 0;
      const newPath = stripDiffPrefix(line.slice(4), "b/");
      if (newPath && newPath !== "/dev/null") sec.file = newPath;
      sec.lines.push(`<div class="t3-patch-line t3-patch-meta">${esc}</div>`);
      continue;
    }
    if (line.startsWith("@@")) {
      const m = line.match(/^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@/);
      if (m) {
        remainingOld = m[2] !== undefined ? Number(m[2]) : 1;
        newLine = Number(m[3]);
        remainingNew = m[4] !== undefined ? Number(m[4]) : 1;
        inHunk = remainingOld > 0 || remainingNew > 0;
      } else {
        newLine = null;
        inHunk = false;
        remainingOld = 0;
        remainingNew = 0;
      }
      sec.sawHunk = true;
      sec.lines.push(`<div class="t3-patch-line t3-patch-hunk">${esc}</div>`);
      continue;
    }
    if (line.startsWith("+")) {
      const lineAttr = newLine != null ? ` data-patch-line="${newLine}"` : "";
      if (newLine != null) newLine += 1;
      if (inHunk && remainingNew > 0) remainingNew -= 1;
      if (inHunk && remainingOld <= 0 && remainingNew <= 0) inHunk = false;
      sec.lines.push(`<div class="t3-patch-line t3-diff-add"${lineAttr}>${esc}</div>`);
      continue;
    }
    if (line.startsWith("-")) {
      if (inHunk && remainingOld > 0) remainingOld -= 1;
      if (inHunk && remainingOld <= 0 && remainingNew <= 0) inHunk = false;
      sec.lines.push(`<div class="t3-patch-line t3-diff-del">${esc}</div>`);
      continue;
    }
    if (line.startsWith("\\")) {
      sec.lines.push(`<div class="t3-patch-line t3-patch-meta">${esc}</div>`);
      continue;
    }
    const lineAttr = insideHunk && newLine != null ? ` data-patch-line="${newLine}"` : "";
    if (insideHunk) {
      if (newLine != null) newLine += 1;
      if (remainingOld > 0) remainingOld -= 1;
      if (remainingNew > 0) remainingNew -= 1;
      if (remainingOld <= 0 && remainingNew <= 0) inHunk = false;
    }
    sec.lines.push(`<div class="t3-patch-line"${lineAttr}>${esc || " "}</div>`);
  }
  return sections
    .map((sec) => {
      const escFile = escapeHtml(sec.file);
      return `<div class="t3-patch-file" data-diff-file="${escFile}" data-patch-file="${escFile}">${sec.lines.join("")}</div>`;
    })
    .join("");
}

export function clearCommitPaneDom(): void {
  __set_detailReqSeq(detailReqSeq + 1);
  if (typeof branchDiffReqSeq === "number") __set_branchDiffReqSeq(branchDiffReqSeq + 1);
  if (typeof hideGitStatPopover === "function") hideGitStatPopover();
  __set_selectedCommitHash(null);
  __set_selectedCommitDetail(null);
  __set_activeDetailJumpKey(null);
  commitPane.classList.add("hidden");
  commitMsgEl.textContent = "";
  commitMetaEl.textContent = "";
  commitBodyEl.textContent = "";
}

export function clearGitDrawerDom(): void {
  hideGitStatPopover();
  clearCommitPaneDom();
  __set_latestGraph(null);
  __set_lastLoadedGraphThreadId(null);
  if (branchDiffBarEl) {
    branchDiffBarEl.classList.add("hidden");
    branchDiffBarEl.innerHTML = "";
  }
  gitListEl.textContent = "";
}

export function getFallbackCwd(): FallbackCwdInfo | null {
  if (!lastRemotePayload) return null;
  const cwd = lastRemotePayload.gitCwd || lastRemotePayload.repoPath || null;
  const environmentId = lastRemotePayload.environmentId || "";
  if (!cwd && !environmentId) return null;
  return { cwd, environmentId };
}
