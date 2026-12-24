// Dual-view interactive SVG architecture map (Flow + Layers) and Boss 30s card.
// Pure renderer: every dynamic string and attribute passes esc().
import type { WikiArchEdge, WikiArchNode, WikiArchitectureGraph, WikiVizSnapshot } from "./types";

type Tr = (zh: string, en: string) => string;
type Esc = (value: unknown) => string;

export interface ArchWikiRenderInput {
  readonly graph: WikiArchitectureGraph;
  readonly overallCompletionPct: number;
  readonly scannedFilesCount: number;
  readonly viz: WikiVizSnapshot;
  readonly compiling: boolean;
  readonly loading: boolean;
  readonly remote: boolean;
  readonly errorText: string;
  readonly busy?: boolean;
  readonly statusText?: string | null;
  readonly evidenceText?: string | null;
  readonly draftText?: string | null;
}

interface PlacedNode {
  readonly node: WikiArchNode;
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
}

interface RoutedEdge {
  readonly edge: WikiArchEdge;
  readonly d: string;
  readonly lx: number;
  readonly ly: number;
}

function clipLabel(text: string, maxChars: number): string {
  const s = text.trim();
  return s.length > maxChars ? `${s.slice(0, maxChars - 1)}…` : s;
}

function statusClass(status: WikiArchNode["status"]): string {
  if (status === "done") return "is-done";
  if (status === "risk") return "is-risk";
  return "is-wip";
}

function statusBadgeLabel(status: WikiArchNode["status"], pct: number, tr: Tr): string {
  if (status === "done") return tr(`已完成 ${pct}%`, `Done ${pct}%`);
  if (status === "risk") return tr(`需关注 ${pct}%`, `Risk ${pct}%`);
  return tr(`开发中 ${pct}%`, `WIP ${pct}%`);
}

function layoutFlowNodes(nodes: readonly WikiArchNode[]): PlacedNode[] {
  const cols: [WikiArchNode[], WikiArchNode[], WikiArchNode[]] = [[], [], []];
  for (const n of nodes) cols[n.column].push(n);
  const colX = [36, 264, 492] as const;
  const w = 172;
  const topPad = 24;
  const areaH = 282;
  const out: PlacedNode[] = [];
  for (let c = 0; c < 3; c++) {
    const bucket = cols[c]!;
    if (!bucket.length) continue;
    const count = bucket.length;
    const gap = count >= 4 ? 10 : count === 3 ? 16 : 22;
    const h = Math.max(48, Math.min(72, Math.floor((areaH - gap * (count - 1)) / count)));
    const totalH = count * h + (count - 1) * gap;
    const startY = topPad + Math.floor((areaH - totalH) / 2);
    bucket.forEach((node, idx) => {
      out.push({ node, x: colX[c]!, y: startY + idx * (h + gap), w, h });
    });
  }
  return out;
}

function layoutLayerNodes(graph: WikiArchitectureGraph): { placed: PlacedNode[]; lanes: Array<{ id: string; label: string; y: number; h: number }> } {
  const sorted = [...graph.layers].sort((a, b) => a.order - b.order);
  const count = Math.max(1, sorted.length);
  const topPad = 14;
  const totalAvail = 302;
  const laneGap = 10;
  const laneH = Math.max(60, Math.floor((totalAvail - laneGap * (count - 1)) / count));
  const lanes = sorted.map((layer, idx) => ({
    id: layer.id,
    label: layer.label,
    y: topPad + idx * (laneH + laneGap),
    h: laneH,
  }));
  const laneMap = new Map(lanes.map((l) => [l.id, l]));
  const placed: PlacedNode[] = [];
  for (const lane of lanes) {
    const group = graph.nodes.filter((n) => n.layerId === lane.id);
    if (!group.length) continue;
    const innerLeft = 142;
    const innerRight = 674;
    const availW = innerRight - innerLeft;
    const gap = 12;
    const w = Math.min(170, Math.max(96, Math.floor((availW - gap * (group.length - 1)) / group.length)));
    const h = Math.min(60, lane.h - 18);
    const y = lane.y + Math.floor((lane.h - h) / 2);
    group.forEach((node, idx) => {
      placed.push({ node, x: innerLeft + idx * (w + gap), y, w, h });
    });
  }
  // Place any unmatched nodes into the first lane defensively.
  const placedIds = new Set(placed.map((p) => p.node.id));
  const fallbackLane = laneMap.get(sorted[0]?.id ?? "") ?? lanes[0];
  if (fallbackLane) {
    for (const node of graph.nodes) {
      if (!placedIds.has(node.id)) placed.push({ node, x: 142, y: fallbackLane.y + 10, w: 150, h: 52 });
    }
  }
  return { placed, lanes };
}

function routeEdges(edges: readonly WikiArchEdge[], placed: readonly PlacedNode[], mode: "flow" | "layers"): RoutedEdge[] {
  const byId = new Map(placed.map((p) => [p.node.id, p]));
  const pairSeen = new Map<string, number>();
  return edges.map((edge) => {
    const a = byId.get(edge.from);
    const b = byId.get(edge.to);
    if (!a || !b) return null;
    const pairKey = [edge.from, edge.to].sort().join("|");
    const dupIdx = pairSeen.get(pairKey) ?? 0;
    pairSeen.set(pairKey, dupIdx + 1);
    const ax = a.x + a.w / 2;
    const ay = a.y + a.h / 2;
    const bx = b.x + b.w / 2;
    const by = b.y + b.h / 2;

    if (edge.feedback) {
      const x1 = a.x + a.w / 2;
      const x2 = b.x + b.w / 2;
      const goBelow = Math.max(a.y + a.h, b.y + b.h) < 276;
      const y1 = goBelow ? a.y + a.h : a.y;
      const y2 = goBelow ? b.y + b.h : b.y;
      const bendY = goBelow ? Math.min(318, Math.max(y1, y2) + 34 + dupIdx * 10) : Math.max(14, Math.min(y1, y2) - 28 - dupIdx * 10);
      const d = `M${x1},${y1} C${x1},${bendY} ${x2},${bendY} ${x2},${y2}`;
      const lx = Math.round((x1 + x2) / 2);
      const ly = Math.round(0.25 * (y1 + y2) / 2 + 0.75 * bendY);
      return { edge, d, lx, ly };
    }

    if (mode === "flow") {
      if (Math.abs(a.x - b.x) < 10) {
        const goDown = ay < by;
        const x1 = a.x + a.w / 2 + (dupIdx ? 14 : 0);
        const y1 = goDown ? a.y + a.h : a.y;
        const y2 = goDown ? b.y : b.y + b.h;
        const mx = x1 + (a.x > 300 ? 22 : -22);
        const my = Math.round((y1 + y2) / 2);
        return { edge, d: `M${x1},${y1} Q${mx},${my} ${x1},${y2}`, lx: mx, ly: my };
      }
      const goRight = ax < bx;
      const x1 = goRight ? a.x + a.w : a.x;
      const x2 = goRight ? b.x : b.x + b.w;
      const y1 = a.y + a.h / 2 + (dupIdx ? (dupIdx % 2 === 1 ? -10 : 10) : 0);
      const y2 = b.y + b.h / 2;
      const cx = Math.round((x1 + x2) / 2);
      return { edge, d: `M${x1},${y1} C${cx},${y1} ${cx},${y2} ${x2},${y2}`, lx: cx, ly: Math.round((y1 + y2) / 2) + (dupIdx ? 10 : 0) };
    }

    // Layers view routing
    if (Math.abs(a.y - b.y) < 10) {
      const goRight = ax < bx;
      const x1 = goRight ? a.x + a.w : a.x;
      const x2 = goRight ? b.x : b.x + b.w;
      const y = Math.round(ay);
      return { edge, d: `M${x1},${y} L${x2},${y}`, lx: Math.round((x1 + x2) / 2), ly: y - 10 };
    }
    const goDown = ay < by;
    const x1 = a.x + a.w / 2;
    const y1 = goDown ? a.y + a.h : a.y;
    const x2 = b.x + b.w / 2;
    const y2 = goDown ? b.y : b.y + b.h;
    const cy = Math.round((y1 + y2) / 2);
    return { edge, d: `M${x1},${y1} C${x1},${cy} ${x2},${cy} ${x2},${y2}`, lx: Math.round((x1 + x2) / 2), ly: cy };
  }).filter((r): r is RoutedEdge => r !== null);
}

export function buildNodeMermaid(graph: WikiArchitectureGraph, nodeId: string | null): string {
  const focus = (nodeId ? graph.nodes.find((n) => n.id === nodeId) : null) ?? graph.nodes.find((n) => n.layerId === "L2") ?? graph.nodes[0];
  if (!focus) return "flowchart LR";
  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  const safeLbl = (t: string): string => t.replace(/["[\]]/g, "'");
  const related = graph.edges.filter((e) => e.from === focus.id || e.to === focus.id);
  const lines = ["flowchart LR"];
  if (!related.length) {
    lines.push(`  ${focus.id}["${safeLbl(focus.title)}"]`);
  } else {
    for (const e of related) {
      const a = byId.get(e.from);
      const b = byId.get(e.to);
      if (!a || !b) continue;
      lines.push(`  ${e.from}["${safeLbl(a.title)}"] -->|"${safeLbl(e.verb)}"| ${e.to}["${safeLbl(b.title)}"]`);
    }
  }
  return lines.join("\n");
}

function computeHighlights(graph: WikiArchitectureGraph, viz: WikiVizSnapshot) {
  const hiNodes = new Set<string>();
  const hiEdges = new Set<string>();
  if (viz.archView === "flow" && viz.activeFlow !== "all") {
    for (const e of graph.edges) {
      if (e.flowIds.includes(viz.activeFlow)) {
        hiEdges.add(e.id);
        hiNodes.add(e.from);
        hiNodes.add(e.to);
      }
    }
    return { hiNodes, hiEdges, filtering: true };
  }
  if (viz.archView === "layers" && viz.layerFilter !== "all") {
    for (const n of graph.nodes) if (n.layerId === viz.layerFilter) hiNodes.add(n.id);
    for (const e of graph.edges) if (hiNodes.has(e.from) || hiNodes.has(e.to)) hiEdges.add(e.id);
    return { hiNodes, hiEdges, filtering: true };
  }
  if (viz.selectedNodeId) {
    hiNodes.add(viz.selectedNodeId);
    for (const e of graph.edges) {
      if (e.from === viz.selectedNodeId || e.to === viz.selectedNodeId) {
        hiEdges.add(e.id);
        hiNodes.add(e.from);
        hiNodes.add(e.to);
      }
    }
    return { hiNodes, hiEdges, filtering: true };
  }
  return { hiNodes, hiEdges, filtering: false };
}

export function renderArchWikiPageHtml(input: ArchWikiRenderInput, tr: Tr, esc: Esc): string {
  const { graph, viz, compiling, loading, remote, errorText } = input;
  const topBanner = (errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(errorText)}</p>` : "") +
    (input.evidenceText ? `<pre class="t3-comp-bubble-draft">${esc(input.evidenceText)}</pre>` : "") +
    (input.statusText ? `<p class="t3-comp-bubble-status">${esc(input.statusText)}</p>` : "") +
    (input.draftText ? `<div class="t3-comp-draft-strip"><pre class="t3-comp-bubble-draft">${esc(input.draftText)}</pre></div>` : "");
  const compDis = compiling || loading || remote ? " disabled" : "";
  const askDis = input.busy === true ? " disabled" : "";
  const srcLabel = graph.source === "llm" ? tr("✨ AI 深度提炼", "✨ AI distilled") : tr("本地自动派生", "Local derived");
  const head = `<div class="t3-wv-phead"><div><h3>${esc(tr("项目架构与动线", "Architecture & flows"))}</h3>` +
    `<p>${esc(graph.summary || tr("双视角交互图谱，点击任意节点高亮上下游与老板 30 秒看懂卡", "Interactive dual-view graph; click any node to inspect flows"))}</p></div>` +
    `<div class="t3-wv-head-acts"><span class="t3-wv-badge is-green">${esc(tr(`整体 ${input.overallCompletionPct}%`, `${input.overallCompletionPct}%`))}</span>` +
    `<span class="t3-wv-badge is-muted">${esc(srcLabel)}</span>` +
    `<button type="button" class="t3-wv-btn is-soft" data-bubble-action="wiki-compile-now"${compDis}>${esc(compiling ? tr("扫描中…", "Scanning…") : tr("↻ 重新全仓扫描", "↻ Rescan repo"))}</button></div></div>`;

  const isFlow = viz.archView === "flow";
  const viewSwitch = `<div class="t3-wv-seg" role="group" aria-label="${esc(tr("架构图视角", "Graph view"))}">` +
    `<button type="button" class="t3-wv-seg-btn${isFlow ? " is-active" : ""}" data-bubble-action="wv-arch-view" data-view="flow" aria-pressed="${esc(String(isFlow))}">${esc(tr("① 业务动线图", "① Flow view"))}</button>` +
    `<button type="button" class="t3-wv-seg-btn${!isFlow ? " is-active" : ""}" data-bubble-action="wv-arch-view" data-view="layers" aria-pressed="${esc(String(!isFlow))}">${esc(tr("② 分层架构图", "② Layers view"))}</button></div>`;

  const chips = isFlow
    ? `<button type="button" class="t3-wv-chip${viz.activeFlow === "all" ? " is-active" : ""}" data-bubble-action="wv-flow-select" data-flow-id="all">${esc(tr("全部链路", "All flows"))}</button>` +
      graph.flows.slice(0, 3).map((f) => `<button type="button" class="t3-wv-chip${viz.activeFlow === f.id ? " is-active" : ""}" data-bubble-action="wv-flow-select" data-flow-id="${esc(f.id)}">${esc(f.label)}</button>`).join("")
    : `<button type="button" class="t3-wv-chip${viz.layerFilter === "all" ? " is-active" : ""}" data-bubble-action="wv-layer-filter" data-layer-id="all">${esc(tr("全部层级", "All layers"))}</button>` +
      graph.layers.map((l) => `<button type="button" class="t3-wv-chip${viz.layerFilter === l.id ? " is-active" : ""}" data-bubble-action="wv-layer-filter" data-layer-id="${esc(l.id)}">${esc(l.label)}</button>`).join("");

  const toolbar = `<div class="t3-wv-toolbar">${viewSwitch}<div class="t3-wv-chips">${chips}</div></div>`;
  const colHeaders = isFlow
    ? `<div class="t3-wv-col-heads"><span>${esc(tr("输入 / 触发", "Input / trigger"))}</span><span>${esc(tr("核心处理", "Core processing"))}</span><span>${esc(tr("输出 / 沉淀", "Output / store"))}</span></div>`
    : "";

  const layerResult = isFlow ? null : layoutLayerNodes(graph);
  const placed = isFlow ? layoutFlowNodes(graph.nodes) : layerResult!.placed;
  const routed = routeEdges(graph.edges, placed, viz.archView);
  const { hiNodes, hiEdges, filtering } = computeHighlights(graph, viz);

  const defs = `<defs>` +
    `<marker id="t3-wv-arr-m" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M1,1.5 L8.5,5 L1,8.5 Z" fill="currentColor" opacity="0.55"/></marker>` +
    `<marker id="t3-wv-arr-b" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M1,1.5 L8.5,5 L1,8.5 Z" fill="#2563eb"/></marker>` +
    `<marker id="t3-wv-arr-a" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M1,1.5 L8.5,5 L1,8.5 Z" fill="#d97706"/></marker></defs>`;

  const lanesSvg = layerResult ? layerResult.lanes.map((ln) => {
    const dim = viz.layerFilter !== "all" && viz.layerFilter !== ln.id;
    return `<g class="t3-wv-lane${dim ? " is-dimmed" : ""}"><rect class="t3-wv-lane-bg" x="12" y="${ln.y}" width="676" height="${ln.h}" rx="10"/>` +
      `<text class="t3-wv-lane-id" x="24" y="${ln.y + Math.floor(ln.h / 2) - 4}">${esc(ln.id)}</text>` +
      `<text class="t3-wv-lane-title" x="24" y="${ln.y + Math.floor(ln.h / 2) + 12}">${esc(clipLabel(ln.label, 8))}</text></g>`;
  }).join("") : "";

  const edgeLinesSvg = routed.map(({ edge, d }) => {
    const isAct = filtering && hiEdges.has(edge.id);
    const isDim = filtering && !isAct;
    const cls = `t3-wv-edge${isAct ? " is-active" : ""}${isDim ? " is-dimmed" : ""}${edge.feedback ? " is-feedback" : ""}`;
    const mk = isAct ? (edge.feedback ? "t3-wv-arr-a" : "t3-wv-arr-b") : "t3-wv-arr-m";
    return `<g class="${cls}" data-edge-id="${esc(edge.id)}"><path class="t3-wv-edge-line" d="${esc(d)}" marker-end="url(#${mk})"/></g>`;
  }).join("");

  const nodesSvg = placed.map(({ node, x, y, w, h }) => {
    const isSel = viz.selectedNodeId === node.id;
    const isDim = filtering && !hiNodes.has(node.id);
    const stCls = statusClass(node.status);
    const cls = `t3-wv-node ${stCls}${isSel ? " is-selected" : ""}${isDim ? " is-dimmed" : ""}`;
    const titleY = y + (h >= 60 ? 25 : 21);
    const subY = y + (h >= 60 ? 46 : 38);
    const pillW = 34;
    return `<g class="${cls}" data-bubble-action="wv-select-node" data-node-id="${esc(node.id)}" role="button" tabindex="0" aria-label="${esc(node.title)}">` +
      `<rect class="t3-wv-node-ring" x="${x - 3}" y="${y - 3}" width="${w + 6}" height="${h + 6}" rx="12"/>` +
      `<rect class="t3-wv-node-box" x="${x}" y="${y}" width="${w}" height="${h}" rx="9"/>` +
      `<rect class="t3-wv-node-bar ${stCls}" x="${x + 1}" y="${y + 8}" width="3.5" height="${h - 16}" rx="1.75"/>` +
      `<text class="t3-wv-node-title" x="${x + 12}" y="${titleY}">${esc(clipLabel(node.title, 11))}</text>` +
      `<rect class="t3-wv-node-pct-bg ${stCls}" x="${x + w - pillW - 7}" y="${y + 10}" width="${pillW}" height="16" rx="8"/>` +
      `<text class="t3-wv-node-pct ${stCls}" x="${x + w - pillW / 2 - 7}" y="${y + 21}" text-anchor="middle">${esc(`${node.completionPct}%`)}</text>` +
      `<text class="t3-wv-node-sub" x="${x + 12}" y="${subY}">${esc(clipLabel(node.subtitle, 15))}</text></g>`;
  }).join("");

  const pillsSvg = `<g class="t3-wv-edge-pills">${routed.map(({ edge, lx, ly }) => {
    const isAct = filtering && hiEdges.has(edge.id);
    const isDim = filtering && !isAct;
    const cls = `t3-wv-edge${isAct ? " is-active" : ""}${isDim ? " is-dimmed" : ""}${edge.feedback ? " is-feedback" : ""}`;
    const lbl = clipLabel(edge.verb, 8);
    const pw = Math.max(38, lbl.length * 10 + 14);
    return `<g class="${cls}"><rect class="t3-wv-pill-bg" x="${lx - pw / 2}" y="${ly - 8}" width="${pw}" height="16" rx="8"/>` +
      `<text class="t3-wv-pill-txt" x="${lx}" y="${ly + 3.4}" text-anchor="middle">${esc(lbl)}</text></g>`;
  }).join("")}</g>`;

  const svg = `<div class="t3-wv-svg-wrap"><svg class="t3-wv-svg" viewBox="0 0 700 330" role="img" aria-label="${esc(tr("交互式架构动线图", "Interactive architecture flow map"))}">` +
    defs + `<rect x="0" y="0" width="700" height="330" fill="transparent" data-bubble-action="wv-clear-focus"/>` +
    lanesSvg + edgeLinesSvg + nodesSvg + pillsSvg + `</svg></div>`;

  const legend = `<div class="t3-wv-legend"><div class="t3-wv-leg-items">` +
    `<span><i class="t3-wv-dot is-done"></i>${esc(tr("已完成", "Done"))}</span>` +
    `<span><i class="t3-wv-dot is-wip"></i>${esc(tr("开发中", "In progress"))}</span>` +
    `<span><i class="t3-wv-dot is-risk"></i>${esc(tr("风险关注", "Risk"))}</span></div>` +
    `<span class="t3-wv-leg-hint">${esc(tr("点击节点高亮上下游 · 点击空白恢复全图", "Click a node to focus · Click background to reset"))}</span></div>`;

  // Boss 30-second focus card
  const focus = (viz.selectedNodeId ? graph.nodes.find((n) => n.id === viz.selectedNodeId) : null)
    ?? graph.nodes.find((n) => n.layerId === "L2") ?? graph.nodes[0]!;
  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  const layerLabel = graph.layers.find((l) => l.id === focus.layerId)?.label ?? focus.layerId;
  const ups = graph.edges.filter((e) => e.to === focus.id).map((e) => ({ node: byId.get(e.from), verb: e.verb })).filter((x): x is { node: WikiArchNode; verb: string } => Boolean(x.node));
  const downs = graph.edges.filter((e) => e.from === focus.id).map((e) => ({ node: byId.get(e.to), verb: e.verb })).filter((x): x is { node: WikiArchNode; verb: string } => Boolean(x.node));

  const upChain = ups.length
    ? ups.map((u) => `<button type="button" class="t3-wv-chain-btn" data-bubble-action="wv-jump-node" data-node-id="${esc(u.node.id)}">${esc(u.node.title)}</button><span class="t3-wv-chain-v">(${esc(u.verb)})</span>`).join('<span class="t3-wv-chain-v">+</span>') + `<span class="t3-wv-chain-v">→</span>`
    : "";
  const downChain = downs.length
    ? `<span class="t3-wv-chain-v">→</span>` + downs.map((d) => `<span class="t3-wv-chain-v">(${esc(d.verb)})</span><button type="button" class="t3-wv-chain-btn" data-bubble-action="wv-jump-node" data-node-id="${esc(d.node.id)}">${esc(d.node.title)}</button>`).join('<span class="t3-wv-chain-v">/</span>')
    : "";
  const redlinesHtml = focus.redlines.length
    ? `<ul class="t3-wv-rl-list">${focus.redlines.map((r) => `<li><span class="t3-wv-badge is-red">${esc(tr("红线", "Rule"))}</span><span>${esc(r)}</span></li>`).join("")}</ul>`
    : `<p class="t3-wv-card-text is-muted">${esc(tr("该模块暂无额外绑定的硬红线。", "No extra redlines bound to this module."))}</p>`;

  const anchorsHtml = focus.anchors.length
    ? focus.anchors.map((a) => `<div class="t3-wv-anchor-row"><code class="t3-wv-anchor-path">${esc(a.path)}</code><span>${esc(a.role)}</span></div>`).join("")
    : `<p class="t3-wv-card-text is-muted">${esc(tr("暂无已验证的代码文件锚点。", "No verified file anchors yet."))}</p>`;

  const mermaidSrc = buildNodeMermaid(graph, focus.id);
  const mermaidBox = viz.mermaidOpen
    ? `<div class="t3-wv-mermaid-box"><div class="t3-wv-mermaid-head"><span>${esc(tr("局部 Mermaid 源码（可复制到文档）", "Node Mermaid source"))}</span>` +
      `<button type="button" class="t3-wv-link" data-bubble-action="wv-mermaid-toggle">${esc(tr("收起", "Hide"))}</button></div>` +
      `<pre class="t3-wv-mermaid-pre">${esc(mermaidSrc)}</pre></div>`
    : "";
  const toastHtml = viz.toastText
    ? `<div class="t3-wv-toast" role="status"><span>${esc(viz.toastText)}</span><button type="button" class="t3-wv-link" data-bubble-action="wv-toast-dismiss">${esc(tr("关闭", "Dismiss"))}</button></div>`
    : "";

  const bossCard = `<section class="t3-wv-card t3-wv-boss-card">` +
    `<div class="t3-wv-boss-head"><div class="t3-wv-boss-title"><h4>${esc(focus.title)}</h4>` +
    `<span class="t3-wv-badge is-muted">${esc(layerLabel)}</span>` +
    `<span class="t3-wv-badge ${statusClass(focus.status)}">${esc(statusBadgeLabel(focus.status, focus.completionPct, tr))}</span></div>` +
    `<div class="t3-wv-boss-acts">` +
    `<button type="button" class="t3-wv-btn" data-bubble-action="wv-ask-node"${askDis}>${esc(tr("针对这块问小人", "Ask buddy"))}</button>` +
    `<button type="button" class="t3-wv-btn" data-bubble-action="wv-fill-node">${esc(tr("让主 AI 改这块", "Fill main AI"))}</button>` +
    `<button type="button" class="t3-wv-btn is-primary" data-bubble-action="wv-mermaid-copy">${esc(tr("复制 Mermaid", "Copy Mermaid"))}</button></div></div>` +
    `<div class="t3-wv-boss-grid"><div class="t3-wv-subbox"><h5>${esc(tr("设计思路（老板 30 秒看懂）", "Design idea (30s read)"))}</h5><p class="t3-wv-card-text">${esc(focus.idea || focus.subtitle || tr("待补充说明。", "Details pending."))}</p></div>` +
    `<div class="t3-wv-subbox"><h5>${esc(tr("绑定红线", "Bound redlines"))}</h5>${redlinesHtml}</div></div>` +
    `<div class="t3-wv-chain-box"><h5>${esc(tr("上下游动线（点击节点直接跳转联动）", "Upstream / downstream flows"))}</h5><div class="t3-wv-chain">${upChain}<span class="t3-wv-chain-btn is-current">${esc(focus.title)}</span>${downChain}</div></div>` +
    `<details class="t3-wv-anchors"><summary><span>${esc(tr(`技术代码锚点（${focus.anchors.length} 处安全相对路径）`, `Code anchors (${focus.anchors.length})`))}</span><span>${esc(tr("展开 ▾", "Expand ▾"))}</span></summary><div class="t3-wv-anchor-list">${anchorsHtml}</div></details>` +
    mermaidBox + toastHtml + `</section>`;

  return `<div class="t3-comp-page t3-wv-page">${topBanner}<section class="t3-wv-card">${head}${toolbar}${colHeaders}${svg}${legend}</section>${bossCard}</div>`;
}
