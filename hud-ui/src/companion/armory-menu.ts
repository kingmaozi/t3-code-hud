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

export const ARMORY_COMMANDS: readonly ArmoryCommand[] = [
  { command: "/grill", intent: "grill", zh: "需求互搏 · 逐题拍板", en: "Grill me · decide item by item" },
  { command: "/first", intent: "armory:first", zh: "#2 第一性原理拆解", en: "#2 First principles" },
  { command: "/100x", intent: "armory:100x", zh: "#4 100 倍性能基准", en: "#4 100x performance" },
  { command: "/cut50", intent: "armory:cut50", zh: "#5 删一半代码保留全部功能", en: "#5 Cut 50%" },
  { command: "/hunt", intent: "armory:hunt", zh: "#6 极端边界条件狩猎", en: "#6 Edge-case hunt" },
  { command: "/redteam", intent: "armory:redteam", zh: "#7 上线前红队审查", en: "#7 Red-team review" },
  { command: "/immune", intent: "armory:immune", zh: "#8 同类 Bug 永久免疫", en: "#8 Permanent immunity" },
];

export function parseArmoryCommand(text: string): { readonly command: string; readonly intent: string; readonly rest: string } | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return null;
  const match = /^(\S+)(?:\s+([\s\S]*))?$/.exec(trimmed);
  if (!match) return null;
  const token = match[1] ?? "";
  const hit = ARMORY_COMMANDS.find((c) => c.command === token);
  if (!hit) return null;
  return { command: hit.command, intent: hit.intent, rest: (match[2] ?? "").trim() };
}

export function armoryCommandForIntent(intent: string): string | null {
  const hit = ARMORY_COMMANDS.find((c) => c.intent === intent);
  return hit ? hit.command : null;
}

export function armoryFilterForDraft(draft: string): { readonly open: boolean; readonly query: string } {
  if (!draft.startsWith("/") || /\s/.test(draft)) return { open: false, query: "" };
  return { open: true, query: draft };
}

export function renderArmoryMenu(input: { readonly open: boolean; readonly query: string } & ArmoryHelpers): string {
  if (!input.open) return "";
  const q = input.query.toLowerCase();
  const matches = ARMORY_COMMANDS.filter((c) => !q || q === "/" || c.command.toLowerCase().startsWith(q));
  if (!matches.length) return "";
  const { tr, esc } = input;
  const items = matches
    .map(
      (c) =>
        `<button type="button" class="t3-comp-armory-item" data-bubble-action="armory-pick" data-armory-command="${esc(c.command)}" data-armory-intent="${esc(c.intent)}">${esc(c.command)} ${esc(tr(c.zh, c.en))}</button>`,
    )
    .join("");
  return `<div class="t3-comp-armory-menu" data-armory-menu="true" role="menu">${items}</div>`;
}

export function renderArmoryNudge(
  nudge: { readonly intent: string; readonly label: string } | null | undefined,
  helpers: ArmoryHelpers,
): string {
  if (!nudge) return "";
  const hit = ARMORY_COMMANDS.find((c) => c.intent === nudge.intent);
  if (!hit) return "";
  const label = nudge.label.trim() || helpers.tr(hit.zh, hit.en);
  return `<div class="t3-comp-armory-nudge-bar"><button type="button" class="t3-comp-armory-nudge" data-bubble-action="armory-nudge" data-armory-intent="${helpers.esc(nudge.intent)}">${helpers.esc(label)}</button></div>`;
}
