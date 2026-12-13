import { callBackend } from "./backend-rpc";
import {
  __set_activeDetailJumpKey,
  __set_branchDiffReqSeq,
  __set_detailReqSeq,
  __set_lastLoadedGraphThreadId,
  __set_latestGraph,
  __set_selectedCommitDetail,
  __set_selectedCommitHash,
  activeDetailJumpKey,
  activeStatPopoverTrigger,
  branchDiffBarEl,
  branchDiffReqSeq,
  commitBodyEl,
  commitMetaEl,
  commitMsgEl,
  commitPane,
  detailReqSeq,
  drawer,
  drawerOpen,
  gitListEl,
  hudLocalQuotaEnvironmentId,
  lastRemotePayload,
  latestGraph,
  searchInput,
  selectedCommitHash,
} from "./dom-shell";
import {
  clearCommitPaneDom,
  formatColoredPatch,
  getFallbackCwd,
  hideGitStatPopover,
  isTestFilePath,
  openBranchDiffDetail,
  renderGitGraphList,
  resolveDiffStats,
  showGitStatPopover,
} from "./git-graph";
import { escapeHtml, hudLang, t } from "./i18n-format";
import { getHudRemoteProject, readFiberThreadProjection } from "./projection";
import { isConfirmedLocalQuotaEnv } from "./quota-external";
import { extractLastThreadIdFromHint, getRouteHint } from "./router-hint";
import { extractEnvironmentIdFromRouteHint, isRemoteMainSession } from "./subagent-pane-dom";
import type { HudGitDiffStatBucket, HudGitDiffStats, RendererCommitDetail, RendererGitGraph } from "./types";

interface RemoteGitBundleCache {
  inFlight?: Map<string, Promise<RendererGitGraph | null>>;
  cache?: Map<string, { at: number; value: string }>;
}

interface RemoteCommitPreviewCache {
  inFlight?: Map<string, Promise<Record<string, unknown> | null>>;
  cache?: Map<string, { at: number; value: string }>;
}

// Remote Git bundle over the T3 Connect WebSocket relay: pulls the raw git
// metadata files out of the remote repo and lets the backend assemble them.
export async function fetchRemoteGitBundle(
  envId: string,
  cwd: string,
  branch: string | null,
  options: { threadId?: string | null } = {},
): Promise<RendererGitGraph | null> {
  if (typeof window.__t3HudRemoteRpc !== "function" || !envId || !cwd) return null;
  const self = fetchRemoteGitBundle as unknown as RemoteGitBundleCache;
  const identity = JSON.stringify([envId, cwd, branch || "", options.threadId || ""]);
  const inFlight = (self.inFlight ||= new Map());
  if (inFlight.has(identity)) return inFlight.get(identity) ?? null;
  const work = (async (): Promise<RendererGitGraph | null> => {
    const rpc = (tag: string, payload: Record<string, unknown>) =>
      window.__t3HudRemoteRpc!(envId, tag, payload, 4500)
        .then((result) => (result?.ok ? result.value : null))
        .catch(() => null);
    const readFile = (relativePath: string) => rpc("projects.readFile", { cwd, relativePath, allowMissing: true });
    const toText = (value: unknown): string | null => {
      if (typeof value === "string") return value;
      const rec = value && typeof value === "object" ? (value as Record<string, unknown>) : null;
      if (rec && !rec.truncated && rec.exists !== false) {
        const candidate = rec.contents ?? rec.content ?? rec.text ?? rec.fileContent ?? null;
        return typeof candidate === "string" ? candidate : null;
      }
      return null;
    };
    const [headRaw, packedRaw, logRaw, configRaw, refs, status, branchResult] = await Promise.all([
      readFile(".git/HEAD"),
      readFile(".git/packed-refs"),
      readFile(".git/logs/HEAD"),
      readFile(".git/config"),
      rpc("vcs.listRefs", { cwd, limit: 50 }),
      rpc("vcs.refreshStatus", { cwd }),
      rpc("review.getBranchCommits", { cwd }),
    ]);
    let branchCommits = branchResult;
    if (!toText(logRaw) && (!Array.isArray(branchResult?.commits) || !branchResult.commits.length)) {
      // A linked worktree has a .git file, so the normal reflog may be unavailable.
      for (const baseRef of ["HEAD~30", "HEAD~1"]) {
        const range = await rpc("review.getBranchCommits", { cwd, baseRef });
        if (Array.isArray(range?.commits) && range.commits.length) {
          branchCommits = range;
          break;
        }
      }
    }
    const bundle: Record<string, unknown> = {
      environmentId: envId,
      cwd,
      branch: branch || null,
      gitConfig: null,
      gitHead: toText(headRaw),
      packedRefs: toText(packedRaw),
      headLog: toText(logRaw),
      vcsRefs: refs ?? null,
      vcsStatus: status ?? null,
      branchCommits: branchCommits ?? null,
      nativeCommits: [],
      nativeHistoryTruncated: true,
    };
    const headText = String(bundle.gitHead || "").trim();
    const refMatch = headText.match(/^ref:\s*(refs\/heads\/[A-Za-z0-9_./-]+)$/);
    const headRef = refMatch && refMatch[1] && !refMatch[1].split("/").some((part) => part === "." || part === "..") ? refMatch[1] : null;
    const headBranch = headRef ? headRef.slice("refs/heads/".length) : null;
    const looseRaw = headRef ? await readFile(`.git/${headRef}`) : null;
    const loose = toText(looseRaw)?.trim() || "";
    const packed =
      headRef && looseRaw?.exists === false
        ? String(bundle.packedRefs || "")
            .split("\n")
            .find((line) => line.endsWith(` ${headRef}`))
            ?.split(/\s+/)[0] || null
        : null;
    const headSha = (/^[a-f0-9]{40}$/i.test(headText) ? headText : /^[a-f0-9]{40}$/i.test(loose) ? loose : packed || "").toLowerCase();
    const verifiedHead = /^[a-f0-9]{40}$/.test(headSha) && !/^0{40}$/.test(headSha) ? headSha : null;
    bundle.resolvedHeadSha = verifiedHead;
    const origin = toText(configRaw)
      ?.match(/\[remote\s+"origin"\]\s*\n([\s\S]*?)(?:\n\s*\[[^\]\n]+\]\s*\n|$)/i)?.[1]
      ?.match(/^\s*url\s*=\s*(.+?)\s*$/im)?.[1]
      ?.trim();
    const github = origin?.match(/^(?:https:\/\/github\.com\/|git@github\.com:)([A-Za-z0-9_.-]+)\/([A-Za-z0-9_.-]+?)(?:\.git)?$/i);
    const githubRepo = github ? `${github[1]}/${github[2]}` : null;
    const cache = (self.cache ||= new Map());
    const now = Date.now();
    for (const [k, value] of cache) if (now - value.at > 120000) cache.delete(k);
    const key = JSON.stringify([identity, bundle.gitHead, bundle.packedRefs, bundle.headLog, verifiedHead, githubRepo, refs, status, branchCommits]);
    const safeToCache =
      key.length <= 65536 &&
      headRaw != null &&
      (!headRef || looseRaw != null) &&
      packedRaw != null &&
      logRaw != null &&
      configRaw != null &&
      refs != null &&
      status != null &&
      branchCommits != null;
    const hit = safeToCache && cache.get(key);
    if (hit) return JSON.parse(hit.value) as RendererGitGraph;
    let result = (await callBackend<RendererGitGraph | null>("getRemoteGitGraph", bundle)) || null;
    if (result?.ok && Array.isArray(result.commits)) {
      const historyScope = String(bundle.headLog || "")
        .split("\n")
        .some((line) => /\t(?:commit|merge\b)/i.test(line))
        ? "repo-activity"
        : "branch-range";
      const resultBranch = result.branch;
      result = {
        ...result,
        githubRepo,
        historyScope,
        commits: result.commits.map((commit) => {
          const commitRefs = Array.isArray(commit.refs) ? commit.refs : [];
          const falselyMarked = commitRefs.some((ref) => ref?.isHead === true || ref?.kind === "head");
          const cleanRefs = commitRefs.filter(
            (ref) =>
              ref?.isHead !== true &&
              ref?.kind !== "head" &&
              !(headBranch && ref?.kind === "branch" && ref?.label === headBranch) &&
              !(falselyMarked && ref?.kind === "branch" && ref?.label === resultBranch),
          );
          if (verifiedHead && String(commit.hash || "").toLowerCase() === verifiedHead) {
            cleanRefs.unshift({ kind: "head", label: "HEAD", isHead: true });
            if (headBranch && !cleanRefs.some((ref) => ref?.kind === "branch" && ref.label === headBranch)) {
              cleanRefs.splice(1, 0, { kind: "branch", label: headBranch, isHead: false });
            }
          }
          return { ...commit, refs: cleanRefs };
        }),
      };
    }
    if (safeToCache && result?.ok) {
      const value = JSON.stringify(result);
      if (value.length <= 512 * 1024) {
        cache.set(key, { at: Date.now(), value });
        while (cache.size > 8) {
          const firstKey = cache.keys().next().value;
          if (firstKey !== undefined) cache.delete(firstKey);
          else break;
        }
      }
    }
    return result;
  })();
  if (inFlight.size < 8) inFlight.set(identity, work);
  try {
    return await work;
  } finally {
    if (inFlight.get(identity) === work) inFlight.delete(identity);
  }
}

export async function fetchRemoteCommitPreview(
  envId: string,
  cwd: string,
  branch: string | null,
  threadId: string | null,
  hash: string,
): Promise<Record<string, unknown> | null> {
  if (!envId || !cwd || !/^[a-f0-9]{6,40}$/i.test(hash || "") || typeof window.__t3HudRemoteRpc !== "function") return null;
  const self = fetchRemoteCommitPreview as unknown as RemoteCommitPreviewCache;
  const identity = JSON.stringify([envId, cwd, branch || "", threadId || "", hash.toLowerCase()]);
  const cache = (self.cache ||= new Map());
  const inFlight = (self.inFlight ||= new Map());
  const now = Date.now();
  for (const [k, value] of cache) if (now - value.at > 30000) cache.delete(k);
  const hit = cache.get(identity);
  if (hit) return JSON.parse(hit.value) as Record<string, unknown>;
  if (inFlight.has(identity)) return inFlight.get(identity) ?? null;
  const work = (async (): Promise<Record<string, unknown> | null> => {
    const result = (await window.__t3HudRemoteRpc!(envId, "review.getDiffPreview", { cwd, commitSha: hash }, 4500).catch(
      () => null,
    )) as Record<string, unknown> | null;
    const valObj = result?.value as Record<string, unknown> | undefined;
    const sources = Array.isArray(valObj?.sources) ? (valObj.sources as Array<Record<string, unknown>>) : [];
    const source = sources.find((item) => item?.kind === "commit" && typeof item.headRef === "string" && item.headRef.toLowerCase() === hash.toLowerCase());
    if (result?.ok && source) {
      const value = JSON.stringify(result);
      if (value.length <= 512 * 1024) {
        cache.set(identity, { at: Date.now(), value });
        while (cache.size > 8) {
          const firstKey = cache.keys().next().value;
          if (firstKey !== undefined) cache.delete(firstKey);
          else break;
        }
      }
    }
    return result;
  })();
  if (inFlight.size < 8) inFlight.set(identity, work);
  try {
    return await work;
  } finally {
    if (inFlight.get(identity) === work) inFlight.delete(identity);
  }
}

export async function openCommitDetail(hash: string): Promise<void> {
  hideGitStatPopover();
  if (selectedCommitHash === hash && !commitPane.classList.contains("hidden")) {
    clearCommitPaneDom();
    renderGitGraphList();
    return;
  }
  const reqSeq = detailReqSeq + 1;
  __set_detailReqSeq(reqSeq);
  if (typeof branchDiffReqSeq === "number") __set_branchDiffReqSeq(branchDiffReqSeq + 1);
  __set_selectedCommitHash(hash);
  __set_selectedCommitDetail(null);
  __set_activeDetailJumpKey(null);
  commitPane.classList.remove("hidden");
  renderGitGraphList();
  commitMsgEl.textContent = t("loadingDetail");
  commitMetaEl.textContent = hash.slice(0, 10);
  commitBodyEl.textContent = "";

  let res: RendererCommitDetail | null;
  const hintSnap = getRouteHint();
  const graphSnap = latestGraph;
  const threadSnap = lastRemotePayload?.threadId || (graphSnap?.isRemoteGit && graphSnap.threadId) || null;
  const branchSnap = lastRemotePayload?.branch || null;
  if (graphSnap?.isRemoteGit) {
    const fb = getFallbackCwd();
    const cwd = fb?.cwd || graphSnap.repoPath || "";
    const envId = fb?.environmentId || graphSnap.environmentId || "";
    const entry = (graphSnap.commits || []).find((c) => c.hash === hash);
    const previewResult = await fetchRemoteCommitPreview(envId, cwd, branchSnap, threadSnap, hash);
    const current = getFallbackCwd();
    if (
      reqSeq !== detailReqSeq ||
      selectedCommitHash !== hash ||
      !drawerOpen ||
      getRouteHint() !== hintSnap ||
      latestGraph !== graphSnap ||
      ((fb?.environmentId || current?.environmentId) && getFallbackCwd()?.environmentId !== envId) ||
      ((fb?.cwd || current?.cwd) && getFallbackCwd()?.cwd !== cwd) ||
      (lastRemotePayload?.threadId || graphSnap.threadId || null) !== threadSnap ||
      ((fb || branchSnap) && (lastRemotePayload?.branch || null) !== branchSnap)
    ) {
      return;
    }
    const valObj = previewResult?.value as Record<string, unknown> | undefined;
    const sources = Array.isArray(valObj?.sources) ? (valObj.sources as Array<Record<string, unknown>>) : [];
    const source = previewResult?.ok
      ? sources.find((item) => item?.kind === "commit" && typeof item.headRef === "string" && item.headRef.toLowerCase() === hash.toLowerCase()) || null
      : null;
    if (source) {
      const rawFiles = Array.isArray(source.files) ? (source.files as Array<Record<string, unknown>>) : [];
      res = {
        ok: true,
        hash,
        authorName: entry?.author || "",
        authorEmail: "",
        message: (typeof source.commitSubject === "string" ? source.commitSubject : "") || entry?.subject || "",
        files: rawFiles.map((f) => ({
          path: String(f.path || ""),
          added: typeof f.additions === "number" ? f.additions : null,
          deleted: typeof f.deletions === "number" ? f.deletions : null,
        })),
        patch: typeof source.diff === "string" ? source.diff : "",
        diffUnavailable: !!(source.truncated || source.patchesDeferred || valObj?.incomplete),
        remoteUnanalyzed: true,
      };
    } else {
      res = await callBackend<RendererCommitDetail>("getRemoteCommitDetail", {
        githubRepo: graphSnap.githubRepo || null,
        hash,
        cwd,
        environmentId: envId,
        commitMeta: { author: entry?.author || "", subject: entry?.subject || "", relTime: entry?.relTime || "" },
      });
    }
  } else {
    res = await callBackend<RendererCommitDetail>("getCommitDetail", getRouteHint(), hash, getFallbackCwd());
  }
  if (
    reqSeq !== detailReqSeq ||
    selectedCommitHash !== hash ||
    !drawerOpen ||
    getRouteHint() !== hintSnap ||
    (lastRemotePayload?.threadId || (latestGraph?.isRemoteGit && latestGraph.threadId) || null) !== threadSnap
  ) {
    return;
  }
  if (!res || !res.ok) {
    commitMsgEl.textContent = res?.error || t("readFail");
    return;
  }
  __set_selectedCommitDetail(res);
  renderCommitDetail(res);
}

export function renderCommitDetail(res: RendererCommitDetail): void {
  const isEn = hudLang === "en";
  const label = (key: string, zh: string, en: string): string => {
    const val = typeof t === "function" ? t(key) : key;
    return val && val !== key ? val : isEn ? en : zh;
  };
  const isTestPath = (filePath: unknown): boolean => {
    if (typeof isTestFilePath === "function") return isTestFilePath(filePath);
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
  };
  const files = Array.isArray(res?.files) ? res.files : [];
  const resolveStats = (): HudGitDiffStats | null => {
    if (typeof resolveDiffStats === "function") return resolveDiffStats(res?.diffStats, files);
    const raw = res?.diffStats;
    if (raw && typeof raw === "object" && raw.total && typeof raw.total === "object") {
      const norm = (b: Partial<HudGitDiffStatBucket> | undefined): HudGitDiffStatBucket => ({
        added: Math.max(0, Number(b?.added) || 0),
        deleted: Math.max(0, Number(b?.deleted) || 0),
        files: Math.max(0, Number(b?.files) || 0),
      });
      return { code: norm(raw.code), test: norm(raw.test), total: norm(raw.total) };
    }
    if (!files.length) return null;
    const code: HudGitDiffStatBucket = { added: 0, deleted: 0, files: 0 };
    const test: HudGitDiffStatBucket = { added: 0, deleted: 0, files: 0 };
    for (const f of files) {
      if (!f || typeof f !== "object") continue;
      const b = f.category === "test" || (f.category !== "code" && isTestPath(f.path)) ? test : code;
      b.added += Math.max(0, Number(f.added) || 0);
      b.deleted += Math.max(0, Number(f.deleted) || 0);
      b.files += 1;
    }
    return {
      code,
      test,
      total: { added: code.added + test.added, deleted: code.deleted + test.deleted, files: code.files + test.files },
    };
  };

  if (res?.isBranchDiff) {
    const isWorktree = res.kind === "worktree";
    const baseRef = String(res.baseRef || "").trim();
    const baseText = baseRef ? `${label("compareVs", "对比", "vs")} ${baseRef}` : "";
    const fallbackTitle = isWorktree
      ? label("worktreeChanges", "工作区改动", "Working tree")
      : [label("branchChanges", "改动", "Changes"), baseText].filter(Boolean).join(" ");
    commitMsgEl.textContent = res.message || fallbackTitle || t("noMessage");
    const metaParts: string[] = [];
    if (baseText) metaParts.push(baseText);
    if (!res.diffUnavailable) metaParts.push(`${files.length} ${t("filesCount")}`);
    commitMetaEl.textContent = metaParts.join(" · ");
  } else {
    commitMsgEl.textContent = res.message || t("noMessage");
    const countSuffix = res.diffUnavailable ? "" : ` · ${files.length} ${t("filesCount")}`;
    const emailPart = res.authorEmail ? ` <${res.authorEmail}>` : "";
    commitMetaEl.textContent = `${res.authorName || ""}${emailPart} · ${String(res.hash || "").slice(0, 10)}${countSuffix}`;
  }

  const stats = resolveStats();
  let summaryHtml = "";
  if (stats && (stats.total.added > 0 || stats.total.deleted > 0 || stats.total.files > 0)) {
    const codeLines = stats.code.added + stats.code.deleted;
    const testLines = stats.test.added + stats.test.deleted;
    const totalLines = codeLines + testLines;
    const codePct =
      totalLines > 0
        ? Math.round((codeLines / totalLines) * 100)
        : stats.total.files > 0
          ? Math.round((stats.code.files / stats.total.files) * 100)
          : 0;
    const testPct = totalLines > 0 || stats.total.files > 0 ? Math.max(0, 100 - codePct) : 0;
    const codeLbl = label("diffCode", "代码", "Code");
    const testLbl = label("diffTest", "测试", "Tests");
    const totalLbl = label("diffTotal", "总计", "Total");
    summaryHtml = `
        <div class="t3-commit-summary-card">
          <div class="t3-commit-summary-row">
            <span class="t3-commit-summary-item">
              <span class="t3-commit-summary-lbl">${escapeHtml(codeLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.code.added}</span><span class="t3-diff-del">-${stats.code.deleted}</span></span>
            </span>
            <span class="t3-commit-summary-item">
              <span class="t3-commit-summary-lbl">${escapeHtml(testLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.test.added}</span><span class="t3-diff-del">-${stats.test.deleted}</span></span>
            </span>
            <span class="t3-commit-summary-item is-total">
              <span class="t3-commit-summary-lbl">${escapeHtml(totalLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.total.added}</span><span class="t3-diff-del">-${stats.total.deleted}</span></span>
            </span>
          </div>
          <div class="t3-commit-ratio-wrap">
            <div class="t3-commit-ratio-bar" aria-hidden="true">
              <div class="t3-commit-ratio-code" style="width:${codePct}%"></div>
              <div class="t3-commit-ratio-test" style="width:${testPct}%"></div>
            </div>
            <span class="t3-commit-ratio-meta">${escapeHtml(codeLbl)} ${codePct}% · ${escapeHtml(testLbl)} ${testPct}%</span>
          </div>
        </div>`;
  }

  const rawInsights = Array.isArray(res?.insights) ? res.insights : null;
  const insightHitsByFile = new Map<string, number>();
  if (rawInsights) {
    for (const item of rawInsights) {
      const locs = Array.isArray(item?.locations) ? item.locations : [];
      for (const loc of locs) {
        const fp = String(loc?.file || "").trim();
        if (!fp) continue;
        insightHitsByFile.set(fp, (insightHitsByFile.get(fp) || 0) + 1);
      }
    }
  }

  let insightsHtml = "";
  const panelTitle = label("codeHealth", "代码体检", "Code Health");
  if (res?.insightsUnavailable || res?.diffUnavailable) {
    const unavailableLbl = label(
      "insightUnavailable",
      "补丁未加载或已截断，代码体检不可用",
      "Patch unavailable or truncated — code health check skipped",
    );
    insightsHtml = `
        <div class="t3-insights-panel is-unavailable">
          <div class="t3-insights-hdr">
            <span class="t3-insights-title">${escapeHtml(panelTitle)}</span>
          </div>
          <div class="t3-insight-unavailable">${escapeHtml(unavailableLbl)}</div>
        </div>`;
  } else if (!res?.remoteUnanalyzed && (rawInsights !== null || res?.isBranchDiff)) {
    const list = (rawInsights || []).filter((item) => item && typeof item === "object");
    const sorted = list.slice().sort((a, b) => {
      const rank = (x: { category?: string }): number => (x.category === "over_defensive" ? 0 : 1);
      return rank(a) - rank(b);
    });
    const overLbl = label("insightOverDefensive", "过度防御", "Over-defensive");
    const optLbl = label("insightOptimizable", "可优化", "Optimizable");
    const cleanLbl = label("insightClean", "未检出明显过度防御或冗余信号", "No obvious over-defensive or redundant patterns");
    const hitsUnit = label("insightHits", "项", "hits");
    if (sorted.length === 0) {
      insightsHtml = `
          <div class="t3-insights-panel">
            <div class="t3-insights-hdr">
              <span class="t3-insights-title">${escapeHtml(panelTitle)}</span>
              <span class="t3-insights-clean">✓ ${escapeHtml(cleanLbl)}</span>
            </div>
          </div>`;
    } else {
      const itemsHtml = sorted
        .map((item) => {
          const isOver = item.category === "over_defensive";
          const catClass = isOver ? "over-defensive" : "optimizable";
          const catText = isOver ? overLbl : optLbl;
          const titleText = isEn ? item.titleEn || item.titleZh || item.id || "" : item.titleZh || item.titleEn || item.id || "";
          const detailText = isEn ? item.detailEn || item.detailZh || "" : item.detailZh || item.detailEn || "";
          const locs = Array.isArray(item.locations) ? item.locations : [];
          const cnt = Math.max(0, Number(item.count) || locs.length);
          const locsHtml = locs.length
            ? `<div class="t3-insight-locs">${locs
                .map((loc) => {
                  const lf = String(loc?.file || "").trim();
                  const ll = loc?.line != null && String(loc.line).trim() !== "" ? String(loc.line).trim() : "";
                  const refText = ll ? `${lf}:${ll}` : lf;
                  const snippet = String(loc?.snippet || "").trim();
                  const tip = snippet ? `${refText} — ${snippet}` : refText;
                  return `<button type="button" class="t3-insight-loc-btn" data-jump-file="${escapeHtml(lf)}" data-jump-line="${escapeHtml(ll)}" title="${escapeHtml(tip)}"><span class="t3-insight-loc-ref">${escapeHtml(refText)}</span>${snippet ? `<span class="t3-insight-loc-snippet">${escapeHtml(snippet)}</span>` : ""}</button>`;
                })
                .join("")}</div>`
            : "";
          return `
            <div class="t3-insight-item">
              <div class="t3-insight-item-hdr">
                <span class="t3-insight-tag ${catClass}">${escapeHtml(catText)}</span>
                <span class="t3-insight-item-title" title="${escapeHtml(titleText)}">${escapeHtml(titleText)}</span>
                ${cnt > 0 ? `<span class="t3-insight-item-cnt">×${cnt}</span>` : ""}
              </div>
              ${detailText ? `<div class="t3-insight-detail">${escapeHtml(detailText)}</div>` : ""}
              ${locsHtml}
            </div>`;
        })
        .join("");
      insightsHtml = `
          <div class="t3-insights-panel">
            <div class="t3-insights-hdr">
              <span class="t3-insights-title">${escapeHtml(panelTitle)} · ${escapeHtml(overLbl)} / ${escapeHtml(optLbl)}</span>
              <span class="t3-insights-count">${sorted.length} ${escapeHtml(hitsUnit)}</span>
            </div>
            <div class="t3-insights-list">${itemsHtml}</div>
          </div>`;
    }
  }

  const codeBadgeLbl = label("diffCode", "代码", "Code");
  const testBadgeLbl = label("diffTest", "测试", "Tests");
  const fileHitsUnit = label("insightHits", "项", "hits");
  const filesHtml = files.length
    ? `<div class="t3-commit-files">${files
        .map((f) => {
          const cat = f.category === "test" || f.category === "code" ? f.category : isTestPath(f.path) ? "test" : "code";
          const catLbl = cat === "test" ? testBadgeLbl : codeBadgeLbl;
          const hits = f.insightCount != null ? Math.max(0, Number(f.insightCount) || 0) : insightHitsByFile.get(String(f.path || "")) || 0;
          return `
              <div class="t3-commit-file" role="button" tabindex="0" data-file-path="${escapeHtml(f.path)}">
                <span class="t3-commit-file-left">
                  <span class="t3-file-cat-badge ${cat}">${escapeHtml(catLbl)}</span>
                  <span class="t3-commit-file-path" title="${escapeHtml(f.path)}">${escapeHtml(f.path)}</span>
                </span>
                <span class="t3-commit-file-right">
                  ${hits > 0 ? `<span class="t3-file-insight-badge">${hits} ${escapeHtml(fileHitsUnit)}</span>` : ""}
                  ${f.added != null ? `<span class="t3-diff-add">+${escapeHtml(f.added)}</span>` : ""}
                  ${f.deleted != null ? `<span class="t3-diff-del">-${escapeHtml(f.deleted)}</span>` : ""}
                </span>
              </div>`;
        })
        .join("")}</div>`
    : "";

  const patchHtml = res.patch ? `<div class="t3-patch-box">${formatColoredPatch(res.patch)}</div>` : "";
  const notice = res.diffUnavailable
    ? `<div class="t3-empty-msg">${escapeHtml(isEn ? "Diff unavailable or incomplete." : "变更详情不可用或不完整。")}</div>`
    : "";
  commitBodyEl.innerHTML = notice + summaryHtml + insightsHtml + filesHtml + patchHtml;
}

gitListEl.addEventListener("click", (e: MouseEvent) => {
  const row = (e.target as Element | null)?.closest(".t3-git-row");
  if (!row) return;
  const hash = row.getAttribute("data-hash");
  if (hash) void openCommitDetail(hash);
});

gitListEl.addEventListener("keydown", (e: KeyboardEvent) => {
  if (e.key !== "Enter" && e.key !== " ") return;
  const row = (e.target as Element | null)?.closest(".t3-git-row");
  if (!row) return;
  e.preventDefault();
  const hash = row.getAttribute("data-hash");
  if (hash) void openCommitDetail(hash);
});

gitListEl.addEventListener("mouseover", (e: MouseEvent) => {
  const trigger = (e.target as Element | null)?.closest?.('[data-git-stat-trigger="commit"]');
  if (!trigger) return;
  if (trigger === activeStatPopoverTrigger) return;
  const hash = trigger.getAttribute("data-stat-hash");
  const entry = (latestGraph?.commits || []).find((c) => c.hash === hash);
  if (entry?.diffStats) showGitStatPopover(trigger, entry.diffStats);
});

gitListEl.addEventListener("mouseout", (e: MouseEvent) => {
  if (!activeStatPopoverTrigger || !gitListEl.contains(activeStatPopoverTrigger)) return;
  const related = e.relatedTarget as Node | null;
  if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
});

gitListEl.addEventListener("mouseleave", hideGitStatPopover);
gitListEl.addEventListener("scroll", hideGitStatPopover, { passive: true });

if (branchDiffBarEl) {
  branchDiffBarEl.addEventListener("click", (e: MouseEvent) => {
    const pill = (e.target as Element | null)?.closest?.(".t3-git-branch-diff-pill");
    if (pill) void openBranchDiffDetail();
  });
  branchDiffBarEl.addEventListener("mouseover", (e: MouseEvent) => {
    const trigger = (e.target as Element | null)?.closest?.('[data-git-stat-trigger="branch-diff"]');
    if (!trigger || trigger === activeStatPopoverTrigger) return;
    if (latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly && latestGraph.branchDiff?.diffStats) {
      showGitStatPopover(trigger, latestGraph.branchDiff.diffStats);
    }
  });
  branchDiffBarEl.addEventListener("mouseout", (e: MouseEvent) => {
    if (!activeStatPopoverTrigger || !branchDiffBarEl.contains(activeStatPopoverTrigger)) return;
    const related = e.relatedTarget as Node | null;
    if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
  });
  branchDiffBarEl.addEventListener("mouseleave", hideGitStatPopover);
  branchDiffBarEl.addEventListener("focusin", (e: FocusEvent) => {
    const trigger = (e.target as Element | null)?.closest?.('[data-git-stat-trigger="branch-diff"]');
    if (!trigger) return;
    if (latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly && latestGraph.branchDiff?.diffStats) {
      showGitStatPopover(trigger, latestGraph.branchDiff.diffStats);
    }
  });
  branchDiffBarEl.addEventListener("focusout", (e: FocusEvent) => {
    if (!activeStatPopoverTrigger || !branchDiffBarEl.contains(activeStatPopoverTrigger)) return;
    const related = e.relatedTarget as Node | null;
    if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
  });
}
drawer.addEventListener("mouseleave", hideGitStatPopover);

export function clearPatchJumpHighlight(): void {
  __set_activeDetailJumpKey(null);
  commitBodyEl.querySelectorAll(".is-active").forEach((el) => el.classList.remove("is-active"));
  commitBodyEl.querySelectorAll(".is-highlighted").forEach((el) => el.classList.remove("is-highlighted"));
  commitBodyEl.querySelectorAll(".is-line-highlighted").forEach((el) => el.classList.remove("is-line-highlighted"));
}

export function jumpToPatchLocation(filePath: string | null, lineNum: string | number | null, clickedEl?: Element | null): void {
  const targetFile = String(filePath || "").trim();
  const targetLine = lineNum != null && String(lineNum).trim() !== "" ? String(lineNum).trim() : "";
  if (!targetFile) return;
  const key = `${targetFile}:${targetLine}`;
  if (activeDetailJumpKey === key) {
    clearPatchJumpHighlight();
    return;
  }
  clearPatchJumpHighlight();
  __set_activeDetailJumpKey(key);

  const norm = (p: string): string => String(p || "").replace(/\\/g, "/").replace(/^(?:\.\/|[ab]\/)/, "");
  const targetNorm = norm(targetFile);

  if (clickedEl) clickedEl.classList.add("is-active");
  commitBodyEl.querySelectorAll(".t3-commit-file").forEach((el) => {
    const fp = el.getAttribute("data-file-path") || "";
    if (fp === targetFile || norm(fp) === targetNorm) el.classList.add("is-active");
  });

  let matchedSection: Element | null = null;
  for (const sec of commitBodyEl.querySelectorAll(".t3-patch-file")) {
    const pf = sec.getAttribute("data-diff-file") || sec.getAttribute("data-patch-file") || "";
    if (pf === targetFile || (targetNorm && norm(pf) === targetNorm)) {
      matchedSection = sec;
      break;
    }
  }
  if (!matchedSection) return;
  matchedSection.classList.add("is-highlighted");

  let matchedLine: Element | null = null;
  if (targetLine) {
    for (const ln of matchedSection.querySelectorAll(".t3-patch-line")) {
      if (ln.getAttribute("data-patch-line") === targetLine) {
        matchedLine = ln;
        break;
      }
    }
  }
  if (matchedLine) {
    matchedLine.classList.add("is-line-highlighted");
    if (typeof matchedLine.scrollIntoView === "function") matchedLine.scrollIntoView({ block: "nearest" });
  } else if (typeof matchedSection.scrollIntoView === "function") {
    matchedSection.scrollIntoView({ block: "nearest" });
  }
}

commitBodyEl.addEventListener("click", (e: MouseEvent) => {
  const target = e.target as Element | null;
  const locBtn = target?.closest?.(".t3-insight-loc-btn");
  if (locBtn) {
    jumpToPatchLocation(locBtn.getAttribute("data-jump-file"), locBtn.getAttribute("data-jump-line"), locBtn);
    return;
  }
  const fileRow = target?.closest?.(".t3-commit-file");
  if (fileRow) {
    jumpToPatchLocation(fileRow.getAttribute("data-file-path"), "", fileRow);
  }
});

commitBodyEl.addEventListener("keydown", (e: KeyboardEvent) => {
  if (e.key !== "Enter" && e.key !== " ") return;
  const fileRow = (e.target as Element | null)?.closest?.(".t3-commit-file");
  if (!fileRow) return;
  e.preventDefault();
  jumpToPatchLocation(fileRow.getAttribute("data-file-path"), "", fileRow);
});

document.getElementById("t3-commit-close")?.addEventListener("click", () => {
  clearCommitPaneDom();
  renderGitGraphList();
});

searchInput.addEventListener("input", () => {
  if (drawerOpen) renderGitGraphList();
});

let gitGraphReqSeq = 0;
export async function refreshGitGraph(force = false): Promise<void> {
  if (!drawerOpen && !force) return;
  const reqSeq = ++gitGraphReqSeq;
  const hint = getRouteHint();
  const fbSnap = getFallbackCwd();
  const branchSnap = lastRemotePayload?.branch || null;
  const threadSnap = lastRemotePayload?.threadId || null;
  const initialRouteEnv = extractEnvironmentIdFromRouteHint(hint);
  const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId : "";
  const isForeignEnv = (env: string): boolean => Boolean(env && localEnv && typeof isConfirmedLocalQuotaEnv === "function" && !isConfirmedLocalQuotaEnv(env));
  const knownRemoteEnv = isForeignEnv(fbSnap?.environmentId || "")
    ? fbSnap!.environmentId
    : isForeignEnv(initialRouteEnv)
      ? initialRouteEnv
      : typeof isRemoteMainSession === "function" && isRemoteMainSession()
        ? fbSnap?.environmentId || initialRouteEnv
        : "";
  let graph = knownRemoteEnv
    ? ({ ok: false, remoteOnly: true, environmentId: knownRemoteEnv, remoteCwd: fbSnap?.cwd || "(remote)", error: "Remote workspace" } as RendererGitGraph)
    : await callBackend<RendererGitGraph | null>("getGitGraph", hint, 120, fbSnap);
  if (reqSeq !== gitGraphReqSeq || !drawerOpen || getRouteHint() !== hint) return;
  if (graph && !graph.ok && graph.remoteOnly) {
    const routeEnv = extractEnvironmentIdFromRouteHint(hint);
    const envId = fbSnap?.environmentId || graph.environmentId || routeEnv;
    const target = routeEnv && !/^\/?_t3_env_\//.test(hint) ? "/_t3_env_/" + hint.replace(/^\//, "") : hint;
    const routeThread = extractLastThreadIdFromHint(target);
    if ((routeEnv && routeEnv !== envId) || (routeThread && threadSnap && threadSnap !== routeThread)) return;
    const threadId = threadSnap || routeThread || "";
    const projectedCwd = () => getHudRemoteProject({ environmentId: envId, threadId })?.projectRoot ||
      readFiberThreadProjection(target)?.gitCwd || "";
    const directCwd = fbSnap?.cwd || (graph.remoteCwd && graph.remoteCwd !== "(remote)" ? graph.remoteCwd : "");
    const cwd = directCwd || projectedCwd();
    if (envId && cwd) {
      try {
        const remote = await fetchRemoteGitBundle(envId, cwd, branchSnap, { threadId });
        const current = getFallbackCwd();
        if (
          reqSeq !== gitGraphReqSeq ||
          !drawerOpen ||
          getRouteHint() !== hint ||
          ((fbSnap?.environmentId || current?.environmentId) && getFallbackCwd()?.environmentId !== envId) ||
          ((fbSnap?.cwd || current?.cwd) && current?.cwd !== cwd) ||
          (!directCwd && !current?.cwd && projectedCwd() !== cwd) ||
          ((threadSnap || lastRemotePayload?.threadId) && lastRemotePayload?.threadId !== threadId) ||
          ((threadSnap || branchSnap) && (lastRemotePayload?.branch || null) !== branchSnap)
        ) {
          return;
        }
        if (remote) {
          graph = { ...remote, threadId: remote.threadId || threadId || null, environmentId: envId, repoPath: remote.repoPath || cwd };
        }
      } catch {
        // Keep the remoteOnly message when the relay bundle fails.
      }
      if (reqSeq !== gitGraphReqSeq || !drawerOpen || getRouteHint() !== hint) return;
    }
  }
  __set_latestGraph(graph);
  __set_lastLoadedGraphThreadId(graph?.threadId || threadSnap || null);
  renderGitGraphList();
}
