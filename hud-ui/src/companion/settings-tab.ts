// Companion settings tab. Changes auto-save via change events in index.ts.
// companion:probe fires only from its explicit button.

import type {
  CompanionAdvisorStatus,
  CompanionBackend,
  CompanionBotSkillsSettings,
  CompanionCustomRule,
  CompanionEffort,
  CompanionModelPreset,
  CompanionProbeResult,
  CompanionRedactionOutcome,
  CompanionRoute,
  CompanionSettings,
  CompanionSupervisionPreferences,
  CompanionSymptomKind,
} from "./types";
import { BACKEND_OPTIONS, clampAdvisorInt, narrowSupervisionPreferences, REDACTION_KINDS, SYMPTOM_KINDS } from "./types";
import { BOT_SKILL_COMMANDS, BOT_SKILL_MODE_GROUPS, isBotSkillDisabled, type BotSkillId } from "./armory-menu";
import { readSavedFanStyle } from "./ghost-candidate";
export { clampAdvisorInt };

const SYMPTOM_LABELS: Readonly<Record<CompanionSymptomKind, readonly [string, string]>> = {
  redline_conflict: ["红线冲突", "Redline conflict"],
  scope_bloat: ["范围膨胀", "Scope bloat"],
  missing_verification: ["缺少验证", "Missing verification"],
  repeat_mistake: ["重复踩坑", "Repeat mistake"],
  root_cause_bypass: ["绕过根因", "Root cause bypass"],
  jargon_or_vague: ["含糊黑话", "Jargon or vague"],
  active_explore: ["主动发散探索", "Active exploration"],
};

export interface CompanionSettingsViewState {
  readonly settings: CompanionSettings | null;
  readonly models: readonly CompanionModelPreset[];
  readonly route: CompanionRoute | null;
  readonly probeResult: CompanionProbeResult | null;
  readonly redactionTestText: string;
  readonly redactionOutcome: CompanionRedactionOutcome | null;
  readonly busyOp: string | null;
  readonly errorText: string;
  readonly rulePrefix: string;
  readonly ruleAction: string;
  readonly savingRule: boolean;
  readonly refreshingRoute: boolean;
  readonly advisorStatus?: CompanionAdvisorStatus | null;
  readonly strategyMode?: "stable" | "active";
  readonly strategyScopeSig?: string;
  readonly supervisionPreferences?: CompanionSupervisionPreferences | null;
  readonly remoteMode?: boolean;
  readonly strategyEditable?: boolean;
}

export interface SettingsHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
}

export function clampTimeoutSecs(value: number): number {
  if (!Number.isFinite(value)) return 60;
  return Math.min(90, Math.max(1, Math.round(value)));
}

/** Static paired defaults mirroring the Rust builtin presets, used before models:list lands. */
export const STATIC_BACKEND_DEFAULTS: Readonly<Record<CompanionBackend, { readonly modelId: string; readonly effort: CompanionEffort }>> = {
  "muse-code": { modelId: "muse-ember-1.1", effort: "max" },
  "codex": { modelId: "gpt-6.3-astra", effort: "max" },
  "claude-code": { modelId: "muse/muse-ember-1.1[1m]", effort: "max" },
};

/** Switching backend must carry a modelId paired with that backend. */
export function buildBackendSwitchPatch(
  backend: CompanionBackend,
  models: readonly CompanionModelPreset[],
): Partial<CompanionSettings> {
  const paired = models.filter((m) => m.backend === backend);
  const pick = paired.find((m) => m.default) ?? paired[0];
  if (pick) return { backend, modelId: pick.modelId, effort: pick.effort };
  const fallback = STATIC_BACKEND_DEFAULTS[backend];
  return { backend, modelId: fallback.modelId, effort: fallback.effort };
}

/** Rust validate() rejects max_rounds == 0; valid range is 1..=20, fallback 5. */
export function clampMaxRounds(value: number): number {
  if (!Number.isFinite(value)) return 5;
  return Math.min(20, Math.max(1, Math.round(value)));
}

export function validateCustomRulesCount(rules: readonly CompanionCustomRule[]): boolean {
  return rules.length <= 32;
}

export function capCustomRules(rules: readonly CompanionCustomRule[]): CompanionCustomRule[] {
  return rules.slice(0, 32);
}

export function describeCustomRule(rule: CompanionCustomRule): string {
  if ("Prefix" in rule) return `Prefix · ${rule.Prefix.prefix} · ${rule.Prefix.action}`;
  return `Regex · ${rule.Regex.pattern} · ${rule.Regex.action}`;
}

function checked(v: boolean): string {
  return v ? " checked" : "";
}

export function botSkillSettingId(name: string): BotSkillId | "enabled" | undefined {
  if (name === "companionBotSkillsEnabled") return "enabled";
  return BOT_SKILL_COMMANDS.find(c => name === `companionBotSkill-${c.id}`)?.id;
}

export function applyBotSkillsChange(
  id: BotSkillId | "enabled",
  checkedOn: boolean,
  current: CompanionBotSkillsSettings,
): CompanionBotSkillsSettings {
  if (id === "enabled") return { enabled: checkedOn, disabled: current.disabled };
  const rest = current.disabled.filter((x) => x !== id);
  return { enabled: current.enabled, disabled: checkedOn ? rest : [...rest, id] };
}

export function renderCompanionSettings(vm: CompanionSettingsViewState, h: SettingsHelpers): string {
  const { tr, esc } = h;
  const s = vm.settings;
  if (!s) {
    return `<div class="t3-comp-panel"><p class="t3-comp-meta">${esc(vm.errorText || tr("正在加载小助手设置…", "Loading companion settings…"))}</p></div>`;
  }
  const opts = (pairs: ReadonlyArray<readonly [string, string]>, current: string): string =>
    pairs.map(([v, label]) => `<option value="${esc(v)}"${v === current ? " selected" : ""}>${esc(label)}</option>`).join("");
  const backendPairs: ReadonlyArray<readonly [string, string]> = BACKEND_OPTIONS;
  const modelPairs: Array<readonly [string, string]> = vm.models
    .filter((m) => m.backend === s.backend)
    .map((m) => [m.modelId, `${m.modelId} · ${m.effort}${m.default ? " ★" : ""}`] as readonly [string, string]);
  if (!modelPairs.some(([v]) => v === s.modelId)) modelPairs.unshift([s.modelId, s.modelId]);
  const effortPairs: Array<readonly [string, string]> = (["low", "medium", "high", "xhigh", "max"] as const).map(
    (e) => [e, e] as readonly [string, string],
  );
  const skinPairs: Array<readonly [string, string]> = [
    ["muse-3d", tr("Muse 毛绒团子", "Muse plush")],
    ["claude-pixel", tr("Claude 像素小橘人", "Claude pixel")],
  ];
  const routeBlock = renderRoute(vm, h);
  const red = s.redaction;
  const kindsToggle = REDACTION_KINDS.map((k) =>
    `<label class="t3-comp-check"><input type="checkbox" name="companionRedKind-${esc(k)}"${checked(red.kinds[k] !== false)}><span>${esc(k)}</span></label>`,
  ).join("");
  const rulesList = red.customRules.length
    ? red.customRules
        .map((r, i) => `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(describeCustomRule(r))}</span><button type="button" class="hub-btn hub-small" data-action="companion-rule-del" data-id="${esc(i)}">${esc(tr("删掉", "Delete"))}</button></div>`)
        .join("")
    : `<p class="t3-comp-meta">${esc(tr("还没有自定义规则（最多 32 条）。", "No custom rules yet (max 32)."))}</p>`;
  const outcome = vm.redactionOutcome;
  const outcomeBlock = outcome
    ? "Masked" in outcome
      ? `<div class="t3-comp-card"><strong>${esc(tr("已脱敏", "Masked"))}</strong><p class="t3-comp-claim-text">${esc(outcome.Masked.kinds.join(", "))}</p><pre class="t3-comp-bubble-draft">${esc(outcome.Masked.text)}</pre></div>`
      : `<div class="t3-comp-card" role="alert"><strong>${esc(tr("已拦截", "Blocked"))}</strong><p class="t3-comp-claim-text">${esc(outcome.Blocked.kinds.join(", "))}</p></div>`
    : "";

  const prefs = narrowSupervisionPreferences(vm.supervisionPreferences);
  const editable = vm.strategyEditable === true;
  const dis = editable ? "" : " disabled";
  const scopeAttr = vm.strategyScopeSig ? ` data-strategy-scope="${esc(vm.strategyScopeSig)}"` : "";
  const mode = vm.strategyMode === "active" ? "active" : "stable";
  const sensitivityPairs: ReadonlyArray<readonly [string, string]> = [
    ["low", tr("低（少打扰）", "Low (quiet)")],
    ["normal", tr("标准", "Normal")],
    ["high", tr("高（更严格）", "High (strict)")],
  ];
  const tabLengthPairs: ReadonlyArray<readonly [string, string]> = [
    ["short", tr("短 · 40–80 字", "Short · 40–80 chars")],
    ["medium", tr("中 · 60–120 字", "Medium · 60–120 chars")],
    ["long", tr("长 · 80–160 字", "Long · 80–160 chars")],
  ];
  const symptomToggles = SYMPTOM_KINDS.map((k) => {
    const [zh, en] = SYMPTOM_LABELS[k];
    return `<label class="t3-comp-check"><input type="checkbox" name="companionSymptom-${esc(k)}"${scopeAttr}${checked(prefs.enabledSymptoms[k])}${dis}><span>${esc(tr(zh, en))}</span></label>`;
  }).join("");
  const botSkills = s.botSkills;
  const botSkillGroupsHtml = BOT_SKILL_MODE_GROUPS.map((g) => {
    const chips = BOT_SKILL_COMMANDS.filter((c) => c.mode === g.mode).map((c) => {
      const on = !isBotSkillDisabled(botSkills, c.id);
      return `<label class="t3-comp-botskill-chip${on ? " is-on" : ""}"><input type="checkbox" name="companionBotSkill-${esc(c.id)}"${checked(on)}${botSkills.enabled ? "" : " disabled"}><span>${esc(`${c.command} ${tr(c.zh, c.en)}`)}</span></label>`;
    }).join("");
    return `<div class="t3-comp-botskill-group" data-botskill-mode="${esc(g.mode)}"><div class="t3-comp-botskill-group-title">${esc(tr(g.zh, g.en))}</div><div class="t3-comp-botskill-chips">${chips}</div></div>`;
  }).join("");

  return `<div class="t3-comp-panel">` +
    (vm.errorText ? `<div class="t3-comp-card" role="alert"><p class="t3-comp-claim-text">${esc(vm.errorText)}</p></div>` : "") +
    `<section class="t3-comp-card" data-ceo-block="1"><h4>${esc(tr("大脑模型与上下文", "Brain, model & context"))}</h4>` +
    `<label class="t3-comp-field"><span>${esc(tr("底座", "Backend"))}</span><select class="t3-comp-select" name="companionBackend">${opts(backendPairs, s.backend)}</select></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("模型预设", "Model preset"))}</span><select class="t3-comp-select" name="companionModel">${opts(modelPairs, s.modelId)}</select></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("思考档位", "Effort"))}</span><select class="t3-comp-select" name="companionEffort">${opts(effortPairs, s.effort)}</select></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("小伙伴皮肤", "Companion skin"))}</span><select class="t3-comp-select" name="companionSkin">${opts(skinPairs, s.skin)}</select></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionLively"${checked(s.livelyMotion)}><span>${esc(tr("活泼动效", "Lively motion"))}</span></label>` +
    `<p class="t3-comp-meta">${esc(tr("底部切模型仅作用于当前会话，连续 10 轮不断片，不用重开对话。", "Switching models at the bottom applies only to this session — keeps context across 10+ turns without restarting."))}</p>` +
    `</section>` +
    `<section class="t3-comp-card" data-ceo-block="2"><h4>${esc(tr("项目模式、监工灵敏度与弹药开关", "Project mode, supervision sensitivity & checks"))}</h4>` +
    `<div class="t3-comp-row">` +
    `<button type="button" class="hub-btn hub-small" data-action="companion-set-mode" data-mode="stable"${scopeAttr}${dis} aria-pressed="${mode === "stable" ? "true" : "false"}">${esc(tr("🛡️ 稳定守城", "🛡️ Stable"))}</button>` +
    `<button type="button" class="hub-btn hub-small" data-action="companion-set-mode" data-mode="active"${scopeAttr}${dis} aria-pressed="${mode === "active" ? "true" : "false"}">${esc(tr("🚀 积极发散", "🚀 Active"))}</button>` +
    `</div>` +
    `<label class="t3-comp-field"><span>${esc(tr("监工灵敏度", "Supervision sensitivity"))}</span><select class="t3-comp-select" name="companionSensitivity"${scopeAttr}${dis}>${opts(sensitivityPairs, prefs.sensitivity)}</select></label>` +
    symptomToggles +
    (vm.remoteMode === true ? `<p class="t3-comp-warn-note">${esc(tr("远端会话只读：项目模式与监工偏好在本机项目会话中修改。", "Remote session is read-only: change project mode and supervision preferences in a local session."))}</p>` : "") +
    `</section>` +
    `<section class="t3-comp-card" data-bot-skills="true"><h4>${esc(tr("监工驯服技能（Bot Skills）", "Supervisor bot skills"))}</h4>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionBotSkillsEnabled"${checked(botSkills.enabled)}><span>${esc(tr("开启内置驯服技能总开关", "Enable built-in taming skills"))}</span></label>` +
    botSkillGroupsHtml +
    `<p class="t3-comp-meta">${esc(tr("12 大内置监工技能（含土豆姐 @poteto 监工/创意/优化 6 技）可在气泡输入 /命令 直接调用；关闭的技能不可触发。", "All 12 built-in supervisor skills (including 6 @poteto supervise/creative/optimize skills) can be invoked via /commands in the bubble; disabled skills are blocked."))}</p>` +
    `</section>` +
    `<section class="t3-comp-card" data-ceo-block="3"><h4>${esc(tr("Tab 预测与托管上限", "Tab suggestions & autopilot cap"))}</h4>` +
    `<label class="t3-comp-field"><span>${esc(tr("Tab 预测长度", "Tab suggestion length"))}</span><select class="t3-comp-select" name="companionTabLength"${scopeAttr}${dis}>${opts(tabLengthPairs, prefs.tabLength)}</select></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("最大监工轮次", "Max supervision rounds"))}</span><input class="t3-comp-input" type="number" min="1" max="20" name="companionMaxRounds" value="${esc(String(s.supervision.maxRounds))}"></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionAutoPopupOnAsk"${checked(s.supervision.autoPopupOnAsk)}><span>${esc(tr("待拍板/遗漏自动弹框探讨（默认开）", "Open a private discussion for decisions or gaps (on by default)"))}</span></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionL2Experimental"${checked(s.supervision.l2AutoSendExperimental)}><span>${esc(tr("托管模式：自动连干（3 秒倒计时可急停）", "Autopilot: auto-send (3s countdown, instant stop)"))}</span></label>` +
    `<p class="t3-comp-warn-note">${esc(tr("默认关闭，仅本机项目会话可用。开启后自动发送前有 3 秒倒计时且可一键急停；遇高风险指令、AI 提问、证据不足、连续 2 轮遗漏、输入框不空闲、用户击键或达轮次上限均自动刹车暂停。", "Off by default; local sessions only. Auto-sending uses a 3s countdown with instant stop and brakes on high-risk commands, AI questions, insufficient evidence, 2 consecutive gaps, busy composer, user typing, or round cap."))}</p>` +
    `<p class="t3-comp-meta">${esc(tr("已静音会话数", "Muted threads"))}：${esc(String(s.mutedThreads.length))}</p>` +
    `<p class="t3-comp-meta">${esc(tr("架构大改、新方向与 #1–#8 大招永不自动托管，只会先给你建议。", "Major refactors, new directions, and #1–#8 armory plays never auto-send — they always ask you first."))}</p>` +
    `</section>` +
    `<section class="t3-comp-card" data-ceo-block="4"><h4>${esc(tr("隐私隔离与导出", "Privacy isolation & export"))}</h4>` +
    `<p class="t3-comp-mem-privacy-lock">${esc(tr("🔒 小人独立记忆 · 主会话默认 0 可见", "🔒 Private companion memory · 0 visibility to main chat by default"))}</p>` +
    `<div class="t3-comp-row"><button type="button" class="hub-btn hub-small" data-action="companion-export-strategy">${esc(tr("导出脱敏战略卡", "Export redacted strategy card"))}</button></div>` +
    `<details class="t3-comp-tech-diag"><summary>${esc(tr("技术诊断与高级脱敏 ▾", "Technical diagnostics & advanced redaction ▾"))}</summary>` +
    routeBlock +
    `<label class="t3-comp-field"><span>${esc(tr("单跳超时（秒，1–90）", "Per-hop timeout (sec, 1–90)"))}</span><input class="t3-comp-input" type="number" min="1" max="90" name="companionTimeout" value="${esc(String(s.timeoutSecs))}"></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionBlockApiKeyFallback"${checked(s.blockApiKeyFallback)}><span>${esc(tr("禁止 API Key 回退", "Block API key fallback"))}</span></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionEnforceContributorOff"${checked(s.enforceContributorOff)}><span>${esc(tr("强制关闭 Contributor", "Enforce Contributor off"))}</span></label>` +
    `<h4>${esc(tr("脱敏防火墙（Magpie）", "Redaction firewall (Magpie)"))}</h4>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionRedSecrets" checked disabled><span>${esc(tr("硬密钥脱敏（强制开启，不可关闭）", "Hard secrets redaction (always on)"))}</span></label>` +
    `<label class="t3-comp-check"><input type="checkbox" name="companionRedPersonal"${checked(red.personal)}><span>${esc(tr("个人隐私脱敏", "Personal data redaction"))}</span></label>` +
    kindsToggle +
    `<label class="t3-comp-field"><span>${esc(tr("自定义敏感词（每行一个）", "Custom sensitive words (one per line)"))}</span><textarea class="t3-comp-textarea" name="companionCustomWords">${esc(red.customWords.join("\n"))}</textarea></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("允许词（每行一个）", "Allow words (one per line)"))}</span><textarea class="t3-comp-textarea" name="companionAllowWords">${esc(red.allowWords.join("\n"))}</textarea></label>` +
    `<label class="t3-comp-field"><span>${esc(tr("命中即阻断的类型（每行一个）", "Block kinds (one per line)"))}</span><textarea class="t3-comp-textarea" name="companionBlockKinds">${esc(red.blockKinds.join("\n"))}</textarea></label>` +
    `<h4>${esc(tr("自定义规则（最多 32 条）", "Custom rules (max 32)"))}</h4>${rulesList}` +
    `<div class="t3-comp-row"><input class="t3-comp-input" type="text" name="companionRulePrefix" value="${esc(vm.rulePrefix)}" placeholder="${esc(tr("前缀，例如 internal-", "Prefix, e.g. internal-"))}">` +
    `<select class="t3-comp-select" name="companionRuleAction">${opts([["Mask", "Mask"], ["Block", "Block"], ["Allow", "Allow"]] as Array<readonly [string, string]>, vm.ruleAction === "Block" || vm.ruleAction === "Allow" ? vm.ruleAction : "Mask")}</select>` +
    `<button type="button" class="hub-btn hub-small" data-action="companion-rule-add"${vm.savingRule || red.customRules.length >= 32 ? " disabled" : ""}>${esc(tr("添加前缀规则", "Add prefix rule"))}</button></div>` +
    `<label class="t3-comp-field"><span>${esc(tr("实时脱敏测试", "Live redaction test"))}</span><textarea class="t3-comp-textarea" name="companionRedTestText" placeholder="${esc(tr("粘贴一句话试试脱敏效果…", "Paste a sentence to test redaction…"))}">${esc(vm.redactionTestText)}</textarea></label>` +
    `<div class="t3-comp-row"><button type="button" class="hub-btn hub-small" data-action="companion-redaction-test">${esc(tr("测试脱敏", "Test redaction"))}</button></div>` +
    outcomeBlock +
    `</details></section></div>`;
}

function sRouteBase(route: CompanionRoute | null): string {
  return route && typeof route.baseUrl === "string" ? route.baseUrl : "";
}

function renderRoute(vm: CompanionSettingsViewState, { tr, esc }: SettingsHelpers): string {
  const isLocalProxy = Boolean(sRouteBase(vm.route) && /^https?:\/\/127\.0\.0\.1(?::\d+)?(?:[/?#]|$)/.test(sRouteBase(vm.route)));
  return `<section data-companion-route class="t3-comp-card"><h4>${esc(tr("路由与计费", "Route & billing"))}</h4>` +
    `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(vm.route ? `${vm.route.routeKind}${sRouteBase(vm.route) ? ` · ${sRouteBase(vm.route)}` : ""}` : vm.refreshingRoute ? tr("正在刷新底座路由状态…", "Refreshing backend route…") : tr("路由未知", "Route unknown"))}</span></div>` +
    (vm.route?.billingNote ? `<p class="t3-comp-claim-text">${esc(vm.route.billingNote)}</p>` : "") +
    (isLocalProxy
      ? `<p class="t3-comp-warn-note">${esc(tr("当前走本机代理转发，费用以代理服务商账单为准。", "Traffic goes through a local proxy — billing follows that provider's account."))}</p>`
      : "") +
    `<div class="t3-comp-row"><button type="button" class="hub-btn hub-small" data-action="companion-probe" ${vm.busyOp === "probe" ? "disabled" : ""}>${esc(tr("试跑一次", "Probe once"))}</button>` +
    `<span class="t3-comp-meta">${esc(tr("仅手动点击触发，不会自动试跑。", "Manual only — never runs automatically."))}</span></div>` +
    (vm.probeResult
      ? `<div class="t3-comp-row"><span class="t3-comp-meta">${esc(tr("耗时", "Elapsed"))} ${esc(String(vm.probeResult.elapsedMs))}ms` +
        (vm.probeResult.usage
          ? ` · in ${esc(String(vm.probeResult.usage.inputTokens))} / cached ${esc(String(vm.probeResult.usage.cachedTokens))} / out ${esc(String(vm.probeResult.usage.outputTokens))}`
          : "") +
        `</span></div>`
      : "") +
    `</section>`;

}

// While editing another field, only patch independent controls.
export function updateSettingsControls(el: HTMLElement, vm: CompanionSettingsViewState, h: SettingsHelpers, routeChanged: boolean): void {
  const add = el.querySelector<HTMLButtonElement>('[data-action="companion-rule-add"]');
  if (add) add.disabled = vm.savingRule || (vm.settings?.redaction.customRules.length ?? 0) >= 32;
  const route = el.querySelector("[data-companion-route]");
  if (routeChanged && route) route.outerHTML = renderRoute(vm, h);
}

/** Inline Page 7 Studio Settings — keeps badges inline-flex and never stretches them to block. */
export function renderInlineStudioSettings(vm: CompanionSettingsViewState, h: SettingsHelpers): string {
  const { tr, esc } = h;
  const s = vm.settings;
  const head = `<div class="t3-comp-phead"><div><h3>${esc(tr("小人设置", "Companion settings"))}</h3>` +
    `<p>${esc(tr("底座、模型选择与偏好开关统一收在这里，平时侧聊和看板保持绝对清爽", "Provider, model, and preference controls live here so chat stays clean"))}</p></div></div>`;
  if (!s) {
    return `<div class="t3-comp-page">${head}<div class="t3-comp-set-box"><div class="t3-comp-set-row">` +
      `<div><strong>${esc(tr("正在加载设置…", "Loading settings…"))}</strong>` +
      `<span class="t3-comp-set-desc">${esc(vm.errorText || tr("稍等片刻", "Please wait"))}</span></div></div></div></div>`;
  }
  const opts = (pairs: ReadonlyArray<readonly [string, string]>, current: string): string =>
    pairs.map(([v, label]) => `<option value="${esc(v)}"${v === current ? " selected" : ""}>${esc(label)}</option>`).join("");
  const modelPairs: Array<readonly [string, string]> = vm.models
    .filter((m) => m.backend === s.backend)
    .map((m) => [m.modelId, `${m.modelId} · ${m.effort}${m.default ? " ★" : ""}`] as readonly [string, string]);
  if (!modelPairs.some(([v]) => v === s.modelId)) modelPairs.unshift([s.modelId, s.modelId]);
  const effortPairs: ReadonlyArray<readonly [string, string]> = (["low", "medium", "high", "xhigh", "max"] as const).map(
    (e) => [e, e] as readonly [string, string],
  );
  const busyDis = vm.busyOp === "config" ? " disabled" : "";
  const modeDis = vm.busyOp === "config" || vm.remoteMode === true ? " disabled" : "";
  const mode = vm.strategyMode === "active" ? "active" : "stable";
  const autoPopup = s.supervision.autoPopupOnAsk === true;
  const skin = s.skin === "claude-pixel" ? "claude-pixel" : "muse-3d";
  const fanStyle = readSavedFanStyle();
  const remoteNote = vm.remoteMode === true
    ? `<span class="t3-comp-set-desc">${esc(tr("远端会话只读：合作风格仅本机项目会话可改", "Remote read-only: change style in a local session"))}</span>`
    : `<span class="t3-comp-set-desc">${esc(tr("稳定模式遇边界先问你；积极模式主动给更多优化建议", "Stable asks before boundaries; Active suggests more improvements"))}</span>`;
  return `<div class="t3-comp-page">${head}` +
    (vm.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(vm.errorText)}</p>` : "") +
    `<div class="t3-comp-set-box">` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("底座（Provider）", "Provider"))} <span class="t3-comp-tag is-blue">${esc(tr("已从底栏移入", "Moved here"))}</span></strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("切换后下方思考模型自动过滤并联动保存", "Switching updates and persists a paired model below"))}</span></div>` +
    `<select class="t3-comp-sel" data-studio-setting="backend" aria-label="${esc(tr("底座", "Provider"))}"${busyDis}>${opts(BACKEND_OPTIONS, s.backend)}</select></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("思考模型（Model）", "Model"))}</strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("用于侧聊、全仓大白话整理与后台提醒", "Used for side-chat, repo summaries, and background nudges"))}</span></div>` +
    `<select class="t3-comp-sel" data-studio-setting="modelId" aria-label="${esc(tr("思考模型", "Model"))}"${busyDis}>${opts(modelPairs, s.modelId)}</select></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("思考档位（Effort）", "Effort"))}</strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("按需调节推理深度与响应速度", "Balance reasoning depth and response speed"))}</span></div>` +
    `<select class="t3-comp-sel" data-studio-setting="effort" aria-label="${esc(tr("思考档位", "Effort"))}"${busyDis}>${opts(effortPairs, s.effort)}</select></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("合作风格", "Collaboration style"))}</strong>${remoteNote}</div>` +
    `<div class="t3-comp-seg" role="group" aria-label="${esc(tr("合作风格", "Collaboration style"))}">` +
    `<button type="button"${mode === "stable" ? ' class="on"' : ""} data-bubble-action="strategy-mode-set" data-mode="stable" aria-pressed="${esc(String(mode === "stable"))}"${modeDis}>${esc(tr("🛡️ 稳定", "🛡️ Stable"))}</button>` +
    `<button type="button"${mode === "active" ? ' class="on"' : ""} data-bubble-action="strategy-mode-set" data-mode="active" aria-pressed="${esc(String(mode === "active"))}"${modeDis}>${esc(tr("🚀 积极", "🚀 Active"))}</button>` +
    `</div></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("高风险 / 待拍板自动提醒", "High-risk & decision alerts"))}</strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("只在右侧「建议与草稿」温和提示，绝不盖住历史聊天", "Appears gently in the right tray without covering chat history"))}</span></div>` +
    `<button type="button" class="t3-comp-sw${autoPopup ? " on" : ""}" role="switch" aria-checked="${esc(String(autoPopup))}" aria-label="${esc(tr("高风险 / 待拍板自动提醒", "High-risk & decision alerts"))}" data-bubble-action="studio-toggle-autopopup"${busyDis}></button></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("小人外观", "Companion skin"))}</strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("切换桌面右下角小人形象", "Choose the mascot appearance"))}</span></div>` +
    `<div class="t3-comp-seg" role="group" aria-label="${esc(tr("小人外观", "Companion skin"))}">` +
    `<button type="button"${skin === "muse-3d" ? ' class="on"' : ""} data-bubble-action="studio-skin-set" data-skin="muse-3d" aria-pressed="${esc(String(skin === "muse-3d"))}"${busyDis}>${esc(tr("Muse 团子", "Muse plush"))}</button>` +
    `<button type="button"${skin === "claude-pixel" ? ' class="on"' : ""} data-bubble-action="studio-skin-set" data-skin="claude-pixel" aria-pressed="${esc(String(skin === "claude-pixel"))}"${busyDis}>${esc(tr("Claude 小橘人", "Claude pixel"))}</button>` +
    `</div></div>` +
    `<div class="t3-comp-set-row"><div><strong>${esc(tr("右侧建议条样式", "Right suggestion strip style"))}</strong>` +
    `<span class="t3-comp-set-desc">${esc(tr("切换小人右侧 3 方向建议的展示形态，实时生效", "Switch how the 3 right-side suggestion strips appear, live"))}</span></div>` +
    `<div class="t3-comp-seg" role="group" aria-label="${esc(tr("右侧建议条样式", "Right suggestion strip style"))}">` +
    `<button type="button"${fanStyle === "fan" ? ' class="on"' : ""} data-bubble-action="studio-fan-style-set" data-fan-style="fan" aria-pressed="${esc(String(fanStyle === "fan"))}">${esc(tr("扇形条", "Fan"))}</button>` +
    `<button type="button"${fanStyle === "step" ? ' class="on"' : ""} data-bubble-action="studio-fan-style-set" data-fan-style="step" aria-pressed="${esc(String(fanStyle === "step"))}">${esc(tr("阶梯条", "Step"))}</button>` +
    `<button type="button"${fanStyle === "ghost" ? ' class="on"' : ""} data-bubble-action="studio-fan-style-set" data-fan-style="ghost" aria-pressed="${esc(String(fanStyle === "ghost"))}">${esc(tr("幽灵条", "Ghost"))}</button>` +
    `</div></div>` +
    `</div>` +
    `<div class="t3-comp-row-end"><button type="button" class="t3-comp-mbtn" data-bubble-action="open-drawer-settings">${esc(tr("更多高级脱敏与诊断 ↗", "More redaction & diagnostics ↗"))}</button></div>` +
    `</div>`;
}
