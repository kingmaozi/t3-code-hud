// Pure chat-view markup & bubble helper functions. Every dynamic string
// passes through helpers.esc; buttons never contain nested tags.

import type { BubbleEscHelpers, BubbleViewModel } from "./bubble-render";
import type { AutopilotState } from "./autopilot";
import type { FillBlockReason } from "./tiptap-fill";
import type { CompanionViewState } from "./companion-client";
import {
  humanizeAdvisorTrigger, narrowAdvisorSettings, isRecord,
  type CompanionAdvisorAdvice, type CompanionAdvisorHint, type CompanionBrief,
  type CompanionDecisionKind, type CompanionFinal, type CompanionThreadState,
} from "./types";
import type { MascotMicroPill } from "./mascot-anchor";
import { extractProseOptions, plainDraftText } from "./chat-history";
import { isBotSkillDisabled, QUICK_BOT_ACTIONS } from "./armory-menu";

export function fillBlockLabel(reason: FillBlockReason, tr: (zh: string, en: string) => string): string {
  switch (reason) {
    case "non_empty_doc": return tr("输入框里已经有字了，我不覆盖它。", "The composer already has text — I won't overwrite it.");
    case "composer_atom": return tr("输入框里有引用或附件卡片，我不覆盖它。", "The composer has mentions/attachments — I won't overwrite it.");
    case "composing": return tr("你正在输入，我等一下再填。", "You're still composing — try again in a moment.");
    case "answering_question": return tr("AI 正在等你回答，我不打扰。", "AI is waiting for your answer — I won't intrude.");
    case "has_attachments": return tr("输入框有附件，我不覆盖它。", "The composer has attachments — I won't overwrite it.");
    case "has_queued_turn": return tr("还有排队的消息，我先不填。", "A turn is already queued — holding off.");
    case "editor_unavailable": return tr("没找到输入框编辑器，我不硬填。", "Composer editor not found — I won't force it.");
    case "editor_not_editable": return tr("输入框暂时不能编辑，我不硬填。", "The composer isn't editable right now — I won't force it.");
    case "empty_text": return tr("没有可填的内容。", "Nothing to fill.");
    case "dispatch_failed": return tr("填入失败了，我不重试发送。", "Fill failed — I won't retry a send.");
  }
}

/** Known gateway codes become fixed plain language — raw error text never leaks. */
export function plainErrorText(code: string, tr: (zh: string, en: string) => string): string {
  switch (code) {
    case "REDACTION_BLOCKED": return tr("这句里有敏感信息，我先拦下来了，换个说法再问我。", "That contains sensitive info — blocked. Please rephrase.");
    case "ADVISOR_NEEDS_INTERACTION": return tr("外援那边需要你先点一下确认，弄好后我再请它。", "The advisor needs your confirmation first.");
    case "DEADLINE_EXCEEDED": return tr("小助手思考超时了，我没自动重试，稍后再试。", "Companion timed out — not retrying automatically.");
    case "COMPANION_UNAVAILABLE": return tr("小助手暂时连不上，我没发出去任何东西，稍等再试。", "Companion is unreachable — nothing was sent.");
    case "BUSY": return tr("我正在处理上一件事，等一下再试。", "Still working on the previous request.");
    case "CANCELLED": return tr("已取消。", "Cancelled.");
    case "INVALID_PARAMS": return tr("这次没带对上下文，我先停在这里，没乱发。", "Missing context — stopped without sending.");
    case "COMPANION_SCOPE_INCOMPLETE":
    case "PROJECT_MISMATCH": return tr("当前会话还没对齐，我先不发请求。", "Session scope not ready — no request sent.");
    case "REVISION_CONFLICT": return tr("项目记忆刚被更新过，我已刷新到最新版，草稿还留着，请再点一次。", "Project memory just changed — refreshed to the latest. Your draft is kept; please try again.");
    case "SIZE_LIMIT_EXCEEDED": return tr("项目战略卡太满了，这条没存下，我没有丢掉任何一条旧记录。", "The strategy card is full — this entry was not saved and nothing old was dropped.");
    case "PROTOCOL_RETIRED": return tr("小助手前后端版本不对齐，这次没发出去任何东西，刷新或更新后再试。", "Companion client and backend versions do not match — nothing was sent. Reload or update and try again.");
    default: return tr("小助手出了点问题，我先停在这里。", "Something went wrong — stopping here.");
  }
}

export interface MicroPillSnapshot {
  readonly busyOp: string | null; readonly verdict: CompanionFinal["verdict"] | null;
  readonly decisionKind?: CompanionDecisionKind | null;
  readonly supervising: boolean; readonly muted: boolean;
  readonly hint: CompanionAdvisorHint | null; readonly adviceFresh: boolean;
  readonly autopilotSecs?: number; readonly autopilotEnabled?: boolean;
}

export function deriveMicroPill(s: MicroPillSnapshot): MascotMicroPill | null {
  if ((s.autopilotSecs ?? 0) > 0) return { text: `⚡ ${s.autopilotSecs}s`, tone: "warn" };
  const dk = s.decisionKind ?? null;
  if (
    s.verdict === "missing_items" || s.verdict === "insufficient_evidence" ||
    dk === "fix_gap" || dk === "verify_risk" || dk === "correct_drift"
  ) {
    return { text: "!", tone: "warn" };
  }
  if (s.adviceFresh) return { text: "!", tone: "warn" };
  return null;
}

export function draftLabel(draft: string): string {
  const base = plainDraftText(draft);
  if (!base) return "";
  return base.length > 24 ? `一键填入：${base.slice(0, 24)}…` : `一键填入：${base}`;
}

export function settingOf(target: HTMLElement): string {
  return target.dataset?.["bubbleSetting"] ?? target.getAttribute?.("data-bubble-setting") ?? "";
}

export function starterAskText(action: string, tr: (zh: string, en: string) => string): string | null {
  switch (action) {
    case "starter-progress":
      return tr("团队现在忙到哪一步了？有没有跑偏", "What is the main session doing right now? Is it off track?");
    case "starter-check":
      return tr("帮我核对一下：刚才有没有漏掉什么", "Check for gaps: review current goals, completed items, and omissions, and tell me what is still missing.");
    case "starter-next":
      return tr("盘点项目进度，给我下一步建议", "Scan project progress and help me figure out what to do next.");
    default:
      return null;
  }
}

export function advisorGate(state: CompanionViewState, local: boolean, tr: (zh: string, en: string) => string): { readonly disabled: boolean; readonly text: string | null } {
  const adv = state.settings ? narrowAdvisorSettings(state.settings.advisor) : null;
  if (!local) return { disabled: true, text: tr("外援仅本机可用，远端会话不能调用本机外援。", "Advisor is local-only.") };
  if (adv && !adv.enabled) return { disabled: true, text: tr("外援还没开启，去快捷设置里打开。", "Advisor is off — enable it in quick settings.") };
  if (state.advisorStatus && !state.advisorStatus.available) return { disabled: true, text: tr("外援程序未就绪。", "Advisor program unavailable.") };
  return { disabled: false, text: null };
}

export function bubblePresentation(vm: BubbleViewModel, state: CompanionViewState, ap: AutopilotState | null,
  local: boolean, autopilotEnabled: boolean, adviceFresh: boolean, tr: BubbleEscHelpers["tr"]): BubbleViewModel {
  const { settings, threadState, lastFinal } = state;
  const active = ap?.active && ap.remainingSecs > 0;
  const gate = advisorGate(state, local, tr);
  const maxRounds = settings?.supervision.maxRounds ?? 5;
  return {
    ...vm, ...modelCapsule(state), botSkills: settings?.botSkills,
    ...(active && ap.draft ? { draftPrompt: ap.draft, isHandoff: false } : {}),
    skinLabel: settings?.skin === "claude-pixel" ? tr("换 Muse 团子", "Switch to Muse") : tr("换 Claude 小橘人", "Switch to Claude"),
    livelyMotion: settings?.livelyMotion ?? true, muted: threadState?.muted === true,
    supervising: threadState?.supervising === true, autopilotEnabled,
    autopilotSecs: active ? ap.remainingSecs : 0, autopilotRound: ap?.round ?? 0, autopilotMaxRounds: ap?.maxRounds ?? maxRounds,
    rounds: threadState?.rounds ?? 0, maxRounds, showDraftPreview: vm.showDraftPreview || Boolean(active),
    statusText: vm.statusText ?? ap?.pausedReason ?? null,
    advisorEnabled: settings?.advisor.enabled ?? true, advisorDisabled: gate.disabled, advisorDisabledText: gate.text,
    advisorBusy: state.busyOp === "advisor", ctoMode: threadState?.ctoMode ?? state.brief?.ctoMode ?? "milestone", remoteMode: !local,
    memoryAttention: adviceFresh || lastFinal?.verdict === "missing_items" || lastFinal?.verdict === "waiting_user" ||
      ["ask_decision", "fix_gap", "verify_risk", "correct_drift"].includes(lastFinal?.decision_kind ?? ""),
  };
}

export function compactModelLabel(id: string): string {
  return id.replace(/^.*\//, "").replace(/^muse-/, "").replace(/\[(?:1m|200k)\]$/i, "");
}

export function optionsHtml(
  pairs: readonly (readonly [string, string])[] | undefined,
  current: string | undefined,
  esc: BubbleEscHelpers["esc"],
): string {
  return (pairs ?? []).map(([v, label]) => `<option value="${esc(v)}"${v === current ? " selected" : ""}>${esc(label)}</option>`).join("");
}

export function renderChatTopBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const modeDisabled = Boolean(vm.loadingText || vm.busy || vm.remoteMode === true) ? " disabled" : "";
  const modeLabel = vm.strategyMode === "active"
    ? tr("🚀 积极", "🚀 Active")
    : tr("🛡️ 稳定", "🛡️ Stable");
  const compact = vm.compactLayout === true;
  const adviceActive = !vm.memoryBookOpen && vm.adviceView === true;
  const chatActive = !vm.memoryBookOpen && !adviceActive;
  const adviceDot = (vm.adviceCount ?? 0) > 0
    ? `<span class="t3-comp-advice-dot" aria-label="${esc(tr("有待看建议", "Pending advice"))}">•</span>` : "";
  return `<div class="t3-comp-topbar">` +
    `<button type="button" class="t3-comp-topbar-tab${chatActive ? " is-active" : ""}" data-bubble-action="view-chat" aria-pressed="${esc(String(chatActive))}">${esc(tr("对话", "Chat"))}</button>` +
    `<button type="button" class="t3-comp-topbar-tab${adviceActive ? " is-active" : ""}" data-bubble-action="view-advice" aria-pressed="${esc(String(adviceActive))}">${esc(tr("建议", "Advice"))}${adviceDot}</button>` +
    `<button type="button" class="t3-comp-topbar-tab${vm.memoryBookOpen ? " is-active" : ""}${vm.memoryAttention ? " is-attention" : ""}" data-bubble-action="view-steward" aria-pressed="${esc(String(Boolean(vm.memoryBookOpen)))}">${esc(tr("记忆", "Memory"))}</button>` +
    `<button type="button" class="t3-comp-mode-capsule" data-bubble-action="strategy-mode-toggle"${modeDisabled}>${esc(modeLabel)}</button>` +
    `<div class="t3-comp-layout-seg" role="group" aria-label="${esc(tr("布局模式切换", "Layout mode"))}">` +
    `<button type="button" class="t3-comp-layout-btn${!compact ? " is-active" : ""}" data-bubble-action="layout-wide" aria-pressed="${esc(String(!compact))}">${esc(tr("◫ 宽屏双栏", "◫ Split"))}</button>` +
    `<button type="button" class="t3-comp-layout-btn${compact ? " is-active" : ""}" data-bubble-action="layout-compact" aria-pressed="${esc(String(compact))}">${esc(tr("▭ 窄窗双 Tab", "▭ Tabs"))}</button></div>` +
    `<span class="t3-comp-topbar-spacer"></span>` +
    `<button type="button" class="t3-comp-topbar-icon" data-bubble-action="chat-clear" title="${esc(tr("新开一聊", "New chat"))}" aria-label="${esc(tr("新开一聊", "New chat"))}"${vm.busy ? " disabled" : ""}>↺</button>` +
    `<button type="button" class="t3-comp-topbar-icon" data-bubble-action="toggle-dock" aria-label="${esc(tr("浮窗/通栏切换", "Toggle floating/docked"))}">◫</button>` +
    `<button type="button" class="t3-comp-topbar-icon" data-bubble-action="wiki-panorama-open" title="${esc(tr("打开 920px 宽屏项目全景台", "Open 920px project panorama"))}" aria-label="${esc(tr("打开 920px 宽屏项目全景台", "Open 920px project panorama"))}">⛶</button>` +
    `<button type="button" class="t3-comp-topbar-icon" data-bubble-action="open-settings" aria-label="${esc(tr("设置", "Settings"))}">⚙</button>` +
    `<button type="button" class="t3-comp-topbar-icon" data-bubble-action="close" aria-label="${esc(tr("关闭", "Close"))}">×</button>` +
    `</div>`;
}

export function renderChatPaneHead(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  if (vm.memoryBookOpen) return "";
  const { tr, esc } = helpers;
  const clearDisabled = vm.busy ? " disabled" : "";
  const listenText = vm.remoteMode === true
    ? tr("远端会话只读旁听 · 不影响主会话", "Remote read-only listening · won't affect main chat")
    : tr("已读取主会话最新进展 · 不影响主会话", "Reading main session updates · won't affect main chat");
  return `<div class="t3-comp-pane-bar">` +
    `<span class="t3-comp-pane-title">${esc(tr("💬 侧边私聊（仅聊天内容）", "💬 Side-chat (pure chat)"))}</span>` +
    `<span class="t3-comp-pane-acts">` +
    `<span class="t3-comp-pill is-blue">${esc(tr("⚡ Muse 实时旁听", "⚡ Muse live"))}</span>` +
    `<button type="button" class="t3-comp-strip-btn" data-bubble-action="chat-clear"${clearDisabled}>${esc(tr("清屏", "Clear"))}</button>` +
    `</span></div>` +
    `<div class="t3-comp-listen-strip">` +
    `<span class="t3-comp-listen-main"><span class="t3-comp-listen-dot" aria-hidden="true"></span><span>${esc(listenText)}</span></span>` +
    `<span class="t3-comp-listen-tag">${esc(tr("0 干扰", "0 noise"))}</span></div>`;
}

export function renderL2PauseBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  if (vm.autopilotEnabled !== true) return "";
  const { tr, esc } = helpers;
  const round = vm.autopilotRound ?? 1;
  const maxRounds = vm.autopilotMaxRounds ?? vm.maxRounds ?? 5;
  const statusText = (vm.autopilotSecs ?? 0) > 0
    ? tr(
        `⚡ ${vm.autopilotSecs}s 后自动发送给主 AI（第 ${round}/${maxRounds} 轮）`,
        `⚡ Auto-sending in ${vm.autopilotSecs}s (round ${round}/${maxRounds})`,
      )
    : tr("L2 自动托管中", "L2 autopilot on");
  return `<div class="t3-comp-l2-bar" role="status"><span>${esc(statusText)}</span>` +
    `<button type="button" class="t3-comp-l2-stop" data-bubble-action="autopilot-stop">${esc(tr("立即暂停", "Pause now"))}</button></div>`;
}

export function renderQuickChips(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busy = Boolean(vm.loadingText || vm.busy);
  const busyDisabled = busy ? " disabled" : "";
  const cards: readonly (readonly [string, string, string, string])[] = [
    ["starter-progress", "is-green", tr("问进度", "Check progress"), tr("梳理当前做到哪一步、还差什么收尾", "Summarize progress and what remains")],
    ["starter-next", "is-blue", tr("立项拍板", "Decide next"), tr("给出 3 选 1 推荐方案与边界取舍", "Compare 3 options with clear trade-offs")],
    ["starter-check", "is-amber", tr("查漏防偏", "Spot gaps"), tr("核对有没有偏离需求、漏测或碰红线", "Check scope drift, missing tests, or redlines")],
  ];
  const cardsHtml = cards.map(([action, tone, label, sub]) =>
    `<div class="t3-comp-hero-card ${tone}${busy ? " is-disabled" : ""}">` +
    `<div class="t3-comp-hero-card-top">` +
    `<button type="button" class="t3-comp-hero-card-btn" data-bubble-action="${esc(action)}" aria-describedby="t3-comp-hero-sub-${esc(action)}"${busyDisabled}>${esc(label)}</button>` +
    `<span class="t3-comp-hero-card-arrow" aria-hidden="true">→</span></div>` +
    `<p class="t3-comp-hero-card-sub" id="t3-comp-hero-sub-${esc(action)}">${esc(sub)}</p></div>`).join("");
  return `<div class="t3-comp-quick-chips">` +
    `<div class="t3-comp-hero-head"><h3 class="t3-comp-hero-title">${esc(tr("侧聊只聊人话，建议与草稿在右侧独立箱", "Pure side-chat on the left; advice & drafts live on the right"))}</h3>` +
    `<p class="t3-comp-hero-sub">${esc(tr("选一个焦点问句直接开聊，不会发给主会话", "Pick a focus card to chat privately without touching the main session"))}</p></div>` +
    `<div class="t3-comp-hero-grid">${cardsHtml}</div></div>`;
}

export function renderQuickSkillBar(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const buttons = QUICK_BOT_ACTIONS.map((a) => {
    const disabled = vm.loadingText || vm.busy || isBotSkillDisabled(vm.botSkills, a.intent);
    return `<button type="button" class="t3-comp-quick-bar-btn" data-bubble-action="bot-skill-run" data-skill-intent="${esc(a.intent)}"${disabled ? " disabled" : ""}>${esc(tr(a.zh, a.en))}</button>`;
  }).join("");
  return `<div class="t3-comp-quick-bar" role="toolbar" aria-label="${esc(tr("对需求快捷行动", "Quick requirement actions"))}">${buttons}</div>`;
}

export function renderChatComposerMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const busyDisabled = Boolean(vm.loadingText || vm.busy) ? " disabled" : "";
  return `<div class="t3-comp-ask-form t3-comp-composer">` +
    `<input class="t3-comp-bubble-input" type="text" data-bubble-input="true" value="${esc(vm.askDraft ?? "")}" placeholder="${esc(tr("输入你的目标，或随时问现在在干嘛…", "Type a goal, or ask what is happening…"))}">` +
    `<div class="t3-comp-composer-row">` +
    `<button type="button" class="t3-comp-slash-btn" data-bubble-action="open-armory" aria-label="${esc(tr("/ 兵器库", "/ Armory"))}">/</button>` +
    `<select class="t3-comp-model-capsule" data-bubble-setting="modelOverride" aria-label="${esc(tr("模型", "Model"))}">${optionsHtml(vm.modelOptions, vm.modelValue, esc)}</select>` +
    `<button type="button" class="t3-comp-bubble-ask" data-bubble-action="bubble-ask"${busyDisabled} aria-label="${esc(tr("发送", "Send"))}">↑</button>` +
    `</div></div>`;
}

export function observationsOf(input: {
  readonly brief: CompanionBrief | null;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly advice: CompanionAdvisorAdvice | null;
  readonly tr: (zh: string, en: string) => string;
}): string[] {
  const { brief, threadState, lastFinal, advice, tr } = input;
  const out: string[] = [];
  const snap = brief?.workspaceSnapshot ?? threadState?.workspaceSummary;
  if (snap && Number.isFinite(snap.dirtyFiles)) {
    out.push(
      snap.dirtyFiles > 0
        ? tr(`当前有 ${snap.dirtyFiles} 处改动待验收`, `${snap.dirtyFiles} changed files awaiting review`)
        : tr("当前没有待验收的改动", "No pending changes awaiting review"),
    );
  }
  if (snap && (snap.planTitle || snap.planTotal > 0)) {
    out.push(
      snap.planTotal > 0
        ? tr(
            `计划推进：已完成 ${snap.planCompleted}/${snap.planTotal} 步${snap.planTitle ? `（${snap.planTitle}）` : ""}`,
            `Plan progress: ${snap.planCompleted}/${snap.planTotal} steps done${snap.planTitle ? ` (${snap.planTitle})` : ""}`,
          )
        : tr(`当前计划：${snap.planTitle}`, `Current plan: ${snap.planTitle}`),
    );
  }
  if (threadState) {
    out.push(tr(`已自动核对 ${threadState.rounds} 轮`, `Auto-checked ${threadState.rounds} rounds`));
  }
  const seen = new Set<string>();
  for (const obs of threadState?.observations ?? []) {
    if (!obs.kind) continue;
    const label = tr(`${obs.kind} · 命中 ${obs.hitCount} 次`, `${obs.kind} · hit ${obs.hitCount}x`);
    if (seen.has(label)) continue;
    seen.add(label);
    out.push(label);
  }
  let gapCount = 0;
  for (const g of brief?.openGaps ?? []) {
    const t = g.text.trim();
    if (!t || seen.has(t)) continue;
    seen.add(t);
    out.push(t);
    if (++gapCount >= 6) break;
  }
  if (lastFinal?.verdict === "missing_items") {
    const t = lastFinal.text.trim();
    if (t && !seen.has(t)) { seen.add(t); out.push(t); }
  }
  const note = brief?.advisorNotes[0];
  if (note?.summary?.trim()) {
    out.push(note.summary.trim());
    const trig = humanizeAdvisorTrigger(note.trigger, tr);
    if (trig) out.push(trig);
  } else if (advice) {
    if (advice.summary.trim()) out.push(advice.summary.trim());
    if (advice.nextSuggestion?.trim()) out.push(advice.nextSuggestion.trim());
  }
  return out.slice(0, 8);
}

export interface DiscussionCard {
  readonly verdict: "waiting_user" | "ask_decision" | "discussion";
  readonly boundary: string;
  readonly question: string;
  readonly options: readonly { id: string; label: string; recommended: boolean }[];
}

const clean = (value: unknown): string => typeof value === "string" ? value.trim() : "";

export function narrowDiscussionCard(final: unknown, tr: BubbleEscHelpers["tr"] = zh => zh): DiscussionCard | null {
  if (!isRecord(final)) return null;
  const raw = isRecord(final["discussion"]) ? final["discussion"] : null;
  if (!raw && final["verdict"] !== "waiting_user" && final["decision_kind"] !== "ask_decision") return null;
  const text = clean(final["text"]);
  const question = clean(raw?.["question"]) || text || tr("接下来要怎么做？", "How should we proceed?");
  const boundary = clean(raw?.["boundary"]) || tr("AI 在等你回答。先讨论需要你决定的范围，是否采用由你确认。", "The AI is waiting for your answer. You decide what to adopt.");
  const choices: { label: string; recommended: boolean }[] = [];
  const add = (label: string, recommended = false): void => {
    if (label && choices.length < 3 && !choices.some(c => c.label === label)) choices.push({ label, recommended });
  };
  if (Array.isArray(raw?.["options"])) {
    for (const item of raw["options"]) {
      if (isRecord(item)) add(clean(item["label"]) || clean(item["text"]), item["recommended"] === true);
      else add(clean(item));
      if (choices.length === 3) break;
    }
  }
  if (choices.length < 3) for (const option of extractProseOptions(text)) add(option.detail, option.recommended);
  add(tr("先确认最小可行方案和验收标准", "Clarify the smallest viable plan and acceptance criteria"));
  add(tr("比较两种做法的风险和代价", "Compare risks and costs of the alternatives"));
  add(tr("先列出缺失的信息，再做决定", "List what is missing before deciding"));
  const picked = Math.max(0, choices.findIndex(c => c.recommended));
  const verdict = final["verdict"] === "waiting_user" ? "waiting_user" : final["decision_kind"] === "ask_decision" ? "ask_decision" : "discussion";
  return { verdict, boundary, question, options: choices.map(({ label }, i) => ({ id: String(i + 1), label, recommended: i === picked })) };
}

export function renderDiscussionCardHtml(card: DiscussionCard, selectedId: string, esc: BubbleEscHelpers["esc"], tr: BubbleEscHelpers["tr"]): string {
  const options = card.options.map(o => {
    const badge = o.recommended ? `<span class="t3-comp-opt-badge">${esc(tr("推荐", "Recommended"))}</span>` : "";
    return `<div class="t3-comp-opt-item"><button type="button" class="t3-comp-discussion-choice" role="radio" aria-checked="${esc(String(o.id === selectedId))}" data-bubble-action="discussion-select" data-discussion-id="${esc(o.id)}">${esc(o.label)}</button>${badge}</div>`;
  }).join("");
  return `<section class="t3-comp-discussion"><strong>${esc(tr("需先和你对齐（仅发给小人探讨，不发主会话）", "Decide together in private chat only"))}</strong>` +
    `<p>${esc(card.boundary)}</p><b>${esc(card.question)}</b><div class="t3-comp-opt-cards" role="radiogroup" aria-label="${esc(card.question)}">${options}</div>` +
    `<div class="t3-comp-bubble-actions"><button type="button" class="t3-comp-bubble-secondary" data-bubble-action="discussion-later">${esc(tr("稍后再说", "Later"))}</button>` +
    `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="view-chat">${esc(tr("收起此卡", "Collapse card"))}</button>` +
    `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="discussion-submit">${esc(tr("提交给小人探讨", "Discuss privately"))}</button></div></section>`;
}

export function discussionForSnapshot(state: CompanionViewState, tr: BubbleEscHelpers["tr"]): DiscussionCard | null {
  const ts = state.threadState;
  if (!ts?.sync || ts.sync.state === "running" || ts.grill?.step === "question" || ts.grill?.step === "reframe") return null;
  const card = narrowDiscussionCard(ts.askFinal, tr);
  if (card || ts.sync.state !== "waiting_user") return card;
  const last = state.chatTurns.at(-1);
  return narrowDiscussionCard({ verdict: "waiting_user", text: last?.role === "assistant" &&
    (last.verdict === "waiting_user" || last.decisionKind === "ask_decision") ? last.text : "" }, tr);
}

export function clearStewardRuleInput(target: HTMLElement): void {
  try {
    if (target.dataset) delete target.dataset["stewardRuleText"];
    const input = target.getAttribute?.("data-steward-rule-input") === "true" ? target as HTMLInputElement :
      target.closest?.(".t3-comp-memory-book, .t3-comp-bubble-dynamic, .t3-comp-bubble")?.querySelector<HTMLInputElement>('[data-steward-rule-input="true"]');
    if (input) input.value = "";
  } catch { /* the editor may have been detached during a refresh */ }
}

export function modelCapsule(state: CompanionViewState) {
  const modelValue = state.sessionMeta?.modelOverride?.modelId ?? state.settings?.modelId ?? "";
  const modelOptions = state.models.map(({ modelId }) => [modelId, compactModelLabel(modelId)] as const);
  if (modelValue && !modelOptions.some(([v]) => v === modelValue)) modelOptions.unshift([modelValue, compactModelLabel(modelValue)]);
  return { modelValue, modelOptions };
}
