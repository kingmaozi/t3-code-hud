import {
  __set_spacedComposerStack,
  branchBtnText,
  contextControl,
  customDrawerPos,
  drawer,
  drawerOpen,
  gitBtn,
  headerTools,
  popover,
  quotaRings,
  root,
  spacedComposerStack,
  topbar,
} from "./dom-shell";
import { __fwd } from "./forward";
import { t } from "./i18n-format";
import { getRouteHint } from "./router-hint";
import type { HudBoxLayout, HudRectLike } from "./types";

export let lastLayoutState: { hidden: boolean | null; top: string; left: string; right: string } = {
  hidden: null,
  top: "",
  left: "",
  right: "",
};
export let observedHeader: Element | null = null;
export let observedChatCol: Element | null = null;
export let observedComposer: Element | null = null;
export let observedSubComposer: Element | null = null;

export function __set_observedSubComposer(v: Element | null): void {
  observedSubComposer = v;
}

export const layoutResizeObserver =
  typeof ResizeObserver === "function"
    ? new ResizeObserver(() => {
        __fwd.scheduleLayoutSync();
      })
    : null;

export function ensureLayoutObservers(
  header: Element | null,
  chatCol: Element | null,
  composer: Element | null,
  subComposer: Element | null = null,
): void {
  if (!layoutResizeObserver) return;
  if (
    header !== observedHeader ||
    chatCol !== observedChatCol ||
    composer !== observedComposer ||
    subComposer !== observedSubComposer
  ) {
    layoutResizeObserver.disconnect();
    observedHeader = header || null;
    observedChatCol = chatCol || null;
    observedComposer = composer || null;
    observedSubComposer = subComposer || null;
    if (observedHeader) layoutResizeObserver.observe(observedHeader);
    if (observedChatCol) layoutResizeObserver.observe(observedChatCol);
    if (observedComposer) layoutResizeObserver.observe(observedComposer);
    if (observedSubComposer) layoutResizeObserver.observe(observedSubComposer);
  }
}

export function setComposerTopSpacing(stackEl: HTMLElement | null): void {
  if (spacedComposerStack && spacedComposerStack !== stackEl) {
    spacedComposerStack.classList.remove("t3-hud-composer-spaced");
    spacedComposerStack.style.removeProperty("--t3-hud-composer-space");
    __set_spacedComposerStack(null);
  }
  if (stackEl && !stackEl.classList.contains("t3-hud-composer-spaced")) {
    stackEl.classList.add("t3-hud-composer-spaced");
  }
  if (stackEl) {
    const spacing = `${(topbar.offsetHeight || 26) + 2}px`;
    if (stackEl.style.getPropertyValue("--t3-hud-composer-space") !== spacing) {
      stackEl.style.setProperty("--t3-hud-composer-space", spacing);
    }
  }
  __set_spacedComposerStack(stackEl || null);
}

let composerShell: Element | null = null;
let composerSurface: Element | null = null;
let composerSurfaceEditor: Element | null = null;
let composerSurfaceShell: Element | null = null;

export function findComposerShell(): Element | null {
  if (!composerShell?.isConnected || composerShell.closest?.("[data-side-chat-pane]")) {
    const candidate = document.querySelector('[data-slot="composer-shell"]');
    composerShell = candidate?.closest?.("[data-side-chat-pane]")
      ? Array.from(document.querySelectorAll('[data-slot="composer-shell"]')).find(el => !el.closest("[data-side-chat-pane]")) || null
      : candidate;
  }
  return composerShell;
}

export function findComposerSurface(shell: Element): Element {
  if (
    shell === composerSurfaceShell &&
    composerSurface?.isConnected &&
    shell.contains(composerSurface) &&
    composerSurfaceEditor?.isConnected &&
    composerSurface.contains(composerSurfaceEditor)
  ) {
    return composerSurface;
  }
  composerSurface = null;
  composerSurfaceEditor = null;
  composerSurfaceShell = null;
  const editor = shell.querySelector('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]');
  for (let node = editor?.parentElement; node && shell.contains(node); node = node.parentElement) {
    const css = getComputedStyle(node);
    const rect = node.getBoundingClientRect();
    const background = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
    const border = parseFloat(css.borderTopWidth) > 0 && css.borderTopStyle !== "none";
    if (parseFloat(css.borderRadius || css.borderTopLeftRadius) >= 6 && (background || border) && rect.width >= 180 && rect.height >= 28) {
      composerSurface = node;
      composerSurfaceEditor = editor;
      composerSurfaceShell = shell;
      return node;
    }
    if (node === shell) break;
  }
  return shell;
}

/*! @marker // Audit: NEVER cover Settings, Non-Chat Routes, or Modals/Dialogs */
export function isChatComposerVisibleAndUncovered(
  shell?: Element | null,
): { shell: Element; surface: Element; sRect: DOMRect } | null {
  try {
    const hint = getRouteHint();
    const check = (s: string): boolean =>
      s === "/settings" || s.startsWith("/settings/") || s === "/usage" || s.startsWith("/usage/") || s === "/pair" || s.startsWith("/pair/");
    if (check(hint)) return null;
    const path = window.location.pathname || "";
    if (check(path)) return null;
  } catch {
    // ignore
  }
  if (shell === undefined) shell = document.querySelector('[data-slot="composer-shell"]');
  if (!shell) return null;
  const surface = findComposerSurface(shell);
  let sRect: DOMRect | null = null;
  try {
    sRect = surface.getBoundingClientRect();
  } catch {
    // ignore
  }
  if (!sRect) return null;
  if (!(sRect.width >= 180 && sRect.height >= 28 && sRect.top > 40 && sRect.bottom <= window.innerHeight + 4)) {
    return null;
  }
  try {
    const dialogs = document.querySelectorAll(
      '[role="dialog"], [role="alertdialog"], [data-slot="dialog-popup"], [data-slot="sheet-popup"], [data-slot="drawer-popup"]',
    );
    for (const d of dialogs) {
      try {
        if (d.hasAttribute("data-closed")) continue;
        let invisible = false;
        for (let el: HTMLElement | null = d as HTMLElement; el; el = el.parentElement) {
          const css = getComputedStyle(el);
          if (
            el.hidden ||
            el.inert ||
            el.hasAttribute("inert") ||
            el.getAttribute("aria-hidden") === "true" ||
            css.display === "none" ||
            css.visibility === "hidden" ||
            Number(css.opacity) === 0
          ) {
            invisible = true;
            break;
          }
          if (el === document.body) break;
        }
        if (invisible) continue;
        const r = d.getBoundingClientRect();
        if (!(r.width > 100 && r.height > 80)) continue;
        const slot = d.getAttribute("data-slot") || "";
        const modal =
          d.getAttribute("aria-modal") === "true" ||
          d.getAttribute("role") === "alertdialog" ||
          ["dialog-popup", "sheet-popup"].includes(slot);
        const overlaps = r.left < sRect.right && r.right > sRect.left && r.top < sRect.bottom && r.bottom > sRect.top;
        if (modal || overlaps) return null;
      } catch {
        // ignore
      }
    }
  } catch {
    // ignore
  }
  try {
    const hit = document.elementFromPoint(sRect.left + sRect.width / 2, Math.max(4, sRect.top + 10));
    if (hit && !shell.contains(hit) && !root.contains(hit)) {
      if (hit !== popover && !popover.contains(hit) && hit !== topbar && !topbar.contains(hit)) {
        return null;
      }
    }
  } catch {
    // ignore
  }
  return { shell, surface, sRect };
}

export function syncUiVisibility(composer: Element | null): boolean {
  const vis = isChatComposerVisibleAndUncovered(composer);
  drawer.classList.toggle("occluded", !vis);
  drawer.setAttribute("aria-hidden", String(!vis || !drawerOpen));
  if (!vis) {
    if (lastLayoutState.hidden !== true) {
      topbar.classList.add("is-hidden");
      lastLayoutState.hidden = true;
    }
    if (popover.classList.contains("visible")) {
      popover.classList.remove("visible");
      window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: false } }));
    }
    headerTools.classList.add("is-hidden");
    contextControl.classList.add("is-hidden");
    if (typeof __fwd.resetSubagentPaneState === "function") __fwd.resetSubagentPaneState(true);
    try {
      const hint = getRouteHint();
      if ((hint === "/settings" || hint.startsWith("/settings/")) && drawerOpen) {
        __fwd.toggleDrawer(false);
      }
    } catch {
      // ignore
    }
    return false;
  }
  return true;
}

export function hudFreeIntervals(
  left: number,
  right: number,
  obstacles: Array<{ left: number; right: number } | null | undefined>,
): Array<{ left: number; right: number }> {
  let intervals = [{ left, right }];
  for (const item of obstacles || []) {
    if (!item || item.right <= item.left) continue;
    intervals = intervals.flatMap((gap) => {
      if (item.right <= gap.left || item.left >= gap.right) return [gap];
      return [
        { left: gap.left, right: Math.min(gap.right, item.left - 3) },
        { left: Math.max(gap.left, item.right + 3), right: gap.right },
      ].filter((part) => part.right > part.left);
    });
  }
  return intervals;
}

export function calculateHudLayout({
  header,
  title,
  headerObstacles,
  attach,
  model,
  footerObstacles,
  viewportWidth,
  headerFullWidth = 152,
  headerCompactWidth = 96,
  headerCompactGitWidth = headerCompactWidth,
  ringCount = 0,
}: {
  header: HudRectLike | null;
  title: HudRectLike | null;
  headerObstacles: HudRectLike[];
  attach: HudRectLike | null;
  model: HudRectLike | null;
  footerObstacles: HudRectLike[];
  viewportWidth: number;
  headerFullWidth?: number;
  headerCompactWidth?: number;
  headerCompactGitWidth?: number;
  ringCount?: number;
}): { header: HudBoxLayout | null; context: HudBoxLayout | null; stats: HudBoxLayout | null } {
  const result: { header: HudBoxLayout | null; context: HudBoxLayout | null; stats: HudBoxLayout | null } = {
    header: null,
    context: null,
    stats: null,
  };
  if (header && header.width >= 120) {
    const left = Math.max(header.left + 8, title ? title.right + 8 : header.left + 8);
    const gaps = hudFreeIntervals(left, Math.min(header.right - 8, viewportWidth - 8), headerObstacles);
    let bestPriority = -1;
    for (const gap of gaps) {
      const available = gap.right - gap.left;
      const gitFits = available >= headerCompactGitWidth;
      const ringsWithGit = !gitFits
        ? 0
        : available >= headerCompactWidth
          ? ringCount
          : Math.min(ringCount, Math.floor((available - headerCompactGitWidth) / 36));
      const quotaOnly = ringCount > 0 && ringsWithGit === 0 && available >= 32;
      if (!gitFits && !quotaOnly) continue;
      const compact = quotaOnly || available < headerFullWidth;
      const maxVisibleRings = quotaOnly ? 1 : ringsWithGit;
      const width = quotaOnly ? 32 : !compact ? headerFullWidth : headerCompactGitWidth + maxVisibleRings * 36;
      const priority = maxVisibleRings * 3 + (quotaOnly ? 0 : compact ? 1 : 2);
      if (priority > bestPriority || (priority === bestPriority && result.header && gap.right > result.header.left + result.header.width)) {
        bestPriority = priority;
        result.header = { left: gap.right - width, top: header.top + (header.height - 32) / 2, width, compact, quotaOnly, maxVisibleRings };
      }
    }
  }
  if (attach && model && model.left > attach.right && model.width > 0 && attach.width > 0) {
    const contextRight = model.left - 3;
    const contextLeft = contextRight - 22;
    const occupied = (footerObstacles || []).some((rect) => rect.right > contextLeft && rect.left < contextRight);
    if (!occupied && contextLeft > attach.right + 3) {
      result.context = { left: contextLeft, top: model.top + (model.height - 28) / 2, width: 22 };
      const gaps = hudFreeIntervals(attach.right + 5, contextLeft - 4, footerObstacles)
        .filter((gap) => gap.right - gap.left >= 42)
        .sort((a, b) => b.right - b.left - (a.right - a.left));
      if (gaps.length) {
        const gap = gaps[0]!;
        result.stats = { left: gap.left, top: model.top + (model.height - 27) / 2, width: gap.right - gap.left };
      }
    }
  }
  return result;
}

export function visibleHudRect(node: Element | null | undefined, includeAriaHiddenSpacer = false): HudRectLike | null {
  const el = node as HTMLElement | null | undefined;
  if (
    !el ||
    el.hidden ||
    el.closest?.("[hidden], [inert]") ||
    (includeAriaHiddenSpacer ? el.parentElement : el)?.closest?.('[aria-hidden="true"]')
  ) {
    return null;
  }
  const rect = el.getBoundingClientRect();
  if (!(rect.width > 0 && rect.height > 0)) return null;
  if (!includeAriaHiddenSpacer && typeof getComputedStyle === "function" && /^(hidden|collapse)$/.test(getComputedStyle(el).visibility)) {
    return null;
  }
  return rect;
}

export function measureHudTitleRect(title: Element | null | undefined): HudRectLike | null {
  const rect = visibleHudRect(title);
  if (!rect || !title || title.closest?.('button, [role="button"]') || title.tagName === "INPUT") return rect;
  const textRects: DOMRect[] = [];
  try {
    const range = document.createRange();
    const walker = document.createTreeWalker(title, 4);
    for (let text = walker.nextNode() as Text | null; text; text = walker.nextNode() as Text | null) {
      if (!text.data.trim() || text.parentElement?.closest('[hidden], [aria-hidden="true"]')) continue;
      range.selectNodeContents(text);
      textRects.push(...Array.from(range.getClientRects()));
    }
  } catch {
    // ignore
  }
  let content: HudRectLike[] = textRects.filter((part) => part.width > 0 && part.height > 0);
  if (!content.length) {
    content = [...(title.querySelectorAll?.("span, b, em, i, strong") || [])]
      .map((node) => visibleHudRect(node))
      .filter((r): r is HudRectLike => Boolean(r));
  }
  if (!content.length) return rect;
  const left = Math.max(rect.left, Math.min(...content.map((part) => part.left)));
  const right = Math.min(rect.right, Math.max(...content.map((part) => part.right)));
  return right > left ? { top: rect.top, bottom: rect.bottom, height: rect.height, left, right, width: right - left } : rect;
}

export function placeHudElement(element: HTMLElement, layout: HudBoxLayout | null): void {
  element.classList.toggle("is-hidden", !layout);
  if (!layout) return;
  element.style.left = `${Math.round(layout.left)}px`;
  element.style.top = `${Math.round(layout.top)}px`;
  element.style.right = "auto";
}

export function measureHudHeaderWidths(): {
  headerFullWidth: number;
  headerCompactWidth: number;
  headerCompactGitWidth: number;
  ringCount: number;
} {
  const clone = gitBtn.cloneNode(true) as HTMLButtonElement;
  clone.style.position = "fixed";
  clone.style.left = "-10000px";
  clone.style.visibility = "hidden";
  clone.style.pointerEvents = "none";
  clone.setAttribute("aria-hidden", "true");
  clone.tabIndex = -1;
  root.appendChild(clone);
  const full = clone.getBoundingClientRect().width;
  const label = clone.querySelector("#t3-hud-branch") as HTMLElement | null;
  if (label) label.style.display = "none";
  const compact = clone.getBoundingClientRect().width;
  clone.remove();
  const count = quotaRings.children.length;
  const ringSpace = count * 36;
  return {
    headerFullWidth: full > 0 ? Math.ceil(full + ringSpace) + 2 : Infinity,
    headerCompactWidth: compact > 0 ? Math.ceil(compact + ringSpace) + 2 : Infinity,
    headerCompactGitWidth: compact > 0 ? Math.ceil(compact) + 2 : Infinity,
    ringCount: count,
  };
}

export function findHudLayoutAnchors(
  header: Element | null | undefined,
  composer: Element | null | undefined,
  footer: Element | null | undefined,
): { title: Element | null | undefined; attach: Element | null | undefined } {
  const title =
    header?.querySelector('input[aria-label="Thread title"]') ||
    header?.querySelector("input.min-w-0.flex-1") ||
    header?.querySelector("[data-thread-title-chevron]")?.closest('button[aria-haspopup="menu"]') ||
    header?.querySelector('[aria-label^="Thread actions for"], h1, h2');
  const attach =
    (footer || composer)?.querySelector("svg.lucide-paperclip")?.closest("button") ||
    composer?.querySelector('button[aria-label="Attach files"]');
  return { title, attach };
}

export function collectHudLayoutObstacles(
  container: Element | null | undefined,
  selector: string,
  row: HudRectLike | null | undefined,
  excluded: Array<Element | null | undefined>,
  spacerSelector?: string,
): HudRectLike[] {
  if (!row) return [];
  return [...(container?.querySelectorAll(selector) || [])]
    .filter((node) => !excluded.some((anchor) => anchor && (node.contains(anchor) || anchor.contains(node))))
    .map((node) => visibleHudRect(node, Boolean(spacerSelector && node.matches(spacerSelector))))
    .filter((rect): rect is HudRectLike => Boolean(rect && rect.top < row.bottom && rect.bottom > row.top));
}

export function fitHudStatsBar(element: HTMLElement, layout: HudBoxLayout | null): HudBoxLayout | null {
  if (!layout) return null;
  const available = layout.left + layout.width - Math.round(layout.left);
  const metrics = ["cache", "tokens", "cost"]
    .map((key) => element.querySelector(`[data-hud-metric="${key}"]`))
    .filter((m): m is Element => Boolean(m));
  const hide = (metric: Element, hidden: boolean): void => {
    metric.classList.toggle("is-overflow-hidden", hidden);
    metric.previousElementSibling?.classList.toggle("is-overflow-hidden", hidden);
  };
  element.classList.remove("is-hidden", "is-tight", "is-mini");
  for (const metric of metrics) hide(metric, false);
  const fits = (): boolean => element.getBoundingClientRect().width <= available;
  if (fits()) return layout;
  element.classList.add("is-tight");
  if (fits()) return layout;
  element.classList.add("is-mini");
  if (fits()) return layout;
  for (const metric of metrics) {
    hide(metric, true);
    if (fits()) return layout;
  }
  return null;
}

export function fitHudQuotaRings(rings: Element, maxVisibleRings: number): void {
  const ordered = [...rings.children];
  const active = ordered
    .filter((button) => button.hasAttribute("data-hud-quota-active"))
    .sort((a, b) => Number(b.hasAttribute("data-hud-quota-primary")) - Number(a.hasAttribute("data-hud-quota-primary")));
  const visible = new Set([...active, ...ordered.filter((button) => !active.includes(button))].slice(0, maxVisibleRings));
  for (const button of ordered) button.classList.toggle("is-overflow-hidden", !visible.has(button));
}

export function updateLayoutPosition(): void {
  if (document.hidden) return;
  const graphLabel = t(window.innerWidth < 640 ? "graph" : "gitGraph");
  if (branchBtnText.textContent !== graphLabel) branchBtnText.textContent = graphLabel;
  if (customDrawerPos) {
    const rect = drawer.getBoundingClientRect();
    customDrawerPos.left = Math.max(8, Math.min(window.innerWidth - rect.width - 8, customDrawerPos.left));
    customDrawerPos.top = Math.max(8, Math.min(window.innerHeight - rect.height - 8, customDrawerPos.top));
    drawer.style.left = `${customDrawerPos.left}px`;
    drawer.style.top = `${customDrawerPos.top}px`;
  }
  const header = document.querySelector("header[data-chat-header]");
  const chatCol = document.querySelector("[data-chat-column]");
  const composer = findComposerShell();

  if (!syncUiVisibility(composer)) {
    ensureLayoutObservers(header, chatCol, composer, null);
    return;
  }

  const subShell = __fwd.syncSubagentPane(composer, chatCol);
  ensureLayoutObservers(header, chatCol, composer, subShell);

  setComposerTopSpacing(null);
  const model = composer?.querySelector("[data-chat-provider-model-picker]");
  const footer = composer?.querySelector('[data-chat-composer-footer="true"]');
  const { title, attach } = findHudLayoutAnchors(header, composer, footer);
  const hRect = visibleHudRect(header);
  const titleRect = measureHudTitleRect(title);
  const modelRect = visibleHudRect(model);
  const attachRect = visibleHudRect(attach);
  const headerSpacer = ':scope > span[aria-hidden="true"]';
  const headerObstacles = collectHudLayoutObstacles(header, `button, [role="button"], ${headerSpacer}`, hRect, [title], 'span[aria-hidden="true"]');
  const footerObstacles = collectHudLayoutObstacles(
    footer,
    'button, [role="button"], [data-resting-block], [data-resting-controls-separator], [data-resting-controls-overflow]',
    modelRect,
    [attach, model],
  );
  const layout = calculateHudLayout({
    header: hRect,
    title: titleRect,
    headerObstacles,
    attach: attachRect,
    model: modelRect,
    footerObstacles,
    viewportWidth: window.innerWidth,
    ...measureHudHeaderWidths(),
  });
  headerTools.classList.toggle("is-compact", !!layout.header?.compact);
  headerTools.classList.toggle("is-quota-only", !!layout.header?.quotaOnly);
  const visibleRings = layout.header?.maxVisibleRings || 0;
  headerTools.classList.toggle("has-no-rings", visibleRings === 0);
  fitHudQuotaRings(quotaRings, visibleRings);
  const statsLayout = fitHudStatsBar(topbar, layout.stats);
  placeHudElement(headerTools, layout.header);
  placeHudElement(contextControl, layout.context);
  placeHudElement(topbar, statsLayout);
  lastLayoutState.hidden = !statsLayout;
}
