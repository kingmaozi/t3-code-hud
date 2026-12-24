// Structured architecture graph, handoff brief, and Fleet loop view types.
// Mirrors rust/crates/t3-companion/src/wiki_graph.rs (camelCase) with strict narrowing
// and deterministic fallbacks when running against older daemons.

export interface WikiArchLayer { readonly id: string; readonly label: string; readonly order: number; }
export interface WikiArchAnchor { readonly path: string; readonly role: string; }
export type WikiArchNodeStatus = "done" | "wip" | "risk";

export interface WikiArchNode {
  readonly id: string; readonly title: string; readonly subtitle: string;
  readonly layerId: string; readonly column: 0 | 1 | 2; readonly status: WikiArchNodeStatus;
  readonly completionPct: number; readonly idea: string;
  readonly redlines: readonly string[]; readonly anchors: readonly WikiArchAnchor[];
}
export interface WikiArchEdge {
  readonly id: string; readonly from: string; readonly to: string;
  readonly verb: string; readonly flowIds: readonly string[]; readonly feedback: boolean;
}
export interface WikiArchFlow { readonly id: string; readonly label: string; readonly summary: string; }
export interface WikiArchitectureGraph {
  readonly source: "llm" | "derived"; readonly summary: string;
  readonly layers: readonly WikiArchLayer[]; readonly nodes: readonly WikiArchNode[];
  readonly edges: readonly WikiArchEdge[]; readonly flows: readonly WikiArchFlow[];
}
export interface WikiHandoffBrief {
  readonly source: "llm" | "derived"; readonly oneLiner: string; readonly branch: string;
  readonly overallCompletionPct: number; readonly mainFlows: readonly string[];
  readonly doneSummary: readonly string[]; readonly nextSteps: readonly string[];
  readonly redlines: readonly string[]; readonly aiHandoffMd: string;
}

export type FleetLoopMode = "off" | "bounded" | "red_hunter" | "blue_solver";
export type FleetLoopState = "quiet" | "cruising" | "needs_you" | "held_quota" | "paused_circuit" | "done";
export type StallSeverity = "ok" | "warn" | "stuck";
export type StallSuggestedAction = "continue" | "watch" | "surface_needs_you" | "switch_approach";
export interface StallReport {
  repeatToolCount: number;
  repeatErrorCount: number;
  zeroDiffTurns: number;
  spinningOn: string;
  severity: StallSeverity;
  suggestedAction: StallSuggestedAction;
}
export interface AutoloopBudgetState {
  globalDispatchUsed: number;
  globalDispatchCap: number;
  windowStartMs: number;
  openBlockerDefects: number | null;
  codegraphCycles: number | null;
}

function boundedCount(value: unknown, cap: number): number {
  return typeof value === "number" && Number.isFinite(value) ? Math.min(cap, Math.max(0, Math.trunc(value))) : 0;
}

export function narrowStallReport(raw: unknown): StallReport | null {
  if (!isRec(raw)) return null;
  const severity = raw["severity"], action = raw["suggestedAction"], summary = raw["spinningOn"];
  return {
    repeatToolCount: boundedCount(raw["repeatToolCount"], 999),
    repeatErrorCount: boundedCount(raw["repeatErrorCount"], 999),
    zeroDiffTurns: boundedCount(raw["zeroDiffTurns"], 999),
    spinningOn: typeof summary === "string" ? summary.replace(/\p{Cc}/gu, "").trim().slice(0, 64) : "",
    severity: severity === "warn" || severity === "stuck" ? severity : "ok",
    suggestedAction: action === "watch" || action === "surface_needs_you" || action === "switch_approach" ? action : "continue",
  };
}

export function narrowAutoloopBudget(raw: unknown): AutoloopBudgetState | null {
  if (!isRec(raw)) return null;
  const signal = (v: unknown) => typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : null;
  return {
    globalDispatchUsed: boundedCount(raw["globalDispatchUsed"], 9999),
    globalDispatchCap: boundedCount(raw["globalDispatchCap"], 9999),
    windowStartMs: boundedCount(raw["windowStartMs"], Number.MAX_SAFE_INTEGER),
    openBlockerDefects: signal(raw["openBlockerDefects"]),
    codegraphCycles: signal(raw["codegraphCycles"]),
  };
}

export interface FleetLoopViewState {
  readonly stall?: StallReport | null;
  readonly stallThreadId?: string;
  readonly autoloop?: AutoloopBudgetState | null;
  readonly enabled: boolean; readonly scopeReady: boolean; readonly remoteReadonly: boolean;
  readonly globalPaused: boolean; readonly threadMode: FleetLoopMode; readonly fleetState: FleetLoopState;
  readonly holdReason: string | null; readonly idleStallCount: number; readonly boostReworkCount: number;
  readonly needsYouCount: number;
  readonly stats: { readonly total: number; readonly quiet: number; readonly cruising: number; readonly needsYou: number; readonly heldQuota: number; readonly pausedCircuit: number; };
  readonly workBusEnabled: boolean;
  readonly workBusStats: { readonly open: number; readonly leased: number; readonly prReady: number; readonly deferredHuman: number; readonly closed: number; };
  readonly busyGlobal: boolean; readonly busyMode: boolean; readonly errorText: string;
}
export interface WikiVizSnapshot {
  readonly health?: import("./health-types").HealthState;
  readonly archView: "flow" | "layers"; readonly activeFlow: string; readonly layerFilter: string;
  readonly selectedNodeId: string | null; readonly mermaidOpen: boolean;
  readonly handoffAudience: "human" | "ai"; readonly ackRedlines: ReadonlySet<string>; readonly toastText: string;
}
export interface FallbackScanModule { readonly name: string; readonly summary: string; readonly completionPct: number; readonly role: string; }
export interface FallbackProjectScan { readonly overallCompletionPct: number; readonly statusSummary: string; readonly modules: readonly FallbackScanModule[]; }
export interface FallbackBoundaryRecord { readonly boundaryId: string; readonly level: "red" | "amber" | "green"; readonly plainText: string; readonly status: "pending" | "confirmed" | "obsolete"; }
export interface WikiVizDocLike { readonly slug: string; readonly bodyMd: string; }
export interface WikiVizDataLike {
  readonly docs?: readonly WikiVizDocLike[];
  readonly architectureGraph?: WikiArchitectureGraph | null;
  readonly handoffBrief?: WikiHandoffBrief | null;
}

const DEFAULT_LAYERS: readonly WikiArchLayer[] = [
  { id: "L1", label: "交互与入口", order: 0 },
  { id: "L2", label: "核心业务与编排", order: 1 },
  { id: "L3", label: "数据存储与外部依赖", order: 2 },
];
const DENIED_ANCHOR_RE = /(?:^|\/)(?:\.env(?:\.[^/]*)?|id_rsa|id_ed25519|credentials(?:\.json)?|secrets?(?:\.[^/]*)?|\.\.)(?:$|\/)|\.pem$|\.key$|\.p12$|^[a-z][a-z0-9+.-]*:/i;

const isRec = (v: unknown): v is Record<string, unknown> => Boolean(v) && typeof v === "object" && !Array.isArray(v);
const collapseInline = (v: unknown, max: number): string => (typeof v === "string" ? v.replace(/\s+/g, " ").trim().slice(0, max) : "");
const cleanId = (v: unknown): string => (typeof v === "string" ? v.replace(/[^A-Za-z0-9_-]/g, "").slice(0, 32) : "");
const clampPct = (v: unknown): number => (typeof v === "number" && Number.isFinite(v) ? Math.min(100, Math.max(0, Math.round(v))) : 0);
const clampColumn = (v: unknown): 0 | 1 | 2 => {
  const n = typeof v === "number" && Number.isFinite(v) ? Math.trunc(v) : 0;
  return n <= 0 ? 0 : n >= 2 ? 2 : 1;
};
const normStatus = (v: unknown): WikiArchNodeStatus => {
  const s = typeof v === "string" ? v.trim().toLowerCase() : "";
  return s === "done" ? "done" : s === "risk" ? "risk" : "wip";
};

function narrowStrList(raw: unknown, maxItems: number, maxChars: number): string[] {
  const out: string[] = [];
  if (!Array.isArray(raw)) return out;
  for (const item of raw) {
    if (out.length >= maxItems) break;
    const s = collapseInline(item, maxChars);
    if (s && !out.includes(s)) out.push(s);
  }
  return out;
}

export function isSafeRelativeAnchorPath(raw: string): boolean {
  const p = raw.trim();
  if (!p || p.length > 200 || p.startsWith("/") || p.startsWith("\\") || p.startsWith("~")) return false;
  if (/[\x00-\x1f\x7f]/.test(p) || p.includes("\\")) return false;
  if (p.split("/").some((seg) => seg === ".." || seg === "")) return false;
  return !DENIED_ANCHOR_RE.test(p);
}

export function narrowArchitectureGraph(raw: unknown): WikiArchitectureGraph | null {
  if (!isRec(raw)) return null;
  const source: "llm" | "derived" = raw["source"] === "llm" ? "llm" : "derived";
  const summary = collapseInline(raw["summary"], 160);
  const seenLayers = new Set<string>();
  const indexedLayers: Array<{ ord: number; idx: number; layer: WikiArchLayer }> = [];
  if (Array.isArray(raw["layers"])) {
    raw["layers"].forEach((item, idx) => {
      if (indexedLayers.length >= 4 || !isRec(item)) return;
      const id = cleanId(item["id"]), label = collapseInline(item["label"], 40);
      if (!id || !label || seenLayers.has(id)) return;
      seenLayers.add(id);
      const ord = Math.min(16, Math.max(0, typeof item["order"] === "number" && Number.isFinite(item["order"]) ? Math.trunc(item["order"]) : idx));
      indexedLayers.push({ ord, idx, layer: { id, label, order: Math.min(3, ord) } });
    });
  }
  indexedLayers.sort((a, b) => a.ord - b.ord || a.idx - b.idx);
  const layers: readonly WikiArchLayer[] = indexedLayers.length ? indexedLayers.map((e, i) => ({ ...e.layer, order: i })) : DEFAULT_LAYERS;
  const layerIds = new Set(layers.map((l) => l.id)), fallbackLayer = layerIds.has("L2") ? "L2" : layers[0]!.id;

  const seenNodes = new Set<string>(), nodes: WikiArchNode[] = [];
  if (Array.isArray(raw["nodes"])) {
    for (const item of raw["nodes"]) {
      if (nodes.length >= 9 || !isRec(item)) continue;
      const id = cleanId(item["id"]), title = collapseInline(item["title"], 40);
      if (!id || !title || seenNodes.has(id)) continue;
      seenNodes.add(id);
      const candLayer = cleanId(item["layerId"] ?? item["layer_id"]);
      const anchors: WikiArchAnchor[] = [], seenPaths = new Set<string>();
      if (Array.isArray(item["anchors"])) {
        for (const anc of item["anchors"]) {
          if (anchors.length >= 4 || !isRec(anc)) continue;
          const p = collapseInline(anc["path"], 200);
          if (!isSafeRelativeAnchorPath(p) || seenPaths.has(p)) continue;
          seenPaths.add(p); anchors.push({ path: p, role: collapseInline(anc["role"], 80) });
        }
      }
      nodes.push({
        id, title, subtitle: collapseInline(item["subtitle"], 64),
        layerId: layerIds.has(candLayer) ? candLayer : fallbackLayer,
        column: clampColumn(item["column"]), status: normStatus(item["status"]),
        completionPct: clampPct(item["completionPct"] ?? item["completion_pct"]),
        idea: collapseInline(item["idea"], 240),
        redlines: narrowStrList(item["redlines"], 3, 120), anchors,
      });
    }
  }
  if (!nodes.length) return null;

  const seenFlows = new Set<string>(), flows: WikiArchFlow[] = [];
  if (Array.isArray(raw["flows"])) {
    for (const item of raw["flows"]) {
      if (flows.length >= 3 || !isRec(item)) continue;
      const id = cleanId(item["id"]), label = collapseInline(item["label"], 24);
      if (!id || !label || seenFlows.has(id)) continue;
      seenFlows.add(id); flows.push({ id, label, summary: collapseInline(item["summary"], 140) });
    }
  }

  const validNodes = new Set(nodes.map((n) => n.id)), validFlows = new Set(flows.map((f) => f.id));
  const seenEdges = new Set<string>(), edges: WikiArchEdge[] = [];
  let seq = 1;
  if (Array.isArray(raw["edges"])) {
    for (const item of raw["edges"]) {
      if (edges.length >= 16 || !isRec(item)) continue;
      const from = cleanId(item["from"] ?? item["source"]), to = cleanId(item["to"] ?? item["target"]);
      if (!from || !to || from === to || !validNodes.has(from) || !validNodes.has(to)) continue;
      let id = cleanId(item["id"]);
      while (!id || seenEdges.has(id)) id = `e${seq++}`;
      seenEdges.add(id);
      const rawFids = item["flowIds"] ?? item["flow_ids"], flowIds: string[] = [];
      if (Array.isArray(rawFids)) {
        for (const fid of rawFids) {
          const clean = cleanId(fid);
          if (validFlows.has(clean) && !flowIds.includes(clean)) flowIds.push(clean);
        }
      }
      edges.push({ id, from, to, verb: collapseInline(item["verb"], 24) || "流转", flowIds, feedback: item["feedback"] === true });
    }
  }
  return { source, summary, layers, nodes, edges, flows };
}

export function narrowHandoffBrief(raw: unknown): WikiHandoffBrief | null {
  if (!isRec(raw)) return null;
  const oneLiner = collapseInline(raw["oneLiner"] ?? raw["one_liner"], 200);
  if (!oneLiner) return null;
  const mdRaw = raw["aiHandoffMd"] ?? raw["ai_handoff_md"];
  return {
    source: raw["source"] === "llm" ? "llm" : "derived",
    oneLiner,
    branch: collapseInline(raw["branch"], 80) || "未知",
    overallCompletionPct: clampPct(raw["overallCompletionPct"] ?? raw["overall_completion_pct"]),
    mainFlows: narrowStrList(raw["mainFlows"] ?? raw["main_flows"], 3, 120),
    doneSummary: narrowStrList(raw["doneSummary"] ?? raw["done_summary"], 4, 120),
    nextSteps: narrowStrList(raw["nextSteps"] ?? raw["next_steps"], 4, 120),
    redlines: narrowStrList(raw["redlines"], 6, 140),
    aiHandoffMd: (typeof mdRaw === "string" ? mdRaw.trim() : "").slice(0, 4096),
  };
}

function classifyLayer(text: string): "L1" | "L2" | "L3" {
  const lower = text.toLowerCase();
  if (["ui", "hud", "web", "frontend", "view", "client", "app", "page", "component", "前台", "交互", "界面", "入口", "复核台", "接单"].some((kw) => lower.includes(kw))) return "L1";
  if (["store", "db", "sql", "migrat", "data", "storage", "cache", "memory", "infra", "repo", "存储", "数据库", "账本"].some((kw) => lower.includes(kw))) return "L3";
  return "L2";
}

function extractSectionBullets(md: string, heading: string, limit: number): string[] {
  const out: string[] = [];
  let inside = false;
  for (const raw of md.split(/\r?\n/)) {
    const t = raw.trim();
    if (t.startsWith("### ") || t.startsWith("## ")) { if (t.startsWith(heading)) { inside = true; continue; } if (inside) break; }
    if (!inside || !t || t.startsWith("#")) continue;
    const item = t.replace(/^[-*•]\s+/, "").trim();
    if (item && !item.startsWith("暂无") && !out.includes(item)) { out.push(item.slice(0, 120)); if (out.length >= limit) break; }
  }
  return out;
}

export function resolveArchitectureGraph(wikiData: WikiVizDataLike | null | undefined, fallbackScan: FallbackProjectScan, fallbackBoundaries: readonly FallbackBoundaryRecord[]): WikiArchitectureGraph {
  const existing = wikiData?.architectureGraph ? narrowArchitectureGraph(wikiData.architectureGraph) : null;
  if (existing && existing.nodes.length > 0) return existing;

  const overallPct = clampPct(fallbackScan.overallCompletionPct);
  const activeRedlines = fallbackBoundaries.filter((b) => b.status !== "obsolete" && b.plainText.trim().length > 0).map((b) => ({ text: b.plainText.trim().slice(0, 120), level: b.level }));
  const colCounter: Record<"L1" | "L2" | "L3", number> = { L1: 0, L2: 0, L3: 0 };
  const nodes: WikiArchNode[] = [];
  for (let i = 0; i < Math.min(9, fallbackScan.modules.length); i++) {
    const m = fallbackScan.modules[i]!, title = collapseInline(m.name, 40);
    if (!title) continue;
    const layer = classifyLayer(`${m.name} ${m.role}`), colNum = Math.min(2, colCounter[layer]);
    colCounter[layer] += 1;
    const pct = clampPct(m.completionPct);
    const matched = activeRedlines.filter((r) => r.text.includes(title) || (layer === "L3" && r.level === "red")).slice(0, 3);
    nodes.push({
      id: `n${i + 1}`, title, subtitle: collapseInline(m.summary, 64), layerId: layer,
      column: colNum === 0 ? 0 : colNum === 1 ? 1 : 2,
      status: pct >= 100 ? "done" : matched.some((r) => r.level === "red") ? "risk" : "wip",
      completionPct: pct, idea: collapseInline(m.role || m.summary || m.name, 240),
      redlines: matched.map((r) => r.text), anchors: [],
    });
  }
  if (!nodes.length) {
    const st: WikiArchNodeStatus = overallPct >= 100 ? "done" : "wip";
    nodes.push(
      { id: "n1", title: "入口与交互层", subtitle: "承接输入与展示", layerId: "L1", column: 0, status: st, completionPct: overallPct, idea: "负责接收请求、展示状态并引导操作。", redlines: [], anchors: [] },
      { id: "n2", title: "核心业务编排", subtitle: "主流程校验调度", layerId: "L2", column: 1, status: st, completionPct: overallPct, idea: "统一协调业务规则、边界检查与模块协作。", redlines: [], anchors: [] },
      { id: "n3", title: "私有存储与状态", subtitle: "持久化项目数据", layerId: "L3", column: 2, status: st, completionPct: overallPct, idea: "保存本地状态快照、历史记录与受保护边界。", redlines: [], anchors: [] },
    );
  }
  if (activeRedlines.length && nodes.every((n) => n.redlines.length === 0)) {
    const idx = Math.max(0, nodes.findIndex((n) => n.layerId === "L2")), target = nodes[idx]!, picked = activeRedlines.slice(0, 3);
    nodes[idx] = { ...target, redlines: picked.map((r) => r.text), status: target.status !== "done" && picked.some((r) => r.level === "red") ? "risk" : target.status };
  }
  const l1 = nodes.filter((n) => n.layerId === "L1").map((n) => n.id);
  const l2 = nodes.filter((n) => n.layerId === "L2").map((n) => n.id);
  const l3 = nodes.filter((n) => n.layerId === "L3").map((n) => n.id);
  const flows: WikiArchFlow[] = [{ id: "f1", label: "核心业务主链路", summary: "入口触发业务编排、落盘持久化并回流最新状态。" }];
  if (activeRedlines.length) flows.push({ id: "f2", label: "红线守卫链路", summary: "关键变更前核验已锁定红线与项目边界，阻断越界风险。" });
  const edges: WikiArchEdge[] = [];
  const push = (from: string, to: string, verb: string, feedback: boolean, flowId: string): void => {
    if (edges.length >= 16 || from === to || edges.some((e) => e.from === from && e.to === to && e.feedback === feedback)) return;
    edges.push({ id: `e${edges.length + 1}`, from, to, verb, flowIds: [flowId], feedback });
  };
  if (l2[0]) for (const src of l1) push(src, l2[0], "触发请求", false, "f1");
  else if (l3[0]) for (const src of l1) push(src, l3[0], "触发请求", false, "f1");
  if (l2[0] && l3[0]) { for (const dst of l3) push(l2[0], dst, "读写落盘", false, "f1"); push(l3[0], l2[0], "状态回流", true, "f1"); }
  for (const grp of [l1, l2, l3]) for (let i = 0; i + 1 < grp.length; i++) push(grp[i]!, grp[i + 1]!, "协同处理", false, "f1");
  const reqMd = wikiData?.docs?.find((d) => d.slug === "requirements")?.bodyMd ?? "";
  const ovMd = wikiData?.docs?.find((d) => d.slug === "overview")?.bodyMd ?? "";
  const summary = extractSectionBullets(reqMd, "### 核心目标", 1)[0]
    || ovMd.split(/\r?\n/).map((l) => l.trim()).find((l) => l && !l.startsWith("#"))?.slice(0, 160)
    || collapseInline(fallbackScan.statusSummary, 160) || "已按项目模块自动派生三层架构与动线视图。";
  return { source: "derived", summary, layers: DEFAULT_LAYERS, nodes, edges, flows };
}

export function resolveHandoffBrief(wikiData: WikiVizDataLike | null | undefined, fallbackScan: FallbackProjectScan, fallbackBoundaries: readonly FallbackBoundaryRecord[], graph: WikiArchitectureGraph, branch: string): WikiHandoffBrief {
  const existing = wikiData?.handoffBrief ? narrowHandoffBrief(wikiData.handoffBrief) : null;
  if (existing && existing.oneLiner) return existing;
  const reqMd = wikiData?.docs?.find((d) => d.slug === "requirements")?.bodyMd ?? "";
  const progMd = wikiData?.docs?.find((d) => d.slug === "progress")?.bodyMd ?? "";
  const overallPct = clampPct(fallbackScan.overallCompletionPct), safeBranch = collapseInline(branch, 80) || "未知";
  const oneLiner = extractSectionBullets(reqMd, "### 核心目标", 1)[0] || graph.summary || collapseInline(fallbackScan.statusSummary, 200) || "当前项目已完成本地骨架梳理，可结合架构图谱与边界清单快速接手。";
  const mainFlows = graph.flows.slice(0, 3).map((f) => (f.summary ? `${f.label}：${f.summary}` : f.label));
  const doneSummary = reqMd.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.includes("[已实现]")).map((l) => l.replace(/^[-*•]\s+/, "").slice(0, 120)).slice(0, 4);
  if (!doneSummary.length && fallbackScan.statusSummary.trim()) doneSummary.push(collapseInline(fallbackScan.statusSummary, 120));
  let nextSteps = reqMd.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.includes("[进行中]") || l.includes("[待拍板]")).map((l) => l.replace(/^[-*•]\s+/, "").slice(0, 120)).slice(0, 4);
  if (!nextSteps.length) nextSteps = progMd.split(/\r?\n/).map((l) => l.trim()).filter((l) => /^[-*•]\s+/.test(l) && !l.includes("Git 脏文件") && !l.includes("暂无")).map((l) => l.replace(/^[-*•]\s+/, "").slice(0, 120)).slice(0, 4);
  const redlines = fallbackBoundaries.filter((b) => b.status !== "obsolete" && b.plainText.trim().length > 0).map((b) => collapseInline(b.plainText, 140)).filter((v, i, a) => v.length > 0 && a.indexOf(v) === i).slice(0, 6);
  const lines = ["# 项目交接速览", "", "## 项目定位", `- 概览：${oneLiner}`, `- 分支：${safeBranch}`, `- 整体进度：${overallPct}%`];
  if (mainFlows.length) lines.push("", "## 核心主链路", ...mainFlows.map((x) => `- ${x}`));
  if (doneSummary.length) lines.push("", "## 已完成", ...doneSummary.map((x) => `- ${x}`));
  if (nextSteps.length) lines.push("", "## 下一步", ...nextSteps.map((x) => `- ${x}`));
  if (redlines.length) lines.push("", "## 硬红线与边界", ...redlines.map((x) => `- ${x}`));
  return { source: "derived", oneLiner, branch: safeBranch, overallCompletionPct: overallPct, mainFlows, doneSummary, nextSteps, redlines, aiHandoffMd: lines.join("\n").slice(0, 4096) };
}
