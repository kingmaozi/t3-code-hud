// Prompt Enrich workspace, Demo 2-tier header, and light-card CSS.
// Pure leaf module (type-only imports from bubble-render). Every dynamic string passes esc.

import type { BubbleEscHelpers, BubbleViewModel, StudioPage } from "./bubble-render";

export interface EnrichGap {
  readonly category: string;
  readonly text: string;
}

export interface EnrichVariant {
  readonly tone: "green" | "amber" | "blue" | "purple" | "violet";
  readonly title: string;
  readonly focus: string;
  readonly prompt: string;
}

export interface EnrichResult {
  readonly summary: string;
  readonly gaps: readonly EnrichGap[];
  readonly variants: readonly EnrichVariant[];
  readonly legacyFallback?: boolean;
}

export interface EnrichPreset {
  readonly label: string;
  readonly template: string;
}

export const ENRICH_PRESETS: readonly EnrichPreset[] = [
  { label: "加新功能防漏", template: "我想给当前页面加一个新功能，请帮我补齐边界条件、错误处理、不碰存量数据的约束和验收步骤。" },
  { label: "重构防回归", template: "我要重构这块代码，请帮我明确不动对外行为、拆小步骤、补齐修复前复现单测和回退方案。" },
  { label: "复杂 Bug 排障", template: "这里出现了一个不好复现的问题，请帮我按先定位根因、最小复现、修复后验证和防再犯的口径整理指令。" },
];

const GAP_TONES: Record<string, string> = {
  "边界": "amber", "风险": "amber", "防坑": "amber", "回滚": "green", "备份": "green",
  "验收": "green", "测试": "green", "性能": "blue", "权限": "red", "安全": "red",
};

function isRec(v: unknown): v is Record<string, unknown> {
  return Boolean(v) && typeof v === "object" && !Array.isArray(v);
}
function str(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }
function gapToneOf(category: string): string {
  for (const [k, tone] of Object.entries(GAP_TONES)) if (category.includes(k)) return tone;
  return "blue";
}

export function narrowEnrichResult(res: Record<string, unknown>, opts?: { legacyFallback?: boolean }): EnrichResult | null {
  const raw = isRec(res["enrich"]) ? res["enrich"] : null;
  if (raw && !opts?.legacyFallback) {
    const gaps: EnrichGap[] = [];
    if (Array.isArray(raw["gaps"])) {
      for (const item of raw["gaps"]) {
        if (gaps.length >= 8) break;
        if (typeof item === "string") {
          const t = item.trim();
          if (t) gaps.push({ category: "防漏", text: t });
          continue;
        }
        if (!isRec(item)) continue;
        const text = str(item["point"]) || str(item["text"]) || str(item["detail"]) || str(item["label"]);
        if (!text) continue;
        const category = (str(item["category"]) || str(item["kind"]) || "防漏").slice(0, 16);
        gaps.push({ category, text });
      }
    }
    const defaultTones = ["green", "amber", "blue", "purple", "violet"] as const;
    const defaultTitles = ["稳妥落地", "严谨防漏", "精简快验", "土豆姐变种一", "土豆姐变种二"] as const;
    const variants: EnrichVariant[] = [];
    if (Array.isArray(raw["variants"])) {
      for (const item of raw["variants"]) {
        if (variants.length >= 5 || !isRec(item)) continue;
        const prompt = str(item["prompt"]) || str(item["text"]);
        if (!prompt) continue;
        const tRaw = item["tone"];
        const idx = variants.length;
        const tone = tRaw === "green" || tRaw === "amber" || tRaw === "blue" || tRaw === "purple" || tRaw === "violet" ? tRaw : (defaultTones[idx] ?? "purple");
        const title = str(item["title"]) || str(item["label"]) || defaultTitles[idx] || "方案稿";
        const focus = str(item["focus"]) || str(item["summary"]) || "";
        variants.push({ tone, title, focus, prompt });
      }
    }
    if (variants.length > 0) {
      const summary = str(raw["summary"]) || `已补全 ${gaps.length} 个易漏点，并整理出 ${variants.length} 份不同方向方案。`;
      return { summary, gaps, variants, legacyFallback: false };
    }
  }
  // Graceful fallback for older daemons without features.promptEnrich or res.enrich.
  const analysis = isRec(res["analysis"]) ? res["analysis"] : res;
  const pa = isRec(analysis["primary_action"]) ? analysis["primary_action"] : null;
  const draft = str(analysis["suggested_reply"]) || str(res["suggested_reply"]) || (pa ? str(pa["draft_prompt"]) : "") || str(analysis["text"]) || str(res["text"]);
  if (!draft) return null;
  return {
    summary: "已为你整理出 1 份可直接填入主框的可用指令稿。",
    gaps: [],
    variants: [{ tone: "green", title: "稳妥可用稿", focus: "单稿兼容模式", prompt: draft }],
    legacyFallback: true,
  };
}

export interface EnrichRunnerInput {
  readonly text: string;
  readonly supported: boolean;
  readonly variantMode?: "enrich5" | "poteto2";
  readonly skillIntent?: string;
  readonly callRpc: (action: "companion:rewrite", extra: Record<string, unknown>, opts: { op: string; target: unknown; surviveSameProject: boolean }) => Promise<Record<string, unknown>>;
  readonly target: unknown;
  readonly surviveSameProject: boolean;
  readonly buildExtra: (input: { readonly text: string; readonly automatic: boolean; readonly protocolVersion: number }) => Record<string, unknown>;
}
export async function executePromptEnrich(input: EnrichRunnerInput): Promise<EnrichResult | null> {
  const enrichExtra = input.supported
    ? { mode: "enrich", variantMode: input.variantMode ?? "enrich5", ...(input.skillIntent ? { skillIntent: input.skillIntent } : {}) }
    : {};
  const extra = { ...input.buildExtra({ text: input.text, automatic: false, protocolVersion: 3 }), ...enrichExtra };
  const res = await input.callRpc("companion:rewrite", extra, { op: "prompt-enrich", target: input.target, surviveSameProject: input.surviveSameProject });
  return narrowEnrichResult(res, { legacyFallback: !input.supported });
}

export function resolveEnrichPreset(target: HTMLElement): string | null {
  const raw = target.getAttribute?.("data-enrich-preset") ?? target.dataset?.["enrichPreset"] ?? "";
  const idx = Number(raw);
  return Number.isInteger(idx) && idx >= 0 && idx < ENRICH_PRESETS.length ? ENRICH_PRESETS[idx]!.template : null;
}

export function resolveEnrichVariantPrompt(result: EnrichResult | null, target: HTMLElement): string {
  if (!result) return "";
  const raw = target.getAttribute?.("data-enrich-idx") ?? target.dataset?.["enrichIdx"] ?? "";
  const idx = Number(raw);
  return Number.isInteger(idx) && idx >= 0 && idx < result.variants.length ? result.variants[idx]!.prompt : "";
}

function boardTitleOf(page: StudioPage, tr: BubbleEscHelpers["tr"]): string {
  switch (page) {
    case "arch": return tr("架构动线", "Architecture");
    case "memory":
    case "reqs":
    case "rules": return tr("接手与规矩", "Handoff & rules");
    case "changes": return tr("改动与验收", "Changes");
    case "loop": return tr("监工循环", "Monitor & loop");
    case "settings": return tr("设置", "Settings");
    default: return tr("侧聊", "Side-chat");
  }
}

export function renderPrimaryViewButtons(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const count = Number.isFinite(vm.adviceCount) && (vm.adviceCount ?? 0) > 0 ? Math.floor(vm.adviceCount!) : 0;
  const enrichOn = vm.enrichView === true;
  const adviceOn = !enrichOn && vm.adviceView === true;
  const chatOn = !enrichOn && !adviceOn;
  const adviceAria = count > 0 ? tr(`建议与拍板（${count} 项待看）`, `Advice & decisions (${count} pending)`) : tr("建议与拍板（平稳）", "Advice & decisions (calm)");
  const adviceAttr = count > 0 ? ` data-advice-count="${esc(count)}"` : "";
  return `<button type="button" class="t3-comp-stab${adviceOn ? " on" : ""}${count > 0 ? " is-has-advice" : " is-calm"}" data-bubble-action="view-advice"${adviceAttr} aria-pressed="${esc(String(adviceOn))}" aria-label="${esc(adviceAria)}">${esc(tr("💡 建议与拍板", "💡 Advice"))}</button>` +
    `<button type="button" class="t3-comp-stab${chatOn ? " on" : ""}" data-bubble-action="single-pane-chat" aria-pressed="${esc(String(chatOn))}">${esc(tr("💬 侧边私聊", "💬 Side-chat"))}</button>` +
    `<button type="button" class="t3-comp-stab is-enrich-pill${enrichOn ? " on" : ""}" data-bubble-action="view-enrich" aria-pressed="${esc(String(enrichOn))}">${esc(tr("✨ 补充提示词", "✨ Enrich"))}</button>`;
}

export interface TopBarShell {
  readonly update: (vm: BubbleViewModel, helpers: BubbleEscHelpers) => void;
  readonly reset: () => void;
}
function mkEl(doc: Document, tag: string, cls: string, attrs?: Record<string, string>): HTMLElement {
  const el = doc.createElement(tag);
  el.className = cls;
  if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}
export function renderFormSegButtons(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers, rawForm = vm.layoutForm ?? "single", activeForm = rawForm === "dual" ? "single" : rawForm;
  return ([["suggest", "框", "Box", "轻量建议框", "Compact advice box"], ["single", "宽", "Wide", "宽工作台", "Wide workbench"]] as const).map(([k, zh, en, tzh, ten]) =>
    `<button type="button" class="t3-comp-form-btn${activeForm === k ? " on" : ""}" data-bubble-action="layout-form" data-form="${k}" aria-pressed="${esc(String(activeForm === k))}" title="${esc(tr(tzh, ten))}">${esc(tr(zh, en))}</button>`).join("");
}
export function createTwoTierTopBarShell(slot: HTMLElement, l2Fn: (vm: BubbleViewModel, h: BubbleEscHelpers) => string): TopBarShell {
  const doc = slot.ownerDocument;
  const topbar = mkEl(doc, "header", "t3-comp-topbar");
  const suggestTitle = mkEl(doc, "span", "t3-comp-suggest-title");
  const dualTitle = mkEl(doc, "span", "t3-comp-dual-title");
  const boardTitle = mkEl(doc, "span", "t3-comp-board-title");
  const singleTabs = mkEl(doc, "div", "t3-comp-single-tabs", { role: "group", "aria-label": "主视图切换" });
  const topRight = mkEl(doc, "div", "t3-comp-top-right");
  const liveChip = mkEl(doc, "span", "t3-comp-live-chip");
  const formSeg = mkEl(doc, "div", "t3-comp-form-seg", { role: "group", "aria-label": "展示形式" });
  const settingsBtn = mkEl(doc, "button", "t3-comp-icon-btn", { type: "button", "data-bubble-action": "nav-page", "data-page": "settings" });
  settingsBtn.textContent = "⚙";
  const closeBtn = mkEl(doc, "button", "t3-comp-icon-btn", { type: "button", "data-bubble-action": "close" });
  closeBtn.textContent = "×";
  topbar.appendChild(suggestTitle); topbar.appendChild(dualTitle); topbar.appendChild(boardTitle); topbar.appendChild(singleTabs);
  topRight.appendChild(liveChip); topRight.appendChild(settingsBtn); topRight.appendChild(closeBtn);
  topbar.appendChild(topRight);
  const subbar = mkEl(doc, "div", "t3-comp-subbar");
  const ctxWrap = mkEl(doc, "div", "t3-comp-ctx-wrap");
  const ctxLabel = mkEl(doc, "span", "t3-comp-ctx-label");
  const nav = mkEl(doc, "nav", "t3-comp-nav", { role: "tablist" });
  ctxWrap.appendChild(ctxLabel); ctxWrap.appendChild(nav);
  subbar.appendChild(ctxWrap); subbar.appendChild(formSeg);
  const l2Slot = mkEl(doc, "div", "t3-comp-l2-slot");
  slot.appendChild(topbar); slot.appendChild(subbar);
  let lastTabs = "", lastNav = "", lastForm = "", lastLive = "", lastL2 = "";
  return {
    update(vm, helpers) {
      const { tr, esc } = helpers, page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
      const hasAlert = Boolean(vm.adviceCount && vm.adviceCount > 0) || vm.memoryAttention === true;
      const isSuggest = (vm.layoutForm ?? "single") === "suggest", setOn = page === "settings";
      suggestTitle.textContent = tr("建议框", "Advice"); dualTitle.textContent = tr("伴读双栏", "Companion Split"); boardTitle.textContent = boardTitleOf(page, tr);
      singleTabs.setAttribute("aria-label", tr("主视图切换", "Primary views"));
      const nextTabs = renderPrimaryViewButtons(vm, helpers);
      if (nextTabs !== lastTabs) { singleTabs.innerHTML = nextTabs; lastTabs = nextTabs; }
      const liveLabel = vm.remoteMode === true ? tr("只读旁听", "Read-only") : tr("旁听中", "Listening");
      const nextLive = `<span class="t3-comp-live-dot" aria-hidden="true"></span>${esc(liveLabel)}`;
      if (nextLive !== lastLive) { liveChip.innerHTML = nextLive; lastLive = nextLive; }
      settingsBtn.className = `t3-comp-icon-btn${setOn ? " on" : ""}`;
      settingsBtn.setAttribute("title", tr("设置（底座与模型）", "Settings (provider & model)"));
      settingsBtn.setAttribute("aria-label", tr("设置", "Settings")); settingsBtn.setAttribute("aria-pressed", String(setOn));
      closeBtn.setAttribute("title", tr("收起", "Close")); closeBtn.setAttribute("aria-label", tr("收起", "Close"));
      formSeg.setAttribute("aria-label", tr("展示形式", "Layout form"));
      const nextForm = renderFormSegButtons(vm, helpers);
      if (nextForm !== lastForm) { formSeg.innerHTML = nextForm; lastForm = nextForm; }
      if (isSuggest) { if (formSeg.parentElement !== topRight) { topRight.appendChild(formSeg); topRight.appendChild(settingsBtn); topRight.appendChild(closeBtn); } }
      else if (formSeg.parentElement !== subbar) subbar.appendChild(formSeg);
      ctxLabel.textContent = tr("只读上下文", "Context"); nav.setAttribute("aria-label", tr("工作台页面", "Studio pages"));
      const navItems: readonly (readonly [string, string, string])[] = [["chat", "侧聊", "Chat"], ["arch", "架构动线", "Arch"], ["memory", "接手与规矩", "Handoff"], ["loop", "监工循环", "Loop"]];
      const nextNav = navItems.map(([key, zh, en]) => {
        const on = page === key;
        return `<button type="button" class="t3-comp-nav-btn${on ? " on" : ""}${key === "chat" && hasAlert ? " has-alert" : ""}" role="tab" tabindex="${on ? "0" : "-1"}" data-bubble-action="nav-page" data-page="${esc(key)}" aria-selected="${esc(String(on))}">${esc(tr(zh, en))}</button>`;
      }).join("");
      if (nextNav !== lastNav) { nav.innerHTML = nextNav; lastNav = nextNav; }
      const nextL2 = l2Fn(vm, helpers);
      if (nextL2 !== lastL2) { l2Slot.innerHTML = nextL2; lastL2 = nextL2; }
      if (nextL2) { if (l2Slot.parentElement !== slot) slot.appendChild(l2Slot); } else if (l2Slot.parentElement === slot) l2Slot.remove();
    },
    reset() { lastTabs = lastNav = lastForm = lastLive = lastL2 = ""; },
  };
}

export function renderTwoTierTopBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
  const hasAlert = Boolean(vm.adviceCount && vm.adviceCount > 0) || vm.memoryAttention === true;
  const navItems: readonly (readonly [string, string, string])[] = [
    ["chat", "侧聊", "Chat"], ["arch", "架构动线", "Arch"], ["memory", "接手与规矩", "Handoff"], ["loop", "监工循环", "Loop"],
  ];
  const navHtml = navItems.map(([key, zh, en]) => {
    const on = page === key;
    const alertCls = key === "chat" && hasAlert ? " has-alert" : "";
    return `<button type="button" class="t3-comp-nav-btn${on ? " on" : ""}${alertCls}" role="tab" tabindex="${on ? "0" : "-1"}" data-bubble-action="nav-page" data-page="${esc(key)}" aria-selected="${esc(String(on))}">${esc(tr(zh, en))}</button>`;
  }).join("");
  const liveLabel = vm.remoteMode === true ? tr("只读旁听", "Read-only") : tr("旁听中", "Listening");
  const setOn = page === "settings";
  const isSuggest = (vm.layoutForm ?? "single") === "suggest";
  const formSeg = `<div class="t3-comp-form-seg" role="group" aria-label="${esc(tr("展示形式", "Layout form"))}">${renderFormSegButtons(vm, helpers)}</div>`;
  const primaryTabs = `<div class="t3-comp-single-tabs" role="group" aria-label="${esc(tr("主视图切换", "Primary views"))}">${renderPrimaryViewButtons(vm, helpers)}</div>`;
  const topbar = `<header class="t3-comp-topbar">` +
    `<span class="t3-comp-suggest-title">${esc(tr("建议框", "Advice"))}</span>` +
    `<span class="t3-comp-dual-title">${esc(tr("伴读双栏", "Companion Split"))}</span>` +
    `<span class="t3-comp-board-title">${esc(boardTitleOf(page, tr))}</span>` +
    primaryTabs +
    `<div class="t3-comp-top-right">` +
    `<span class="t3-comp-live-chip"><span class="t3-comp-live-dot" aria-hidden="true"></span>${esc(liveLabel)}</span>` +
    (isSuggest ? formSeg : "") +
    `<button type="button" class="t3-comp-icon-btn${setOn ? " on" : ""}" data-bubble-action="nav-page" data-page="settings" title="${esc(tr("设置（底座与模型）", "Settings (provider & model)"))}" aria-label="${esc(tr("设置", "Settings"))}" aria-pressed="${esc(String(setOn))}">⚙</button>` +
    `<button type="button" class="t3-comp-icon-btn" data-bubble-action="close" title="${esc(tr("收起", "Close"))}" aria-label="${esc(tr("收起", "Close"))}">×</button>` +
    `</div></header>`;
  const subbar = `<div class="t3-comp-subbar">` +
    `<div class="t3-comp-ctx-wrap"><span class="t3-comp-ctx-label">${esc(tr("只读上下文", "Context"))}</span>` +
    `<nav class="t3-comp-nav" role="tablist" aria-label="${esc(tr("工作台页面", "Studio pages"))}">${navHtml}</nav></div>` +
    (isSuggest ? "" : formSeg) + `</div>`;
  return topbar + subbar;
}

export function renderEnrichEntryStrip(tr: BubbleEscHelpers["tr"], esc: BubbleEscHelpers["esc"]): string {
  return `<button type="button" class="t3-comp-enrich-entry" data-bubble-action="view-enrich">${esc(tr("✨ 补充提示词 · 提一句话需求，我帮你拓展想不到的坑和防漏方案 →", "✨ Enrich prompt · Turn one line into a gap-proof brief →"))}</button>`;
}

export function renderEnrichWorkspaceHtml(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busy = Boolean(vm.loadingText || vm.busy);
  const dis = busy ? " disabled" : "";
  const loading = vm.loadingText
    ? `<div class="t3-comp-bubble-loading"><span>${esc(vm.loadingText)}</span><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="bubble-cancel">${esc(tr("取消", "Cancel"))}</button></div>`
    : "";
  const error = vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "";
  const presets = ENRICH_PRESETS.map((p, i) =>
    `<button type="button" class="t3-comp-enrich-preset" data-bubble-action="enrich-preset" data-enrich-preset="${esc(i)}"${dis}>${esc(p.label)}</button>`).join("");
  const inputCard = `<section class="t3-comp-enrich-box">` +
    `<textarea class="t3-comp-enrich-input" data-enrich-input="true" rows="3" placeholder="${esc(tr("把你想发给主 AI 的粗略需求写在这里…", "Write your rough request for the main AI here…"))}">${esc(vm.enrichDraft ?? "")}</textarea>` +
    `<div class="t3-comp-enrich-presets">${presets}</div>` +
    `<div class="t3-comp-enrich-actions">` +
    `<button type="button" class="t3-comp-enrich-run" data-bubble-action="enrich-run"${dis}>${esc(tr("✨ 补全出稿（含土豆姐 2 变种）", "✨ Enrich & draft (incl. 2 @poteto)"))}</button>` +
    `<button type="button" class="t3-comp-mbtn" data-bubble-action="enrich-clear"${dis}>${esc(tr("清空", "Clear"))}</button>` +
    `</div></section>`;
  let resultHtml = "";
  const res = vm.enrichResult;
  if (res) {
    const legacyBanner = res.legacyFallback
      ? `<div class="t3-comp-enrich-legacy">${esc(tr("当前后台为旧版，升级后自动开启多方向（含土豆姐 2 变种）防漏分析", "Legacy backend detected — upgrade to unlock multi-direction gap analysis (incl. 2 @poteto variants)"))}</div>`
      : "";
    const summaryStrip = `<div class="t3-comp-fmt-lead"><span class="t3-comp-fmt-tag">${esc(tr("结论", "Summary"))}</span><span class="t3-comp-fmt-lead-text">${esc(res.summary)}</span></div>`;
    const gapsHtml = res.gaps.length
      ? `<section class="t3-comp-enrich-gaps"><strong class="t3-comp-enrich-sec-t">${esc(tr("🔍 帮你补齐的易漏点与防坑清单", "🔍 Gaps & guardrails added"))}</strong>` +
        res.gaps.map((g) => `<div class="t3-comp-enrich-gap-row"><span class="t3-comp-tag ${esc(gapToneOf(g.category))}">${esc(g.category)}</span><span>${esc(g.text)}</span></div>`).join("") + `</section>`
      : "";
    const cardsHtml = res.variants.map((v, i) =>
      `<article class="t3-comp-enrich-card is-${esc(v.tone)}">` +
      `<div class="t3-comp-enrich-card-head"><span class="t3-comp-tag ${esc(v.tone)}">${esc(v.title)}</span>` +
      (v.focus ? `<span class="t3-comp-enrich-focus">${esc(v.focus)}</span>` : "") + `</div>` +
      `<details class="t3-comp-enrich-fold"${i === 0 ? " open" : ""}><summary class="t3-comp-enrich-sum">${esc(tr("预览完整提示词", "Preview prompt"))}</summary>` +
      `<pre class="t3-comp-enrich-pre">${esc(v.prompt)}</pre></details>` +
      `<div class="t3-comp-enrich-card-acts">` +
      `<button type="button" class="t3-comp-enrich-fill-btn" data-bubble-action="enrich-fill" data-enrich-idx="${esc(i)}"${dis}>${esc(tr("› 填入主框（只填不发）", "› Fill composer (don't send)"))}</button>` +
      `<button type="button" class="t3-comp-mbtn" data-bubble-action="enrich-copy" data-enrich-idx="${esc(i)}"${dis}>${esc(tr("复制", "Copy"))}</button>` +
      `</div></article>`).join("");
    resultHtml = legacyBanner + summaryStrip + gapsHtml + `<div class="t3-comp-enrich-variants">${cardsHtml}</div>`;
  }
  return `<div class="t3-comp-subhead"><span class="t3-comp-eyebrow">${esc(tr("✨ 补充提示词 · 只填不发", "✨ Prompt Enrich · fill only"))}</span>` +
    `<div class="t3-comp-subhead-acts"><button type="button" class="t3-comp-ghost" data-bubble-action="view-advice">${esc(tr("← 回建议", "← Advice"))}</button>` +
    `<button type="button" class="t3-comp-ghost" data-bubble-action="single-pane-chat">${esc(tr("← 去私聊", "← Side-chat"))}</button></div></div>` +
    `<div class="t3-comp-tray-body t3-comp-enrich-body">${loading}${error}${inputCard}${resultHtml}</div>`;
}

// Desktop-only Demo 2-tier topbar, light-card bubbles, and Prompt Enrich styles.
export const V77_UI_CSS: string = [
  `.t3-comp-dual-title,.t3-comp-board-title{display:none;font-size:12.5px;font-weight:600;color:var(--t3-comp-ink);white-space:nowrap}`,
  `.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-dual-title,.t3-comp-bubble.is-board-open .t3-comp-board-title{display:inline}`,
  `.t3-comp-topbar .t3-comp-single-tabs{padding:3px;border:1px solid rgba(15,23,42,.06);border-radius:9px;background:rgba(15,23,42,.055);gap:2px;flex:0 1 auto;min-width:0}`,
  `.t3-comp-topbar .t3-comp-stab{flex:0 1 auto;height:26px;padding:0 7.5px;border:0;border-radius:6.5px;background:transparent;color:var(--t3-comp-secondary);font-size:11px;font-weight:500}`,
  `.t3-comp-topbar .t3-comp-stab:hover{background:rgba(15,23,42,.045);color:var(--t3-comp-ink)}`,
  `.t3-comp-topbar .t3-comp-stab.on{background:var(--t3-comp-bg);color:var(--t3-comp-ink);font-weight:600;box-shadow:0 1px 2px rgba(15,23,42,.09),0 0 0 .5px rgba(15,23,42,.05)}`,
  `.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-single-tabs{display:inline-flex;padding:0;border:0;background:transparent;margin-right:auto}`,
  `.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-single-tabs .t3-comp-stab:not(.is-enrich-pill){display:none}`,
  `.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-single-tabs .t3-comp-stab.is-enrich-pill{border:1px solid rgba(37,99,235,.24);background:#eef4ff;color:#1e4ed8;font-weight:600}`,
  `.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-single-tabs .t3-comp-stab.is-enrich-pill.on{background:#2563eb;border-color:#2563eb;color:#fff;box-shadow:none}`,
  `.t3-comp-subbar{height:32px;flex:none;display:flex;align-items:center;justify-content:space-between;gap:6px;padding:0 10px;border-top:1px solid rgba(15,23,42,.055);border-bottom:1px solid var(--t3-comp-border);background:rgba(15,23,42,.018)}`,
  `.t3-comp-bubble.is-form-suggest .t3-comp-subbar{display:none}`,
  `.t3-comp-ctx-wrap{display:flex;align-items:center;gap:4px;min-width:0;flex:1 1 auto;overflow:hidden}`,
  `.t3-comp-ctx-label{font-size:10.5px;color:var(--t3-comp-secondary);opacity:.78;white-space:nowrap;flex:none;margin-right:2px}`,
  `.t3-comp-bubble.is-form-single .t3-comp-ctx-label,.t3-comp-bubble.is-right-dock.is-stacked .t3-comp-ctx-label{display:none}`,
  `.t3-comp-subbar .t3-comp-nav{gap:2px}`,
  `.t3-comp-subbar .t3-comp-nav-btn{border-radius:5px;padding:2px 6px;font-size:11px;font-weight:500;color:var(--t3-comp-secondary)}`,
  `.t3-comp-subbar .t3-comp-nav-btn.on{background:rgba(15,23,42,.065);color:var(--t3-comp-ink);font-weight:600}`,
  `.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-split-body{display:flex;flex-direction:column}`,
  `.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-pane-chat{display:none}`,
  `.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-pane-tray,.t3-comp-bubble.is-form-single.is-enrich-open:not(.is-board-open) .t3-comp-pane-tray,.t3-comp-bubble.is-right-dock.is-stacked.is-enrich-open:not(.is-board-open) .t3-comp-pane-tray{display:flex;order:0;flex:1 1 0;height:auto;max-height:none;border-bottom:0;overflow:hidden}`,
  `.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-tray-body{display:flex}`,
  `.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-tray-calm-inline,.t3-comp-bubble.is-enrich-open:not(.is-board-open) .t3-comp-tray-toggle{display:none}`,
  `.t3-comp-pane-chat .t3-comp-bubble-scroll{padding:10px 14px 12px;gap:8px}`,
  `.t3-comp-pane-chat .t3-comp-ask-history{gap:8px}`,
  `.t3-comp-ask-turn.is-assistant{padding:11px 13px;border-radius:14px;line-height:1.52;box-shadow:0 1px 2px rgba(15,23,42,.03)}`,
  `.t3-comp-ask-turn.is-user{padding:7px 11px;border-radius:13px 13px 4px 13px}`,
  `.t3-comp-fmt-lead{gap:6px;margin:0 0 6px;padding:7px 10px;border-radius:10px;border:1px solid rgba(37,99,235,.22);background:#eef4ff;line-height:1.42;font-size:12px}`,
  `.t3-comp-fmt-tag{padding:1px 6px;background:#2563eb;font-size:10px;line-height:1.45}`,
  `.t3-comp-md-h{margin:8px 0 4px;font-size:12px;line-height:1.38}`,
  `.t3-comp-md-sub{padding:3px 0;border:0;border-radius:0;background:transparent;gap:6px;margin:2px 0;font-size:12px;line-height:1.44}`,
  `.t3-comp-md-num{min-width:17px;height:16px;padding:0 4px;border-radius:999px;font-size:10px;line-height:16px}`,
  `.t3-comp-md-ul{gap:2px;margin:0 0 4px;font-size:11.5px;line-height:1.45}`,
  `.t3-comp-fmt-fold{margin:6px 0 2px;border:1px solid rgba(217,119,6,.2);border-left:2.5px solid #d97706;border-radius:9px;background:rgba(245,158,11,.045)}`,
  `.t3-comp-fmt-fold-sum{padding:5px 9px;font-size:11.5px}`,
  `.t3-comp-fmt-fold-body{padding:2px 9px 7px}`,
  `.t3-comp-enrich-entry{width:100%;text-align:left;padding:8px 11px;border:1px dashed rgba(37,99,235,.32);border-radius:10px;background:#eef4ff;color:#1e4ed8;font:600 11.5px/1.4 inherit;cursor:pointer;transition:background .14s ease,border-color .14s ease}`,
  `.t3-comp-enrich-entry:hover{background:#dfeaff;border-color:#2563eb}`,
  `.t3-comp-enrich-body{gap:9px;padding:8px 14px 14px}`,
  `.t3-comp-enrich-box{display:flex;flex-direction:column;gap:8px;padding:11px 12px;border:1px solid var(--t3-comp-border);border-radius:12px;background:var(--t3-comp-bg)}`,
  `.t3-comp-enrich-input{width:100%;min-height:66px;resize:vertical;padding:8px 10px;border:1px solid var(--t3-comp-border);border-radius:9px;background:rgba(15,23,42,.025);color:var(--t3-comp-ink);font:12.5px/1.5 inherit;outline:none}`,
  `.t3-comp-enrich-input:focus{border-color:#2563eb;background:var(--t3-comp-bg);box-shadow:0 0 0 3px rgba(37,99,235,.12)}`,
  `.t3-comp-enrich-presets{display:flex;flex-wrap:wrap;gap:5px}`,
  `.t3-comp-enrich-preset{border:1px solid var(--t3-comp-border);border-radius:999px;padding:3px 9px;background:rgba(15,23,42,.03);color:var(--t3-comp-secondary);font:500 11px/1.35 inherit;cursor:pointer}`,
  `.t3-comp-enrich-preset:hover:not(:disabled){border-color:rgba(37,99,235,.32);color:#1e4ed8;background:#eef4ff}`,
  `.t3-comp-enrich-actions{display:flex;align-items:center;gap:6px}`,
  `.t3-comp-enrich-run{height:28px;padding:0 12px;border:0;border-radius:8px;background:#2563eb;color:#fff;font:600 11.5px/1 inherit;cursor:pointer;box-shadow:none}`,
  `.t3-comp-enrich-run:hover:not(:disabled){background:#1d4ed8}`,
  `.t3-comp-enrich-run:disabled,.t3-comp-enrich-preset:disabled,.t3-comp-enrich-fill-btn:disabled{opacity:.5;cursor:not-allowed}`,
  `.t3-comp-enrich-legacy{padding:7px 10px;border:1px solid rgba(217,119,6,.25);border-radius:9px;background:#fffbeb;color:#b45309;font-size:11.5px;font-weight:500}`,
  `.t3-comp-enrich-gaps{display:flex;flex-direction:column;gap:5px;padding:10px 12px;border:1px solid var(--t3-comp-border);border-radius:12px;background:var(--t3-comp-bg)}`,
  `.t3-comp-enrich-sec-t{font-size:11.5px;font-weight:650;color:var(--t3-comp-ink)}`,
  `.t3-comp-enrich-gap-row{display:flex;align-items:flex-start;gap:6px;font-size:11.5px;line-height:1.45;color:var(--t3-comp-secondary)}`,
  `.t3-comp-enrich-variants{display:flex;flex-direction:column;gap:8px}`,
  `.t3-comp-enrich-card{display:flex;flex-direction:column;gap:7px;padding:10px 12px;border:1px solid var(--t3-comp-border);border-left:3px solid #2563eb;border-radius:12px;background:var(--t3-comp-bg)}`,
  `.t3-comp-enrich-card.is-green{border-left-color:#10b981}`,
  `.t3-comp-enrich-card.is-amber{border-left-color:#f59e0b}`,
  `.t3-comp-enrich-card.is-purple{border-left-color:#a855f7}`,
  `.t3-comp-enrich-card.is-violet{border-left-color:#7c3aed}`,
  `.t3-comp-tag.purple{background:rgba(168,85,247,.12);color:#7e22ce}`,
  `.t3-comp-tag.violet{background:rgba(124,58,237,.12);color:#6d28d9}`,
  `.t3-comp-enrich-card-head{display:flex;align-items:center;gap:7px;flex-wrap:wrap}`,
  `.t3-comp-enrich-focus{font-size:11px;color:var(--t3-comp-secondary)}`,
  `.t3-comp-enrich-fold{border:1px solid rgba(15,23,42,.06);border-radius:8px;background:rgba(15,23,42,.025);overflow:hidden}`,
  `.t3-comp-enrich-sum{padding:5px 9px;font-size:11px;font-weight:600;color:var(--t3-comp-secondary);cursor:pointer;user-select:none}`,
  `.t3-comp-enrich-pre{margin:0;padding:7px 9px;border-top:1px dashed var(--t3-comp-border);white-space:pre-wrap;word-break:break-word;font:11.5px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--t3-comp-ink);max-height:160px;overflow:auto}`,
  `.t3-comp-enrich-card-acts{display:flex;align-items:center;gap:6px}`,
  `.t3-comp-enrich-fill-btn{height:24px;padding:0 10px;border:1px solid #2563eb;border-radius:7px;background:#2563eb;color:#fff;font:600 11px/1 inherit;cursor:pointer;box-shadow:none}`,
  `.t3-comp-enrich-fill-btn:hover{background:#1d4ed8;border-color:#1d4ed8}`,
  `@media (prefers-color-scheme:dark){.t3-comp-topbar .t3-comp-single-tabs{background:rgba(255,255,255,.065);border-color:rgba(255,255,255,.08)}.t3-comp-topbar .t3-comp-stab.on{background:#232834;box-shadow:0 1px 2px rgba(0,0,0,.45)}.t3-comp-subbar{background:rgba(255,255,255,.02);border-top-color:rgba(255,255,255,.06)}.t3-comp-subbar .t3-comp-nav-btn.on{background:rgba(255,255,255,.09)}.t3-comp-fmt-lead{background:rgba(79,134,255,.13);border-color:rgba(96,146,255,.3)}.t3-comp-enrich-entry,.t3-comp-bubble.is-form-dual:not(.is-board-open) .t3-comp-single-tabs .t3-comp-stab.is-enrich-pill{background:rgba(79,134,255,.14);border-color:rgba(96,146,255,.32);color:#93c5fd}.t3-comp-enrich-legacy{background:rgba(245,158,11,.12);border-color:rgba(251,191,36,.28);color:#fbbf24}.t3-comp-enrich-input,.t3-comp-enrich-fold{background:rgba(255,255,255,.04)}.t3-comp-draft-card-btn.is-primary{background:#2563eb;border-color:#4f86ff;color:#fff;box-shadow:none}.t3-comp-tag.purple{background:rgba(192,132,252,.18);color:#d8b4fe}.t3-comp-tag.violet{background:rgba(167,139,250,.2);color:#c4b5fd}}`,
].join("\n");
