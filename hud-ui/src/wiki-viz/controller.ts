// UI interaction state and action dispatcher for wiki-viz (arch / handoff / loop).
import type { FleetLoopMode, WikiArchitectureGraph, WikiHandoffBrief, WikiVizSnapshot } from "./types";

const ALLOWED_WEAPONS: ReadonlySet<string> = new Set(["/grill", "/scout", "/redteam"]);
const ALLOWED_MODES: ReadonlySet<string> = new Set(["off", "bounded", "red_hunter", "blue_solver"]);

export type WikiVizFillOutcome = "filled" | "fallback" | "busy" | "no_scope";
export type WikiVizAskOutcome = "sent" | "busy" | "no_scope";

export interface WikiVizActionCallbacks {
  readonly getGraph: () => WikiArchitectureGraph;
  readonly getHandoff: () => WikiHandoffBrief;
  readonly getMermaidForNode: (nodeId: string | null) => string;
  readonly repaint: () => void;
  readonly copyText: (text: string) => Promise<boolean | void>;
  readonly toast: (msg: string) => void;
  readonly askSideChat: (text: string) => WikiVizAskOutcome;
  readonly fillDraft: (draft: string, onOutcome: (outcome: WikiVizFillOutcome) => void) => void;
  readonly navigatePage: (page: "arch" | "memory" | "loop" | "chat") => void;
  readonly runWeapon: (cmd: "/grill" | "/scout" | "/redteam") => WikiVizAskOutcome;
  readonly setFleetMode: (mode: FleetLoopMode) => void;
  readonly toggleFleetPause: () => void;
}

function firstNodeIdForFlow(graph: WikiArchitectureGraph, flowId: string): string | null {
  const edge = graph.edges.find((e) => e.flowIds.includes(flowId));
  return edge ? edge.from : (graph.nodes[0]?.id ?? null);
}

function resolveFocusNode(graph: WikiArchitectureGraph, selectedNodeId: string | null) {
  if (selectedNodeId) {
    const hit = graph.nodes.find((n) => n.id === selectedNodeId);
    if (hit) return hit;
  }
  return graph.nodes.find((n) => n.layerId === "L2") ?? graph.nodes[0] ?? null;
}

export function createWikiVizState() {
  let archView: "flow" | "layers" = "flow";
  let activeFlow = "all";
  let layerFilter = "all";
  let selectedNodeId: string | null = null;
  let mermaidOpen = false;
  let handoffAudience: "human" | "ai" = "human";
  let toastText = "";
  let scopeGen = 0;
  const ackRedlines = new Set<string>();

  const runCopy = (text: string, okMsg: string, okGlobalToast: string, cb: WikiVizActionCallbacks): void => {
    const gen = scopeGen;
    let task: Promise<boolean | void>;
    try { task = cb.copyText(text); } catch { task = Promise.reject(new Error("copy_failed")); }
    void Promise.resolve(task).then(
      (res) => {
        if (gen !== scopeGen) return;
        if (res === false) {
          toastText = "复制失败，请手动复制。";
          cb.toast("复制失败，请手动复制");
        } else {
          toastText = okMsg;
          cb.toast(okGlobalToast);
        }
        cb.repaint();
      },
      () => {
        if (gen !== scopeGen) return;
        toastText = "复制失败，请手动复制。";
        cb.toast("复制失败，请手动复制");
        cb.repaint();
      },
    );
  };

  const applyFill = (draft: string, filledMsg: string, cb: WikiVizActionCallbacks): void => {
    const gen = scopeGen;
    toastText = "";
    cb.fillDraft(draft, (outcome) => {
      if (gen !== scopeGen) return;
      if (outcome === "filled") toastText = filledMsg;
      else if (outcome === "fallback") toastText = "";
      else if (outcome === "busy") toastText = "小人正忙，请等当前操作完成后再填入。";
      else toastText = "当前不在会话页，请切回会话后再填入主输入框。";
      cb.repaint();
    });
  };

  const applyAsk = (outcome: WikiVizAskOutcome, cb: WikiVizActionCallbacks): void => {
    if (outcome === "sent") {
      toastText = "";
      return;
    }
    toastText = outcome === "busy"
      ? "小人正忙，请等当前操作完成后再发起。"
      : "当前不在会话页，请先切回会话再发起提问。";
    cb.repaint();
  };

  const snapshot = (): WikiVizSnapshot => ({
    archView,
    activeFlow,
    layerFilter,
    selectedNodeId,
    mermaidOpen,
    handoffAudience,
    ackRedlines: new Set(ackRedlines),
    toastText,
  });

  const resetForScope = (): void => {
    scopeGen += 1;
    archView = "flow";
    activeFlow = "all";
    layerFilter = "all";
    selectedNodeId = null;
    mermaidOpen = false;
    handoffAudience = "human";
    toastText = "";
    ackRedlines.clear();
  };

  const handleAction = (action: string, target: HTMLElement, cb: WikiVizActionCallbacks): boolean => {
    if (!action.startsWith("wv-")) return false;
    switch (action) {
      case "wv-arch-view": {
        const view = target.getAttribute("data-view");
        if (view !== "flow" && view !== "layers") return true;
        archView = view;
        activeFlow = "all";
        layerFilter = "all";
        selectedNodeId = null;
        mermaidOpen = false;
        toastText = "";
        cb.repaint();
        return true;
      }
      case "wv-flow-select": {
        const fid = target.getAttribute("data-flow-id") ?? "all";
        const graph = cb.getGraph();
        activeFlow = fid === "all" || graph.flows.some((f) => f.id === fid) ? fid : "all";
        mermaidOpen = false;
        toastText = "";
        selectedNodeId = activeFlow === "all" ? null : firstNodeIdForFlow(graph, activeFlow);
        cb.repaint();
        return true;
      }
      case "wv-layer-filter": {
        const lid = target.getAttribute("data-layer-id") ?? "all";
        const graph = cb.getGraph();
        layerFilter = lid === "all" || graph.layers.some((l) => l.id === lid) ? lid : "all";
        mermaidOpen = false;
        toastText = "";
        if (layerFilter === "all") selectedNodeId = null;
        else selectedNodeId = graph.nodes.find((n) => n.layerId === layerFilter)?.id ?? null;
        cb.repaint();
        return true;
      }
      case "wv-select-node":
      case "wv-jump-node": {
        const nid = target.getAttribute("data-node-id") ?? "";
        const graph = cb.getGraph();
        if (!nid || !graph.nodes.some((n) => n.id === nid)) return true;
        selectedNodeId = nid;
        activeFlow = "all";
        layerFilter = "all";
        mermaidOpen = false;
        toastText = "";
        cb.repaint();
        return true;
      }
      case "wv-clear-focus": {
        selectedNodeId = null;
        activeFlow = "all";
        layerFilter = "all";
        mermaidOpen = false;
        toastText = "";
        cb.repaint();
        return true;
      }
      case "wv-mermaid-toggle": {
        mermaidOpen = !mermaidOpen;
        cb.repaint();
        return true;
      }
      case "wv-mermaid-copy": {
        mermaidOpen = true;
        toastText = "";
        const graph = cb.getGraph();
        const node = resolveFocusNode(graph, selectedNodeId);
        const mermaid = cb.getMermaidForNode(node?.id ?? null);
        cb.repaint();
        runCopy(
          mermaid,
          node ? `已复制「${node.title}」局部 Mermaid 源码，下方已展开预览。` : "已复制 Mermaid 源码。",
          "Mermaid 源码已复制",
          cb,
        );
        return true;
      }
      case "wv-ask-node": {
        const node = resolveFocusNode(cb.getGraph(), selectedNodeId);
        if (!node) return true;
        const prompt = `请用大白话帮我解释「${node.title}」的上下游关系、核心职责与绑定风险（只读说明，不改代码）。`;
        applyAsk(cb.askSideChat(prompt), cb);
        return true;
      }
      case "wv-fill-node": {
        const node = resolveFocusNode(cb.getGraph(), selectedNodeId);
        if (!node) return true;
        const anchorHint = node.anchors[0]?.path ? `基于 ${node.anchors[0].path} ` : "";
        const ruleHint = node.redlines.length ? `，并严格遵守红线：${node.redlines.join("；")}` : "";
        const prompt = `${anchorHint}优化「${node.title}」${ruleHint}。先说明改动范围与验证方案。`;
        applyFill(prompt, `已填入主输入框：「${node.title}」改写草稿（只填不发）。`, cb);
        return true;
      }
      case "wv-handoff-audience": {
        const aud = target.getAttribute("data-audience");
        if (aud === "human" || aud === "ai") {
          handoffAudience = aud;
          toastText = "";
          cb.repaint();
        }
        return true;
      }
      case "wv-handoff-copy": {
        const md = cb.getHandoff().aiHandoffMd;
        if (!md) {
          toastText = "当前交接包为空。";
          cb.repaint();
          return true;
        }
        toastText = "";
        runCopy(md, `已复制脱敏交接包 Markdown（${md.length} 字符）。`, "交接包已复制", cb);
        return true;
      }
      case "wv-handoff-fill": {
        const md = cb.getHandoff().aiHandoffMd;
        if (!md) return true;
        applyFill(md, "已将脱敏交接包填入主输入框（只填不发）。", cb);
        return true;
      }
      case "wv-redline-ack": {
        const key = target.getAttribute("data-redline-key") ?? "";
        if (!key) return true;
        if (ackRedlines.has(key)) ackRedlines.delete(key);
        else ackRedlines.add(key);
        cb.repaint();
        return true;
      }
      case "wv-jump-flow": {
        const fid = target.getAttribute("data-flow-id") ?? "all";
        const graph = cb.getGraph();
        archView = "flow";
        activeFlow = fid === "all" || graph.flows.some((f) => f.id === fid) ? fid : "all";
        layerFilter = "all";
        selectedNodeId = activeFlow === "all" ? null : firstNodeIdForFlow(graph, activeFlow);
        mermaidOpen = false;
        toastText = "";
        cb.navigatePage("arch");
        return true;
      }
      case "wv-weapon": {
        const cmd = target.getAttribute("data-weapon-cmd") ?? "";
        if (ALLOWED_WEAPONS.has(cmd)) {
          applyAsk(cb.runWeapon(cmd as "/grill" | "/scout" | "/redteam"), cb);
        }
        return true;
      }
      case "wv-fleet-mode": {
        const mode = target.getAttribute("data-fleet-mode") ?? "";
        if (ALLOWED_MODES.has(mode)) cb.setFleetMode(mode as FleetLoopMode);
        return true;
      }
      case "wv-fleet-pause": {
        cb.toggleFleetPause();
        return true;
      }
      case "wv-toast-dismiss": {
        toastText = "";
        cb.repaint();
        return true;
      }
      default:
        return false;
    }
  };

  return { snapshot, resetForScope, handleAction };
}
