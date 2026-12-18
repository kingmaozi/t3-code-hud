// Pure markup renderer, strategy candidate narrower, and approvalId cache for inline /grill cards.
// Every dynamic string passes through helpers.esc; all buttons are type="button" with no inline handlers.

import type { CompanionClient, GrillApplyInput, LoadedScope } from "./companion-client";
import {
  narrowGrillState, scopeSignatureOf,
  type CompanionGrillDecision, type CompanionGrillQuestion,
  type CompanionGrillReframe, type CompanionGrillSpec, type CompanionGrillState,
} from "./protocol-v3";
import { companionErrorCode } from "./types";

export interface GrillCardHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly busy?: boolean;
}

export interface StrategyCandidate {
  readonly kind: string;
  readonly text: string;
}

export interface GrillApprovalCache {
  idFor(scopeSig: string, digest: string): string;
  invalidate(): void;
}

const VALID_STRATEGY_KINDS: ReadonlySet<string> = new Set([
  "goal",
  "redline",
  "preference",
  "spec",
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

export function narrowStrategyCandidate(value: unknown): StrategyCandidate | null {
  if (!isRecord(value)) return null;
  const rawText = value["text"];
  if (typeof rawText !== "string" || rawText.trim().length === 0) return null;
  const rawKind = value["kind"];
  const kind =
    typeof rawKind === "string" && VALID_STRATEGY_KINDS.has(rawKind)
      ? rawKind
      : "preference";
  return { kind, text: rawText };
}

export function renderStrategyCandidateHtml(
  candidate: StrategyCandidate | null,
  saved: boolean,
  helpers: GrillCardHelpers,
): string {
  if (candidate === null) return "";
  const { tr, esc } = helpers;
  if (saved) {
    return `<span class="t3-comp-strategy-saved">${esc(tr("已记入战略卡", "Saved to strategy card"))}</span>`;
  }
  const dis = helpers.busy === true ? " disabled" : "";
  return (
    `<button type="button" class="t3-comp-strategy-candidate"` +
    ` data-bubble-action="strategy-candidate-add"` +
    ` data-strategy-kind="${esc(candidate.kind)}"` +
    ` data-strategy-text="${esc(candidate.text)}"${dis}>` +
    `${esc(tr("＋ 顺手记入项目战略卡", "+ Save to project strategy card"))}` +
    `</button>`
  );
}

export function createGrillApprovalCache(): GrillApprovalCache {
  let slot: { readonly scopeSig: string; readonly digest: string; readonly approvalId: string } | null = null;
  let seq = 0;
  return {
    idFor(scopeSig: string, digest: string): string {
      const sig = scopeSig || "none";
      const key = digest || "none";
      if (slot && slot.scopeSig === sig && slot.digest === key) return slot.approvalId;
      seq += 1;
      const approvalId = `appr-${Date.now().toString(36)}-${seq.toString(36)}`;
      slot = { scopeSig: sig, digest: key, approvalId };
      return approvalId;
    },
    invalidate(): void {
      slot = null;
    },
  };
}

function renderFoldedDecisions(
  decisions: readonly CompanionGrillDecision[],
  canEdit: boolean,
  helpers: GrillCardHelpers,
): string {
  if (decisions.length === 0) return "";
  const { tr, esc } = helpers;
  const dis = helpers.busy === true ? " disabled" : "";
  return decisions
    .map((d) => {
      const displayText = d.label || d.customText || "";
      const editBtn = canEdit
        ? `<button type="button" class="t3-comp-grill-edit" data-bubble-action="grill-edit-decision" data-question-id="${esc(d.questionId)}"${dis}>${esc(tr("修改", "Edit"))}</button>`
        : "";
      return (
        `<div class="t3-comp-grill-folded">` +
        `<span class="t3-comp-grill-folded-text">${esc(displayText)}</span>` +
        `${editBtn}` +
        `</div>`
      );
    })
    .join("");
}

function renderReframeCard(
  reframe: CompanionGrillReframe,
  helpers: GrillCardHelpers,
): string {
  const { tr, esc } = helpers;
  const dis = helpers.busy === true ? " disabled" : "";
  const summaryHtml = reframe.summary
    ? `<div class="t3-comp-grill-summary">${esc(reframe.summary)}</div>`
    : "";
  const goalHtml = reframe.goal.trim()
    ? `<div class="t3-comp-grill-goal">${esc(tr(`目标：${reframe.goal}`, `Goal: ${reframe.goal}`))}</div>`
    : "";
  const termsHtml =
    reframe.terms.length > 0
      ? `<div class="t3-comp-grill-terms">` +
        reframe.terms
          .map(
            (t) =>
              `<div class="t3-comp-grill-term">${esc(`${t.raw} → ${t.formal}`)}</div>`,
          )
          .join("") +
        `</div>`
      : "";
  const actionsHtml =
    `<div class="t3-comp-grill-actions">` +
    `<button type="button" class="t3-comp-grill-secondary" data-bubble-action="grill-direct-fast"${dis}>${esc(tr("直接快答", "Quick answer"))}</button>` +
    `<button type="button" class="t3-comp-grill-primary" data-bubble-action="grill-enter"${dis}>${esc(tr("进入逐题拍板", "Start decision flow"))}</button>` +
    `</div>`;
  return (
    `<div class="t3-comp-grill-card" data-grill-step="reframe">` +
    summaryHtml +
    goalHtml +
    termsHtml +
    actionsHtml +
    `</div>`
  );
}

function renderQuestionCard(
  q: CompanionGrillQuestion,
  helpers: GrillCardHelpers,
): string {
  const { tr, esc } = helpers;
  const dis = helpers.busy === true ? " disabled" : "";
  const headerHtml = `<div class="t3-comp-grill-header">${esc(`${q.index}/${q.total}`)}</div>`;
  const questionHtml = `<div class="t3-comp-grill-question">${esc(q.question)}</div>`;
  const optionsHtml =
    `<div class="t3-comp-grill-options">` +
    q.options
      .map((opt) => {
        const optionText =
          opt.label +
          (opt.recommended ? ` · ${tr("推荐", "Recommended")}` : "") +
          (opt.tradeOff.trim() ? ` — ${opt.tradeOff}` : "");
        return `<button type="button" class="t3-comp-grill-option${opt.recommended ? " is-recommended" : ""}" data-bubble-action="grill-answer" data-question-id="${esc(q.id)}" data-choice-id="${esc(opt.id)}"${dis}>${esc(optionText)}</button>`;
      })
      .join("") +
    `</div>`;
  const customHtml =
    q.allowCustom !== false
      ? `<div class="t3-comp-grill-custom">` +
        `<input class="t3-comp-grill-custom-input" type="text" data-grill-custom-input="true" placeholder="${esc(tr("输入自定义答案…", "Enter custom answer…"))}"${dis}>` +
        `<button type="button" class="t3-comp-grill-secondary" data-bubble-action="grill-custom-answer" data-question-id="${esc(q.id)}"${dis}>${esc(tr("用我写的答案", "Use my answer"))}</button>` +
        `</div>`
      : "";
  const fastHtml =
    `<div class="t3-comp-grill-actions">` +
    `<button type="button" class="t3-comp-grill-secondary" data-bubble-action="grill-direct-fast"${dis}>${esc(tr("直接快答", "Quick answer"))}</button>` +
    `</div>`;
  return (
    `<div class="t3-comp-grill-card" data-grill-step="question">` +
    headerHtml +
    questionHtml +
    optionsHtml +
    customHtml +
    fastHtml +
    `</div>`
  );
}

function renderSpecListSection(
  label: string,
  items: readonly string[],
  esc: (value: unknown) => string,
): string {
  const nonEmpty = items.filter((item) => item.trim().length > 0);
  if (nonEmpty.length === 0) return "";
  const listHtml = nonEmpty.map((item) => `<li>${esc(item)}</li>`).join("");
  return (
    `<div class="t3-comp-grill-spec-sec">` +
    `<div class="t3-comp-grill-spec-label">${esc(label)}</div>` +
    `<ul>${listHtml}</ul>` +
    `</div>`
  );
}

function renderReviewCard(
  spec: CompanionGrillSpec,
  helpers: GrillCardHelpers,
): string {
  const { tr, esc } = helpers;
  const dis = helpers.busy === true ? " disabled" : "";
  const goalHtml = spec.goal.trim()
    ? `<div class="t3-comp-grill-spec-sec">` +
      `<div class="t3-comp-grill-spec-label">${esc(tr("目标", "Goal"))}</div>` +
      `<div class="t3-comp-grill-spec-value">${esc(spec.goal)}</div>` +
      `</div>`
    : "";
  const invariantsHtml = renderSpecListSection(
    tr("核心底线", "Core invariants"),
    spec.invariants,
    esc,
  );
  const nonGoalsHtml = renderSpecListSection(
    tr("明确不做", "Non-goals"),
    spec.nonGoals,
    esc,
  );
  const contractHtml = spec.contract.trim()
    ? `<div class="t3-comp-grill-spec-sec">` +
      `<div class="t3-comp-grill-spec-label">${esc(tr("契约", "Contract"))}</div>` +
      `<div class="t3-comp-grill-spec-value">${esc(spec.contract)}</div>` +
      `</div>`
    : "";
  const acceptanceHtml = renderSpecListSection(
    tr("验收标准", "Acceptance criteria"),
    spec.acceptance,
    esc,
  );
  const actionsHtml =
    `<div class="t3-comp-grill-actions">` +
    `<button type="button" class="t3-comp-grill-secondary" data-bubble-action="grill-back"${dis}>${esc(tr("返回修改", "Back to edit"))}</button>` +
    `<button type="button" class="t3-comp-grill-primary" data-bubble-action="grill-approve"${dis}>${esc(tr("拍板开工 → 填入主框", "Approve → Fill composer"))}</button>` +
    `</div>`;
  return (
    `<div class="t3-comp-grill-card t3-comp-grill-spec" data-grill-step="review">` +
    goalHtml +
    invariantsHtml +
    nonGoalsHtml +
    contractHtml +
    acceptanceHtml +
    actionsHtml +
    `</div>`
  );
}

function renderPackageStatus(helpers: GrillCardHelpers): string {
  const { tr, esc } = helpers;
  const dis = helpers.busy === true ? " disabled" : "";
  return (
    `<div class="t3-comp-grill-package">` +
    `<span>${esc(tr("已拍板并记入项目战略卡", "Approved and saved to project strategy card"))}</span>` +
    `<button type="button" class="t3-comp-grill-primary" data-bubble-action="grill-fill-package"${dis}>${esc(tr("填入主框", "Fill composer"))}</button>` +
    `<button type="button" class="t3-comp-grill-secondary" data-bubble-action="grill-restart"${dis}>${esc(tr("开启新拍板", "Start new decision"))}</button>` +
    `</div>`
  );
}

export function renderGrillCardsHtml(
  grill: CompanionGrillState | null | undefined,
  helpers: GrillCardHelpers,
): string {
  if (!grill) return "";
  const canEdit =
    grill.step === "question" ||
    grill.step === "review" ||
    grill.step === "reframe";
  const folded = renderFoldedDecisions(grill.decisions, canEdit, helpers);
  if (grill.step === "idle") return folded;
  if (grill.step === "reframe" && grill.reframe) {
    return folded + renderReframeCard(grill.reframe, helpers);
  }
  if (grill.step === "question" && grill.currentQuestion) {
    return folded + renderQuestionCard(grill.currentQuestion, helpers);
  }
  if (grill.step === "review" && grill.spec) {
    return folded + renderReviewCard(grill.spec, helpers);
  }
  if (
    grill.step === "package_ready" ||
    (grill.step === "approved" && Boolean(grill.handoffPackage))
  ) {
    return folded + renderPackageStatus(helpers);
  }
  return folded;
}

export interface GrillControllerDeps {
  readonly client: CompanionClient;
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
  readonly toast: (msg: string) => void;
  readonly fail: (error: unknown) => void;
  readonly repaint: () => void;
  readonly fillDraft: (draft: string, opts?: { readonly handoff?: boolean; readonly title?: string; readonly primaryLabel?: string }) => Promise<void>;
  readonly runGrillAnalyze: (text?: string) => void;
}
export interface GrillController {
  render(grill: CompanionGrillState | null | undefined, busy: boolean): string;
  isBusy(): boolean;
  setCandidate(candidate: StrategyCandidate | null): void;
  candidateHtml(): string;
  handle(action: string, target: HTMLElement): boolean;
  reset(): void;
}
export function createGrillController(deps: GrillControllerDeps): GrillController {
  let busy = false;
  let opSeq = 0;
  let activeToken = 0;
  let trackedSig: string | null = null;
  const approvalCache = createGrillApprovalCache();
  let candidate: StrategyCandidate | null = null;
  let candidateSaved = false;

  const snap = (): LoadedScope | null => deps.client.loadedScope();
  const isLive = (s: LoadedScope | null): s is LoadedScope => {
    if (!s || deps.client.epoch() !== s.atEpoch) return false;
    const cur = deps.client.scopeNow();
    return cur.ok && cur.remote === s.remote && scopeSignatureOf(cur.scope) === s.sig;
  };
  const liveSnap = (): LoadedScope | null => {
    const s = snap();
    if (isLive(s)) return s;
    void deps.client.loadThread(); return null;
  };
  const attr = (target: HTMLElement, name: string, dataKey: string): string =>
    target.getAttribute?.(name) ?? target.dataset?.[dataKey] ?? "";
  const handoffOpts = () => ({
    handoff: true,
    title: deps.tr("拍板交底包已备好", "Approved handoff ready"),
    primaryLabel: deps.tr("一键填入：拍板交底包", "Fill in: approved handoff"),
  });
  const runLive = (fn: (s: LoadedScope) => Promise<void>): void => {
    const s = liveSnap();
    if (s && s.sig !== trackedSig) {
      trackedSig = s.sig;
      opSeq += 1;
      activeToken = opSeq;
      busy = false;
      approvalCache.invalidate();
    }
    if (busy || !s) return;
    const token = ++opSeq;
    activeToken = token;
    busy = true; deps.repaint();
    void (async (): Promise<void> => {
      try { await fn(s); }
      catch (e) { if (isLive(s)) deps.fail(e); }
      finally { if (activeToken === token) { busy = false; deps.repaint(); } }
    })();
  };
  const runOp = (
    input: GrillApplyInput,
    opts?: { readonly invalidate?: boolean; readonly afterAnswer?: boolean; readonly afterGrill?: string },
  ): void => {
    runLive(async (s) => {
      if (opts?.invalidate) approvalCache.invalidate();
      const res = await deps.client.applyGrill(input);
      if (!isLive(s)) return;
      const g = narrowGrillState(res["grill"]);
      if (opts?.afterAnswer) {
        approvalCache.invalidate();
        if (g.step === "question") deps.runGrillAnalyze();
      } else if (opts?.afterGrill !== undefined && g.step === "question") {
        deps.runGrillAnalyze(opts.afterGrill);
      }
    });
  };

  const handle = (action: string, target: HTMLElement): boolean => {
    const grill = deps.client.state.threadState?.grill;
    const rev = grill ? { grillRevision: grill.grillRevision } : {};
    const reconfirmText = () =>
      deps.tr(
        "请重新确认已修改的问题及后续决策，并继续逐题拍板。",
        "Please re-confirm the edited question and following decisions, then continue the decision flow.",
      );
    switch (action) {
      case "grill-answer": {
        const questionId = attr(target, "data-question-id", "questionId");
        const choiceId = attr(target, "data-choice-id", "choiceId");
        const opt = grill?.currentQuestion?.options.find((o) => o.id === choiceId);
        runOp({ op: "answer", questionId, choiceId, ...(opt ? { label: opt.label } : {}), ...rev }, { afterAnswer: true });
        return true;
      }
      case "grill-custom-answer": {
        const questionId = attr(target, "data-question-id", "questionId");
        const sel = '[data-grill-custom-input="true"]';
        const inp = (
          target.closest?.(".t3-comp-grill-card")?.querySelector?.(sel) ??
          target.closest?.(".t3-comp-bubble-dynamic")?.querySelector?.(sel) ??
          target.ownerDocument?.querySelector?.(sel)
        ) as HTMLInputElement | null;
        const customText = (typeof inp?.value === "string" ? inp.value : "").trim();
        if (!customText) { deps.toast(deps.tr("先写一句你的答案，我再帮你拍板。", "Write your answer first.")); return true; }
        runOp({ op: "answer", questionId, customText, ...rev }, { afterAnswer: true });
        return true;
      }
      case "grill-direct-fast": runOp({ op: "directFastAnswer", ...rev }, { invalidate: true }); return true;
      case "grill-back": runOp({ op: "back", ...rev }, { invalidate: true, afterGrill: reconfirmText() }); return true;
      case "grill-edit-decision":
        runOp(
          { op: "editDecision", questionId: attr(target, "data-question-id", "questionId"), ...rev },
          { invalidate: true, afterGrill: reconfirmText() },
        );
        return true;
      case "grill-restart": runOp({ op: "start" }, { invalidate: true }); return true;
      case "grill-enter": if (!busy) deps.runGrillAnalyze(); return true;
      case "grill-fill-package":
        if (!busy && grill?.handoffPackage) void deps.fillDraft(grill.handoffPackage, handoffOpts());
        return true;
      case "grill-approve": {
        if (!grill?.spec) return true;
        const spec = grill.spec, grillRevision = grill.grillRevision;
        runLive(async (s) => {
          const cardRev = () => deps.client.state.strategyCard?.revision;
          let projRev = cardRev();
          if (projRev === undefined) {
            await deps.client.loadStrategy();
            if (!isLive(s)) return;
            projRev = cardRev();
            if (projRev === undefined) {
              deps.toast(deps.tr("战略卡版本还没加载好，已刷新失败，请稍后再试拍板。", "Strategy card version is not loaded yet — please retry approval shortly."));
              return;
            }
          }
          const approvalId = approvalCache.idFor(s.sig, spec.digest);
          let res: Record<string, unknown>;
          try {
            res = await deps.client.applyGrill({
              op: "approve", approvalId, approvedSpecDigest: spec.digest, grillRevision, projectBaseRevision: projRev,
            });
          } catch (e) {
            if (companionErrorCode(e) === "REVISION_CONFLICT" && isLive(s)) {
              await deps.client.loadStrategy();
              await deps.client.loadThread();
              if (isLive(s)) {
                deps.toast(deps.tr("战略卡刚更新过，我已刷新到最新版本，请再拍板一次。", "Strategy card just changed — refreshed to the latest version. Please approve again."));
              }
              return;
            }
            throw e;
          }
          if (!isLive(s)) return;
          approvalCache.invalidate();
          const pkg = typeof res["handoffPackage"] === "string" && res["handoffPackage"]
            ? res["handoffPackage"] : (deps.client.state.threadState?.grill?.handoffPackage ?? "");
          if (!pkg) { if (isLive(s)) deps.fail(new Error("COMPANION_UNAVAILABLE")); return; }
          await deps.fillDraft(pkg, handoffOpts());
        });
        return true;
      }
      case "strategy-candidate-add": {
        if (!candidate || candidateSaved) return true;
        const kind = attr(target, "data-strategy-kind", "strategyKind") || candidate.kind;
        const text = attr(target, "data-strategy-text", "strategyText") || candidate.text;
        runLive(async (s) => {
          await deps.client.applyStrategy({ op: "add", item: { kind, text } });
          if (!isLive(s)) return;
          candidateSaved = true;
          deps.toast(deps.tr("已记入项目战略卡", "Saved to the strategy card"));
        });
        return true;
      }
      default: return false;
    }
  };

  return {
    render: (grill, externalBusy) => renderGrillCardsHtml(grill, { tr: deps.tr, esc: deps.esc, busy: externalBusy || busy }),
    isBusy: () => busy,
    setCandidate: (c) => { candidate = c; candidateSaved = false; },
    candidateHtml: () => renderStrategyCandidateHtml(candidate, candidateSaved, { tr: deps.tr, esc: deps.esc, busy }),
    handle,
    reset: () => {
      opSeq += 1; activeToken = opSeq; busy = false; trackedSig = null;
      approvalCache.invalidate(); candidate = null; candidateSaved = false;
    },
  };
}
