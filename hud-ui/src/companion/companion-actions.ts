// Plugin action handlers (click/input/change) for drawer + settings panes.

import type { PluginActionHandlerEntry, PluginContext } from "../drawer/types";
import { buildBackendSwitchPatch, capCustomRules, clampMaxRounds, clampTimeoutSecs } from "./settings-tab";
import {
  companionErrorCode,
  narrowProbeResult,
  narrowRedactionOutcome,
  type CompanionSettings,
} from "./types";
import type { CompanionClient, CompanionViewState, SettingsUpdate } from "./companion-client";
import type { AutopilotController } from "./autopilot";
import { clampAdvisorInt, narrowAdvisorAdvice, narrowProjectBrief, type CompanionAdvisorLimitKey, type CompanionAdvisorSettings } from "./handoff-types";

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
  readonly toggleSupervise?: (next: boolean) => Promise<void>;
  readonly autopilot?: AutopilotController | null;
  readonly fail: (error: unknown) => void;
  readonly renderPanes: (explicit?: boolean) => void;
  readonly syncMascot: () => void;
}

export type CompanionActions = Omit<PluginActionHandlerEntry, "pluginId">;

function inputValue(target: HTMLElement): string {
  const v = (target as HTMLInputElement).value;
  return typeof v === "string" ? v : "";
}

export function createCompanionActions(deps: CompanionActionsDeps): CompanionActions {
  const { ctx, state, client } = deps;
  const tr = ctx.tr;
  const callRpc = client.callRpc;

  const withBusy = async (op: string, work: () => Promise<void>): Promise<void> => {
    const epoch = client.epoch();
    state.busyOp = op;
    deps.syncMascot();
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

  const click: Record<string, (target: HTMLElement, id: string | undefined, event: Event) => void> = {
    "companion-brief-refresh": () => { briefCall("brief-refresh", "companion:brief:refresh", {}); },
    "companion-brief-copy": () => {
      if (!state.briefMarkdown) return;
      void ctx.copyText(state.briefMarkdown).then(() => ctx.toast(tr("交接单已复制，去新对话粘贴即可。", "Handoff brief copied — paste it into a new chat."))).catch(() => undefined);
    },
    "companion-brief-promote-text": () => {
      const text = state.briefRuleText.trim();
      if (!text) return;
      state.briefRuleText = "";
      briefCall("brief-promote", "companion:brief:promote", { text });
    },
    "companion-brief-promote-claim": (target, id) => {
      const claimId = id || target.dataset?.id || "";
      if (!claimId) return;
      briefCall("brief-promote", "companion:brief:promote", { claimId });
    },
    "companion-brief-dismiss": (target, id) => {
      const itemId = id || target.dataset?.id || "";
      if (!itemId) return;
      briefCall("brief-dismiss", "companion:brief:dismiss", { id: itemId });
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
      const draft = state.lastFinal?.primary_action?.draft_prompt ?? null;
      if (draft) void deps.fillDraft(draft);
    },
    "companion-supervise-start": () => {
      if (deps.toggleSupervise) { void deps.toggleSupervise(true); return; }
      void withBusy("supervise", async () => {
        await callRpc("companion:supervise:start", {}, { op: "supervise" });
        if (state.threadState) state.threadState = { ...state.threadState, supervising: true };
        deps.renderPanes();
      });
    },
    "companion-supervise-stop": () => {
      if (deps.toggleSupervise) { void deps.toggleSupervise(false); return; }
      void withBusy("supervise", async () => {
        await callRpc("companion:supervise:stop", {}, { op: "supervise" });
        if (state.threadState) state.threadState = { ...state.threadState, supervising: false };
        deps.renderPanes();
      });
    },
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
    const redPatch = (patch: Partial<CompanionSettings["redaction"]>): void => {
      save({ redaction: patch });
    };
    const lines = (v: string): string[] => v.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (name === "companionBackend") {
      save(buildBackendSwitchPatch(value === "claude-code" ? "claude-code" : "muse-code", state.models));
    } else if (name === "companionModel") {
      const preset = state.models.find((m) => m.modelId === value && m.backend === settings.backend);
      save({ modelId: value, ...(preset ? { effort: preset.effort } : {}) });
    } else if (name === "companionEffort") {
      save({ effort: value === "low" || value === "medium" || value === "high" || value === "xhigh" ? value : "max" });
    } else if (name === "companionTimeout") {
      save({ timeoutSecs: clampTimeoutSecs(Number(value)) });
    } else if (name === "companionBlockApiKeyFallback") {
      save({ blockApiKeyFallback: checked });
    } else if (name === "companionEnforceContributorOff") {
      save({ enforceContributorOff: checked });
    } else if (name === "companionSkin") {
      save({ skin: value === "claude-pixel" ? "claude-pixel" : "muse-3d" });
    } else if (name === "companionLively") {
      save({ livelyMotion: checked });
    } else if (name === "companionRedPersonal") {
      redPatch({ personal: checked });
    } else if (name === "companionRedSecrets") {
      return true; // hard secrets stay locked on
    } else if (name.startsWith("companionRedKind-")) {
      const kind = name.slice("companionRedKind-".length);
      save(current => ({ redaction: { kinds: { ...current.redaction.kinds, [kind]: checked } } }));
    } else if (name === "companionCustomWords") {
      redPatch({ customWords: lines(value) });
    } else if (name === "companionAllowWords") {
      redPatch({ allowWords: lines(value) });
    } else if (name === "companionBlockKinds") {
      redPatch({ blockKinds: lines(value) });
    } else if (name === "companionRuleAction") {
      state.ruleAction = value === "Block" || value === "Allow" ? value : "Mask";
    } else if (name === "companionMaxRounds") {
      save({ supervision: { maxRounds: clampMaxRounds(Number(value)) } });
    } else if (name === "companionL2Experimental") {
      if (checked) deps.autopilot?.clearHardStop();
      save({ supervision: { l2AutoSendExperimental: checked } });
    } else if (name === "companionAdvisorEnabled") {
      save({ advisor: { enabled: checked } });
    } else if (name === "companionAdvisorAuto") {
      save({ advisor: { autoEscalate: checked } });
    } else if (name.startsWith("companionAdvisor")) {
      const keys: Record<string, CompanionAdvisorLimitKey> = {
        companionAdvisorCooldown: "cooldownMins", companionAdvisorMaxAuto: "maxAutoPerThread",
        companionAdvisorDirty: "dirtyFilesThreshold", companionAdvisorHygiene: "turnsHygieneThreshold",
        companionAdvisorStalled: "stalledTurnsThreshold", companionAdvisorProjectTurns: "projectTurnsThreshold",
        companionAdvisorProjectSessions: "projectSessionsThreshold",
      };
      const key = keys[name]; if (!key) return false;
      const patch: Partial<CompanionAdvisorSettings> = { [key]: clampAdvisorInt(key, Number(value)) };
      save({ advisor: patch });
    } else {
      return false;
    }
    return true;
  };

  return { click, input, change, keydown: null };
}
