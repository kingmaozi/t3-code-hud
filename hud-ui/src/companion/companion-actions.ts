// Plugin action handlers (click/input/change) for drawer + settings panes.

import type { PluginActionHandlerEntry, PluginContext } from "../drawer/types";
import { applyBotSkillsChange, botSkillSettingId, buildBackendSwitchPatch, capCustomRules, clampMaxRounds, clampTimeoutSecs } from "./settings-tab";
import {
  clampAdvisorInt, companionErrorCode, isRecord, narrowAdvisorAdvice, narrowBackend, narrowProbeResult,
  narrowProjectBrief, narrowRedactionOutcome, narrowStrategyCard, narrowSupervisionPreferences, SYMPTOM_KINDS,
  type CompanionAdvisorLimitKey, type CompanionAdvisorSettings, type CompanionClaim, type CompanionSettings, type CompanionSupervisionPreferences, type CompanionSymptomKind,
} from "./types";
import { staleError, type CompanionClient, type CompanionViewState, type LoadedScope, type SettingsUpdate } from "./companion-client";
import { scopeSignatureOf } from "./protocol-v3";
import { narrowChatHistory } from "./chat-history";

type SupervisionPreferencePatch = { readonly sensitivity: CompanionSupervisionPreferences["sensitivity"] } | { readonly tabLength: CompanionSupervisionPreferences["tabLength"] } | { readonly symptom: CompanionSymptomKind; readonly enabled: boolean };
function mergeSupervisionPreference(latest: Record<string, unknown>, patch: SupervisionPreferencePatch): Record<string, unknown> {
  const base = narrowSupervisionPreferences(latest), enabledSymptoms = { ...base.enabledSymptoms };
  if ("symptom" in patch) enabledSymptoms[patch.symptom] = patch.enabled;
  return { ...(isRecord(latest) ? latest : {}), sensitivity: "sensitivity" in patch ? patch.sensitivity : base.sensitivity, tabLength: "tabLength" in patch ? patch.tabLength : base.tabLength, enabledSymptoms };
}
interface ScopeTokenTarget { readonly getAttribute?: (name: string) => string | null; readonly dataset?: Readonly<Record<string, string | undefined>>; }
function matchesBoundStrategyScope(client: CompanionClient, target: ScopeTokenTarget): boolean {
  const attr = typeof target.getAttribute === "function" ? target.getAttribute("data-strategy-scope") : null;
  const ds = target.dataset?.["strategyScope"], token = typeof attr === "string" && attr ? attr : (typeof ds === "string" ? ds : "");
  if (!token) return true;
  const cur = client.scopeNow();
  return token === (cur.ok ? encodeURIComponent(scopeSignatureOf(cur.scope)) : "");
}
function isLiveTarget(client: CompanionClient, target: LoadedScope): boolean {
  const cur = client.scopeNow();
  return client.epoch() === target.atEpoch && cur.ok && cur.remote === target.remote && scopeSignatureOf(cur.scope) === target.sig;
}

type RuleChange = { op: "add"; item: { kind: "redline" | "goal"; text: string } } | { op: "remove"; id: string };
export async function applyStrategyRule(client: CompanionClient, target: LoadedScope, change: RuleChange): Promise<void> {
  const card = client.state.strategyCard;
  if (!card || !client.isProtocolV3() || (change.op === "remove" && !card.items.some((item) => item.id === change.id))) throw staleError();
  try {
    await client.callRpc("companion:strategy:apply", { ...change, baseRevision: card.revision }, { target });
  } catch (error) {
    if (companionErrorCode(error) === "REVISION_CONFLICT" && isLiveTarget(client, target)) await client.loadStrategy();
    throw error;
  }
}

export function claimRule(claim: CompanionClaim): { kind: "redline" | "goal"; text: string } {
  return { kind: claim.kind === "prohibition" || claim.polarity === "forbid" ? "redline" : "goal", text: claim.text };
}

export interface BubbleMemoryActionsDeps {
  readonly tr: (zh: string, en: string) => string; readonly client: CompanionClient;
  readonly isDisposed: () => boolean; readonly isConfigBusy: () => boolean; readonly isBusy: () => boolean;
  readonly getRenderedScopeSig: () => string | null;
  readonly toast: (msg: string) => void; readonly fail: (error: unknown) => void; readonly repaint: () => void;
  readonly preemptAutoAnalyze?: (alive: () => boolean) => Promise<boolean>;
  readonly onChatClearConfirmed?: () => void; readonly onChatCleared?: () => void;
}
export interface BubbleMemoryActions {
  clearChatHistory(): Promise<void>; loadProjectChatHistory(): Promise<void>;
  addRule(text: string, kind?: string): Promise<boolean>; dismissRule(id: string): Promise<void>; isBusy(): boolean;
}
const BUBBLE_RULE_KINDS: ReadonlySet<string> = new Set(["goal", "redline", "preference", "spec"]);
export function createBubbleMemoryActions(deps: BubbleMemoryActionsDeps): BubbleMemoryActions {
  const { tr, client } = deps;
  let busy = false;
  const sameTarget = (snap: LoadedScope): boolean => !deps.isDisposed() && isLiveTarget(client, snap);
  const snapshot = (): LoadedScope | null => {
    const loaded = client.loadedScope(), renderedSig = deps.getRenderedScopeSig();
    if (loaded && renderedSig && renderedSig === loaded.sig && sameTarget(loaded)) return loaded;
    void client.loadThread();
    return null;
  };
  const blocked = (): boolean => busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy();
  const runGuarded = async (snap: LoadedScope, fn: () => Promise<void>, beforePreempt?: () => void): Promise<void> => {
    busy = true; deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      beforePreempt?.();
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!sameTarget(snap)) return;
      await fn();
    } catch (error) {
      if (sameTarget(snap)) { deps.fail(error); deps.repaint(); }
    } finally { busy = false; deps.repaint(); }
  };

  const addRule = async (text: string, kind?: string): Promise<boolean> => {
    if (blocked()) return false;
    const trimmed = text.trim();
    if (!trimmed) return false;
    const snap = snapshot();
    if (!snap || snap.remote || !client.isProtocolV3()) return false;
    const ruleKind = kind && BUBBLE_RULE_KINDS.has(kind) ? kind : "redline";
    let added = false;
    await runGuarded(snap, async () => {
      await client.applyStrategy({ op: "add", item: { kind: ruleKind, text: trimmed } });
      if (!sameTarget(snap)) return;
      deps.toast(tr("已记入跨会话项目红线", "Saved to cross-chat project rules"));
      deps.repaint(); added = true;
    });
    return added;
  };

  const dismissRule = async (id: string): Promise<void> => {
    if (blocked() || !id) return;
    const snap = snapshot();
    if (!snap || snap.remote || !client.state.strategyCard?.items.some((r) => r.id === id) || !client.isProtocolV3()) return;
    await runGuarded(snap, async () => {
      await client.applyStrategy({ op: "remove", id });
      if (sameTarget(snap)) deps.repaint();
    });
  };

  const clearChatHistory = async (): Promise<void> => {
    if (blocked()) return;
    const snap = snapshot();
    if (!snap) return;
    await runGuarded(snap, async () => {
      await client.callRpc("companion:chat:clear", snap.remote ? {} : { allThreads: true }, { op: "steward-chat-clear", target: snap });
      if (!sameTarget(snap)) return;
      client.state.chatTurns = []; client.state.projectChatTurns = [];
      client.state.projectChatLoaded = false; client.state.lastFinal = null;
      deps.onChatCleared?.();
      deps.toast(tr("已开启新话题（项目记忆和红线都保留着）", "Started a new topic (project memory and rules are kept)"));
      deps.repaint();
    }, () => deps.onChatClearConfirmed?.());
  };

  const loadProjectChatHistory = async (): Promise<void> => {
    if (blocked()) return;
    const snap = snapshot();
    if (!snap || snap.remote) return;
    await runGuarded(snap, async () => {
      const res = await client.callRpc("companion:chat:history", { allThreads: true, limit: 30 }, { op: "steward-project-chat", target: snap });
      if (!sameTarget(snap)) return;
      client.state.projectChatTurns = narrowChatHistory(res["turns"]);
      client.state.projectChatLoaded = true;
      deps.repaint();
    });
  };

  return { clearChatHistory, loadProjectChatHistory, addRule, dismissRule, isBusy: () => busy };
}

export interface CompanionActionsDeps {
  readonly ctx: PluginContext;
  readonly state: CompanionViewState;
  readonly client: CompanionClient;
  readonly loadEvidence: (refOrMessageId: string, byNode?: boolean) => Promise<void>;
  readonly fillDraft: (draft: string) => Promise<void>;
  readonly runAnalyze: (mode: "verdict" | "translate_question", text?: string) => Promise<void>;
  readonly runRewrite: (text: string) => Promise<void>;
  readonly runAdvisor?: (opts: { readonly automatic: boolean; readonly trigger?: string; readonly question?: string }) => Promise<void>;
  readonly toggleMute: () => Promise<void>;
  readonly toggleSupervise: (next: boolean) => Promise<void>;
  readonly setAutopilot: (on: boolean) => Promise<boolean>;
  readonly fail: (error: unknown) => void;
  readonly renderPanes: (explicit?: boolean) => void;
  readonly syncMascot: () => void;
}

export type CompanionActions = Omit<PluginActionHandlerEntry, "pluginId">;

function inputValue(target: HTMLElement): string {
  const v = (target as HTMLInputElement).value;
  return typeof v === "string" ? v : "";
}

export async function packHandoffBrief(
  client: CompanionClient,
  opts: { readonly alive?: () => boolean; readonly allowBriefFallback?: boolean } = {},
): Promise<string> {
  const { state } = client, atEpoch = client.epoch(), allowFallback = opts.allowBriefFallback !== false;
  const isAlive = (): boolean => atEpoch === client.epoch() && opts.alive?.() !== false;
  const fallbackBriefGet = async (): Promise<string> => {
    const built = client.scopeNow();
    if (!allowFallback || !built.ok || built.remote) return "";
    const atSeq = client.briefWriteSeq();
    const res = await client.callRpc("companion:brief:get", {}, { op: "brief-get" });
    if (!isAlive()) return "";
    const markdown = typeof res["markdown"] === "string" ? res["markdown"] : "";
    if (atSeq === client.briefWriteSeq()) { state.brief = narrowProjectBrief(res["brief"]); state.briefMarkdown = markdown; }
    return markdown;
  };
  if (client.isProtocolV3()) {
    const fetchCard = async () => {
      const res = await client.callRpc("companion:strategy:get", {}, { op: "strategy-get" });
      if (!isAlive()) return null;
      const card = narrowStrategyCard(res);
      state.strategyCard = card;
      if (state.threadState) state.threadState = { ...state.threadState, strategySummary: { ...state.threadState.strategySummary, mode: card.mode, revision: card.revision, count: card.items.length } };
      return card;
    };
    let card = await fetchCard();
    if (!isAlive()) return "";
    if (card && card.items.length > 0) {
      const sendPack = (c: NonNullable<typeof card>) =>
        client.callRpc("companion:strategy:apply", { baseRevision: c.revision, op: "packHandoff", ids: c.items.map((i) => i.id) }, { op: "pack-handoff" });
      let req = sendPack(card), atSeq = client.briefWriteSeq(), res: Record<string, unknown>;
      try {
        res = await req;
      } catch (err) {
        if (companionErrorCode(err) !== "REVISION_CONFLICT" || !isAlive()) throw err;
        card = await fetchCard();
        if (!isAlive()) return "";
        if (!card || card.items.length === 0) return allowFallback ? fallbackBriefGet() : "";
        req = sendPack(card); atSeq = client.briefWriteSeq(); res = await req;
      }
      if (!isAlive()) return "";
      const pkg = typeof res["handoffPackage"] === "string" ? res["handoffPackage"] : "";
      if (atSeq === client.briefWriteSeq() && pkg) state.briefMarkdown = pkg;
      return pkg;
    }
  }
  return allowFallback ? fallbackBriefGet() : "";
}

export function createCompanionActions(deps: CompanionActionsDeps): CompanionActions {
  const { ctx, state, client } = deps;
  const tr = ctx.tr;
  const callRpc = client.callRpc;

  const withBusy = async (op: string, work: () => Promise<void>): Promise<void> => {
    const epoch = client.epoch();
    state.busyOp = op;
    deps.syncMascot(); deps.renderPanes();
    try {
      await work();
    } catch (e) {
      if (epoch === client.epoch()) deps.fail(e);
    } finally {
      if (epoch === client.epoch()) {
        state.busyOp = null;
        deps.renderPanes();
        deps.syncMascot();
      }
    }
  };

  const applyBrief = (res: Record<string, unknown>, expectedWriteSeq?: number): void => {
    if (expectedWriteSeq !== undefined && expectedWriteSeq !== client.briefWriteSeq()) return;
    state.brief = narrowProjectBrief(res["brief"]);
    state.briefMarkdown = typeof res["markdown"] === "string" ? res["markdown"] : state.briefMarkdown;
    const advice = narrowAdvisorAdvice(res["advice"]);
    if (advice) state.lastAdvice = advice;
    deps.renderPanes();
  };
  const briefCall = (op: string, action: Parameters<typeof callRpc>[0], extra: Record<string, unknown>): void => {
    void withBusy(op, async () => {
      const atEpoch = client.epoch();
      const req = callRpc(action, extra, { op });
      const atBriefSeq = client.briefWriteSeq();
      const res = await req;
      if (atEpoch !== client.epoch() || ctx.isDisposed()) return;
      applyBrief(res, atBriefSeq);
    });
  };

  const editStrategy = (change: Parameters<typeof applyStrategyRule>[2]): void => {
    const target = client.loadedScope();
    if (!target || !isLiveTarget(client, target)) { void client.loadThread(); return; }
    void withBusy("strategy", () => applyStrategyRule(client, target, change));
  };
  const click: Record<string, (target: HTMLElement, id: string | undefined, event: Event) => void> = {
    "companion-brief-refresh": () => {
      if (state.busyOp === "brief-refresh") return;
      void withBusy("brief-refresh", async () => {
        const atEpoch = client.epoch();
        await packHandoffBrief(client, { alive: () => atEpoch === client.epoch() && !ctx.isDisposed() });
        if (atEpoch === client.epoch() && !ctx.isDisposed()) deps.renderPanes();
      });
    },
    "companion-brief-copy": () => {
      if (!state.briefMarkdown) return;
      void ctx.copyText(state.briefMarkdown).then(() => ctx.toast(tr("交接单已复制，去新对话粘贴即可。", "Handoff brief copied — paste it into a new chat."))).catch(() => undefined);
    },
    "companion-brief-promote-text": () => {
      const text = state.briefRuleText.trim();
      if (!text) return;
      state.briefRuleText = "";
      editStrategy({ op: "add", item: { kind: "redline", text } });
    },
    "companion-brief-promote-claim": (target, id) => {
      const claimId = id || target.dataset?.id || "";
      if (!claimId) return;
      const claim = state.claims.find(c => c.id === claimId);
      if (claim) editStrategy({ op: "add", item: claimRule(claim) });
    },
    "companion-brief-dismiss": (target, id) => {
      const itemId = id || target.dataset?.id || "";
      if (!itemId) return;
      editStrategy({ op: "remove", id: itemId });
    },
    "companion-advisor-run": () => {
      if (deps.runAdvisor) void deps.runAdvisor({ automatic: false });
      else briefCall("advisor-run", "companion:advisor:run", { automatic: false });
    },
    "companion-advisor-fill": () => {
      const draft = state.lastAdvice?.draftPrompt ?? null;
      if (draft) void deps.fillDraft(draft);
    },
    "companion-refresh": () => { void client.loadThread(); },
    "companion-analyze": () => { void deps.runAnalyze("verdict"); },
    "companion-translate-question": () => { void deps.runAnalyze("translate_question", state.lastFinal?.text || undefined); },
    "companion-rewrite-submit": () => { void deps.runRewrite(state.rewriteText); },
    "companion-fill-draft": () => {
      const draft = state.lastFinal?.suggested_reply ?? state.lastFinal?.primary_action?.draft_prompt ?? null;
      if (draft) void deps.fillDraft(draft);
    },
    "companion-supervise-start": () => { void deps.toggleSupervise(true); },
    "companion-supervise-stop": () => { void deps.toggleSupervise(false); },
    "companion-mute-toggle": () => { void deps.toggleMute(); },
    "companion-ledger-confirm": (target, id) => {
      const claimId = id || target.dataset?.id || "";
      if (!claimId) return;
      void (async (): Promise<void> => {
        const epoch = client.epoch();
        state.busyOp = "ledger-confirm";
        try {
          await callRpc("companion:ledger:confirm", { id: claimId }, { op: "ledger-confirm" });
          if (epoch !== client.epoch()) return;
          state.errorText = "";
          await client.loadThread();
        } catch (e) {
          if (epoch !== client.epoch()) return;
          if (companionErrorCode(e) === "REVISION_CONFLICT") {
            await client.loadThread();
            if (epoch !== client.epoch() || ctx.isDisposed()) return;
            state.errorText = tr("账本刚更新过，我已刷新——请再确认一次。", "Ledger just changed — refreshed. Please confirm again.");
          } else {
            deps.fail(e);
          }
        } finally {
          if (epoch === client.epoch()) {
            state.busyOp = null;
            deps.renderPanes();
            deps.syncMascot();
          }
        }
      })();
    },
    "companion-ledger-forget": (target) => {
      const term = target.dataset?.term || "";
      if (!term) return;
      void withBusy("ledger-forget", async () => {
        await callRpc("companion:ledger:forget", { term }, { op: "ledger-forget" });
        await client.loadThread();
        ctx.toast(tr("已忘掉这条。", "Forgotten."));
      });
    },
    "companion-ledger-forget-term": () => {
      const term = state.forgetTerm.trim();
      if (!term) return;
      void withBusy("ledger-forget", async () => {
        await callRpc("companion:ledger:forget", { term }, { op: "ledger-forget" });
        state.forgetTerm = "";
        await client.loadThread();
      });
    },
    "companion-evidence": (_target, id) => { if (id) void deps.loadEvidence(id); },
    "companion-evidence-read": (_target, id) => {
      const claim = state.claims.find((c) => c.id === id);
      if (claim?.sourceMessageId) void deps.loadEvidence(claim.sourceMessageId);
      else if (id) void deps.loadEvidence(id, true);
    },
    "companion-probe": () => {
      void withBusy("probe", async () => {
        const settings = state.settings;
        const res = await callRpc("companion:probe", {}, { op: "probe" });
        if (settings !== state.settings) return;
        state.probeResult = narrowProbeResult(res);
        if (state.probeResult?.route) state.route = state.probeResult.route;
        deps.renderPanes();
      });
    },
    "companion-redaction-test": () => {
      void withBusy("redaction-test", async () => {
        const res = await callRpc("companion:redaction:test", { text: state.redactionTestText }, { scoped: false, op: "redaction-test" });
        state.redactionOutcome = narrowRedactionOutcome(res);
        deps.renderPanes();
      });
    },
    "companion-rule-add": () => {
      const prefix = state.rulePrefix.trim();
      if (!state.settings || !prefix || state.savingRule || state.settings.redaction.customRules.length >= 32) return;
      const action = state.ruleAction === "Block" || state.ruleAction === "Allow" ? state.ruleAction : "Mask";
      state.rulePrefix = "";
      state.ruleAction = "Mask";
      state.savingRule = true;
      deps.renderPanes(true);
      void client.saveSettings(current => ({
        redaction: { customRules: capCustomRules([...current.redaction.customRules, { Prefix: { prefix, action } }]) },
      })).finally(() => { state.savingRule = false; deps.renderPanes(); });
    },
    "companion-rule-del": (_target, id) => {
      const index = Number(id);
      const rule = state.settings?.redaction.customRules[index];
      if (!rule) return;
      void client.saveSettings(current => {
        const rules = [...current.redaction.customRules];
        const match = rules.findIndex(r => JSON.stringify(r) === JSON.stringify(rule));
        if (match >= 0) rules.splice(match, 1);
        return { redaction: { customRules: rules } };
      });
    },
    "companion-set-mode": (el, id) => {
      const mode = (typeof el.getAttribute === "function" ? el.getAttribute("data-mode") : null) ?? el.dataset?.["mode"] ?? (id === "stable" || id === "active" ? id : "");
      if ((mode !== "stable" && mode !== "active") || !matchesBoundStrategyScope(client, el)) return;
      const scope = client.loadedScope();
      if (!scope || scope.remote || !client.isProtocolV3()) { ctx.toast(tr("远端会话只读：项目模式请在本机项目会话中修改。", "Remote sessions are read-only — change project mode in a local session.")); return; }
      void client.applyStrategy({ op: "setMode", mode }).then(() => { if (isLiveTarget(client, scope)) deps.renderPanes(); }, (e) => { if (isLiveTarget(client, scope)) deps.fail(e); });
    },
    "companion-export-strategy": () => {
      const emptyToast = (): void => { ctx.toast(tr("项目战略卡为空，暂无需导出", "Project strategy card is empty — nothing to export.")); };
      if (state.strategyCard && state.strategyCard.items.length === 0) { emptyToast(); return; }
      const atEpoch = client.epoch();
      void packHandoffBrief(client, { alive: () => atEpoch === client.epoch() && !ctx.isDisposed(), allowBriefFallback: false }).then(async (md) => {
        if (atEpoch !== client.epoch() || ctx.isDisposed()) return;
        if (!md) { emptyToast(); return; }
        await ctx.copyText(md);
        if (atEpoch === client.epoch() && !ctx.isDisposed()) ctx.toast(tr("已复制脱敏战略卡，去新对话粘贴即可。", "Redacted strategy card copied — paste it into a new chat."));
      }).catch((e) => { if (atEpoch === client.epoch() && !ctx.isDisposed()) deps.fail(e); });
    },
  };

  const input = (event: Event): boolean => {
    const target = event.target as HTMLInputElement | null;
    if (!target || !("name" in target)) return false;
    const name = target.name;
    if (name === "companionRewriteText") state.rewriteText = inputValue(target);
    else if (name === "companionForgetTerm") state.forgetTerm = inputValue(target);
    else if (name === "companionRedTestText") state.redactionTestText = inputValue(target);
    else if (name === "companionRulePrefix") state.rulePrefix = inputValue(target);
    else if (name === "companionRuleAction") state.ruleAction = inputValue(target);
    else if (name === "companionBriefRule") state.briefRuleText = inputValue(target);
    else return false;
    return true;
  };
  const change = (event: Event): boolean => {
    const target = event.target as (HTMLInputElement & HTMLSelectElement) | null;
    const settings = state.settings;
    if (!target || !settings) return false;
    const name = target.name;
    const checked = (target as HTMLInputElement).checked === true;
    const value = typeof target.value === "string" ? target.value : "";
    const save = (patch: SettingsUpdate): void => { void client.saveSettings(patch); };
    const redPatch = (patch: Partial<CompanionSettings["redaction"]>): void => { save({ redaction: patch }); };
    const lines = (v: string): string[] => v.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (name === "companionBackend") { save(buildBackendSwitchPatch(narrowBackend(value) ?? "muse-code", state.models)); }
    else if (name === "companionModel") {
      const preset = state.models.find((m) => m.modelId === value && m.backend === settings.backend);
      save({ modelId: value, ...(preset ? { effort: preset.effort } : {}) });
    } else if (name === "companionEffort") { save({ effort: value === "low" || value === "medium" || value === "high" || value === "xhigh" ? value : "max" }); }
    else if (name === "companionTimeout") { save({ timeoutSecs: clampTimeoutSecs(Number(value)) }); }
    else if (name === "companionBlockApiKeyFallback") { save({ blockApiKeyFallback: checked }); }
    else if (name === "companionEnforceContributorOff") { save({ enforceContributorOff: checked }); }
    else if (name === "companionSkin") { save({ skin: value === "claude-pixel" ? "claude-pixel" : "muse-3d" }); }
    else if (name === "companionLively") { save({ livelyMotion: checked }); }
    else if (name === "companionRedPersonal") { redPatch({ personal: checked }); }
    else if (name === "companionRedSecrets") { return true; } // hard secrets stay locked on
    else if (name.startsWith("companionRedKind-")) {
      const kind = name.slice("companionRedKind-".length);
      save(current => ({ redaction: { kinds: { ...current.redaction.kinds, [kind]: checked } } }));
    } else if (name === "companionCustomWords") { redPatch({ customWords: lines(value) }); }
    else if (name === "companionAllowWords") { redPatch({ allowWords: lines(value) }); }
    else if (name === "companionBlockKinds") { redPatch({ blockKinds: lines(value) }); }
    else if (name === "companionRuleAction") { state.ruleAction = value === "Block" || value === "Allow" ? value : "Mask"; }
    else if (name === "companionMaxRounds") { save({ supervision: { maxRounds: clampMaxRounds(Number(value)) } }); }
    else if (name === "companionAutoPopupOnAsk") { save((cur) => ({ supervision: { ...cur.supervision, autoPopupOnAsk: checked } })); }
    else if (name === "companionL2Experimental") { void deps.setAutopilot(checked); }
    else if (name === "companionAdvisorEnabled") { save({ advisor: { enabled: checked } }); }
    else if (name === "companionAdvisorAuto") { save({ advisor: { autoEscalate: checked } }); }
    else if (name.startsWith("companionAdvisor")) {
      const keys: Record<string, CompanionAdvisorLimitKey> = {
        companionAdvisorCooldown: "cooldownMins", companionAdvisorMaxAuto: "maxAutoPerThread",
        companionAdvisorDirty: "dirtyFilesThreshold", companionAdvisorHygiene: "turnsHygieneThreshold",
        companionAdvisorStalled: "stalledTurnsThreshold", companionAdvisorProjectTurns: "projectTurnsThreshold",
        companionAdvisorProjectSessions: "projectSessionsThreshold",
      };
      const key = keys[name]; if (!key) return false;
      const patch: Partial<CompanionAdvisorSettings> = { [key]: clampAdvisorInt(key, Number(value)) };
      save({ advisor: patch });
    } else if (name === "companionSensitivity" || name === "companionTabLength" || name.startsWith("companionSymptom-")) {
      const scope = client.loadedScope(); if (!matchesBoundStrategyScope(client, target) || !scope || scope.remote || !client.isProtocolV3()) return true;
      let patch: SupervisionPreferencePatch | null = null;
      if (name === "companionSensitivity") patch = { sensitivity: value === "low" || value === "high" ? value : "normal" };
      else if (name === "companionTabLength") patch = { tabLength: value === "short" || value === "long" ? value : "medium" };
      else { const sym = SYMPTOM_KINDS.find((k) => k === name.slice("companionSymptom-".length)); if (sym) patch = { symptom: sym, enabled: checked }; }
      const nextPatch = patch; if (!nextPatch) return true;
      void client.applyStrategy({ op: "setPreferences", preferences: (latest) => mergeSupervisionPreference(latest, nextPatch) }).then(() => { if (isLiveTarget(client, scope)) deps.renderPanes(); }, (e) => { if (isLiveTarget(client, scope)) deps.fail(e); });
    } else {
      const id = botSkillSettingId(name); if (!id) return false;
      save((cur) => ({ botSkills: applyBotSkillsChange(id, checked, cur.botSkills) }));
    }
    return true;
  };
  return { click, input, change, keydown: null };
}
