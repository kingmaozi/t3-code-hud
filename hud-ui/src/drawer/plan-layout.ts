import { esc, formatRuntimeMs, readStyle } from "./helpers";
import type { DrawerRuntime, PlanRouteIdentity, TaskRuntimeState } from "./types";

interface ObstructionEntry {
  readonly el: HTMLElement;
  readonly rect: DOMRect;
}

const NATIVE_PILL_RE = /(?:文件变更|个文件|file(?:s)?\s+changed|changed|已结束|finished|completed\s+\d+|subagent|子代理|子任务|diff)/i;
const SCROLL_PILL_RE = /(?:滚动到底部|回到底部|scroll\s+to\s+bottom|jump\s+to\s+bottom)/i;

export interface PlanLayoutDeps {
  readonly activePlanRouteIdentity: () => PlanRouteIdentity;
  readonly positionConversationTools: () => void;
}

export interface PlanLayoutModule {
  composerFor: (target: EventTarget | null) => HTMLElement | null;
  visibleComposer: () => HTMLElement | null;
  composerSurface: (editor: HTMLElement | null) => HTMLElement | null;
  findConversationTitleAnchor: () => HTMLElement | null;
  placeTitleControls: () => boolean;
  findNativeComposerPillRow: (shell: Element | null, surfaceRect: DOMRect | null, surface?: Element | null, editor?: Element | null) => HTMLElement | null;
  placePlanHandle: (allowNativeDock?: boolean, vis?: { plan: boolean; runtime: boolean } | null) => boolean;
  positionPlanPopover: () => void;
  hasValidTaskRuntime: (rtState?: TaskRuntimeState | null) => boolean;
  stopRuntimeTimer: () => void;
  syncRuntimeTimer: (visible: boolean) => void;
  clearTaskRuntime: (reposition?: boolean) => void;
  renderRuntimePill: (reposition?: boolean) => void;
  onTaskRuntimeEvent: (e: unknown) => void;
}

export function createPlanLayout(rt: DrawerRuntime, deps: PlanLayoutDeps): PlanLayoutModule {
  const { state, tr } = rt;

  function isComposerEditorVisible(ed: Element | null | undefined): ed is HTMLElement {
    const h = ed as (HTMLElement & { disabled?: boolean; readOnly?: boolean }) | null | undefined;
    return Boolean(h?.isConnected && !h.disabled && !h.readOnly && h.getClientRects?.().length && readStyle(h).visibility !== "hidden");
  }

  function composerFor(target: EventTarget | null): HTMLElement | null {
    const node = target as Node | null;
    const el = (node?.nodeType === 1 ? node : node?.parentElement) as Element | null;
    const ed = el?.closest?.('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]') as
      | (HTMLElement & { disabled?: boolean; readOnly?: boolean })
      | null;
    if (!ed || ed.closest?.('#t3-sidecar-hub-root,#t3-hub-live-board,[role="dialog"],[role="alertdialog"],dialog') || ed.disabled || ed.readOnly || ed.closest?.('aside,nav,[role="navigation"],[role="search"],.monaco-editor,.cm-editor')) {
      return null;
    }
    return ed.closest?.('[data-slot="composer-shell"],[data-testid="chat-composer"],[data-testid="composer"],[data-composer],main,[role="main"]') ? ed : null;
  }

  function visibleComposer(): HTMLElement | null {
    const mainCol = document.querySelector?.("[data-chat-column]") || null;
    const inMain = (ed: Element | null | undefined): ed is HTMLElement => isComposerEditorVisible(ed) && !ed.closest?.("[data-side-chat-pane]") && (!mainCol || Boolean(mainCol.contains?.(ed)));
    const active = composerFor(document.activeElement);
    if (inMain(active)) {
      rt.lastComposer = active;
      return active;
    }
    if (inMain(rt.lastComposer)) return rt.lastComposer;
    if (rt.cachedComposerShell?.isConnected) {
      const inner = rt.cachedComposerShell.querySelector?.('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]');
      if (inMain(inner)) {
        rt.lastComposer = inner;
        return inner;
      }
    }
    const scope = mainCol || document;
    const found =
      [...(scope.querySelectorAll?.('[data-slot="composer-shell"] textarea,[data-slot="composer-shell"] [contenteditable="true"],[data-slot="composer-shell"] [contenteditable="plaintext-only"],[data-composer] textarea,[data-composer] [contenteditable="true"]') || [])].find(inMain) ||
      null;
    if (found) {
      rt.lastComposer = found;
      return found;
    }
    const inMainAnchor = (ed: Element | null | undefined): ed is HTMLElement => {
      const h = ed as HTMLElement | null | undefined;
      if (!h?.isConnected || !h.getClientRects?.().length) return false;
      const css = readStyle(h);
      const op = css.opacity != null && css.opacity !== "" ? Number(css.opacity) : 1;
      return Boolean(
        css.visibility !== "hidden" &&
          (!Number.isFinite(op) || op > 0.05) &&
          !h.closest?.("[data-side-chat-pane]") &&
          !h.closest?.('#t3-sidecar-hub-root,#t3-hub-live-board,[role="dialog"],[role="alertdialog"],dialog') &&
          !h.closest?.('aside,nav,[role="navigation"],[role="search"],.monaco-editor,.cm-editor') &&
          (!mainCol || Boolean(mainCol.contains?.(h))),
      );
    };
    const fallback =
      [...(scope.querySelectorAll?.('[data-slot="composer-shell"] textarea,[data-slot="composer-shell"] [contenteditable],[data-slot="composer-shell"] [data-testid="composer-editor"],[data-composer] textarea,[data-composer] [contenteditable],[data-composer] [data-testid="composer-editor"]') || [])].find(inMainAnchor) ||
      null;
    if (fallback) {
      rt.lastComposer = fallback;
      return fallback;
    }
    rt.lastComposer = null;
    rt.cachedComposerShell = null;
    rt.cachedComposerSurface = null;
    rt.cachedNativePillRow = null;
    return null;
  }

  function composerSurface(editor: HTMLElement | null): HTMLElement | null {
    if (!editor) return null;
    if (rt.cachedComposerSurface?.isConnected && rt.cachedComposerSurface.contains?.(editor)) {
      const r = rt.cachedComposerSurface.getBoundingClientRect?.();
      if (r && r.width >= 180 && r.height >= 28) return rt.cachedComposerSurface as HTMLElement;
    }
    const shell = (editor.closest?.('[data-slot="composer-shell"],[data-composer]') || editor) as HTMLElement;
    rt.cachedComposerShell = shell;
    for (let node: HTMLElement | null = editor.parentElement; node && shell.contains?.(node); node = node.parentElement) {
      const css = readStyle(node);
      const rect = node.getBoundingClientRect();
      const bg = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
      const border = parseFloat(css.borderTopWidth || "") > 0 && css.borderTopStyle !== "none";
      if (parseFloat(css.borderRadius || css.borderTopLeftRadius || "") >= 6 && (border || bg) && rect.width >= 180 && rect.height >= 28) {
        rt.cachedComposerSurface = node;
        return node;
      }
      if (node === shell) break;
    }
    rt.cachedComposerSurface = shell;
    return shell;
  }

  function findConversationTitleAnchor(): HTMLElement | null {
    const expected = String(state.context?.threadTitle || state.context?.title || state.context?.thread?.title || "").trim();
    const okTitle = (el: Element | null): el is HTMLElement => {
      if (!el || el.isConnected === false) return false;
      const text = String(el.textContent || "").trim();
      const rect = el.getBoundingClientRect?.();
      return Boolean(
        text &&
          text.length < 240 &&
          rect &&
          rect.width > 0 &&
          rect.top >= 0 &&
          rect.top < 180 &&
          !el.closest?.('#t3-sidecar-hub-root,[data-side-chat-pane],[role="log"],[data-message-id],[data-message-role],[data-testid="chat-message"],[data-slot="message"],aside') &&
          readStyle(el).visibility !== "hidden",
      );
    };
    if (rt.cachedTitleAnchor && okTitle(rt.cachedTitleAnchor) && (!expected || String(rt.cachedTitleAnchor.textContent || "").trim() === expected)) {
      return rt.cachedTitleAnchor;
    }
    rt.cachedTitleAnchor = null;
    const sel =
      '[data-testid*="thread-title" i],[data-testid*="conversation-title" i],[data-testid*="chat-title" i],[data-slot*="thread-title" i],[data-slot*="conversation-title" i],[aria-label*="Thread actions" i] :is(h1,h2,[role="heading"]),[data-testid*="thread-actions" i] :is(h1,h2,[role="heading"]),main header h1,main header h2,main header [role="heading"],main h1,main h2,main [role="heading"],header h1,header h2';
    const candidates = [...document.querySelectorAll(sel)].filter(okTitle);
    let picked = expected ? candidates.find((el) => String(el.textContent || "").trim() === expected) || null : null;
    if (!picked) {
      const spec = (el: HTMLElement): number =>
        /thread-title|conversation-title|chat-title/.test(`${el.getAttribute?.("data-testid") || ""} ${el.getAttribute?.("data-slot") || ""}`) ? 0 : 1;
      picked = candidates.sort((a, b) => spec(a) - spec(b) || a.getBoundingClientRect().top - b.getBoundingClientRect().top)[0] || null;
    }
    rt.cachedTitleAnchor = picked;
    return picked;
  }

  function hasTitleControlsContent(): boolean {
    const titleSlot = rt.titleSlot;
    const updateHandle = rt.updateHandle;
    const children = titleSlot?.children ? [...titleSlot.children] : [];
    const hasPluginTitle = Boolean(
      titleSlot &&
        (children.some((c) => !(c as HTMLElement).hidden && (c.children?.length > 0 || String(c.innerHTML || "").trim().length > 0)) ||
          (!children.length && String(titleSlot.innerHTML || "").trim().length > 0)),
    );
    return hasPluginTitle || Boolean(updateHandle && !updateHandle.hidden);
  }

  function placeTitleControls(): boolean {
    const titleControls = rt.titleControls;
    if (!titleControls || rt.disposed) return false;
    if (!hasTitleControlsContent()) {
      titleControls.hidden = true;
      return false;
    }
    const title = findConversationTitleAnchor();
    if (!title) {
      titleControls.hidden = true;
      return false;
    }
    const anchor = (title.closest?.("button,[role=button]") || title) as HTMLElement;
    if (titleControls.parentElement !== anchor.parentElement || titleControls.previousElementSibling !== anchor) anchor.after(titleControls);
    titleControls.hidden = false;
    Object.assign(titleControls.style, {
      position: "relative",
      inset: "auto",
      display: "inline-flex",
      alignItems: "center",
      verticalAlign: "middle",
      margin: "0 0 0 8px",
      width: "auto",
      minWidth: "0",
      height: "27px",
      zIndex: "1",
      WebkitAppRegion: "no-drag",
    });
    return true;
  }

  function isValidNativePillRow(row: Element | null, surfaceRect: DOMRect, surface: Element | null, editor: Element | null): row is HTMLElement {
    const { planDock, planHandle, runtimePill } = rt;
    if (!row?.isConnected || row === surface || row === editor || row === planDock || row === planHandle || row === runtimePill) return false;
    if (row.closest?.('#t3-sidecar-hub-root,#t3-hub-plan-dock,#t3-hub-live-board,[role="log"],[data-message-id],[data-message-role],[data-testid="chat-message"],[data-slot="message"]')) return false;
    if ((surface && row.contains?.(surface)) || (editor && row.contains?.(editor)) || !row.getClientRects?.().length) return false;
    const rect = row.getBoundingClientRect?.();
    if (!rect || rect.width <= 0 || rect.height <= 0 || rect.height > 44 || rect.top < surfaceRect.top - 64 || rect.top > surfaceRect.top + 4) return false;
    const css = readStyle(row);
    if (css.display === "none" || css.visibility === "hidden" || !/flex/i.test(css.display || "") || (css.flexDirection && /^column/i.test(css.flexDirection))) return false;
    return ([...(row.querySelectorAll?.('button,[role="button"]') || [])] as HTMLElement[])
      .filter((b) => b !== planHandle && !planHandle?.contains?.(b) && b !== runtimePill && !runtimePill?.contains?.(b))
      .some((b) => {
        if (b.hidden || !b.getClientRects?.().length) return false;
        const t = String(b.textContent || "").trim();
        return t.length > 0 && t.length < 80 && NATIVE_PILL_RE.test(t);
      });
  }

  function findNativeComposerPillRow(
    shell: Element | null,
    surfaceRect: DOMRect | null,
    surface: Element | null = null,
    editor: Element | null = null,
  ): HTMLElement | null {
    if (!shell || !surfaceRect) {
      rt.cachedNativePillRow = null;
      return null;
    }
    const chatCol = shell.closest?.("[data-chat-column]") || null;
    if (rt.cachedNativePillRow && (!chatCol || chatCol.contains?.(rt.cachedNativePillRow)) && isValidNativePillRow(rt.cachedNativePillRow, surfaceRect, surface, editor)) {
      return rt.cachedNativePillRow as HTMLElement;
    }
    rt.cachedNativePillRow = null;
    const scopes: Element[] = [];
    for (let cur: Element | null = shell, depth = 0; cur && cur !== document.body && depth < (chatCol ? 8 : 3); cur = cur.parentElement, depth++) {
      if (chatCol && cur !== chatCol && !chatCol.contains?.(cur)) break;
      if (!scopes.includes(cur)) scopes.push(cur);
      if (cur === chatCol) break;
    }
    if (chatCol && !scopes.includes(chatCol)) scopes.push(chatCol);
    let best: HTMLElement | null = null;
    const checkCandidates = (list: Iterable<Element> | null | undefined): void => {
      for (const el of list || []) {
        if ((!chatCol || chatCol.contains?.(el)) && isValidNativePillRow(el, surfaceRect, surface, editor) && (!best || best.contains?.(el))) {
          best = el;
        }
      }
    };
    for (const scope of scopes) {
      checkCandidates(scope.querySelectorAll?.('div,section,nav,header,[role="group"]'));
      if (best) break;
    }
    if (!best && !chatCol && shell.parentElement === document.body) checkCandidates(document.body.children);
    rt.cachedNativePillRow = best;
    return best;
  }

  function findComposerTopObstructions(
    shell: Element | null,
    surfaceRect: DOMRect | null,
    surface: Element | null = null,
    editor: Element | null = null,
  ): ObstructionEntry[] {
    if (!shell || !surfaceRect) return [];
    const { root, planDock, planHandle, runtimePill, liveBoard } = rt;
    const chatCol = shell.closest?.("[data-chat-column]") || null;
    const scopes: Element[] = [];
    const mainEl = chatCol ? null : shell.closest?.('main,[role="main"]') || null;
    const seen = new Set<Element>();
    const rects: ObstructionEntry[] = [];
    if (mainEl) scopes.push(mainEl);
    for (let cur: Element | null = chatCol ? shell : shell.parentElement, d = 0; cur && d < (chatCol ? 8 : 4); cur = cur.parentElement, d++) {
      if (chatCol && cur !== chatCol && !chatCol.contains?.(cur)) break;
      if (!scopes.includes(cur)) scopes.push(cur);
      if (cur === chatCol || cur === document.body) break;
    }
    if (chatCol && !scopes.includes(chatCol)) scopes.push(chatCol);
    if (!chatCol && !scopes.length && document.body) scopes.push(document.body);
    for (const scope of scopes) {
      for (const el of (scope.querySelectorAll?.('button,[role="button"]') || []) as Iterable<HTMLElement>) {
        if (!el || seen.has(el) || !el.isConnected || el.hidden || (chatCol && !chatCol.contains?.(el))) continue;
        seen.add(el);
        if (
          el === planHandle ||
          el === runtimePill ||
          el === planDock ||
          el === surface ||
          el === editor ||
          root?.contains?.(el) ||
          planDock?.contains?.(el) ||
          planHandle?.contains?.(el) ||
          runtimePill?.contains?.(el) ||
          liveBoard?.contains?.(el) ||
          surface?.contains?.(el) ||
          editor?.contains?.(el) ||
          el.closest?.('#t3-sidecar-hub-root,#t3-hub-plan-dock,#t3-hub-plan-handle,#t3-hub-runtime-pill,#t3-hub-live-board,[role="log"],[data-message-id],[data-message-role],[data-slot="message"],[data-testid="chat-message"]') ||
          !el.getClientRects?.().length
        ) {
          continue;
        }
        let vis = true;
        for (let a: Element | null = el, depth = 0; a && depth < 5; a = a.parentElement, depth++) {
          const css = readStyle(a);
          const op = css.opacity != null && css.opacity !== "" ? Number(css.opacity) : 1;
          if ((a as HTMLElement).hidden || css.display === "none" || css.visibility === "hidden" || (Number.isFinite(op) && op <= 0.05)) {
            vis = false;
            break;
          }
          if (a === scope) break;
        }
        if (!vis) continue;
        const r = el.getBoundingClientRect?.();
        if (r && r.height >= 16 && r.height <= 48 && r.width >= 24 && r.width < surfaceRect.width * 0.85 && r.bottom >= surfaceRect.top - 64 && r.top <= surfaceRect.top + 6 && r.right > surfaceRect.left && r.left < surfaceRect.right) {
          rects.push({ el, rect: r });
        }
      }
    }
    return rects;
  }

  function applyPlanHandleMetrics(m: typeof rt.matchedFloatingPill): void {
    const s = m
      ? { height: `${m.height}px`, fontSize: m.fontSize, paddingLeft: m.paddingLeft, paddingRight: m.paddingRight }
      : { height: "", fontSize: "", paddingLeft: "", paddingRight: "" };
    if (rt.planHandle?.style) Object.assign(rt.planHandle.style, s);
    if (rt.runtimePill?.style) Object.assign(rt.runtimePill.style, s);
  }

  function syncFloatingPillMetrics(refEntry: ObstructionEntry | null, surfaceRect: DOMRect): string {
    if (refEntry?.rect) {
      const h = Math.round(refEntry.rect.height);
      const appliedH = h >= 20 && h <= 34 ? h : 24;
      const css = readStyle(refEntry.el);
      const fs = parseFloat(css.fontSize || "");
      const pl = parseFloat(css.paddingLeft || "");
      const pr = parseFloat(css.paddingRight || "");
      const delta = (refEntry.rect.height - appliedH) / 2;
      const rawOffset = Math.round(surfaceRect.top - refEntry.rect.bottom + delta);
      rt.matchedFloatingPill = {
        height: appliedH,
        offset: rawOffset >= 4 && rawOffset <= 48 ? rawOffset : 8,
        fontSize: Number.isFinite(fs) && fs >= 10 && fs <= 14 ? `${fs}px` : "",
        paddingLeft: Number.isFinite(pl) && pl >= 6 && pl <= 16 ? `${Math.round(pl)}px` : "",
        paddingRight: Number.isFinite(pr) && pr >= 6 && pr <= 16 ? `${Math.round(pr)}px` : "",
      };
      applyPlanHandleMetrics(rt.matchedFloatingPill);
      return `${Math.round((window.innerHeight ?? globalThis.innerHeight) - refEntry.rect.bottom + delta)}px`;
    }
    applyPlanHandleMetrics(rt.matchedFloatingPill);
    return `${Math.round((window.innerHeight ?? globalThis.innerHeight) - surfaceRect.top + 8)}px`;
  }

  function dockPillsInPlanDock(): void {
    const { planDock, planHandle, runtimePill } = rt;
    if (!planDock) return;
    if (planHandle && planHandle.parentElement !== planDock) planDock.appendChild(planHandle);
    if (runtimePill && (runtimePill.parentElement !== planDock || planDock.lastElementChild !== runtimePill)) planDock.appendChild(runtimePill);
  }

  function resetPillsHidden(clearCachedRow: boolean): void {
    const { planDock, planHandle, runtimePill, liveBoard } = rt;
    if (clearCachedRow) rt.cachedNativePillRow = null;
    dockPillsInPlanDock();
    applyPlanHandleMetrics(null);
    if (planDock?.style) planDock.style.gap = "";
    if (planHandle) {
      delete planHandle.dataset.avoided;
      planHandle.hidden = true;
    }
    if (runtimePill) {
      delete runtimePill.dataset.avoided;
      runtimePill.hidden = true;
    }
    if (planDock) planDock.hidden = true;
    if (liveBoard) liveBoard.hidden = true;
  }

  function placePlanHandle(allowNativeDock = true, vis: { plan: boolean; runtime: boolean } | null = null): boolean {
    const { planDock, planHandle, runtimePill, root } = rt;
    if (!planDock || !planHandle || rt.disposed) return false;
    const editor = visibleComposer();
    const surface = editor ? composerSurface(editor) : null;
    const surfaceRect = surface?.getBoundingClientRect?.() || null;
    if (!editor || !surface || !surfaceRect || surfaceRect.width <= 0 || surfaceRect.height <= 0) {
      resetPillsHidden(true);
      return false;
    }
    if (rt.anchorResize && surface !== rt.observedComposerSurface) {
      rt.anchorResize.disconnect();
      rt.observedComposerSurface = surface;
      try {
        rt.anchorResize.observe?.(surface);
      } catch {
        // ignore
      }
    }
    const showPlan = vis ? Boolean(vis.plan) : Boolean(allowNativeDock);
    const showRuntime = vis ? Boolean(vis.runtime) : Boolean(allowNativeDock && hasValidTaskRuntime());
    if (!allowNativeDock || state.open || root?.classList?.contains?.("is-occluded") || (!showPlan && !showRuntime)) {
      resetPillsHidden(false);
      return true;
    }
    const shell = editor.closest?.('[data-slot="composer-shell"],[data-composer]') || surface.parentElement || surface;
    const pillRow = findNativeComposerPillRow(shell, surfaceRect, surface, editor);
    if (pillRow) {
      const prependInRow = (el: HTMLElement): void => {
        if (el.parentElement !== pillRow || pillRow.firstElementChild !== el) {
          if (typeof pillRow.prepend === "function") pillRow.prepend(el);
          else if (typeof pillRow.insertBefore === "function") pillRow.insertBefore(el, pillRow.firstChild || null);
          else pillRow.appendChild?.(el);
        }
      };
      if (showPlan) {
        prependInRow(planHandle);
        planHandle.dataset.docked = "native";
        if (runtimePill) {
          if (showRuntime) {
            if (runtimePill.parentElement !== pillRow || runtimePill.previousElementSibling !== planHandle) {
              if (typeof planHandle.after === "function") planHandle.after(runtimePill);
              else if (typeof pillRow.insertBefore === "function") pillRow.insertBefore(runtimePill, planHandle.nextSibling || null);
              else pillRow.appendChild?.(runtimePill);
            }
            runtimePill.dataset.docked = "native";
          } else if (runtimePill.parentElement !== planDock) {
            planDock.appendChild(runtimePill);
          }
        }
      } else {
        if (planHandle.parentElement !== planDock) planDock.appendChild(planHandle);
        if (runtimePill) {
          prependInRow(runtimePill);
          runtimePill.dataset.docked = "native";
        }
      }
      applyPlanHandleMetrics(null);
      if (planDock?.style) planDock.style.gap = "";
      delete planHandle.dataset.avoided;
      if (runtimePill) delete runtimePill.dataset.avoided;
      planDock.hidden = true;
    } else {
      dockPillsInPlanDock();
      const gap = 8;
      const center = surfaceRect.left + surfaceRect.width / 2;
      const allObs = findComposerTopObstructions(shell, surfaceRect, surface, editor);
      const scrollRef = allObs.find((o) => SCROLL_PILL_RE.test(`${o.el?.textContent || ""} ${o.el?.getAttribute?.("aria-label") || ""}`)) || null;
      const bottom = syncFloatingPillMetrics(scrollRef, surfaceRect);
      const dockBotY = (window.innerHeight ?? globalThis.innerHeight) - parseFloat(bottom);
      const dockTopY = dockBotY - (rt.matchedFloatingPill?.height || 24);
      const rowObs = allObs.filter((o) => o.rect.bottom > dockTopY + 2 && o.rect.top < dockBotY - 2);
      const measureW = (el: HTMLElement | null, fallback: number): number => {
        let w = el?.getBoundingClientRect?.().width || 0;
        if (w > 0 || !el) return w || fallback;
        const pH = planDock.hidden;
        const pV = planDock.style?.visibility ?? "";
        const eH = el.hidden;
        const eV = el.style?.visibility ?? "";
        try {
          if (planDock.style) planDock.style.visibility = "hidden";
          if (el.style) el.style.visibility = "hidden";
          planDock.hidden = false;
          el.hidden = false;
          w = el.getBoundingClientRect?.().width || 0;
        } finally {
          el.hidden = eH;
          planDock.hidden = pH;
          if (el.style) el.style.visibility = eV;
          if (planDock.style) planDock.style.visibility = pV;
        }
        return w || fallback;
      };
      const hW = showPlan ? measureW(planHandle, 112) : 0;
      const rW = showRuntime ? measureW(runtimePill, 72) : 0;
      const pillW = Math.max(showPlan ? 72 : 56, showPlan && showRuntime ? hW + rW + 6 : hW || rW);
      const minX = Math.max(8, Math.round(surfaceRect.left + 4));
      const rightEdge = Math.min(Math.round((window.innerWidth ?? globalThis.innerWidth) - 8), Math.round(surfaceRect.right - 4));
      const maxX = Math.max(minX, rightEdge - pillW);
      const findHit = (x: number, w = pillW, list: ObstructionEntry[] = rowObs): DOMRect | null =>
        list.find((o) => o.rect.right > x - gap && o.rect.left < x + w + gap)?.rect || null;
      const centerLeft = Math.round(center - pillW / 2);
      const centerHits = rowObs.filter((o) => o.rect.right > centerLeft - gap && o.rect.left < centerLeft + pillW + gap).map((o) => o.rect);
      const setAvoid = (pSide: string, rSide = pSide): void => {
        if (pSide) planHandle.dataset.avoided = pSide;
        else delete planHandle.dataset.avoided;
        if (runtimePill) {
          if (rSide) runtimePill.dataset.avoided = rSide;
          else delete runtimePill.dataset.avoided;
        }
      };
      const flankRef = showPlan && showRuntime && scrollRef && centerHits.length ? scrollRef : null;
      const flankLeft = flankRef ? Math.round(flankRef.rect.left - hW - gap) : 0;
      const flankRight = flankRef ? Math.round(flankRef.rect.right + gap) : 0;
      const flankOthers = flankRef ? rowObs.filter((o) => o !== flankRef) : [];
      if (flankRef && flankLeft >= minX && flankRight + rW <= rightEdge && !findHit(flankLeft, hW, flankOthers) && !findHit(flankRight, rW, flankOthers)) {
        Object.assign(planDock.style, { left: `${flankLeft}px`, bottom, transform: "none", gap: `${Math.round(flankRef.rect.width + gap * 2)}px` });
        setAvoid("left", "right");
      } else if (centerHits.length) {
        let placed: { x: number; side: string } | null = null;
        for (let x = Math.min(maxX, Math.floor(Math.min(...centerHits.map((r) => r.left)) - pillW - gap)), g = 0; x >= minX && g < 12; g++) {
          const hit = findHit(x);
          if (!hit) {
            placed = { x, side: "left" };
            break;
          }
          x = Math.min(x - 1, Math.floor(hit.left - pillW - gap));
        }
        if (!placed) {
          for (let x = Math.max(minX, Math.ceil(Math.max(...centerHits.map((r) => r.right)) + gap)), g = 0; x <= maxX && g < 12; g++) {
            const hit = findHit(x);
            if (!hit) {
              placed = { x, side: "right" };
              break;
            }
            x = Math.max(x + 1, Math.ceil(hit.right + gap));
          }
        }
        Object.assign(planDock.style, {
          left: `${placed ? placed.x : Math.max(8, Math.min(Math.max(8, Math.round((window.innerWidth ?? globalThis.innerWidth) - pillW - 8)), Math.max(minX, Math.min(maxX, centerLeft))))}px`,
          bottom,
          transform: "none",
          gap: "",
        });
        setAvoid(placed?.side || "");
      } else {
        const clampedCenter = Math.max(8, Math.min(Math.max(8, Math.round((window.innerWidth ?? globalThis.innerWidth) - pillW - 8)), centerLeft));
        Object.assign(
          planDock.style,
          clampedCenter === centerLeft
            ? { left: `${Math.round(center)}px`, bottom, transform: "translateX(-50%)", gap: "" }
            : { left: `${clampedCenter}px`, bottom, transform: "none", gap: "" },
        );
        setAvoid("");
      }
      planHandle.dataset.docked = "floating";
      if (runtimePill) runtimePill.dataset.docked = "floating";
    }
    (planHandle.style as CSSStyleDeclaration & { WebkitAppRegion?: string }).WebkitAppRegion = "no-drag";
    if (runtimePill) (runtimePill.style as CSSStyleDeclaration & { WebkitAppRegion?: string }).WebkitAppRegion = "no-drag";
    return true;
  }

  function positionPlanPopover(): void {
    const { liveBoard, planHandle } = rt;
    if (!liveBoard || !planHandle || rt.disposed) return;
    liveBoard.hidden = false;
    const width = Math.min(360, Math.max(240, (window.innerWidth ?? globalThis.innerWidth) - 24));
    liveBoard.style.width = `${width}px`;
    const anchor = planHandle.getBoundingClientRect();
    const left = Math.round(Math.max(8, Math.min((window.innerWidth ?? globalThis.innerWidth) - width - 8, anchor.left + anchor.width / 2 - width / 2)));
    const spaceAbove = Math.max(0, anchor.top - 16);
    const spaceBelow = Math.max(0, (window.innerHeight ?? globalThis.innerHeight) - anchor.bottom - 16);
    const flipDown = spaceAbove < 150 && spaceBelow > spaceAbove;
    const maxHeight = Math.max(100, Math.min(380, flipDown ? spaceBelow : spaceAbove));
    liveBoard.style.maxHeight = `${maxHeight}px`;
    const actualHeight = Math.min(maxHeight, Math.max(64, liveBoard.getBoundingClientRect?.().height || liveBoard.scrollHeight || 220));
    const top = flipDown ? Math.round(anchor.bottom + 8) : Math.max(8, Math.round(anchor.top - actualHeight - 8));
    liveBoard.dataset.placement = flipDown ? "bottom" : "top";
    Object.assign(liveBoard.style, { left: `${left}px`, width: `${width}px`, top: `${top}px`, maxHeight: `${maxHeight}px` });
  }

  function hasValidTaskRuntime(rtState: TaskRuntimeState | null = rt.taskRuntime): boolean {
    return Boolean(
      rtState &&
        (rtState.isRunning === true ||
          (Number.isFinite(rtState.elapsedMs) && (rtState.elapsedMs as number) >= 0) ||
          (Number.isFinite(rtState.startedAtMs) && Number.isFinite(rtState.completedAtMs) && (rtState.completedAtMs as number) >= (rtState.startedAtMs as number))),
    );
  }

  function taskRuntimeElapsedMs(rtState: TaskRuntimeState | null = rt.taskRuntime): number | null {
    if (!rtState) return null;
    if (rtState.isRunning) {
      return Number.isFinite(rtState.startedAtMs)
        ? Math.max(0, Date.now() - (rtState.startedAtMs as number))
        : Number.isFinite(rtState.elapsedMs)
          ? Math.max(0, rtState.elapsedMs as number)
          : 0;
    }
    if (Number.isFinite(rtState.elapsedMs) && (rtState.elapsedMs as number) >= 0) return rtState.elapsedMs as number;
    return Number.isFinite(rtState.startedAtMs) && Number.isFinite(rtState.completedAtMs)
      ? Math.max(0, (rtState.completedAtMs as number) - (rtState.startedAtMs as number))
      : null;
  }

  function stopRuntimeTimer(): void {
    if (rt.runtimeTimer != null) {
      if (typeof clearInterval === "function") clearInterval(rt.runtimeTimer);
      rt.runtimeTimer = null;
    }
  }

  function syncRuntimeTimer(visible: boolean): void {
    if (!rt.disposed && visible && rt.taskRuntime?.isRunning && Number.isFinite(rt.taskRuntime.startedAtMs) && typeof setInterval === "function") {
      if (rt.runtimeTimer == null) {
        rt.runtimeTimer = setInterval(() => {
          if (rt.disposed || !rt.runtimePill || rt.runtimePill.hidden || !rt.taskRuntime?.isRunning || !Number.isFinite(rt.taskRuntime.startedAtMs)) {
            stopRuntimeTimer();
            return;
          }
          renderRuntimePill(false);
        }, 1000);
      }
    } else {
      stopRuntimeTimer();
    }
  }

  function clearTaskRuntime(reposition = false): void {
    rt.taskRuntime = null;
    rt.runtimePillSig = "";
    stopRuntimeTimer();
    if (rt.runtimePill) {
      rt.runtimePill.hidden = true;
      rt.runtimePill.classList.remove("is-running");
      rt.runtimePill.innerHTML = "";
      rt.runtimePill.title = "";
      rt.runtimePill.removeAttribute?.("aria-label");
    }
    if (reposition && !rt.disposed) deps.positionConversationTools();
  }

  function renderRuntimePill(reposition = true): void {
    const runtimePill = rt.runtimePill;
    if (!runtimePill || rt.disposed) return;
    if (!hasValidTaskRuntime(rt.taskRuntime) || !rt.taskRuntime) {
      clearTaskRuntime(reposition);
      return;
    }
    const isRunning = rt.taskRuntime.isRunning === true;
    const sub = rt.taskRuntime.activeSubagentCount || 0;
    const text = formatRuntimeMs(taskRuntimeElapsedMs(rt.taskRuntime));
    const tip = isRunning
      ? sub > 0
        ? tr(`运行时长 · ${sub} 个子代理运行中`, `Runtime · ${sub} ${sub === 1 ? "subagent" : "subagents"} running`)
        : tr("运行时长 · 运行中", "Runtime · Running")
      : tr("运行时长 · 已完成", "Runtime · Completed");
    const sig = `${isRunning ? 1 : 0}\0${text}\0${tip}`;
    if (sig !== rt.runtimePillSig) {
      rt.runtimePillSig = sig;
      runtimePill.classList.toggle("is-running", isRunning);
      const textEl = runtimePill.querySelector?.(".hub-runtime-text");
      if (textEl) {
        textEl.textContent = text;
      } else {
        runtimePill.innerHTML = `<span class="hub-runtime-dot" aria-hidden="true"></span><span class="hub-runtime-text">${esc(text)}</span>`;
      }
      runtimePill.title = tip;
      runtimePill.setAttribute("aria-label", `${tip} (${text})`);
    }
    if (reposition) deps.positionConversationTools();
  }

  function onTaskRuntimeEvent(e: unknown): void {
    if (rt.disposed) return;
    const raw = e && typeof e === "object" && "detail" in e ? (e as { detail?: unknown }).detail : e;
    if (!raw || typeof raw !== "object") return;
    const d = raw as Record<string, unknown>;
    if (d.instanceId && window.__t3HudActiveInstanceId && d.instanceId !== window.__t3HudActiveInstanceId) return;
    const evEnv = typeof d.environmentId === "string" ? d.environmentId.trim().toLowerCase() : "";
    const curEnv = String(deps.activePlanRouteIdentity().environmentId || "").trim().toLowerCase();
    if (evEnv && curEnv && evEnv !== curEnv) return;
    const curTid = rt.currentThreadId();
    const evTid = typeof d.threadId === "string" && d.threadId.trim() ? d.threadId.trim() : "";
    if (d.routeReset === true || d.nonThreadRoute === "new" || curTid === "__NEW__" || curTid === "__ROUTE_invalid__") {
      clearTaskRuntime(true);
      return;
    }
    if (evTid && curTid && evTid !== curTid) return;
    if (d.ok === false) {
      if (hasValidTaskRuntime(rt.taskRuntime)) return;
      clearTaskRuntime(true);
      return;
    }
    if (!d.taskRuntime || typeof d.taskRuntime !== "object") {
      clearTaskRuntime(true);
      return;
    }
    const trObj = d.taskRuntime as Record<string, unknown>;
    const numOrNull = (v: unknown): number | null => (v !== null && v !== "" && v !== undefined && Number.isFinite(Number(v)) ? Number(v) : null);
    const next: TaskRuntimeState = {
      isRunning: trObj.isRunning === true,
      mainRunning: trObj.mainRunning === true,
      activeSubagentCount: Math.max(0, Math.floor(Number(trObj.activeSubagentCount) || 0)),
      startedAtMs: numOrNull(trObj.startedAtMs),
      completedAtMs: numOrNull(trObj.completedAtMs),
      elapsedMs: numOrNull(trObj.elapsedMs),
    };
    if (next.elapsedMs != null && next.elapsedMs < 0) next.elapsedMs = null;
    if (!hasValidTaskRuntime(next)) {
      clearTaskRuntime(true);
      return;
    }
    rt.taskRuntime = next;
    renderRuntimePill(true);
  }

  return {
    composerFor,
    visibleComposer,
    composerSurface,
    findConversationTitleAnchor,
    placeTitleControls,
    findNativeComposerPillRow,
    placePlanHandle,
    positionPlanPopover,
    hasValidTaskRuntime,
    stopRuntimeTimer,
    syncRuntimeTimer,
    clearTaskRuntime,
    renderRuntimePill,
    onTaskRuntimeEvent,
  };
}
