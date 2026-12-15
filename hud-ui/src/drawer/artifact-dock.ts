import type {
  HudArtifactListAppsResponse,
  HudArtifactOpenResponse,
  HudBoardArtifact,
} from "../generated/protocol";
import { esc, formatArtifactBytes, readStyle, storageGet, storageSet } from "./helpers";
import type { DrawerRuntime } from "./types";

export interface ArtifactDockModule {
  resetArtifactDockState: () => void;
  resetArtifactDockScope: () => void;
  setArtifactDockEnabled: (enabled: boolean) => void;
  renderArtifactDock: () => void;
  handleDockToggleClick: () => void;
  handleDockToggleDir: (dirKey: string) => void;
  dockOpenDefault: (index: number, element: HTMLElement | null) => Promise<void>;
  dockToggleMenu: (index: number) => Promise<void>;
  dockOpenWith: (index: number, appPath: string | null, chooseApp: boolean, element: HTMLElement | null) => Promise<void>;
  dockPreviewMarkdown: (index: number, element: HTMLElement | null) => Promise<void>;
  dockReveal: (index: number, element: HTMLElement | null) => Promise<void>;
}

const DETAILS_OUTER_BLOCK_SELECTOR = "[data-thread-details-block-id]";
const DETAILS_INNER_BLOCK_SELECTOR = "[data-thread-details-block]";
const INLINE_OPEN_KEY = "t3-hub-artifact-inline-open-v1";

interface ArtifactGroup {
  readonly dirName: string;
  readonly dirPath: string;
  readonly dirKey: string;
  readonly items: Array<{ readonly art: HudBoardArtifact; readonly index: number }>;
}

type DockArtifactRequest = { projectRoot: string; threadId: string; path: string };

const SIDE_PANEL_FIBER_MAX_NODES = 4000;
const SIDE_PANEL_ROOT_MAX_NODES = 50_000;
const SIDE_PANEL_HOST_MAX_NODES = 300;

interface SidePanelScope {
  readonly normalizedRoot: string;
  readonly expectedEnvId: string;
}

interface T3SidePanelContextValue {
  readonly cwd?: unknown;
  readonly environmentId?: unknown;
  readonly openMention: (path: string) => unknown;
}

interface ReactFiberLike {
  readonly return?: ReactFiberLike | null;
  readonly child?: ReactFiberLike | null;
  readonly sibling?: ReactFiberLike | null;
  readonly stateNode?: unknown;
  readonly memoizedProps?: unknown;
}

function normalizeDirPath(dir: string): string {
  const trimmed = dir.trim();
  if (!trimmed || trimmed === "/") return trimmed;
  return trimmed.replace(/\/+$/, "") || "/";
}

function verifiedArtifactPath(res: HudArtifactListAppsResponse, base: DockArtifactRequest): string {
  if (
    !res || typeof res !== "object" || res.ok !== true || res.kind !== "apps" ||
    typeof res.path !== "string" || normalizeDirPath(res.path) !== normalizeDirPath(base.path)
  ) {
    throw new Error("ARTIFACT_VERIFY_FAILED");
  }
  return base.path;
}

function isSidePanelAncestorValue(v: unknown): v is T3SidePanelContextValue {
  if (!v || typeof v !== "object") return false;
  const rec = v as Record<string, unknown>;
  return (
    typeof rec.openMention === "function" &&
    typeof rec.openFile === "function" &&
    typeof rec.openPullRequest === "function"
  );
}

function extractSidePanelContextValue(
  fiber: ReactFiberLike,
  scope: SidePanelScope,
  source: "ancestor" | "root",
): T3SidePanelContextValue | null {
  try {
    const props = fiber.memoizedProps;
    if (!props || typeof props !== "object") return null;
    const value = (props as Record<string, unknown>).value;
    const raw = source === "ancestor" ? [value, props].find(isSidePanelAncestorValue) : value;
    if (!raw || typeof raw !== "object") return null;
    const candidate = raw as T3SidePanelContextValue;
    if (typeof candidate.openMention !== "function") return null;
    const cwd = candidate.cwd;
    if (typeof cwd !== "string" || normalizeDirPath(cwd) !== scope.normalizedRoot) return null;
    if (scope.expectedEnvId && "environmentId" in candidate) {
      const env = candidate.environmentId;
      if (typeof env !== "string" || env.trim() !== scope.expectedEnvId) return null;
    }
    return candidate;
  } catch {
    return null;
  }
}

function getElementFiber(el: unknown): ReactFiberLike | null {
  if (!el || typeof el !== "object") return null;
  try {
    for (const key of Object.keys(el)) {
      if (key.startsWith("__reactFiber$") || key.startsWith("__reactInternalInstance$")) {
        const fiber = (el as Record<string, unknown>)[key];
        if (fiber && typeof fiber === "object") return fiber as ReactFiberLike;
      }
    }
  } catch {
    // ignore
  }
  return null;
}

function findAncestorSidePanel(seeds: readonly Element[], scope: SidePanelScope): T3SidePanelContextValue | null {
  const visited = new Set<ReactFiberLike>();
  for (const seed of seeds) {
    let fiber = getElementFiber(seed);
    while (fiber && !visited.has(fiber) && visited.size < SIDE_PANEL_FIBER_MAX_NODES) {
      visited.add(fiber);
      const candidate = extractSidePanelContextValue(fiber, scope, "ancestor");
      if (candidate) return candidate;
      fiber = fiber.return ?? null;
    }
  }
  return null;
}

function reactRootFiber(host: Element | null): ReactFiberLike | null {
  if (!host) return null;
  const keys = Object.keys(host);
  const key = keys.find((k) => k.startsWith("__reactContainer$")) || keys.find((k) => k.startsWith("__reactFiber$"));
  if (!key) return null;
  let entry = (host as unknown as Record<string, unknown>)[key] as ReactFiberLike | null;
  if (!entry || typeof entry !== "object") return null;
  const ancestors = new Set<ReactFiberLike>();
  while (entry.return && !(entry.stateNode && typeof entry.stateNode === "object" && "current" in entry.stateNode) && ancestors.size < 400 && !ancestors.has(entry)) {
    ancestors.add(entry);
    entry = entry.return;
  }
  const sn = entry.stateNode && typeof entry.stateNode === "object" ? entry.stateNode as { current?: unknown } : null;
  const root = sn && "current" in sn ? sn.current : "current" in entry ? (entry as { current?: unknown }).current : entry;
  return root && typeof root === "object" ? root as ReactFiberLike : null;
}

function isPopoutPortalFiber(fiber: ReactFiberLike): boolean {
  try {
    const p = fiber.memoizedProps as { popout?: { threadRef?: unknown } } | null | undefined;
    return Boolean(p && typeof p === "object" && p.popout && typeof p.popout === "object" && p.popout.threadRef);
  } catch {
    return false;
  }
}

function firstProviderHost(provider: ReactFiberLike): Element | null {
  // Each queue entry starts one sibling list below this provider. Never queue the provider itself.
  const queue = [provider.child];
  const seen = new Set<ReactFiberLike>();
  for (let head = 0; head < queue.length; head++) {
    for (let c = queue[head]; c && c !== provider && !seen.has(c); c = c.sibling) {
      if (seen.size >= SIDE_PANEL_HOST_MAX_NODES) return null;
      seen.add(c);
      const node = c.stateNode;
      if (node && typeof node === "object" && (
        typeof Element !== "undefined" ? node instanceof Element :
          typeof (node as Element).getBoundingClientRect === "function" || typeof (node as Element).tagName === "string"
      )) return node as Element;
      if (c.child) queue.push(c.child);
    }
  }
  return null;
}

function findRootSidePanel(host: Element | null, scope: SidePanelScope, visible: (el: Element) => boolean): T3SidePanelContextValue | null {
  const root = reactRootFiber(host);
  if (!root) return null;
  const stack = [root];
  const seen = new Set<ReactFiberLike>();
  while (stack.length && seen.size < SIDE_PANEL_ROOT_MAX_NODES) {
    const fiber = stack.pop();
    if (!fiber || seen.has(fiber)) continue;
    seen.add(fiber);
    if (isPopoutPortalFiber(fiber)) {
      if (fiber.sibling) stack.push(fiber.sibling);
      continue;
    }
    const candidate = extractSidePanelContextValue(fiber, scope, "root");
    if (candidate) {
      const el = firstProviderHost(fiber);
      if (el && visible(el)) return candidate;
    }
    if (fiber.sibling) stack.push(fiber.sibling);
    if (fiber.child) stack.push(fiber.child);
  }
  return null;
}

export function createArtifactDock(rt: DrawerRuntime): ArtifactDockModule {
  const { state, cache, tr, icon, toast, busy, errorText, request } = rt;
  let artifactDockSig = "";
  let dockRequestSeq = 0;
  const laneSeq = new Map<string, number>();
  const collapsedDirs = new Set<string>();

  function currentDockScopeKey(): string {
    return `${state.projectRoot || ""}::${state.threadId || ""}`;
  }

  let dockScopeKey = currentDockScopeKey();

  function liveDockRouteKey(): string {
    const contextEnv = state.context?.environmentId || state.context?.environment?.id || "";
    return `${rt.routeKey()}\0${rt.currentThreadId()}\0${rt.remotePlanEnvironmentId()}\0${rt.contextIdentityToken()}\0${contextEnv}`;
  }

  function beginDockRequest(projectRoot: string, threadId: string, lane: string) {
    const ticket = (laneSeq.get(lane) ?? 0) + 1;
    laneSeq.set(lane, ticket);
    return { projectRoot, threadId, seq: dockRequestSeq, lane, ticket, routeKey: liveDockRouteKey() };
  }

  function isDockRequestCurrent(scope: ReturnType<typeof beginDockRequest>): boolean {
    return (
      !rt.disposed &&
      scope.seq === dockRequestSeq &&
      laneSeq.get(scope.lane) === scope.ticket &&
      state.projectRoot === scope.projectRoot &&
      state.threadId === scope.threadId &&
      rt.currentThreadId() === scope.threadId &&
      liveDockRouteKey() === scope.routeKey &&
      rt.projectContextReady()
    );
  }

  function savedInlineOpen(): boolean {
    return storageGet(INLINE_OPEN_KEY) !== "false";
  }
  state.artifactDockOpen = savedInlineOpen();

  function isVisibleDetailsBlock(el: Element): boolean {
    const dock = rt.artifactDock;
    if (el.isConnected === false) return false;
    if (typeof document !== "undefined" && el.ownerDocument && el.ownerDocument !== document) return false;
    if (dock && (el === dock || dock.contains(el))) return false;
    if (rt.root?.contains(el)) return false;
    try {
      const rects = typeof el.getClientRects === "function" ? el.getClientRects() : null;
      if (rects && rects.length === 0) return false;
    } catch {
      return false;
    }
    for (let node: Element | null = el; node; node = node.parentElement) {
      const h = node as HTMLElement;
      if (h.hidden) return false;
      if (typeof h.getAttribute === "function" && h.getAttribute("hidden") !== null) return false;
      const css = readStyle(node);
      if (css.display === "none" || css.visibility === "hidden" || css.visibility === "collapse") return false;
    }
    try {
      const r = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
      if (!r || !(r.width > 0 && r.height > 0)) return false;
    } catch {
      return false;
    }
    return true;
  }

  function findDetailsAnchorHit(): { anchor: Element; visibleTarget: Element } | null {
    try {
      if (typeof document === "undefined" || typeof document.querySelectorAll !== "function") return null;
      // An inner block can be visible even when its display:contents wrapper has no box.
      const lift = (el: Element): Element => {
        for (let n: Element | null = el; n; n = n.parentElement) {
          if (n.getAttribute?.("data-thread-details-block-id") != null) return n;
        }
        return el;
      };
      const hits = Array.from(document.querySelectorAll(`${DETAILS_OUTER_BLOCK_SELECTOR}, ${DETAILS_INNER_BLOCK_SELECTOR}`))
        .filter(isVisibleDetailsBlock);
      const last = hits[hits.length - 1];
      return last ? { anchor: lift(last), visibleTarget: last } : null;
    } catch {
      return null;
    }
  }

  function findDetailsAnchorBlock(): Element | null {
    return findDetailsAnchorHit()?.anchor ?? null;
  }

  function mountArtifactDockInline(anchor: Element): boolean {
    const dock = rt.artifactDock;
    if (!dock) return false;
    try {
      if (dock.parentElement === anchor.parentElement && dock.previousElementSibling === anchor) return true;
      const anchorEl = anchor as HTMLElement;
      if (typeof anchorEl.after === "function") {
        anchorEl.after(dock);
        return true;
      }
      if (anchor.parentElement && typeof anchor.parentElement.appendChild === "function") {
        anchor.parentElement.appendChild(dock);
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }

  function isHostDark(): boolean {
    let hostDark = false;
    try {
      const rootEl = typeof document !== "undefined" ? document.documentElement : null;
      const hasDarkClass = Boolean(rootEl?.classList?.contains("dark"));
      const dataTheme = typeof rootEl?.getAttribute === "function" ? rootEl.getAttribute("data-theme") : rootEl?.dataset?.theme;
      hostDark = hasDarkClass || String(dataTheme || "").toLowerCase() === "dark";
    } catch {
      hostDark = false;
    }
    return hostDark;
  }

  function syncDockTheme(): boolean {
    const dock = rt.artifactDock;
    const hostDark = isHostDark();
    if (dock) dock.classList.toggle("is-dark", hostDark);
    return hostDark;
  }

  function artifactDirOf(path: string | null | undefined): { dirName: string; dirPath: string; dirKey: string } {
    const raw = String(path || "").trim();
    if (!raw) return { dirName: "", dirPath: "", dirKey: "" };
    const slash = Math.max(raw.lastIndexOf("/"), raw.lastIndexOf("\\"));
    const dirPath = slash > 0 ? raw.slice(0, slash) : "";
    const dirName = dirPath ? dirPath.split(/[\\/]+/).filter(Boolean).pop() || "" : "";
    return { dirName, dirPath, dirKey: dirPath };
  }

  function groupArtifacts(list: HudBoardArtifact[]): ArtifactGroup[] {
    const groups: ArtifactGroup[] = [];
    const byKey = new Map<string, ArtifactGroup>();
    list.forEach((art, index) => {
      const { dirName, dirPath, dirKey } = artifactDirOf(art.path);
      let group = byKey.get(dirKey);
      if (!group) {
        group = { dirName, dirPath, dirKey, items: [] };
        byKey.set(dirKey, group);
        groups.push(group);
      }
      group.items.push({ art, index });
    });
    return groups;
  }

  function dockArtifacts(): HudBoardArtifact[] {
    return !state.connected || rt.boardProblem() || rt.boardMismatch()
      ? []
      : Array.isArray(rt.boardData().artifacts)
        ? rt.boardData().artifacts
        : [];
  }

  function setArtifactDockEnabled(enabled: boolean): void {
    state.artifactDockEnabled = Boolean(enabled);
    storageSet("t3-hub-artifact-dock-v1", state.artifactDockEnabled ? "true" : "false");
    if (!state.artifactDockEnabled) {
      state.artifactDockOpen = false;
      state.dockPreview = null;
      closeArtifactMenu();
    } else {
      state.artifactDockOpen = savedInlineOpen();
    }
    renderArtifactDock();
    if (state.hubSettingsOpen) rt.renderHubSettingsPanel();
  }

  function renderArtifactDock(): void {
    const artifactDock = rt.artifactDock;
    const root = rt.root;
    if (!artifactDock || rt.disposed) return;
    const nextScopeKey = currentDockScopeKey();
    if (nextScopeKey !== dockScopeKey) {
      resetArtifactDockScope();
    }
    const hostDark = syncDockTheme();
    const isRemote = Boolean(rt.remotePlanEnvironmentId() || cache.board?.remote === true);
    const showWanted =
      !isRemote &&
      state.artifactDockEnabled &&
      !state.open &&
      !state.hubSettingsOpen &&
      !root?.classList.contains("is-occluded") &&
      Boolean(state.threadId && state.threadId !== "__NEW__");
    const anchorBlock = showWanted ? findDetailsAnchorBlock() : null;
    if (!anchorBlock || !mountArtifactDockInline(anchorBlock)) {
      artifactDock.hidden = true;
      if (artifactDock.innerHTML) artifactDock.innerHTML = "";
      artifactDockSig = "";
      return;
    }
    artifactDock.hidden = false;
    const list = dockArtifacts();
    const count = list.length;
    const activeArt = state.artifactMenuIndex != null ? list[state.artifactMenuIndex] ?? null : null;
    const appsForActive = activeArt?.path
      ? (state.artifactApps[activeArt.path]?.apps || []).map((a) => `${a.name}:${a.path}:${a.isDefault ? 1 : 0}`).join("|")
      : "";
    const nextSig = JSON.stringify([
      state.artifactDockOpen,
      [...collapsedDirs].sort(),
      state.artifactMenuIndex,
      state.artifactMenuLoading,
      hostDark,
      list.map((a) => `${a.path || a.name || ""}:${a.sizeBytes ?? ""}`),
      appsForActive,
      state.lang,
    ]);
    if (nextSig === artifactDockSig) return;
    artifactDockSig = nextSig;
    const fileRowHtml = (item: { art: HudBoardArtifact; index: number }): string => {
      const { art, index: i } = item;
      const name = art.name || String(art.path || "").split(/[\\/]/).pop() || tr("产物", "Artifact");
      const sizeTxt = formatArtifactBytes(art.sizeBytes);
      const menuOpen = state.artifactMenuIndex === i;
      const appInfo = art.path ? state.artifactApps[art.path] || null : null;
      const menuHtml = menuOpen
        ? `<div class="hub-arc-menu"><button type="button" class="hub-arc-opt" data-action="dock-preview-artifact" data-index="${i}"><span>${esc(tr("T3 内置侧面打开", "Open in T3 side panel"))}</span><small>${esc(tr("内置", "Built-in"))}</small></button>${state.artifactMenuLoading && !appInfo ? `<span class="hub-hint" style="padding:4px 6px">${esc(tr("正在读取本机应用…", "Loading apps…"))}</span>` : (appInfo?.apps || []).slice(0, 8).map((app) => `<button type="button" class="hub-arc-opt" data-action="dock-open-with-app" data-index="${i}" data-app-path="${esc(app.path)}"><span>${esc(app.name)}</span>${app.isDefault ? `<small>${esc(tr("默认", "Default"))}</small>` : ""}</button>`).join("")}<button type="button" class="hub-arc-opt" data-action="dock-choose-app" data-index="${i}"><span>${esc(tr("选择其他应用…", "Choose other app…"))}</span></button></div>`
        : "";
      return `<div class="hub-arc-file${menuOpen ? " is-menu-open" : ""}"><div class="hub-arc-row"><span class="hub-arc-file-icon" aria-hidden="true">${icon("file", 13)}</span><button type="button" class="hub-arc-open" data-action="dock-open-default" data-index="${i}" title="${esc(art.path || name)}">${esc(name)}</button>${sizeTxt ? `<span class="hub-arc-meta">${esc(sizeTxt)}</span>` : ""}<span class="hub-arc-file-actions"><button type="button" class="hub-arc-iconbtn" data-action="dock-reveal" data-index="${i}" title="${esc(tr("在 Finder 中显示", "Reveal in Finder"))}" aria-label="${esc(tr("在 Finder 中显示", "Reveal in Finder"))}">${icon("folder", 13)}</button><button type="button" class="hub-arc-iconbtn" data-action="dock-toggle-menu" data-index="${i}" aria-expanded="${menuOpen}" title="${esc(tr("打开方式", "Open With"))}" aria-label="${esc(tr("打开方式", "Open With"))}">▾</button></span></div>${menuHtml}</div>`;
    };
    const groupsHtml = groupArtifacts(list)
      .map((group) => {
        const rowsHtml = group.items.map(fileRowHtml).join("");
        if (!group.dirName) return rowsHtml;
        const collapsed = collapsedDirs.has(group.dirKey);
        const firstIndex = group.items[0]?.index ?? 0;
        return `<div class="hub-arc-group"><div class="hub-arc-group-pill"><button type="button" class="hub-arc-iconbtn hub-arc-group-reveal" data-action="dock-reveal" data-index="${firstIndex}" title="${esc(tr("在 Finder 中显示文件夹", "Reveal folder in Finder"))}" aria-label="${esc(tr("在 Finder 中显示文件夹", "Reveal folder in Finder"))}">${icon("folder", 12)}</button><button type="button" class="hub-arc-group-toggle" data-action="dock-toggle-dir" data-dir-key="${esc(group.dirKey)}" aria-expanded="${!collapsed}" title="${esc(group.dirPath || group.dirName)}"><span class="hub-arc-group-name">${esc(group.dirName)}</span><span class="hub-arc-group-count">${group.items.length}</span><span class="hub-arc-chev" aria-hidden="true">${collapsed ? "›" : "⌄"}</span></button></div>${collapsed ? "" : `<div class="hub-arc-group-list">${rowsHtml}</div>`}</div>`;
      })
      .join("");
    const bodyHtml = !state.artifactDockOpen
      ? ""
      : `<div class="hub-arc-body">${!count ? `<p class="hub-arc-empty">${esc(tr("当前会话暂无可打开的产物。", "No artifacts in this session yet."))}</p>` : groupsHtml}</div>`;
    artifactDock.innerHTML = `<div class="hub-arc-inline"><div class="hub-arc-head"><button type="button" class="hub-arc-title" data-action="dock-toggle" aria-expanded="${state.artifactDockOpen}" title="${esc(tr("交付物", "Artifacts"))}"><span>${esc(tr("交付物", "Artifacts"))}</span>${count ? `<span class="hub-arc-badge">${count}</span>` : ""}</button><span class="hub-arc-head-actions"><button type="button" class="hub-arc-iconbtn" data-action="dock-refresh" title="${esc(tr("刷新", "Refresh"))}" aria-label="${esc(tr("刷新交付物", "Refresh artifacts"))}">${icon("refresh", 12)}</button><button type="button" class="hub-arc-iconbtn hub-arc-head-toggle" data-action="dock-toggle" aria-expanded="${state.artifactDockOpen}" title="${esc(state.artifactDockOpen ? tr("收起交付物", "Collapse artifacts") : tr("展开交付物", "Expand artifacts"))}" aria-label="${esc(state.artifactDockOpen ? tr("收起交付物", "Collapse artifacts") : tr("展开交付物", "Expand artifacts"))}"><span class="hub-arc-chev" aria-hidden="true">${state.artifactDockOpen ? "⌄" : "›"}</span></button></span></div>${bodyHtml}</div>`;
  }

  function handleDockToggleClick(): void {
    state.artifactDockOpen = !state.artifactDockOpen;
    storageSet(INLINE_OPEN_KEY, state.artifactDockOpen ? "true" : "false");
    if (!state.artifactDockOpen) {
      state.dockPreview = null;
      closeArtifactMenu();
    }
    renderArtifactDock();
  }

  function handleDockToggleDir(dirKey: string): void {
    if (!dirKey) return;
    if (collapsedDirs.has(dirKey)) collapsedDirs.delete(dirKey);
    else collapsedDirs.add(dirKey);
    renderArtifactDock();
  }

  async function withDockArtifact(
    index: number,
    keyPrefix: string,
    element: HTMLElement | null,
    work: (base: DockArtifactRequest, isCurrent: () => boolean) => Promise<void>,
    lane = keyPrefix,
  ): Promise<void> {
    if (!rt.projectContextReady()) return;
    const path = dockArtifacts()[index]?.path;
    const { projectRoot, threadId } = state;
    if (!path || !projectRoot || !threadId) return;
    await busy(`${keyPrefix}:${dockRequestSeq}:${index}`, element, async () => {
      // A click suppressed by busy must not invalidate the request already in flight.
      const scope = beginDockRequest(projectRoot, threadId, lane);
      const isCurrent = (): boolean => isDockRequestCurrent(scope);
      try {
        await work({ projectRoot, threadId, path }, isCurrent);
      } catch (e) {
        if (isCurrent()) toast(errorText(e), true);
      }
    });
  }

  function sidePanelSeeds(): Element[] {
    try {
      const hit = findDetailsAnchorHit();
      if (!hit || hit.anchor !== rt.artifactDock?.previousElementSibling) return [];
      return hit.visibleTarget === hit.anchor ? [hit.anchor] : [hit.visibleTarget, hit.anchor];
    } catch {
      return [];
    }
  }

  function openInT3SidePanel(
    absPath: string,
    projectRoot: string,
    seeds: readonly Element[],
    isCurrent: () => boolean,
  ): boolean {
    const normalizedRoot = normalizeDirPath(projectRoot);
    if (!normalizedRoot || !seeds.length) return false;
    try {
      const expectedEnvId = (rt.routeEnvironmentId() || rt.remotePlanEnvironmentId() ||
        state.context?.environmentId || state.context?.environment?.id || "").trim();
      const scope = { normalizedRoot, expectedEnvId };
      // T3 0.1.16 mounts the composer and details panel in sibling React subtrees.
      const candidate = findAncestorSidePanel(seeds, scope) ??
        findRootSidePanel(document.getElementById("root") || document.body, scope, isVisibleDetailsBlock);
      if (!candidate) return false;
      const prefix = normalizedRoot === "/" ? "/" : `${normalizedRoot}/`;
      const targetPath = absPath.startsWith(prefix) ? absPath.slice(prefix.length) : absPath;
      const openMention = candidate.openMention;
      if (!isCurrent()) return false;
      openMention.call(candidate, targetPath);
      return true;
    } catch {
      return false;
    }
  }

  function closeArtifactMenu(): void {
    const hadMenu = state.artifactMenuIndex !== null || state.artifactMenuLoading;
    state.artifactMenuIndex = null;
    state.artifactMenuLoading = false;
    laneSeq.set("menu", (laneSeq.get("menu") ?? 0) + 1);
    if (hadMenu) renderArtifactDock();
  }

  async function openVerifiedArtifact(base: DockArtifactRequest, isCurrent: () => boolean): Promise<void> {
    const apps = await request<HudArtifactListAppsResponse>("artifact:listApps", base);
    if (!isCurrent()) return;
    const path = verifiedArtifactPath(apps, base);
    const seeds = sidePanelSeeds();
    if (!isCurrent()) return;
    const opened = openInT3SidePanel(path, base.projectRoot, seeds, isCurrent);
    // openMention may change the route synchronously, including before it throws.
    if (!isCurrent() || opened) return;
    const res = await request<HudArtifactOpenResponse>("artifact:openDefault", base);
    if (!isCurrent()) return;
    toast(
      res?.kind === "safe-degraded"
        ? tr(`脚本安全保护：已用 ${res.openedWith || "Finder"} 打开（未执行）`, `Executable guard: opened safely with ${res.openedWith || "Finder"}`)
        : tr("已打开产物", "Artifact opened"),
    );
  }

  function dockOpenDefault(index: number, element: HTMLElement | null): Promise<void> {
    closeArtifactMenu();
    return withDockArtifact(index, "dock-open", element, openVerifiedArtifact);
  }

  async function dockToggleMenu(index: number): Promise<void> {
    if (!rt.projectContextReady()) return;
    if (state.artifactMenuIndex === index) {
      closeArtifactMenu();
      return;
    }
    const path = dockArtifacts()[index]?.path;
    const { projectRoot, threadId } = state;
    if (!path || !projectRoot || !threadId) return;
    const base = { projectRoot, threadId, path };
    const scope = beginDockRequest(projectRoot, threadId, "menu");
    state.artifactMenuIndex = index;
    state.artifactMenuLoading = true;
    renderArtifactDock();
    try {
      const res = await request<HudArtifactListAppsResponse>("artifact:listApps", base);
      if (!isDockRequestCurrent(scope)) return;
      const verifiedPath = verifiedArtifactPath(res, base);
      state.artifactApps[verifiedPath] = res;
    } catch (e) {
      if (isDockRequestCurrent(scope)) toast(errorText(e), true);
    } finally {
      // Resetting the scope clears laneSeq, so a new thread can reuse a ticket number.
      if (scope.seq === dockRequestSeq && laneSeq.get("menu") === scope.ticket) {
        state.artifactMenuLoading = false;
        if (!isDockRequestCurrent(scope)) state.artifactMenuIndex = null;
        renderArtifactDock();
      }
    }
  }

  function dockOpenWith(
    index: number,
    appPath: string | null,
    chooseApp: boolean,
    element: HTMLElement | null,
  ): Promise<void> {
    return withDockArtifact(index, "dock-open-with", element, async (base, isCurrent) => {
      // The superseded listApps request can no longer clear its loading indicator.
      if (state.artifactMenuIndex === index && state.artifactMenuLoading) {
        state.artifactMenuLoading = false;
        renderArtifactDock();
      }
      const res = await request<HudArtifactOpenResponse>("artifact:openWith", { ...base, appPath, chooseApp });
      if (!isCurrent()) return;
      if (state.artifactMenuIndex === index) state.artifactMenuIndex = null;
      renderArtifactDock();
      if (res?.kind === "opened-with") {
        toast(tr(`已用 ${res.appName || "所选应用"} 打开`, `Opened with ${res.appName || "selected app"}`));
      }
    }, "menu");
  }

  function dockPreviewMarkdown(index: number, element: HTMLElement | null): Promise<void> {
    closeArtifactMenu();
    return withDockArtifact(index, "dock-preview", element, openVerifiedArtifact, "preview");
  }

  function dockReveal(index: number, element: HTMLElement | null): Promise<void> {
    return withDockArtifact(index, "dock-reveal", element, async (base, isCurrent) => {
      await request("board:openArtifact", { ...base, operation: "reveal" });
      if (!isCurrent()) return;
      toast(tr("已在 Finder 中显示", "Revealed in Finder"));
    });
  }

  function resetArtifactDockScope(): void {
    dockRequestSeq++;
    laneSeq.clear();
    dockScopeKey = currentDockScopeKey();
    artifactDockSig = "";
    collapsedDirs.clear();
    state.dockPreview = null;
    state.artifactMenuIndex = null;
    state.artifactMenuLoading = false;
    state.artifactApps = {};
  }

  function resetArtifactDockState(): void {
    resetArtifactDockScope();
  }

  return {
    resetArtifactDockState,
    resetArtifactDockScope,
    setArtifactDockEnabled,
    renderArtifactDock,
    handleDockToggleClick,
    handleDockToggleDir,
    dockOpenDefault,
    dockToggleMenu,
    dockOpenWith,
    dockPreviewMarkdown,
    dockReveal,
  };
}
