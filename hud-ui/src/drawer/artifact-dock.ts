import type {
  HudArtifactListAppsResponse,
  HudArtifactOpenResponse,
  HudBoardArtifact,
} from "../generated/protocol";
import { esc, formatArtifactBytes, storageGet, storageSet } from "./helpers";
import type { DrawerRuntime } from "./types";

interface DockDragState {
  readonly pointerId: number;
  readonly startX: number;
  readonly startY: number;
  readonly startCenterY: number;
  moved: boolean;
  captured: boolean;
}

export interface ArtifactDockModule {
  applyArtifactDockPosition: () => void;
  startArtifactDockDrag: (event: PointerEvent) => void;
  resetArtifactDockDrag: () => DockDragState | null;
  resetArtifactDockState: () => void;
  setArtifactDockEnabled: (enabled: boolean) => void;
  renderArtifactDock: () => void;
  handleDockToggleClick: () => void;
  dockOpenDefault: (index: number, element: HTMLElement | null) => Promise<void>;
  dockToggleMenu: (index: number) => Promise<void>;
  dockOpenWith: (index: number, appPath: string | null, chooseApp: boolean, element: HTMLElement | null) => Promise<void>;
  dockPreviewMarkdown: (index: number, element: HTMLElement | null) => Promise<void>;
  dockReveal: (index: number, element: HTMLElement | null) => Promise<void>;
}

export function createArtifactDock(rt: DrawerRuntime): ArtifactDockModule {
  const { state, cache, tr, icon, toast, busy, errorText, request } = rt;
  let artifactDockSig = "";
  let dockDrag: DockDragState | null = null;
  let dockSuppressClickUntil = 0;
  const savedDockTop = Number(storageGet("t3-hub-artifact-dock-top-v1"));
  let artifactDockTopPct = Number.isFinite(savedDockTop) && savedDockTop >= 8 && savedDockTop <= 92 ? savedDockTop : 44;

  function applyArtifactDockPosition(): void {
    const artifactDock = rt.artifactDock;
    if (!artifactDock || rt.disposed) return;
    const vh = Math.max(240, window.innerHeight || 720);
    const dockH = Math.max(84, artifactDock.getBoundingClientRect().height || (state.artifactDockOpen ? 260 : 84));
    const half = Math.min(dockH / 2, vh / 2 - 24);
    const minC = Math.max(52 + half, 56);
    const maxC = Math.max(minC, vh - 20 - half);
    artifactDock.style.top = `${Math.round(Math.max(minC, Math.min(maxC, (artifactDockTopPct / 100) * vh)))}px`;
  }

  function setDockDragListeners(on: boolean): void {
    if (on) {
      window.addEventListener("pointermove", moveArtifactDockDrag);
      window.addEventListener("pointerup", endArtifactDockDrag);
      window.addEventListener("pointercancel", endArtifactDockDrag);
    } else {
      window.removeEventListener("pointermove", moveArtifactDockDrag);
      window.removeEventListener("pointerup", endArtifactDockDrag);
      window.removeEventListener("pointercancel", endArtifactDockDrag);
    }
  }

  function resetArtifactDockDrag(): DockDragState | null {
    const prev = dockDrag;
    dockDrag = null;
    setDockDragListeners(false);
    rt.artifactDock?.classList.remove("is-dragging");
    if (prev?.captured) {
      try {
        rt.artifactDock?.releasePointerCapture?.(prev.pointerId);
      } catch {
        // ignore pointer capture errors
      }
    }
    return prev;
  }

  function startArtifactDockDrag(event: PointerEvent): void {
    const artifactDock = rt.artifactDock;
    const target = event.target as Element | null;
    if (!artifactDock || rt.disposed || event.button !== 0 || event.isPrimary === false || !target?.closest?.("[data-dock-drag]")) return;
    if (dockDrag) resetArtifactDockDrag();
    const rect = artifactDock.getBoundingClientRect();
    dockDrag = {
      pointerId: event.pointerId,
      startX: Number.isFinite(event.clientX) ? event.clientX : 0,
      startY: Number.isFinite(event.clientY) ? event.clientY : 0,
      startCenterY: rect.top + rect.height / 2,
      moved: false,
      captured: false,
    };
    setDockDragListeners(true);
  }

  function moveArtifactDockDrag(event: PointerEvent): void {
    if (!dockDrag || event.pointerId !== dockDrag.pointerId) return;
    const curX = Number.isFinite(event.clientX) ? event.clientX : dockDrag.startX;
    const curY = Number.isFinite(event.clientY) ? event.clientY : dockDrag.startY;
    const dx = curX - dockDrag.startX;
    const dy = curY - dockDrag.startY;
    if (!dockDrag.moved) {
      if (Math.abs(dy) < 8 || Math.abs(dy) <= Math.abs(dx)) return;
      dockDrag.moved = true;
      rt.artifactDock?.classList.add("is-dragging");
      if (typeof rt.artifactDock?.setPointerCapture === "function") {
        try {
          rt.artifactDock.setPointerCapture(event.pointerId);
          dockDrag.captured = true;
        } catch {
          // ignore
        }
      }
    }
    event.preventDefault?.();
    const vh = Math.max(240, window.innerHeight || 720);
    artifactDockTopPct = Math.round((Math.max(52, Math.min(vh - 52, dockDrag.startCenterY + dy)) / vh) * 1000) / 10;
    applyArtifactDockPosition();
  }

  function endArtifactDockDrag(event?: PointerEvent): void {
    if (!dockDrag || (event && event.pointerId !== dockDrag.pointerId)) return;
    const prev = resetArtifactDockDrag();
    if (prev?.moved) {
      dockSuppressClickUntil = Date.now() + 260;
      storageSet("t3-hub-artifact-dock-top-v1", String(artifactDockTopPct));
    }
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
      state.artifactMenuIndex = null;
      state.dockPreview = null;
    }
    renderArtifactDock();
    if (state.hubSettingsOpen) rt.renderHubSettingsPanel();
  }

  function renderArtifactDock(): void {
    const artifactDock = rt.artifactDock;
    const root = rt.root;
    if (!artifactDock || rt.disposed) return;
    const isRemote = Boolean(rt.remotePlanEnvironmentId() || cache.board?.remote === true);
    const show =
      !isRemote &&
      state.artifactDockEnabled &&
      !state.open &&
      !state.hubSettingsOpen &&
      !root?.classList.contains("is-occluded") &&
      Boolean(state.threadId && state.threadId !== "__NEW__");
    const list = show ? dockArtifacts() : [];
    const count = list.length;
    const activeArt = state.artifactMenuIndex != null ? list[state.artifactMenuIndex] ?? null : null;
    const appsForActive = activeArt?.path
      ? (state.artifactApps[activeArt.path]?.apps || []).map((a) => `${a.name}:${a.path}:${a.isDefault ? 1 : 0}`).join("|")
      : "";
    const nextSig = JSON.stringify([
      show,
      state.artifactDockOpen,
      state.artifactMenuIndex,
      state.artifactMenuLoading,
      state.dockPreview ? `${state.dockPreview.name}:${(state.dockPreview.content || "").length}` : "",
      list.map((a) => `${a.path || a.name || ""}:${a.sizeBytes ?? ""}`),
      appsForActive,
      state.lang,
    ]);
    if (nextSig === artifactDockSig) {
      if (show) applyArtifactDockPosition();
      return;
    }
    artifactDockSig = nextSig;
    artifactDock.hidden = !show;
    if (!show) {
      if (dockDrag) resetArtifactDockDrag();
      return;
    }
    if (!state.artifactDockOpen) {
      artifactDock.innerHTML = `<button type="button" class="hub-arc-tab" data-action="dock-toggle" data-dock-drag="1" title="${esc(tr(`当前会话产物 (${count}) · 上下拖动可调整位置`, `Session artifacts (${count}) · Drag vertically to move`))}" aria-label="${esc(tr("展开右侧产物悬浮框", "Expand artifacts dock"))}"><span class="hub-arc-grip" aria-hidden="true">⋮</span>${icon("file", 13)}<span class="hub-arc-badge">${count}</span></button>`;
      applyArtifactDockPosition();
      return;
    }
    const previewHtml = state.dockPreview
      ? `<div class="hub-arc-preview"><div class="hub-arc-row"><strong class="hub-arc-name">${esc(state.dockPreview.name)}</strong><button type="button" class="hub-arc-btn" data-action="dock-close-preview">${esc(tr("关闭预览", "Close"))}</button></div><pre>${esc(state.dockPreview.content)}</pre></div>`
      : "";
    const itemsHtml = !count
      ? `<p class="hub-hint" style="margin:6px 0">${esc(tr("当前会话暂无可打开的产物。", "No artifacts in this session yet."))}</p>`
      : list
          .map((art, i) => {
            const name = art.name || String(art.path || "").split(/[\\/]/).pop() || tr("产物", "Artifact");
            const sizeTxt = formatArtifactBytes(art.sizeBytes);
            const isMd = /\.md$/i.test(name);
            const menuOpen = state.artifactMenuIndex === i;
            const appInfo = art.path ? state.artifactApps[art.path] || null : null;
            const menuHtml = menuOpen
              ? `<div class="hub-arc-menu">${isMd ? `<button type="button" class="hub-arc-opt" data-action="dock-preview-artifact" data-index="${i}"><span>${esc(tr("T3 内置预览", "T3 inline preview"))}</span><small>${esc(tr("内置", "Built-in"))}</small></button>` : ""}${state.artifactMenuLoading && !appInfo ? `<span class="hub-hint" style="padding:4px 6px">${esc(tr("正在读取本机应用…", "Loading apps…"))}</span>` : (appInfo?.apps || []).slice(0, 8).map((app) => `<button type="button" class="hub-arc-opt" data-action="dock-open-with-app" data-index="${i}" data-app-path="${esc(app.path)}"><span>${esc(app.name)}</span>${app.isDefault ? `<small>${esc(tr("默认", "Default"))}</small>` : ""}</button>`).join("")}<button type="button" class="hub-arc-opt" data-action="dock-choose-app" data-index="${i}"><span>${esc(tr("选择其他应用…", "Choose other app…"))}</span></button></div>`
              : "";
            return `<div class="hub-arc-item"><div class="hub-arc-row"><span class="hub-arc-name" title="${esc(art.path || name)}">${esc(name)}</span>${sizeTxt ? `<span class="hub-arc-meta">${esc(sizeTxt)}</span>` : ""}</div><div class="hub-arc-actions"><button type="button" class="hub-arc-btn is-primary" data-action="dock-open-default" data-index="${i}">${esc(tr("打开", "Open"))}</button><button type="button" class="hub-arc-btn" data-action="dock-toggle-menu" data-index="${i}">${esc(tr("打开方式 ▾", "Open With ▾"))}</button><button type="button" class="hub-arc-btn" data-action="dock-reveal" data-index="${i}">Finder</button></div>${menuHtml}</div>`;
          })
          .join("");
    artifactDock.innerHTML = `<button type="button" class="hub-arc-tab" data-action="dock-toggle" data-dock-drag="1" title="${esc(tr("点击收起 · 上下拖动可调整位置", "Click to collapse · Drag vertically to move"))}" aria-label="${esc(tr("收起产物悬浮框", "Collapse artifacts dock"))}"><span class="hub-arc-grip" aria-hidden="true">⋮</span>${icon("file", 13)}<span class="hub-arc-badge">${count}</span></button><div class="hub-arc-sheet"><div class="hub-arc-head"><span class="hub-arc-drag" data-dock-drag="1" title="${esc(tr("上下拖动调整位置", "Drag vertically to move"))}"><span class="hub-arc-grip" aria-hidden="true">⋮⋮</span><span>${esc(tr(`会话产物 (${count})`, `Artifacts (${count})`))}</span></span><div style="display:flex;gap:4px"><button type="button" class="hub-arc-btn" data-action="dock-refresh">${esc(tr("刷新", "Refresh"))}</button><button type="button" class="hub-arc-btn" data-action="dock-toggle">${esc(tr("收起", "Hide"))}</button></div></div>${itemsHtml}${previewHtml}</div>`;
    applyArtifactDockPosition();
  }

  function handleDockToggleClick(): void {
    if (Date.now() < dockSuppressClickUntil) {
      dockSuppressClickUntil = 0;
      return;
    }
    state.artifactDockOpen = !state.artifactDockOpen;
    state.artifactMenuIndex = null;
    state.dockPreview = null;
    renderArtifactDock();
  }

  async function withDockArtifact(
    index: number,
    keyPrefix: string,
    element: HTMLElement | null,
    work: (art: HudBoardArtifact, base: { projectRoot: string; threadId: string; path: string }) => Promise<void>,
  ): Promise<void> {
    const art = dockArtifacts()[index];
    if (!art?.path || !state.projectRoot || !state.threadId) return;
    await busy(`${keyPrefix}:${index}`, element, () =>
      work(art, { projectRoot: state.projectRoot as string, threadId: state.threadId as string, path: art.path as string }),
    );
  }

  function dockOpenDefault(index: number, element: HTMLElement | null): Promise<void> {
    return withDockArtifact(index, "dock-open", element, async (_art, base) => {
      const res = await request<HudArtifactOpenResponse>("artifact:openDefault", base);
      if (!rt.disposed) {
        toast(
          res?.kind === "safe-degraded"
            ? tr(`脚本安全保护：已用 ${res.openedWith || "Finder"} 打开（未执行）`, `Executable guard: opened safely with ${res.openedWith || "Finder"}`)
            : tr("已打开产物", "Artifact opened"),
        );
      }
    });
  }

  async function dockToggleMenu(index: number): Promise<void> {
    if (state.artifactMenuIndex === index) {
      state.artifactMenuIndex = null;
      renderArtifactDock();
      return;
    }
    const art = dockArtifacts()[index];
    if (!art?.path || !state.projectRoot || !state.threadId) return;
    state.artifactMenuIndex = index;
    state.artifactMenuLoading = true;
    renderArtifactDock();
    try {
      const res = await request<HudArtifactListAppsResponse>("artifact:listApps", {
        projectRoot: state.projectRoot,
        threadId: state.threadId,
        path: art.path,
      });
      if (!rt.disposed) state.artifactApps[art.path] = res;
    } catch (e) {
      if (!rt.disposed) toast(errorText(e), true);
    } finally {
      state.artifactMenuLoading = false;
      if (!rt.disposed) renderArtifactDock();
    }
  }

  function dockOpenWith(
    index: number,
    appPath: string | null,
    chooseApp: boolean,
    element: HTMLElement | null,
  ): Promise<void> {
    return withDockArtifact(index, "dock-open-with", element, async (_art, base) => {
      const res = await request<HudArtifactOpenResponse>("artifact:openWith", { ...base, appPath, chooseApp });
      if (rt.disposed) return;
      state.artifactMenuIndex = null;
      renderArtifactDock();
      if (res?.kind === "opened-with") {
        toast(tr(`已用 ${res.appName || "所选应用"} 打开`, `Opened with ${res.appName || "selected app"}`));
      }
    });
  }

  function dockPreviewMarkdown(index: number, element: HTMLElement | null): Promise<void> {
    return withDockArtifact(index, "dock-preview", element, async (art, base) => {
      const res = await request<HudArtifactOpenResponse>("board:openArtifact", { ...base, operation: "preview" });
      if (!rt.disposed && res?.kind === "markdown") {
        state.dockPreview = { name: res.name || art.name || "", content: res.content || "" };
        state.artifactMenuIndex = null;
        renderArtifactDock();
      }
    });
  }

  function dockReveal(index: number, element: HTMLElement | null): Promise<void> {
    return withDockArtifact(index, "dock-reveal", element, async (_art, base) => {
      await request("board:openArtifact", { ...base, operation: "reveal" });
      if (!rt.disposed) toast(tr("已在 Finder 中显示", "Revealed in Finder"));
    });
  }

  function resetArtifactDockState(): void {
    resetArtifactDockDrag();
    dockSuppressClickUntil = 0;
    artifactDockSig = "";
  }

  return {
    applyArtifactDockPosition,
    startArtifactDockDrag,
    resetArtifactDockDrag,
    resetArtifactDockState,
    setArtifactDockEnabled,
    renderArtifactDock,
    handleDockToggleClick,
    dockOpenDefault,
    dockToggleMenu,
    dockOpenWith,
    dockPreviewMarkdown,
    dockReveal,
  };
}
