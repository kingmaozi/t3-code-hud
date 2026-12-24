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

export type BotSkillMode = "core" | "supervise" | "creative" | "optimize";

interface BotSkillCommand extends ArmoryCommand {
  readonly id: string;
  readonly mode: BotSkillMode;
}

export const BOT_SKILL_MODE_GROUPS: ReadonlyArray<{ readonly mode: BotSkillMode; readonly zh: string; readonly en: string }> = [
  { mode: "core", zh: "基础核心", en: "Core" },
  { mode: "supervise", zh: "🛡️ 土豆姐·监工", en: "🛡️ @poteto · Supervise" },
  { mode: "creative", zh: "💡 土豆姐·创意", en: "💡 @poteto · Creative" },
  { mode: "optimize", zh: "⚡ 土豆姐·优化", en: "⚡ @poteto · Optimize" },
];

export const BOT_SKILL_COMMANDS = [
  { id: "align", command: "/align", intent: "bot:align", mode: "core", zh: "需求与边界 5 维对齐", en: "Align scope & boundaries" },
  { id: "watch", command: "/watch", intent: "bot:watch", mode: "core", zh: "防跑偏防偷懒监工", en: "Watch for drift & laziness" },
  { id: "arch", command: "/arch", intent: "bot:arch", mode: "core", zh: "架构与先删后加", en: "Architecture: cut before add" },
  { id: "audit", command: "/audit", intent: "bot:audit", mode: "core", zh: "证据审查与搜索", en: "Evidence audit & search" },
  { id: "verify", command: "/verify", intent: "bot:verify", mode: "core", zh: "真实验收防假完成", en: "Real verification" },
  { id: "plain", command: "/plain", intent: "bot:plain", mode: "core", zh: "大白话结构化翻译", en: "Plain-language structure" },
  // Distilled from @poteto (Lauren Tan) X posts & pstack
  { id: "shift-left", command: "/shift-left", intent: "bot:shift-left", mode: "supervise", zh: "左移焊死防复发", en: "Shift-left guardrails" },
  { id: "blast", command: "/blast", intent: "bot:blast", mode: "supervise", zh: "爆炸半径 5 级实证", en: "Blast-radius proof" },
  { id: "reframe", command: "/reframe", intent: "bot:reframe", mode: "creative", zh: "升维破框与磨深需求", en: "Reframe & sharpen" },
  { id: "chaos", command: "/chaos", intent: "bot:chaos", mode: "creative", zh: "混沌速写多原型赛马", en: "Chaos speedpaint & arena" },
  { id: "wish", command: "/wish", intent: "bot:wish", mode: "optimize", zh: "许愿式编程 5 维打磨", en: "Wish-driven 5-lens polish" },
  { id: "deslop", command: "/deslop", intent: "bot:deslop", mode: "optimize", zh: "去屎山注释与规则瘦身", en: "Deslop comments & rules" },
] as const satisfies readonly BotSkillCommand[];

export type BotSkillId = typeof BOT_SKILL_COMMANDS[number]["id"];

export const POTETO_SKILL_INTENTS: readonly string[] = [
  "bot:shift-left", "bot:blast", "bot:reframe", "bot:chaos", "bot:wish", "bot:deslop",
];

export function isPotetoSkillIntent(intent: string): boolean {
  return POTETO_SKILL_INTENTS.includes(intent);
}

export function potetoSkillSeedText(intent: string, rest: string, draft: string, tr: ArmoryHelpers["tr"]): string {
  const fromRest = rest.trim();
  if (fromRest) return fromRest;
  const fromDraft = draft.trim().replace(/^\/\S+(?:\s+|$)/, "").trim();
  if (fromDraft) return fromDraft;
  const hit = BOT_SKILL_COMMANDS.find((c) => c.intent === intent);
  return hit ? tr(hit.zh, hit.en) : tr("土豆姐变种方案", "@poteto variants");
}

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

export const CORE_WEAPON_COMMANDS: readonly ArmoryCommand[] = [
  { command: "/grill", intent: "grill", zh: "需求互搏 · 逐题拍板", en: "Grill me · decide item by item" },
  { command: "/scout", intent: "scout", zh: "GitHub 找更优方案", en: "Scout better open-source solutions" },
  { command: "/redteam", intent: "armory:redteam", zh: "上线前红队审查", en: "Red-team review" },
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
  "bot:shift-left": ["请按土豆姐 Shift Left 原则排查反复出现的同类错，把规则左移焊死到架构、强类型、Lint 或必红单测里，并清理多余文档禁令。", "Apply @poteto's Shift-Left principle to recurring mistakes: encode guardrails into architecture, types, lints, or failing tests first, and trim redundant text rules."],
  "bot:blast": ["请按爆炸半径 5 级实证审查本次改动：找出安全核心前提与 grep 看不见的隐性雷区，至少实跑证伪到第 4 级。", "Run a 5-level blast-radius proof on this change: find the core safety premise and hidden failure paths beyond grep, proving at least level 4 by running code."],
  "bot:reframe": ["请先用大白话复述我的真实目标，再用专家概念与跨领域类比升维破框，按四问把任务磨深并改写可执行提示词。", "Restate my real goal plainly, reframe it with expert terms and cross-domain analogies, sharpen it via the four pro questions, and rewrite an actionable prompt."],
  "bot:chaos": ["请不要只给第一版方案：按混沌速写多原型赛马思路，平行给出 3 条差异化架构/体验方案并横向对比，把落选方案亮点嫁接到胜出主干。", "Skip the first-draft instinct: propose 3 distinct prototype directions, compare them on one rubric, and graft the strongest parts of losers onto the winning base."],
  "bot:wish": ["请启动许愿式编程 5 维打磨（100 倍性能 / 删一半代码保全部功能 / 找齐极端边界与逻辑漏洞 / 无限 Token 重审技术方案 / 顶级工程师标准打磨），附实测基准、先删清单与老板拍板项。", "Run Wish-Driven 5-lens polish (100x perf, cut 50% code keeping all features, edge-case & logic hunt, infinite-token architecture rethink, top-engineer polish) with benchmarks and deletion list."],
  "bot:deslop": ["请按 Comment Sicko 与规则瘦身审计当前代码和文档：清掉废话注释与借口补丁，把能代码化的 AGENTS.md/规则文档下沉成类型、Lint 或测试。", "Audit comments and agent-facing text with Comment Sicko & Unslop: remove tautology/excuse comments, convert enforceable rules into types/lints/tests, and cut AI filler."],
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
  const bareSlash = !q || q === "/";
  const matches = (c: ArmoryCommand): boolean => bareSlash || c.command.toLowerCase().startsWith(q);
  const core = CORE_WEAPON_COMMANDS.filter(matches);
  const typedBotSkills = bareSlash
    ? []
    : BOT_SKILL_COMMANDS.filter((c) => matches(c) && !isBotSkillDisabled(input.botSkills, c.id));
  if (!core.length && !typedBotSkills.length) return "";
  const { tr, esc } = input;
  const item = (c: ArmoryCommand): string =>
    `<button type="button" class="t3-comp-armory-item" data-bubble-action="armory-pick" data-armory-command="${esc(c.command)}" data-armory-intent="${esc(c.intent)}">${esc(c.command)} ${esc(tr(c.zh, c.en))}</button>`;
  const groups: string[] = [];
  if (core.length) {
    groups.push(
      `<div class="t3-comp-armory-group" data-armory-group="weapons"><div class="t3-comp-armory-group-title">${esc(tr("核心重武器", "Core weapons"))}</div>${core.map(item).join("")}</div>`,
    );
  }
  if (typedBotSkills.length) {
    groups.push(
      `<div class="t3-comp-armory-group" data-armory-group="poteto-skills"><div class="t3-comp-armory-group-title">${esc(tr("监工技能（含土豆姐三模式）", "Supervisor & @poteto skills"))}</div>${typedBotSkills.map(item).join("")}</div>`,
    );
  }
  return `<div class="t3-comp-armory-menu" data-armory-menu="true" role="menu">${groups.join("")}</div>`;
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
