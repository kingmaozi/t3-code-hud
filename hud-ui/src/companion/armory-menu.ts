// Self-contained armory slash-command table, parser, and menu/nudge renderers.
// Leaf module: no imports from bubble modules.

export interface ArmoryHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
}

export interface ArmoryCommand {
  readonly command: string;
  readonly intent: string;
  readonly zh: string;
  readonly en: string;
}

export interface BotSkillsLike {
  readonly enabled: boolean;
  readonly disabled: readonly string[];
}

export const ARMORY_COMMANDS: readonly ArmoryCommand[] = [
  { command: "/grill", intent: "grill", zh: "需求互搏 · 逐题拍板", en: "Grill me · decide item by item" },
  { command: "/first", intent: "armory:first", zh: "#2 第一性原理拆解", en: "#2 First principles" },
  { command: "/100x", intent: "armory:100x", zh: "#4 100 倍性能基准", en: "#4 100x performance" },
  { command: "/cut50", intent: "armory:cut50", zh: "#5 删一半代码保留全部功能", en: "#5 Cut 50%" },
  { command: "/hunt", intent: "armory:hunt", zh: "#6 极端边界条件狩猎", en: "#6 Edge-case hunt" },
  { command: "/redteam", intent: "armory:redteam", zh: "#7 上线前红队审查", en: "#7 Red-team review" },
  { command: "/immune", intent: "armory:immune", zh: "#8 同类 Bug 永久免疫", en: "#8 Permanent immunity" },
];

interface BotSkillCommand extends ArmoryCommand {
  readonly id: string;
}

export const BOT_SKILL_COMMANDS = [
  { id: "align", command: "/align", intent: "bot:align", zh: "需求与边界 5 维对齐", en: "Align scope & boundaries" },
  { id: "watch", command: "/watch", intent: "bot:watch", zh: "防跑偏防偷懒监工", en: "Watch for drift & laziness" },
  { id: "arch", command: "/arch", intent: "bot:arch", zh: "架构与先删后加", en: "Architecture: cut before add" },
  { id: "audit", command: "/audit", intent: "bot:audit", zh: "证据审查与搜索", en: "Evidence audit & search" },
  { id: "verify", command: "/verify", intent: "bot:verify", zh: "真实验收防假完成", en: "Real verification" },
  { id: "plain", command: "/plain", intent: "bot:plain", zh: "大白话结构化翻译", en: "Plain-language structure" },
] as const satisfies readonly BotSkillCommand[];

export type BotSkillId = typeof BOT_SKILL_COMMANDS[number]["id"];

// Settings store short IDs. Only analyze requests carry the bot: intent.
export function botSkillIdOf(intentOrId: string): string {
  return BOT_SKILL_COMMANDS.find(c => c.id === intentOrId || c.intent === intentOrId)?.id ?? "";
}

export function isBotSkillDisabled(botSkills: BotSkillsLike | undefined, intentOrId: string): boolean {
  const id = botSkillIdOf(intentOrId);
  return !id || (botSkills !== undefined && (!botSkills.enabled || botSkills.disabled.includes(id)));
}

export const SCOUT_COMMANDS: readonly ArmoryCommand[] = [
  { command: "/scout", intent: "scout", zh: "查更好方案 · GitHub 对比吸收", en: "Scout better open-source solutions" },
];

export const WIKI_SKILL_COMMANDS: readonly ArmoryCommand[] = [
  { command: "/wiki-ingest", intent: "wiki:ingest", zh: "吸收对话与记忆更新需求与 Wiki", en: "Ingest chat & memory into Wiki" },
  { command: "/wiki-lint", intent: "wiki:lint", zh: "语义体检红线冲突与过时规范", en: "Lint redline conflicts & stale docs" },
  { command: "/wiki-compile", intent: "wiki:compile", zh: "去重重构全部项目 Wiki 章节", en: "Compile & deduplicate Wiki pages" },
];

export const ALL_SLASH_COMMANDS: readonly ArmoryCommand[] = [...SCOUT_COMMANDS, ...ARMORY_COMMANDS, ...BOT_SKILL_COMMANDS, ...WIKI_SKILL_COMMANDS];

export interface QuickBotAction {
  readonly intent: string;
  readonly zh: string;
  readonly en: string;
}

export const QUICK_BOT_ACTIONS: readonly QuickBotAction[] = [
  { intent: "bot:align", zh: "对需求定边界", en: "Align scope" },
  { intent: "bot:arch", zh: "看架构", en: "Check architecture" },
  { intent: "bot:watch", zh: "查跑偏", en: "Check drift" },
  { intent: "bot:audit", zh: "核证据", en: "Audit evidence" },
];

const BOT_SKILL_PROMPTS: Readonly<Record<string, readonly [string, string]>> = {
  "bot:align": ["请和我按目标、边界与禁区、架构方案、审查搜索依据、拍板清单五个维度对齐需求。", "Align requirements with me across five dimensions: goal, boundaries, architecture, evidence/search basis, and decision checklist."],
  "bot:arch": ["请检查当前架构方案，按先删后加原则指出多余与可删之处。", "Review the architecture and point out what to remove before adding."],
  "bot:watch": ["请检查当前进度有没有跑偏或偷懒，列出具体偏差与纠正动作。", "Check whether the current work drifted or cut corners; list concrete deviations and fixes."],
  "bot:audit": ["请审查当前结论的证据来源和搜索依据，标出没有证据支撑的部分。", "Audit the evidence and search basis behind the current conclusions; flag unsupported parts."],
  "bot:verify": ["请做一次真实验收，确认不是假完成，给出可复现的验收步骤和结果。", "Run real verification instead of trusting claims; give reproducible steps and results."],
  "bot:plain": ["请把当前结论翻译成大白话，并按结论、分点、风险与建议结构化输出。", "Translate the current conclusion into plain language structured by conclusion, bullets, risks and advice."],
};

export function parseArmoryCommand(text: string): { readonly command: string; readonly intent: string; readonly rest: string } | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return null;
  const match = /^(\S+)(?:\s+([\s\S]*))?$/.exec(trimmed);
  if (!match) return null;
  const token = match[1] ?? "";
  const hit = ALL_SLASH_COMMANDS.find((c) => c.command === token);
  if (!hit) return null;
  return { command: hit.command, intent: hit.intent, rest: (match[2] ?? "").trim() };
}

export function armoryCommandForIntent(intent: string): string | null {
  const hit = ALL_SLASH_COMMANDS.find((c) => c.intent === intent);
  return hit ? hit.command : null;
}

export function isBotSkillIntent(intent: string): boolean {
  return BOT_SKILL_COMMANDS.some((c) => c.intent === intent);
}

export function botSkillPrompt(intent: string, tr: ArmoryHelpers["tr"], botSkills?: BotSkillsLike): string {
  if (!isBotSkillIntent(intent) || isBotSkillDisabled(botSkills, intent)) return "";
  const pair = BOT_SKILL_PROMPTS[intent];
  return pair ? tr(pair[0], pair[1]) : "";
}

type AttributeTarget = {
  readonly getAttribute?: (name: string) => string | null;
  readonly dataset?: Readonly<Record<string, string | undefined>>;
};

export function skillIntentFromTarget(target: AttributeTarget | null | undefined): string {
  if (!target) return "";
  let value: string | null = null;
  try { value = typeof target.getAttribute === "function" ? target.getAttribute("data-skill-intent") : null; } catch { value = null; }
  if (value === null) value = target.dataset?.["skillIntent"] ?? null;
  return typeof value === "string" ? value.trim() : "";
}

export function armoryFilterForDraft(draft: string): { readonly open: boolean; readonly query: string } {
  if (!draft.startsWith("/") || /\s/.test(draft)) return { open: false, query: "" };
  return { open: true, query: draft };
}

export function renderArmoryMenu(
  input: { readonly open: boolean; readonly query: string; readonly botSkills?: BotSkillsLike } & ArmoryHelpers,
): string {
  if (!input.open) return "";
  const q = input.query.toLowerCase();
  const matches = (c: ArmoryCommand): boolean => !q || q === "/" || c.command.toLowerCase().startsWith(q);
  const scouts = SCOUT_COMMANDS.filter(matches), weapons = ARMORY_COMMANDS.filter(matches), skills = BOT_SKILL_COMMANDS.filter(matches), wikiSkills = WIKI_SKILL_COMMANDS.filter(matches);
  if (!scouts.length && !weapons.length && !skills.length && !wikiSkills.length) return "";
  const { tr, esc, botSkills } = input;
  const item = (c: ArmoryCommand, off = false): string =>
    `<button type="button" class="t3-comp-armory-item${off ? " is-disabled" : ""}" data-bubble-action="armory-pick" data-armory-command="${esc(c.command)}" data-armory-intent="${esc(c.intent)}"${off ? " disabled" : ""}>${esc(c.command)} ${esc(tr(c.zh, c.en))}</button>`;
  const group = (key: string, label: string, body: string): string =>
    body ? `<div class="t3-comp-armory-group" data-armory-group="${esc(key)}"><div class="t3-comp-armory-group-title">${esc(label)}</div>${body}</div>` : "";
  return `<div class="t3-comp-armory-menu" data-armory-menu="true" role="menu">` +
    group("scout", tr("方案比对", "Solution scout"), scouts.map((c) => item(c)).join("")) +
    group("weapons", tr("重武器", "Heavy weapons"), weapons.map((c) => item(c)).join("")) +
    group("bot-skills", tr("监工驯服技能", "Supervisor bot skills"), skills.map((c) => item(c, isBotSkillDisabled(botSkills, c.id))).join("")) +
    group("wiki-skills", tr("私有 Wiki 治理", "Private Wiki skills"), wikiSkills.map((c) => item(c)).join("")) +
    `</div>`;
}

export function renderArmoryNudge(
  nudge: { readonly intent: string; readonly label: string } | null | undefined,
  helpers: ArmoryHelpers,
): string {
  if (!nudge) return "";
  const hit = ALL_SLASH_COMMANDS.find((c) => c.intent === nudge.intent);
  if (!hit) return "";
  const label = nudge.label.trim() || helpers.tr(hit.zh, hit.en);
  return `<div class="t3-comp-armory-nudge-bar"><button type="button" class="t3-comp-armory-nudge" data-bubble-action="armory-nudge" data-armory-intent="${helpers.esc(nudge.intent)}">${helpers.esc(label)}</button></div>`;
}
