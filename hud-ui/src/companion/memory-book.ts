// Pure markup for the 3-layer private companion memory book drawer.
// Every dynamic string passes through input.esc; all buttons are type="button" with no inline handlers.

import type { CompanionClient, LoadedScope } from "./companion-client";
import type { CompanionStrategyCard, CompanionStrategyItem } from "./protocol-v3";
import { isLiveTarget } from "./scope";
import { companionErrorCode } from "./types";
import type {
  CompanionAdvisorAdvice,
  CompanionBrief,
  CompanionFinal,
  CompanionThreadState,
  CompanionWorkingState,
} from "./types";
import { renderProjectHistoryHtml, type CompanionChatTurn } from "./chat-history";

export interface MemoryBookInput {
  readonly wikiSubNavHtml?: string;
  readonly wikiPanelHtml?: string;
  readonly brief: CompanionBrief | null;
  readonly strategyCard: CompanionStrategyCard | null;
  readonly threadState: CompanionThreadState | null;
  readonly lastFinal: CompanionFinal | null;
  readonly advice: CompanionAdvisorAdvice | null;
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly busy?: boolean;
  readonly localProject?: boolean;
  readonly ruleDraft?: string;
  readonly workingState?: CompanionWorkingState | null;
  readonly lockedConstraints?: readonly string[];
  readonly observations?: readonly string[];
  readonly mutedObservations?: readonly string[];
  readonly selectedIds?: readonly string[];
  readonly editingRuleId?: string | null;
  readonly editDraft?: string | null;
  readonly projectChatTurns?: readonly CompanionChatTurn[];
  readonly projectChatLoaded?: boolean;
}

const EMPTY_WORKING_STATE: CompanionWorkingState = {
  goal: "",
  decisions: "",
  constraints: "",
  openQuestion: "",
  nextStep: "",
};

function strategyItemBadge(
  item: CompanionStrategyItem,
  tr: (zh: string, en: string) => string,
): { readonly label: string; readonly cls: string } {
  if (item.source === "grill_approved") {
    return { label: tr("已拍板 SPEC", "Approved SPEC"), cls: "is-done" };
  }
  if (item.source === "legacy_confirmed") {
    return { label: tr("历史确认", "Legacy confirmed"), cls: "is-gap" };
  }
  switch (item.kind) {
    case "redline":
      return { label: tr("🔴 红线", "🔴 Red line"), cls: "is-forbid" };
    case "goal":
      return { label: tr("🎯 目标", "🎯 Goal"), cls: "is-goal" };
    case "preference":
      return { label: tr("📌 偏好", "📌 Preference"), cls: "is-req" };
    case "spec":
      return { label: tr("📐 SPEC", "📐 SPEC"), cls: "is-done" };
    default:
      return { label: tr("📌 要求", "📌 Rule"), cls: "is-req" };
  }
}

function renderPrivacyLockHeader(
  tr: (zh: string, en: string) => string,
  esc: (value: unknown) => string,
): string {
  const lockText = tr(
    "🔒 小人独立记忆 · 主会话默认 0 可见",
    "🔒 Companion private memory · 0% visible to main chat by default",
  );
  const noteText = tr(
    "只有你确认并填入主框的提示词才会进入主对话。",
    "Only prompts you confirm and fill into the main composer enter the main chat.",
  );
  return (
    `<div class="t3-comp-mem-privacy-lock">${esc(lockText)}</div>` +
    `<div class="t3-comp-mem-privacy-note">${esc(noteText)}</div>`
  );
}

function renderStrategyLayer(input: MemoryBookInput, busy: boolean): string {
  const { strategyCard, tr, esc } = input;
  const writable = input.localProject === true;
  const dis = busy ? " disabled" : "";
  const selected = new Set(input.selectedIds ?? []);
  const packDis = busy || selected.size === 0 ? " disabled" : "";
  const modeLabel =
    strategyCard?.mode === "active"
      ? tr("🚀 积极", "🚀 Active")
      : tr("🛡️ 稳定", "🛡️ Stable");
  const packBtn = writable
    ? `<button type="button" class="t3-comp-bubble-secondary t3-comp-mem-pack-btn"` +
      ` data-bubble-action="memory-pack-selected"${packDis}>` +
      `${esc(tr("打包勾选项填入主框", "Pack selected into composer"))}` +
      `</button>`
    : "";

  const items = strategyCard?.items ?? [];
  const listHtml =
    items.length === 0
      ? `<p class="t3-comp-mem-empty">${esc(tr("暂无记录", "No records yet"))}</p>`
      : items
          .map((item) => {
            const badge = strategyItemBadge(item, tr);
            const badgeHtml = `<span class="t3-comp-mem-badge ${badge.cls}">${esc(badge.label)}</span>`;
            const promote = `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="wv-promote-rule" data-rule-id="${esc(item.id)}" data-rule-title="${esc(item.text.slice(0, 80))}" data-rule-content="${esc(item.text)}"${!writable || busy || input.editingRuleId === item.id ? " disabled" : ""}>${esc(tr("↑ 晋升项目记忆", "↑ Promote to project"))}</button>`;
            if (!writable) {
              return `<div class="t3-comp-mem-card t3-comp-rule-card">${badgeHtml}<span class="t3-comp-mem-text">${esc(item.text)}</span>${promote}</div>`;
            }
            const checkedAttr = selected.has(item.id) ? " checked" : "";
            const checkboxHtml =
              `<input type="checkbox" class="t3-comp-mem-check"` +
              ` data-memory-pack-check="true"` +
              ` data-bubble-action="memory-pack-toggle"` +
              ` data-rule-id="${esc(item.id)}"${checkedAttr}${dis}>`;
            const contentHtml =
              input.editingRuleId === item.id
                ? `<input class="t3-comp-mem-edit-input" type="text" data-memory-edit-input="true" value="${esc(input.editDraft ?? item.text)}"${dis}>` +
                  `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="memory-save-rule" data-rule-id="${esc(item.id)}"${dis}>${esc(tr("保存", "Save"))}</button>` +
                  `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="memory-cancel-edit" data-rule-id="${esc(item.id)}"${dis}>${esc(tr("取消", "Cancel"))}</button>`
                : `<span class="t3-comp-mem-text">${esc(item.text)}</span>` +
                  `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="memory-edit-rule" data-rule-id="${esc(item.id)}"${dis}>${esc(tr("编辑", "Edit"))}</button>`;
            const deleteHtml = `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="steward-dismiss-rule" data-rule-id="${esc(item.id)}"${dis}>×</button>`;
            return `<div class="t3-comp-mem-card t3-comp-rule-card">${checkboxHtml}${badgeHtml}${contentHtml}${promote}${deleteHtml}</div>`;
          })
          .join("");

  const addRowHtml = writable
    ? `<div class="t3-comp-rule-quick-add">` +
      `<select class="t3-comp-mem-kind-select" data-memory-kind-select="true"${dis}>` +
      `<option value="redline">${esc(tr("红线", "Red line"))}</option>` +
      `<option value="goal">${esc(tr("目标", "Goal"))}</option>` +
      `<option value="preference">${esc(tr("偏好", "Preference"))}</option>` +
      `</select>` +
      `<input class="t3-comp-rule-input" type="text" data-steward-rule-input="true" value="${esc(input.ruleDraft ?? "")}" placeholder="${esc(tr("随手补一条跨会话红线或目标…", "Add a cross-chat rule or goal…"))}"${dis}>` +
      `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="steward-add-rule"${dis}>${esc(tr("记住", "Save"))}</button>` +
      `</div>`
    : "";

  return (
    `<section class="t3-comp-memory-sec t3-comp-mem-layer" data-mem-layer="1">` +
    `<h4><span>${esc(tr("第 1 层 · 项目战略卡", "Layer 1 · Project Strategy Card"))}</span>` +
    `<span class="t3-comp-mem-mode">${esc(modeLabel)}</span></h4>` +
    packBtn +
    listHtml +
    addRowHtml +
    packBtn +
    `</section>`
  );
}

function renderWorkingStateLayer(input: MemoryBookInput): string {
  const { tr, esc } = input;
  const ws =
    input.workingState ?? input.threadState?.workingState ?? EMPTY_WORKING_STATE;
  const emptyText = tr("暂无", "None");
  const rows: readonly (readonly [string, string])[] = [
    [tr("目标", "Goal"), ws.goal],
    [tr("已定决策", "Decisions"), ws.decisions],
    [tr("临时约束", "Temp constraints"), ws.constraints],
    [tr("待解问题", "Open question"), ws.openQuestion],
    [tr("下一步", "Next step"), ws.nextStep],
  ];
  const rowsHtml = rows
    .map(
      ([label, val]) =>
        `<div class="t3-comp-mem-work-row">` +
        `<span class="t3-comp-mem-work-label">${esc(label)}</span>` +
        `<span class="t3-comp-mem-work-value">${esc(val.trim() || emptyText)}</span>` +
        `</div>`,
    )
    .join("");

  const locked =
    input.lockedConstraints ?? input.threadState?.lockedConstraints ?? [];
  const lockedBody =
    locked.length > 0
      ? `<ul class="t3-comp-mem-locked-list">${locked.map((item) => `<li>${esc(item)}</li>`).join("")}</ul>`
      : `<p class="t3-comp-mem-empty">${esc(emptyText)}</p>`;

  return (
    `<section class="t3-comp-memory-sec t3-comp-mem-layer" data-mem-layer="2">` +
    `<h4>${esc(tr("第 2 层 · 当前会话工作态", "Layer 2 · Current Session Working State"))}</h4>` +
    rowsHtml +
    `<div class="t3-comp-mem-locked">` +
    `<div class="t3-comp-mem-locked-title">${esc(tr("宿主锁死红线（清空私聊不解除）", "Host-locked red lines (persist across chat clear)"))}</div>` +
    lockedBody +
    `</div>` +
    `</section>`
  );
}

function renderObservationsLayer(input: MemoryBookInput, busy: boolean): string {
  const { tr, esc } = input;
  const writable = input.localProject === true;
  const dis = busy ? " disabled" : "";
  const muted = new Set(input.mutedObservations ?? []);
  const observations = (input.observations ?? []).filter((obs) => !muted.has(obs));
  const body =
    observations.length === 0
      ? `<p class="t3-comp-mem-empty">${esc(tr("暂无观察", "No observations yet"))}</p>`
      : observations
          .map((obs) => {
            const actionsHtml = writable
              ? `<div class="t3-comp-mem-obs-actions">` +
                `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="memory-corrective-fill" data-observation-text="${esc(obs)}"${dis}>${esc(tr("生成纠偏词填入主框", "Generate corrective prompt"))}</button>` +
                `<button type="button" class="t3-comp-mem-strip-btn" data-bubble-action="memory-mute-observation" data-observation-text="${esc(obs)}"${dis}>${esc(tr("不再提醒", "Don't remind"))}</button>` +
                `</div>`
              : "";
            return `<div class="t3-comp-mem-card t3-comp-mem-obs-card"><span class="t3-comp-mem-obs-text">${esc(obs)}</span>${actionsHtml}</div>`;
          })
          .join("");

  return (
    `<section class="t3-comp-memory-sec t3-comp-mem-layer" data-mem-layer="3">` +
    `<h4>${esc(tr("第 3 层 · 监工观察", "Layer 3 · Supervisor Observations"))}</h4>` +
    body +
    `</section>`
  );
}

export function renderMemoryBookHtml(input: MemoryBookInput): string {
  const { tr, esc } = input;
  const start = `<div class="t3-comp-memory-book">${input.wikiSubNavHtml ?? ""}`;
  if (input.wikiPanelHtml !== undefined) return start + input.wikiPanelHtml + "</div>";
  const busy = input.busy === true;
  const projectHistory = renderProjectHistoryHtml(
    input.projectChatTurns ?? [],
    input.projectChatLoaded === true,
    input.localProject === true,
    busy,
    tr,
    esc,
  );
  return (
    start +
    renderPrivacyLockHeader(tr, esc) +
    renderStrategyLayer(input, busy) +
    renderWorkingStateLayer(input) +
    renderObservationsLayer(input, busy) +
    projectHistory +
    `</div>`
  );
}

export interface MemoryBookControllerDeps {
  readonly client: CompanionClient;
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly toast: (msg: string) => void;
  readonly fail: (error: unknown) => void;
  readonly repaint: () => void;
  readonly fillDraft: (
    draft: string,
    opts?: { readonly handoff?: boolean; readonly title?: string; readonly primaryLabel?: string },
  ) => Promise<void>;
  readonly addRule: (text: string, kind: string) => Promise<boolean>;
  readonly dismissRule: (id: string) => Promise<void>;
  readonly onRuleAdded: (submitted: string, target: HTMLElement) => void;
  readonly getRenderedScopeSig: () => string | null;
}

export interface MemoryBookController {
  selectedIds(): readonly string[];
  mutedObservations(): readonly string[];
  editingRuleId(): string | null;
  editDraft(): string | null;
  setEditDraft(value: string): void;
  handle(action: string, target: HTMLElement): boolean;
  reset(): void;
}

const VALID_RULE_KINDS: ReadonlySet<string> = new Set(["redline", "goal", "preference", "spec"]);

export function createMemoryBookController(deps: MemoryBookControllerDeps): MemoryBookController {
  const selected = new Set<string>();
  const muted = new Set<string>();
  let editingId: string | null = null, editDraftState: string | null = null, trackedSig: string | null = null;
  let busy = false, opSeq = 0, activeToken = 0;

  const liveSnap = (): LoadedScope | null => {
    const loaded = deps.client.loadedScope(), renderedSig = deps.getRenderedScopeSig();
    if (loaded && (renderedSig === null || renderedSig === loaded.sig) && isLiveTarget(deps.client, loaded)) {
      if (loaded.sig !== trackedSig) { trackedSig = loaded.sig; opSeq += 1; activeToken = 0; busy = false; }
      return loaded;
    }
    void deps.client.loadThread();
    return null;
  };
  const runLocked = (s: LoadedScope, fn: (alive: () => boolean) => Promise<void>): void => {
    if (busy) return;
    const token = ++opSeq;
    activeToken = token; busy = true; deps.repaint();
    const alive = (): boolean => activeToken === token && isLiveTarget(deps.client, s);
    void (async (): Promise<void> => {
      try { await fn(alive); }
      catch (e) { if (alive()) deps.fail(e); }
      finally {
        if (activeToken === token) { busy = false; activeToken = 0; if (isLiveTarget(deps.client, s)) deps.repaint(); }
      }
    })();
  };
  const attr = (target: HTMLElement, name: string, dataKey: string): string =>
    target.getAttribute?.(name) ?? target.dataset?.[dataKey] ?? "";
  const inputOf = (
    target: HTMLElement,
    attrName: string,
  ): HTMLInputElement | HTMLSelectElement | null => {
    const selector = `[${attrName}="true"]`;
    if (target.getAttribute?.(attrName) === "true") {
      return target as HTMLInputElement | HTMLSelectElement;
    }
    const found =
      target
        .closest?.(".t3-comp-memory-book, .t3-comp-bubble-dynamic, .t3-comp-bubble")
        ?.querySelector?.(selector) ?? target.ownerDocument?.querySelector?.(selector);
    return (found as HTMLInputElement | HTMLSelectElement | null) ?? null;
  };

  const handle = (action: string, target: HTMLElement): boolean => {
    switch (action) {
      case "memory-pack-toggle": {
        const id = attr(target, "data-rule-id", "ruleId");
        if (id) {
          if (selected.has(id)) selected.delete(id);
          else selected.add(id);
          deps.repaint();
        }
        return true;
      }
      case "memory-pack-selected": {
        const s = liveSnap();
        if (!s || s.remote || busy) return true;
        if (selected.size === 0) {
          deps.toast(deps.tr("先勾选至少一条战略卡再打包。", "Select at least one strategy item first."));
          return true;
        }
        const ids = [...selected];
        runLocked(s, async (alive) => {
          const res = await deps.client.applyStrategy({ op: "packHandoff", ids });
          if (!alive()) return;
          const pkg = typeof res["handoffPackage"] === "string" ? res["handoffPackage"] : "";
          if (pkg) {
            await deps.fillDraft(pkg, {
              handoff: true,
              title: deps.tr("战略卡交底包已备好", "Strategy handoff ready"),
              primaryLabel: deps.tr("一键填入：战略卡交底包", "Fill in: strategy handoff"),
            });
          } else if (alive()) {
            deps.toast(deps.tr("打包结果是空的，请先勾选条目再试。", "Nothing packed — select items first."));
          }
        });
        return true;
      }
      case "memory-edit-rule":
        editingId = attr(target, "data-rule-id", "ruleId") || null;
        editDraftState = null;
        deps.repaint();
        return true;
      case "memory-cancel-edit":
        editingId = null;
        editDraftState = null;
        deps.repaint();
        return true;
      case "memory-save-rule": {
        const s = liveSnap();
        if (!s || s.remote || busy) return true;
        const trimmed = (inputOf(target, "data-memory-edit-input")?.value ?? "").trim();
        const id = editingId;
        if (!trimmed || !id) return true;
        const kind = deps.client.state.strategyCard?.items.find((item) => item.id === id)?.kind ?? "redline";
        runLocked(s, async (alive) => {
          try {
            await deps.client.applyStrategy({ op: "update", item: { id, kind, text: trimmed } });
            if (!alive()) return;
            editDraftState = null;
            editingId = null;
          } catch (e) {
            if (alive() && companionErrorCode(e) === "REVISION_CONFLICT") {
              editDraftState = trimmed;
              await deps.client.loadStrategy();
              if (alive()) {
                deps.toast(deps.tr(
                  "战略卡刚更新过，我已刷新到最新版本——你正在改的草稿已保留，请再保存一次。",
                  "Strategy card just changed — refreshed to the latest version. Your draft is kept; please save again.",
                ));
              }
            } else {
              throw e;
            }
          }
        });
        return true;
      }
      case "memory-corrective-fill": {
        const obs = attr(target, "data-observation-text", "observationText");
        if (!obs) return true;
        void deps.fillDraft(deps.tr(
          `请纠偏并按项目战略卡重新对齐：${obs}`,
          "Please correct course against the project strategy card: " + obs,
        ));
        return true;
      }
      case "memory-mute-observation": {
        const obs = attr(target, "data-observation-text", "observationText");
        if (!obs) return true;
        const s = liveSnap();
        if (!s || s.remote) return true;
        if (muted.has(obs)) {
          deps.toast(deps.tr("这条观察已经静默过了。", "Observation already muted."));
          deps.repaint();
          return true;
        }
        if (busy) return true;
        runLocked(s, async (alive) => {
          await deps.client.callRpc("companion:ledger:forget", { term: obs }, { op: "ledger-forget", target: s });
          if (!alive()) return;
          muted.add(obs);
          deps.toast(deps.tr("这条观察已静默，以后不再提醒。", "Observation muted — you will not be reminded again."));
        });
        return true;
      }
      case "steward-add-rule": {
        const inpVal = inputOf(target, "data-steward-rule-input")?.value;
        const text = (inpVal && inpVal.length > 0 ? inpVal : undefined) ?? target.dataset?.["stewardRuleText"] ?? "";
        const submitted = text.trim();
        if (!submitted) return true;
        const s = liveSnap();
        if (!s || s.remote) return true;
        const rawKind = inputOf(target, "data-memory-kind-select")?.value ?? "";
        const kind = VALID_RULE_KINDS.has(rawKind) ? rawKind : "redline";
        void deps.addRule(text, kind).then((okAdd) => {
          if (okAdd) deps.onRuleAdded(submitted, target);
        });
        return true;
      }
      case "steward-dismiss-rule": {
        const id = attr(target, "data-rule-id", "ruleId");
        if (!id) return true;
        const s = liveSnap();
        if (!s || s.remote) return true;
        void deps.dismissRule(id);
        return true;
      }
      default:
        return false;
    }
  };

  return {
    selectedIds: () => [...selected],
    mutedObservations: () => [...muted],
    editingRuleId: () => editingId,
    editDraft: () => editDraftState,
    setEditDraft(value) { if (editingId) editDraftState = value; },
    handle,
    reset: () => {
      selected.clear(); muted.clear(); editingId = null; editDraftState = null;
      opSeq += 1; activeToken = 0; busy = false; trackedSig = null;
    },
  };
}

