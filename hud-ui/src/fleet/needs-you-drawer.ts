// Right-docked 4-row boss decision drawer & title-slot Needs You badge.
// Desktop-only; zero role="tab"; strict HTML escaping; independent #t3-fleet-style.

import {
  isFleetScopeRemote,
  priorityToAlertLevel,
  type FleetCardAction,
  type FleetCardKind,
  type FleetScope,
  type FleetSnapshot,
  type NeedsYouCard,
} from "./fleet-types";

export const FLEET_STYLE_ID = "t3-fleet-style";

const FLEET_CSS = [
  `.t3-fleet-needs-btn{display:inline-flex;align-items:center;gap:5px;height:27px;padding:0 10px;border:1px solid var(--hub-border,#e4e4e7);border-radius:999px;background:var(--hub-bg,#fff);color:var(--hub-ink,#17171a);font:600 11.5px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif;font-variant-numeric:tabular-nums;white-space:nowrap;cursor:pointer;pointer-events:auto;-webkit-app-region:no-drag;transition:background-color .14s,border-color .14s,color .14s}`,
  `.t3-fleet-needs-btn:hover,.t3-fleet-needs-btn:focus-visible{border-color:var(--hub-border-hover,#cfcfd4);background:var(--hub-bg-subtle,#f7f7f8)}.t3-fleet-needs-btn:focus-visible{outline:1.5px solid var(--hub-ink,#17171a);outline-offset:2px}`,
  `.t3-fleet-needs-btn.is-calm{color:var(--hub-secondary,#52525b)}.t3-fleet-needs-btn.is-alert{border-color:#d97706;background:rgba(217,119,6,.12);color:#92400e}.t3-fleet-needs-btn.is-p0{border-color:#dc2626;background:rgba(220,38,38,.12);color:#991b1b}.t3-fleet-needs-btn.is-paused{border-style:dashed;border-color:#b45309}.t3-fleet-needs-btn[hidden]{display:none!important}`,
  `.t3-fleet-drawer{position:fixed;top:48px;right:16px;bottom:16px;width:400px;max-height:calc(100vh - 64px);z-index:9994;display:flex;flex-direction:column;border:1px solid var(--hub-border,#e4e4e7);border-radius:14px;background:var(--hub-bg,#fff);color:var(--hub-ink,#17171a);box-shadow:0 22px 54px rgba(15,23,42,.16),0 2px 10px rgba(15,23,42,.08);font:12px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif;pointer-events:auto;-webkit-app-region:no-drag;overflow:hidden}`,
  `.t3-fleet-drawer *{box-sizing:border-box}.t3-fleet-drawer[hidden]{display:none!important}.t3-fleet-drawer.is-dark{background:var(--hub-bg,#18181b);color:var(--hub-ink,#fafafa);border-color:var(--hub-border,#2e2e33);box-shadow:0 24px 60px rgba(0,0,0,.55),0 2px 10px rgba(0,0,0,.4)}`,
  `.t3-fleet-head{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:12px 14px;border-bottom:1px solid var(--hub-border,#e4e4e7);flex:none}.t3-fleet-title-group{display:flex;align-items:center;gap:6px;min-width:0}.t3-fleet-title{margin:0;font-size:13.5px;font-weight:700;letter-spacing:-.01em}`,
  `.t3-fleet-count{display:inline-flex;align-items:center;justify-content:center;min-width:20px;height:18px;padding:0 6px;border-radius:999px;background:rgba(127,127,127,.14);font-size:11px;font-weight:700;font-variant-numeric:tabular-nums}.t3-fleet-count.is-alert{background:#dc2626;color:#fff}.t3-fleet-head-actions{display:flex;align-items:center;gap:6px;flex:none}`,
  `.t3-fleet-btn{display:inline-flex;align-items:center;justify-content:center;height:26px;padding:0 9px;border:1px solid var(--hub-border,#e4e4e7);border-radius:8px;background:transparent;color:var(--hub-ink,#17171a);font:600 11px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif;white-space:nowrap;cursor:pointer;transition:background-color .12s,border-color .12s,opacity .12s}`,
  `.t3-fleet-btn:hover:not(:disabled){background:rgba(127,127,127,.1)}.t3-fleet-btn:focus-visible{outline:1.5px solid var(--hub-ink,#17171a);outline-offset:1px}.t3-fleet-btn:disabled{opacity:.42;cursor:not-allowed}`,
  `.t3-fleet-btn.is-danger{border-color:rgba(220,38,38,.45);color:#b91c1c;background:rgba(220,38,38,.08)}.t3-fleet-btn.is-paused{border-color:rgba(217,119,6,.55);color:#92400e;background:rgba(217,119,6,.16)}.t3-fleet-btn.is-toggle-on{border-color:rgba(37,99,235,.4);color:#1d4ed8;background:rgba(37,99,235,.09)}.t3-fleet-btn.is-close{width:26px;padding:0;font-size:15px;font-weight:500}`,
  `.t3-fleet-banner{margin:8px 14px 0;padding:7px 10px;border-radius:9px;border:1px solid rgba(217,119,6,.35);background:rgba(217,119,6,.1);color:#92400e;font-size:11.5px;display:flex;align-items:center;justify-content:space-between;gap:8px;flex:none}.t3-fleet-banner.is-error{border-color:rgba(220,38,38,.4);background:rgba(220,38,38,.1);color:#991b1b}`,
  `.t3-fleet-stats{display:flex;align-items:center;gap:10px;padding:8px 14px;border-bottom:1px solid var(--hub-border,#e4e4e7);color:var(--hub-secondary,#52525b);font-size:11px;font-variant-numeric:tabular-nums;flex:none}`,
  `.t3-fleet-list{flex:1 1 auto;overflow-y:auto;padding:12px 14px;display:flex;flex-direction:column;gap:10px;min-height:0}.t3-fleet-empty{margin:24px 0;padding:18px 14px;border:1px dashed var(--hub-border,#e4e4e7);border-radius:12px;text-align:center;color:var(--hub-secondary,#52525b);font-size:12px}`,
  `.t3-fleet-card{border:1px solid var(--hub-border,#e4e4e7);border-left-width:3px;border-radius:12px;padding:10px 12px;background:var(--hub-bg-subtle,#fafafa);display:flex;flex-direction:column;gap:6px}.t3-fleet-card.is-p0{border-left-color:#dc2626}.t3-fleet-card.is-p1{border-left-color:#d97706}.t3-fleet-card.is-p2{border-left-color:#2563eb}`,
  `.t3-fleet-card-meta{display:flex;align-items:center;gap:6px;font-size:10.5px;color:var(--hub-secondary,#52525b);min-width:0}.t3-fleet-prio{padding:1px 6px;border-radius:999px;font-weight:700;font-variant-numeric:tabular-nums;background:rgba(127,127,127,.14);color:var(--hub-ink,#17171a)}`,
  `.t3-fleet-card.is-p0 .t3-fleet-prio{background:rgba(220,38,38,.14);color:#b91c1c}.t3-fleet-card.is-p1 .t3-fleet-prio{background:rgba(217,119,6,.16);color:#92400e}.t3-fleet-card.is-p2 .t3-fleet-prio{background:rgba(37,99,235,.14);color:#1d4ed8}`,
  `.t3-fleet-thread{margin-left:auto;max-width:120px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:10px}`,
  `.t3-fleet-row{display:grid;grid-template-columns:46px minmax(0,1fr);gap:8px;align-items:start;font-size:12px;line-height:1.45}.t3-fleet-label{font-weight:700;color:var(--hub-secondary,#52525b);font-size:11px;white-space:nowrap}.t3-fleet-val{overflow-wrap:anywhere;word-break:break-word;min-width:0}`,
  `.t3-fleet-opts-text{display:flex;flex-direction:column;gap:2px}.t3-fleet-opt-line{overflow-wrap:anywhere;word-break:break-word}.t3-fleet-actions{display:flex;flex-wrap:wrap;gap:5px;min-width:0}`,
  `.t3-fleet-opt-btn{display:inline-flex;align-items:center;justify-content:center;min-height:25px;padding:3px 9px;border:1px solid var(--hub-border,#d4d4d8);border-radius:7px;background:var(--hub-bg,#fff);color:var(--hub-ink,#17171a);font:600 11px/1.2 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif;cursor:pointer;white-space:nowrap}`,
  `.t3-fleet-opt-btn.is-rec{border-color:#2563eb;background:#2563eb;color:#fff}.t3-fleet-opt-btn.is-muted{color:var(--hub-secondary,#52525b);background:transparent}.t3-fleet-opt-btn:hover:not(:disabled){filter:brightness(.95)}.t3-fleet-opt-btn:disabled{opacity:.42;cursor:not-allowed}`,
  `.t3-fleet-recede{opacity:.42;transition:opacity .16s ease}.t3-fleet-recede:hover,.t3-fleet-recede:focus,.t3-fleet-recede:focus-within{opacity:1}`,
  `[data-t3-fleet-alert="p0"]{box-shadow:inset 3px 0 0 #dc2626}[data-t3-fleet-alert="p1"]{box-shadow:inset 3px 0 0 #d97706}[data-t3-fleet-alert="p2"]{box-shadow:inset 3px 0 0 #2563eb}`,
  `@media (prefers-color-scheme:dark){.t3-fleet-needs-btn{background:var(--hub-bg,#18181b);color:var(--hub-ink,#fafafa);border-color:var(--hub-border,#2e2e33)}.t3-fleet-needs-btn.is-alert{color:#fde68a;background:rgba(217,119,6,.22)}.t3-fleet-needs-btn.is-p0{color:#fecaca;background:rgba(220,38,38,.24)}.t3-fleet-drawer{background:var(--hub-bg,#18181b);color:var(--hub-ink,#fafafa);border-color:var(--hub-border,#2e2e33);box-shadow:0 24px 60px rgba(0,0,0,.55),0 2px 10px rgba(0,0,0,.4)}.t3-fleet-card{background:rgba(255,255,255,.04);border-color:var(--hub-border,#2e2e33)}.t3-fleet-btn.is-danger{color:#fca5a5;background:rgba(220,38,38,.2)}.t3-fleet-btn.is-paused{color:#fde68a;background:rgba(217,119,6,.24)}.t3-fleet-btn.is-toggle-on{color:#93c5fd;background:rgba(59,130,246,.22)}.t3-fleet-banner{color:#fde68a;background:rgba(217,119,6,.18)}.t3-fleet-banner.is-error{color:#fecaca;background:rgba(220,38,38,.2)}.t3-fleet-opt-btn{background:#27272a;color:#fafafa;border-color:#3f3f46}.t3-fleet-opt-btn.is-muted{background:transparent;color:#a1a1aa}}`,
].join("\n");

const styleRefCounts = new WeakMap<Document, number>();

export function escapeFleetHtml(value: unknown): string {
  return String(value ?? "").replace(/[&<>"']/g, (ch) => {
    switch (ch) {
      case "&": return "&amp;";
      case "<": return "&lt;";
      case ">": return "&gt;";
      case '"': return "&quot;";
      default: return "&#39;";
    }
  });
}

function retainFleetStyle(doc: Document): () => void {
  const count = styleRefCounts.get(doc) ?? 0;
  let styleEl = doc.getElementById(FLEET_STYLE_ID);
  if (!styleEl && doc.head && typeof doc.createElement === "function") {
    styleEl = doc.createElement("style");
    styleEl.id = FLEET_STYLE_ID;
    styleEl.textContent = FLEET_CSS;
    doc.head.appendChild(styleEl);
  }
  styleRefCounts.set(doc, count + 1);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const next = Math.max(0, (styleRefCounts.get(doc) ?? 1) - 1);
    styleRefCounts.set(doc, next);
    if (next === 0) {
      const el = doc.getElementById(FLEET_STYLE_ID);
      el?.remove();
    }
  };
}

function kindLabel(kind: FleetCardKind): string {
  switch (kind) {
    case "circuit_break": return "熔断暂停";
    case "defer_redline": return "红线待定";
    case "grill_mini": return "迷你拷问";
    case "boost_proposal": return "增强提案";
    case "pr_ready": return "PR 就绪";
  }
}

function shortThread(threadId: string): string {
  return threadId.length > 12 ? `${threadId.slice(0, 6)}…${threadId.slice(-4)}` : threadId;
}

export interface FleetDrawerRenderModel {
  readonly snapshot: FleetSnapshot | null;
  readonly scope: FleetScope | null;
  readonly recedeEnabled: boolean;
  readonly busyKeys: ReadonlySet<string>;
  readonly errorText: string;
  readonly dark: boolean;
}

export function renderFleetCardHtml(
  card: NeedsYouCard,
  opts: { readonly remoteReadonly: boolean; readonly busy: boolean },
): string {
  const level = priorityToAlertLevel(card.priority);
  const dis = opts.remoteReadonly || opts.busy ? " disabled" : "";
  const optionLines = card.line3Options.length
    ? card.line3Options
        .map((opt) => {
          const recTag = opt.recommended ? " [推荐]" : "";
          const trade = opt.tradeoff ? ` — ${opt.tradeoff}` : "";
          return `<div class="t3-fleet-opt-line">${escapeFleetHtml(`${opt.label}${recTag}${trade}`)}</div>`;
        })
        .join("")
    : `<div class="t3-fleet-opt-line">${escapeFleetHtml("暂无预设选项，可延后或忽略。")}</div>`;
  const optionButtons = card.line3Options
    .map((opt) => {
      const cls = opt.recommended ? "t3-fleet-opt-btn is-rec" : "t3-fleet-opt-btn";
      return `<button type="button" class="${cls}" data-fleet-action="resolve" data-card-id="${escapeFleetHtml(card.cardId)}" data-option-id="${escapeFleetHtml(opt.id)}"${dis}>${escapeFleetHtml(opt.label)}</button>`;
    })
    .join("");
  const secondaryActions: readonly [FleetCardAction, string][] = [
    ["defer_digest", "延后"],
    ["less_noise", "以后这类你自定"],
    ["dismiss", "忽略"],
  ];
  const secondaryHtml = secondaryActions
    .map(
      ([action, label]) =>
        `<button type="button" class="t3-fleet-opt-btn is-muted" data-fleet-action="${action}" data-card-id="${escapeFleetHtml(card.cardId)}"${dis}>${escapeFleetHtml(label)}</button>`,
    )
    .join("");

  return (
    `<article class="t3-fleet-card is-${level}" data-fleet-card-id="${escapeFleetHtml(card.cardId)}">` +
    `<div class="t3-fleet-card-meta">` +
    `<span class="t3-fleet-prio">P${card.priority}</span>` +
    `<span>${escapeFleetHtml(kindLabel(card.cardKind))}</span>` +
    `<span class="t3-fleet-thread">${escapeFleetHtml(shortThread(card.threadId))}</span>` +
    `</div>` +
    `<div class="t3-fleet-row"><span class="t3-fleet-label">①态</span><span class="t3-fleet-val">${escapeFleetHtml(card.line1State)}</span></div>` +
    `<div class="t3-fleet-row"><span class="t3-fleet-label">②卡</span><span class="t3-fleet-val">${escapeFleetHtml(card.line2Blocker)}</span></div>` +
    `<div class="t3-fleet-row"><span class="t3-fleet-label">③选</span><div class="t3-fleet-val t3-fleet-opts-text">${optionLines}</div></div>` +
    `<div class="t3-fleet-row"><span class="t3-fleet-label">④拍板</span><div class="t3-fleet-val t3-fleet-actions">${optionButtons}${secondaryHtml}</div></div>` +
    `</article>`
  );
}

export function renderFleetDrawerHtml(model: FleetDrawerRenderModel): string {
  const { snapshot, scope, recedeEnabled, busyKeys, errorText } = model;
  const scopeMissing = !scope;
  const remoteReadonly = isFleetScopeRemote(scope);
  const writeDisabled = scopeMissing || remoteReadonly;
  const paused = snapshot?.globalPaused === true;
  const openCards = (snapshot?.cards ?? [])
    .filter((c) => c.status === "open")
    .slice()
    .sort((a, b) => a.priority - b.priority || b.updatedAtMs - a.updatedAtMs);
  const count = Math.min(snapshot?.needsYouCount ?? openCards.length, 99);
  const pauseBusy = busyKeys.has("setMode:global");
  const pauseDisabled = writeDisabled || pauseBusy ? " disabled" : "";
  const pauseLabel = paused ? "Resume Autopilot" : "Pause All Autopilot";
  const pauseCls = paused ? "t3-fleet-btn is-paused" : "t3-fleet-btn is-danger";
  const recedeLabel = recedeEnabled ? "退暗: 开" : "退暗: 关";
  const recedeCls = recedeEnabled ? "t3-fleet-btn is-toggle-on" : "t3-fleet-btn";
  const stats = snapshot?.stats;

  const banners: string[] = [];
  if (remoteReadonly) {
    banners.push(`<div class="t3-fleet-banner" role="status">${escapeFleetHtml("远端只读：仅查看队列，所有写操作已禁用")}</div>`);
  } else if (scopeMissing) {
    banners.push(`<div class="t3-fleet-banner" role="status">${escapeFleetHtml("未绑定作用域：等待当前会话身份同步，写操作暂不可用")}</div>`);
  } else if (paused) {
    banners.push(`<div class="t3-fleet-banner" role="status">${escapeFleetHtml("已全局急停：所有后台托管已暂停")}</div>`);
  }
  if (errorText) {
    banners.push(
      `<div class="t3-fleet-banner is-error" role="alert"><span>${escapeFleetHtml(errorText)}</span>` +
      `<button type="button" class="t3-fleet-btn" data-fleet-action="dismiss-error">关闭提示</button></div>`,
    );
  }

  const statsHtml = stats
    ? `<div class="t3-fleet-stats">` +
      `<span>总 ${stats.total}</span><span>安静 ${stats.quiet}</span><span>巡航 ${stats.cruising}</span>` +
      `<span>待拍板 ${stats.needsYou}</span><span>限额 ${stats.heldQuota}</span><span>熔断 ${stats.pausedCircuit}</span>` +
      `</div>`
    : "";

  const listHtml = openCards.length
    ? openCards
        .map((card) =>
          renderFleetCardHtml(card, {
            remoteReadonly: writeDisabled,
            busy: busyKeys.has(`resolve:${card.cardId}`),
          }),
        )
        .join("")
    : `<div class="t3-fleet-empty">${escapeFleetHtml("一切平稳，暂无需要你拍板的事项。")}</div>`;

  return (
    `<header class="t3-fleet-head">` +
    `<div class="t3-fleet-title-group">` +
    `<h3 class="t3-fleet-title">Needs You</h3>` +
    `<span class="t3-fleet-count${count > 0 ? " is-alert" : ""}">${count}</span>` +
    `</div>` +
    `<div class="t3-fleet-head-actions">` +
    `<button type="button" class="${pauseCls}" data-fleet-action="pause-all" aria-pressed="${paused ? "true" : "false"}"${pauseDisabled}>${escapeFleetHtml(pauseLabel)}</button>` +
    `<button type="button" class="${recedeCls}" data-fleet-action="toggle-recede" aria-pressed="${recedeEnabled ? "true" : "false"}">${escapeFleetHtml(recedeLabel)}</button>` +
    `<button type="button" class="t3-fleet-btn is-close" data-fleet-action="close" aria-label="关闭 Needs You 抽屉">×</button>` +
    `</div>` +
    `</header>` +
    banners.join("") +
    statsHtml +
    `<div class="t3-fleet-list">${listHtml}</div>`
  );
}

export interface NeedsYouDrawerDeps {
  readonly doc: Document | null;
  readonly getTitleSlot: () => HTMLElement | null;
  readonly isDark: () => boolean;
  readonly onResolveCard: (cardId: string, action: FleetCardAction, optionId?: string) => void;
  readonly onToggleGlobalPause: (nextPaused: boolean) => void;
  readonly onToggleRecede: () => void;
  readonly onDismissError: () => void;
  readonly onOpenChange?: (open: boolean) => void;
}

export interface NeedsYouDrawerController {
  mount(): void;
  unmount(): void;
  update(state: Omit<FleetDrawerRenderModel, "dark">): void;
  isOpen(): boolean;
  setOpen(next: boolean): void;
  dispose(): void;
}

export function createNeedsYouDrawer(deps: NeedsYouDrawerDeps): NeedsYouDrawerController {
  const { doc } = deps;
  let badgeBtn: HTMLButtonElement | null = null;
  let drawerEl: HTMLElement | null = null;
  let releaseStyle: (() => void) | null = null;
  let mounted = false;
  let open = false;
  let lastState: Omit<FleetDrawerRenderModel, "dark"> = {
    snapshot: null,
    scope: null,
    recedeEnabled: true,
    busyKeys: new Set(),
    errorText: "",
  };

  const syncBadge = (): void => {
    if (!badgeBtn) return;
    const snap = lastState.snapshot;
    const openCards = (snap?.cards ?? []).filter((c) => c.status === "open");
    const count = Math.min(snap?.needsYouCount ?? openCards.length, 99);
    const hasP0 = openCards.some((c) => c.priority === 0);
    const paused = snap?.globalPaused === true;
    badgeBtn.classList.toggle("is-calm", count === 0);
    badgeBtn.classList.toggle("is-alert", count > 0);
    badgeBtn.classList.toggle("is-p0", hasP0);
    badgeBtn.classList.toggle("is-paused", paused);
    badgeBtn.setAttribute("aria-expanded", open ? "true" : "false");
    badgeBtn.textContent = count > 0 ? `Needs You ${count}` : paused ? "● 已急停" : "●";
    badgeBtn.setAttribute(
      "aria-label",
      count > 0 ? `打开 Needs You 拍板抽屉（${count} 项待处理）` : "打开 Needs You 拍板抽屉（当前无待办）",
    );
  };

  const renderDrawer = (): void => {
    if (!drawerEl) return;
    const dark = deps.isDark();
    drawerEl.classList.toggle("is-dark", dark);
    drawerEl.hidden = !open;
    if (!open) return;
    drawerEl.innerHTML = renderFleetDrawerHtml({ ...lastState, dark });
  };

  const setOpen = (next: boolean): void => {
    if (open === next) return;
    open = next;
    syncBadge();
    renderDrawer();
    deps.onOpenChange?.(open);
  };

  const onBadgeClick = (event: Event): void => {
    event?.stopPropagation?.();
    setOpen(!open);
  };

  const onDrawerClick = (event: Event): void => {
    const rawTarget: unknown = Reflect.get(event, "target");
    const closestFn = rawTarget && typeof rawTarget === "object" ? Reflect.get(rawTarget, "closest") : undefined;
    const btn = typeof closestFn === "function" ? closestFn.call(rawTarget, "button") : null;
    if (!btn || typeof btn !== "object" || Reflect.get(btn, "disabled") === true) return;
    const getAttr = Reflect.get(btn, "getAttribute");
    if (typeof getAttr !== "function") return;
    const action = String(getAttr.call(btn, "data-fleet-action") || "");
    if (!action) return;
    event?.stopPropagation?.();
    if (action === "close") {
      setOpen(false);
    } else if (action === "pause-all") {
      if (lastState.scope && !isFleetScopeRemote(lastState.scope)) {
        deps.onToggleGlobalPause(!(lastState.snapshot?.globalPaused === true));
      }
    } else if (action === "toggle-recede") {
      deps.onToggleRecede();
    } else if (action === "dismiss-error") {
      deps.onDismissError();
    } else if (action === "resolve" || action === "defer_digest" || action === "dismiss" || action === "less_noise") {
      const cardId = String(getAttr.call(btn, "data-card-id") || "");
      const optionRaw = getAttr.call(btn, "data-option-id");
      const optionId = typeof optionRaw === "string" && optionRaw ? optionRaw : undefined;
      if (cardId) deps.onResolveCard(cardId, action, optionId);
    }
  };

  const onKeyDown = (event: Event): void => {
    const key = Reflect.get(event, "key");
    if (open && key === "Escape") {
      setOpen(false);
    }
  };

  const mount = (): void => {
    if (!doc || typeof doc.createElement !== "function") return;
    const slot = deps.getTitleSlot();
    if (!mounted) {
      releaseStyle = retainFleetStyle(doc);
      doc.addEventListener?.("keydown", onKeyDown);
      mounted = true;
    }
    if (slot && (!badgeBtn || badgeBtn.parentElement !== slot)) {
      if (!badgeBtn) {
        badgeBtn = doc.createElement("button");
        badgeBtn.className = "t3-fleet-needs-btn is-calm";
        badgeBtn.type = "button";
        badgeBtn.setAttribute("aria-controls", "t3-fleet-drawer");
        badgeBtn.addEventListener("click", onBadgeClick);
      }
      // Append strictly AFTER .t3-comp-title-btn so existing button[0] contracts stay intact.
      slot.appendChild(badgeBtn);
    }
    if (!drawerEl && doc.body) {
      drawerEl = doc.createElement("section");
      drawerEl.id = "t3-fleet-drawer";
      drawerEl.className = "t3-fleet-drawer";
      drawerEl.setAttribute("role", "region");
      drawerEl.setAttribute("aria-label", "Needs You 拍板抽屉");
      drawerEl.hidden = true;
      drawerEl.addEventListener("click", onDrawerClick);
      doc.body.appendChild(drawerEl);
    }
    syncBadge();
    renderDrawer();
  };

  const unmount = (): void => {
    open = false;
    if (badgeBtn) {
      badgeBtn.removeEventListener("click", onBadgeClick);
      badgeBtn.remove();
      badgeBtn = null;
    }
    if (drawerEl) {
      drawerEl.removeEventListener("click", onDrawerClick);
      drawerEl.remove();
      drawerEl = null;
    }
    if (mounted) {
      doc?.removeEventListener?.("keydown", onKeyDown);
      mounted = false;
    }
    releaseStyle?.();
    releaseStyle = null;
  };

  const update = (next: Omit<FleetDrawerRenderModel, "dark">): void => {
    lastState = next;
    syncBadge();
    renderDrawer();
  };

  return { mount, unmount, update, isOpen: () => open, setOpen, dispose: unmount };
}
