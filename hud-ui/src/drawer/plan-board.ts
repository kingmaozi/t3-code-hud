import { chatEnvironmentId } from "./router-context";
import type { HudBoardArtifact } from "../generated/protocol";
import { esc, items } from "./helpers";
import { createPlanLayout, type PlanLayoutModule } from "./plan-layout";
import type {
  DrawerBoardPayload, DrawerBoardStepInput, DrawerRuntime, NormalizedBoard, NormalizedBoardStep, PlanRouteIdentity, PlanStepProgress, RemoteRpcResult,
} from "./types";

type RemoteRpcWithErr = RemoteRpcResult & { readonly error?: unknown };

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

export interface PlanBoardModule extends PlanLayoutModule {
  positionConversationTools: () => void;
  boardMismatch: () => boolean;
  boardProblem: () => string;
  boardData: () => NormalizedBoard;
  planStepProgress: (board?: NormalizedBoard) => PlanStepProgress;
  activePlanRouteIdentity: () => PlanRouteIdentity;
  remotePlanEnvironmentId: () => string;
  remotePlanContextReady: () => boolean;
  normalizeRemoteThreadPlan: (projection: Record<string, unknown>, environmentId: string, threadId: string, projectRoot?: string) => DrawerBoardPayload;
  planMirrorRelativePath: (threadId: string) => Promise<string>;
  normalizeRemotePlanMirror: (contents: string, environmentId: string, threadId: string, projectRoot: string) => DrawerBoardPayload | null;
  newestRemotePlan: (nativePlan: DrawerBoardPayload | null, mirroredPlan: DrawerBoardPayload | null) => DrawerBoardPayload | null;
  renderLiveBoard: () => void;
  setPlanPopover: (open: boolean, pinned?: boolean) => void;
  deferPlanPopoverClose: () => void;
  handlePlanPointerDown: (e: PointerEvent) => void;
  handlePlanPointerEnter: (e: PointerEvent) => void;
  handlePlanPointerLeave: (e: PointerEvent) => void;
  handlePlanClick: (e: MouseEvent) => void;
  pollBoard: () => Promise<boolean>;
  scheduleBoardPoll: () => void;
}

export function createPlanBoard(rt: DrawerRuntime): PlanBoardModule {
  const { state, cache, errors, tr, icon, later, cancelTimer, request, UUID_RE } = rt;

  const layout = createPlanLayout(rt, {
    activePlanRouteIdentity: () => activePlanRouteIdentity(),
    positionConversationTools: () => positionConversationTools(),
  });

  function positionConversationTools(): void {
    const { root, liveBoard, planHandle, runtimePill, planDock } = rt;
    if (!root || !liveBoard || rt.disposed) return;
    layout.placeTitleControls();
    const board = boardData();
    const available = (state.connected || remotePlanContextReady()) && !boardProblem() && hasActualPlan(board) && !boardMismatch();
    const hudPop = document.getElementById?.("t3-hud-popover");
    const hudPopBlocking = hudPop ? Boolean(hudPop.classList?.contains?.("visible") && hudPop.dataset?.mode !== "quota") : rt.hudComposerPopoverOpen;
    const occluded = root.classList.contains("is-occluded");
    const canShow = !state.open && !occluded && !hudPopBlocking;
    const wantPlan = available && canShow;
    const wantRuntime = layout.hasValidTaskRuntime() && canShow;
    const anchored = layout.placePlanHandle(wantPlan || wantRuntime, { plan: wantPlan, runtime: wantRuntime });
    const showPlan = anchored && wantPlan;
    const showRuntime = anchored && wantRuntime;
    if (planHandle) {
      planHandle.hidden = !showPlan;
      planHandle.classList.toggle("is-occluded", occluded);
      planHandle.setAttribute("aria-haspopup", "true");
      planHandle.setAttribute("aria-controls", "t3-hub-live-board");
      planHandle.setAttribute("aria-expanded", String(!!(showPlan && state.planOpen)));
    }
    if (runtimePill) {
      runtimePill.hidden = !showRuntime;
      runtimePill.classList.toggle("is-occluded", occluded);
      if (showRuntime) layout.renderRuntimePill(false);
    }
    if (planDock) {
      planDock.hidden = !((showPlan && planHandle?.parentElement === planDock) || (showRuntime && runtimePill?.parentElement === planDock));
      planDock.classList.toggle("is-occluded", occluded);
    }
    layout.syncRuntimeTimer(showRuntime);
    if (!(showPlan && state.planOpen)) liveBoard.hidden = true;
    else {
      renderPlanPopoverContent(board);
      layout.positionPlanPopover();
    }
  }

  function boardMismatch(): boolean {
    const remoteEnv = remotePlanEnvironmentId();
    if (cache.board?.remote === true) {
      const cur = rt.currentThreadId();
      return !remoteEnv || String(cache.board.environmentId || "").toLowerCase() !== remoteEnv.toLowerCase() || String(cache.board.threadId || "") !== cur || String(state.threadId || "") !== cur;
    }
    const route = rt.routeHint();
    const prefixed = /^\/?_t3_env_(?:\/|[?#]|$)/i.test(route);
    const explicitPair = route.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i);
    if (prefixed && (!explicitPair || /\/\//.test(route.replace(/[?#].*$/, "")))) return true;
    if (state.threadId === "__NEW__") {
      const projectId = route.match(new RegExp(`^/?(?:_t3_env_/)?(?:projects?|workspaces?)/(${UUID_RE})/(?:new|draft)(?:[/?#]|$)`, "i"))?.[1];
      return !projectId || state.context?.draftProjectVerified !== true || state.context?.threadId !== "__NEW__" || String(state.context?.projectId || "").toLowerCase() !== projectId.toLowerCase() || !state.projectRoot || state.context?.projectRoot !== state.projectRoot;
    }
    const candidate = explicitPair || route.match(/^\/?([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/);
    let routeEnvId = candidate?.[1] || "";
    let routeThreadId = candidate?.[2] || "";
    try {
      if (candidate) {
        routeEnvId = decodeURIComponent(routeEnvId);
        routeThreadId = decodeURIComponent(routeThreadId);
      }
    } catch {
      return true;
    }
    const pair = candidate && !/^(?:projects?|workspaces?)$/i.test(routeEnvId) && (explicitPair || !/^(?:threads|_chat)$/i.test(routeEnvId)) ? candidate : null;
    if (pair && (String(state.context?.environmentId || "").toLowerCase() !== routeEnvId.toLowerCase() || String(state.threadId || "") !== routeThreadId || !state.projectRoot || state.context?.projectRoot !== state.projectRoot)) return true;
    const contextId = state.context?.threadId || state.context?.thread?.id;
    if (!pair && rt.currentThreadId() !== (state.threadId || "__NEW__")) return true;
    return !!(contextId && state.threadId && String(contextId) !== String(state.threadId));
  }

  function boardProblem(): string {
    const boardErr = errors.board as { code?: string } | undefined;
    if (cache.board?.remote === true) return boardMismatch() ? tr("会话未匹配", "Session mismatch") : errors.board ? tr("远程计划暂不可用", "Remote plan unavailable") : "";
    if (rt.contextLoading) return tr("读取中", "Loading");
    if (!state.connected) return /无法确认(?:新)?会话所属项目/.test(state.contextError) ? tr("未确认所属项目", "Project not identified") : state.contextError ? tr("连接失败", "Connection failed") : tr("读取中", "Loading");
    if (boardMismatch() || boardErr?.code === "board_thread_mismatch") return tr("会话未匹配", "Session mismatch");
    if (errors.board) return tr("读取失败，请刷新", "Read failed; refresh");
    if (cache.board?.planReadError === "too_large") return tr("计划文件过大，暂无法显示", "Plan file is too large to display");
    if (cache.board?.planReadError === "unsafe_path") return tr("计划路径无法安全确认", "Plan path cannot be verified safely");
    if (cache.board?.planReadError) return tr("计划读取失败", "Could not read the plan");
    return cache.board ? "" : tr("读取中", "Loading");
  }

  function boardData(): NormalizedBoard {
    const raw: DrawerBoardPayload = cache.board?.board || cache.board || {};
    const steps: NormalizedBoardStep[] = items<string | DrawerBoardStepInput>(raw, ["steps", "items", "plan"]).map((rawStep, i) => {
      const step: DrawerBoardStepInput = typeof rawStep === "string" ? { text: rawStep } : rawStep;
      const s = String(step.status || step.state || (step.completed ? "completed" : "pending")).replace(/_/g, "-");
      const status: NormalizedBoardStep["status"] = /^(completed|done|success|succeeded)$/.test(s)
        ? "completed"
        : /^(in-progress|running|active|started)$/.test(s)
          ? "in-progress"
          : "pending";
      return { ...step, id: String(step.id ?? i), text: String(step.text || step.title || step.content || step.step || ""), status };
    });
    const completed = Number(raw.progress?.completed ?? steps.filter((s) => s.status === "completed").length) || 0;
    const total = Number(raw.progress?.total ?? steps.length) || 0;
    return {
      ...raw,
      steps,
      progress: { completed, total },
      subagents: items<Record<string, unknown>>(raw, ["subagents", "runs", "delegates"]),
      artifacts: items<HudBoardArtifact>(raw, ["artifacts", "documents"]),
    };
  }

  function planStepProgress(board: NormalizedBoard = boardData()): PlanStepProgress {
    const steps = Array.isArray(board.steps) ? board.steps : [];
    const total = Math.max(0, Number(board.progress?.total) || steps.length || 0);
    if (!total) return { current: 0, total: 0, completed: 0, done: false, percent: 0, label: tr("查看计划", "View plan") };
    const completed = Math.max(0, Number(board.progress?.completed) || 0);
    const activeIdx = steps.findIndex((s) => s.status === "in-progress");
    const pendingIdx = steps.findIndex((s) => s.status !== "completed" && s.status !== "in-progress");
    const done = steps.length ? steps.length >= total && steps.slice(0, total).every((s) => s.status === "completed") : completed >= total;
    const current = Math.min(total, Math.max(1, activeIdx >= 0 ? activeIdx + 1 : pendingIdx >= 0 ? pendingIdx + 1 : done ? total : completed + 1));
    return {
      current,
      total,
      completed,
      done,
      percent: done ? 100 : Math.round((current / total) * 100),
      label: done ? tr(`第 ${total} / ${total} 步 · 已完成`, `Step ${total} of ${total} · complete`) : tr(`第 ${current} / ${total} 步`, `Step ${current} of ${total}`),
    };
  }

  function activePlanRouteIdentity(): PlanRouteIdentity {
    const src = String(rt.routeHint() || "");
    const path = (src.includes("#") ? src.slice(src.lastIndexOf("#") + 1) : src).split(/[?#]/, 1)[0] || "";
    let environmentId = "";
    let routeThreadId = "";
    let explicitEnvironment = false;
    let match = path.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i);
    if (match) {
      environmentId = match[1] || "";
      routeThreadId = match[2] || "";
      explicitEnvironment = true;
    } else {
      match = path.match(/^\/?([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/);
      if (match && match[1] && chatEnvironmentId(path)) {
        environmentId = match[1];
        routeThreadId = match[2] || "";
      }
    }
    try {
      if (environmentId) environmentId = decodeURIComponent(environmentId);
      if (routeThreadId) routeThreadId = decodeURIComponent(routeThreadId);
    } catch {
      return { environmentId: "", threadId: "" };
    }
    const threadId = rt.currentThreadId();
    if (!environmentId || !routeThreadId || routeThreadId !== threadId) {
      return { environmentId: "", threadId };
    }
    return { environmentId, threadId, explicitEnvironment };
  }

  function remotePlanProject(environmentId: string, threadId: string): { environmentId: string; threadId: string; projectRoot: string } | null {
    if (!environmentId || !threadId || typeof window.__t3HudRemoteProject !== "function") return null;
    try {
      const p = window.__t3HudRemoteProject({ environmentId, threadId });
      const pr = p?.projectRoot;
      const ok = typeof pr === "string" && (pr.startsWith("/") || /^[A-Za-z]:[\\/]/.test(pr)) && pr.trim() === pr && !hasControlChars(pr) && !pr.split(/[\\/]+/).includes("..");
      return p?.environmentId === environmentId && p?.threadId === threadId && ok ? { environmentId, threadId, projectRoot: pr } : null;
    } catch {
      return null;
    }
  }

  function isRemotePlanContext(): boolean {
    return state.context?.remote === true || state.context?.isRemote === true || state.context?.environment?.remote === true;
  }

  function verifiedLocalPlanContext({ environmentId, threadId }: PlanRouteIdentity = activePlanRouteIdentity()): boolean {
    const ctx = state.context;
    const localEnv = ctx?.environmentId || ctx?.environment?.id;
    return !!(
      state.connected &&
      !rt.contextLoading &&
      !isRemotePlanContext() &&
      environmentId &&
      String(localEnv || "").toLowerCase() === environmentId.toLowerCase() &&
      threadId === state.threadId &&
      threadId === (ctx?.threadId || ctx?.thread?.id) &&
      state.projectRoot &&
      state.projectRoot === ctx?.projectRoot
    );
  }

  function remotePlanEnvironmentId(): string {
    if (!state.threadId || state.threadId === "__NEW__") return "";
    const id = activePlanRouteIdentity();
    const envId = id.environmentId;
    if (!envId || id.threadId !== String(state.threadId) || verifiedLocalPlanContext(id)) return "";
    const explicitRemote = isRemotePlanContext();
    if (rt.contextLoading && !explicitRemote) return "";
    return remotePlanProject(envId, id.threadId) || explicitRemote || (!state.context && !!state.contextError) ? envId : "";
  }

  function remotePlanContextReady(): boolean {
    const envId = remotePlanEnvironmentId();
    const b = cache.board;
    return !!envId && b?.remote === true && String(b.environmentId || "").toLowerCase() === envId.toLowerCase() && String(b.threadId || "") === rt.currentThreadId();
  }

  function normalizeRemoteThreadPlan(
    projection: Record<string, unknown>,
    environmentId: string,
    threadId: string,
    projectRoot = "",
  ): DrawerBoardPayload {
    const projThread = projection?.thread as Record<string, unknown> | undefined;
    if (String(projThread?.id || "") !== threadId) throw new Error("remote thread mismatch");
    const plans = Array.isArray(projection.plans) ? (projection.plans as Record<string, unknown>[]) : [];
    const turns = [...items<Record<string, unknown>>(projection, ["turnItems"]), ...items<Record<string, unknown>>(projection, ["visibleTurnItems"])].map((t) => {
      const inner = t?.item as Record<string, unknown> | undefined;
      return inner && typeof inner === "object"
        ? {
            ...inner,
            parentItemId: inner.parentItemId ?? t.parentItemId,
            parent_item_id: inner.parent_item_id ?? t.parent_item_id,
            ordinal: Number.isFinite(inner.ordinal) ? inner.ordinal : t.ordinal,
          }
        : t;
    });
    const extractRemotePlanUpdateItem = (): { steps: NormalizedBoardStep[]; cleared: boolean; updatedAt: string; callTime: number } | null => {
      const toolTypes = ["mcp_tool_call", "dynamic_tool", "dynamic_tool_call", "tool_call"];
      const doneStatuses = new Set(["completed", "succeeded", "success", "done"]);
      const firstText = (...vals: unknown[]): string => (vals.find((v) => typeof v === "string" && v) as string | undefined) || "";
      const knownServer = /^(?:t3[_-](?:hub|code)|briking[_-]t3[_-]hub)$/i;
      const normRoot = (v: string): string => v.replace(/[\\/]+$/, "") || (v.startsWith("/") ? "/" : v);
      const expectedRoot = typeof projectRoot === "string" && projectRoot ? normRoot(projectRoot) : "";
      let newest: { candidate: { steps: NormalizedBoardStep[]; cleared: boolean; updatedAt: string; callTime: number }; callTime: number; ordinal: number } | null = null;
      for (const item of turns) {
        if (!item || typeof item !== "object" || !toolTypes.includes(String(item.type || item.kind || "")) || item.parentItemId || item.parent_item_id) continue;
        const itemThread = item.thread as Record<string, unknown> | undefined;
        if ((item.threadId && String(item.threadId) !== threadId) || (itemThread?.id && String(itemThread.id) !== threadId)) continue;
        const itemOut = item.output as Record<string, unknown> | undefined;
        if (!doneStatuses.has(String(item.status || "").toLowerCase()) || itemOut?.isError === true) continue;
        const name = firstText(item.toolName, item.tool, item.name);
        const server = firstText(item.serverName, item.server);
        const qualified = /^(?:mcp__(.+)__plan_update|([\w.-]+)\.plan_update)$/.exec(name);
        const toolSource = item.toolSource as Record<string, unknown> | undefined;
        const mcpSrc = toolSource?.kind === "integration" ? firstText(toolSource.key) : "";
        const srcNs = /^mcp:([\w.-]+)$/.exec(mcpSrc)?.[1] || "";
        const qNs = qualified?.[1] || qualified?.[2] || "";
        const nss = [qNs, server, srcNs].filter(Boolean);
        if (nss.length > 1 && new Set(nss.map((ns) => ns.toLowerCase())).size > 1) continue;
        const ns = qNs || server || srcNs;
        if (!(qualified || name === "plan_update") || !knownServer.test(ns)) continue;
        const rawArgs = item.input ?? item.arguments;
        if (!rawArgs || typeof rawArgs !== "object" || Array.isArray(rawArgs)) continue;
        const args = rawArgs as Record<string, unknown>;
        if (args.threadId != null && args.threadId !== "" && args.threadId !== threadId) continue;
        if (args.projectRoot != null && args.projectRoot !== "" && (typeof args.projectRoot !== "string" || !expectedRoot || normRoot(args.projectRoot) !== expectedRoot)) continue;
        const cleared = args.clear === true;
        if (!cleared && !Array.isArray(args.steps)) continue;
        const steps: NormalizedBoardStep[] = cleared
          ? []
          : (args.steps as unknown[]).slice(0, 300).flatMap((rawSt, i): NormalizedBoardStep[] => {
              const st = rawSt as Record<string, unknown> | null;
              if (!st || typeof st !== "object" || typeof st.text !== "string" || !st.text.trim() || typeof st.status !== "string") return [];
              const rs = st.status.toLowerCase().trim().replace(/_/g, "-");
              return [
                {
                  id: (firstText(st.id) || `step-${i + 1}`).slice(0, 120),
                  text: st.text.slice(0, 2000),
                  status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending",
                },
              ];
            });
        if (!cleared && !steps.length) continue;
        const updatedAt = firstText(item.updatedAt, item.completedAt, item.startedAt);
        const callTime = [item.startedAt, item.updatedAt, item.completedAt].map((v) => (typeof v === "string" && v ? Date.parse(v) : NaN)).find(Number.isFinite) || 0;
        const ordinal = Number.isFinite(item.ordinal) ? Number(item.ordinal) : 0;
        const candidate = { steps, cleared, updatedAt, callTime };
        if (!newest || callTime > newest.callTime || (callTime === newest.callTime && (ordinal > newest.ordinal || (ordinal === newest.ordinal && cleared && !newest.candidate.cleared)))) {
          newest = { candidate, callTime, ordinal };
        }
      }
      return newest?.candidate || null;
    };
    const matches: Array<{ plan: Record<string, unknown>; updatedAt: string }> = [];
    for (const plan of plans) {
      const kind = String(plan?.kind || plan?.type || "");
      const planId = String(plan?.id || plan?.planId || "");
      if (String(plan?.threadId || "") !== threadId || String(plan?.status || "").toLowerCase() === "superseded" || !["todo_list", "proposed_plan"].includes(kind) || !planId) continue;
      const update = turns
        .filter((t) => {
          const tThread = t?.thread as Record<string, unknown> | undefined;
          const tPayload = t?.payload as Record<string, unknown> | undefined;
          return String(t?.threadId || tThread?.id || projThread?.id || "") === threadId && String(t?.type || t?.kind || "") === kind && String(t?.planId || tPayload?.planId || "") === planId;
        })
        .sort((a, b) => String(b.updatedAt || "").localeCompare(String(a.updatedAt || "")))[0];
      if (update) matches.push({ plan, updatedAt: String(update.updatedAt || plan.updatedAt || "") });
    }
    matches.sort((a, b) => String(b.updatedAt || "").localeCompare(String(a.updatedAt || "")));
    const latest = matches[0]?.plan;
    const nativeUpdatedAt = matches[0]?.updatedAt || "";
    const nativeTime = Date.parse(nativeUpdatedAt) || 0;
    const toolPlan = extractRemotePlanUpdateItem();
    const toolTime = toolPlan ? Date.parse(toolPlan.updatedAt || "") || toolPlan.callTime || 0 : 0;
    if (toolPlan && (!latest || toolTime > nativeTime || (toolTime === nativeTime && toolPlan.cleared === true))) {
      return {
        remote: true,
        environmentId,
        threadId,
        source: "t3-connect-plan-update",
        planStatus: toolPlan.cleared ? "" : "active",
        planMarkdown: "",
        steps: toolPlan.steps,
        updatedAt: toolPlan.updatedAt,
        ...(toolPlan.cleared ? { cleared: true } : {}),
        subagents: [],
        artifacts: [],
      };
    }
    const steps: NormalizedBoardStep[] = (Array.isArray(latest?.steps) ? latest.steps : []).map((rawStep, i) => {
      const step = typeof rawStep === "object" && rawStep ? (rawStep as Record<string, unknown>) : null;
      const rs = String(step ? step.status || step.state || "pending" : "pending").toLowerCase().replace(/_/g, "-");
      return {
        id: step ? String(step.id ?? i) : String(i),
        text: String(typeof rawStep === "string" ? rawStep : step?.text || step?.title || step?.content || step?.step || ""),
        status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending",
      };
    });
    return {
      remote: true,
      environmentId,
      threadId,
      source: "t3-connect",
      planStatus: String(latest?.status || ""),
      planMarkdown: typeof latest?.markdown === "string" ? latest.markdown : "",
      steps,
      updatedAt: nativeUpdatedAt,
      subagents: [],
      artifacts: [],
    };
  }

  async function planMirrorRelativePath(threadId: string): Promise<string> {
    let key = String(threadId || "");
    if (new RegExp(`^${UUID_RE}$`, "i").test(key)) {
      key = key.toLowerCase();
    } else {
      const cryptoApi = window.crypto?.subtle ? window.crypto : globalThis.crypto;
      if (!cryptoApi?.subtle || typeof TextEncoder !== "function") throw new Error("remote plan unavailable");
      const bytes = new Uint8Array(await cryptoApi.subtle.digest("SHA-256", new TextEncoder().encode(`t3-hub-plan-mirror-v1\0${key}`)));
      const hex = [...bytes].map((v) => v.toString(16).padStart(2, "0")).join("").slice(0, 32).split("");
      hex[12] = "5";
      hex[16] = ((parseInt(hex[16] || "0", 16) & 0x3) | 0x8).toString(16);
      const c = hex.join("");
      key = `${c.slice(0, 8)}-${c.slice(8, 12)}-${c.slice(12, 16)}-${c.slice(16, 20)}-${c.slice(20)}`;
    }
    return `.t3-hub/plans/${key}.json`;
  }

  function normalizeRemotePlanMirror(
    contents: string,
    environmentId: string,
    threadId: string,
    projectRoot: string,
  ): DrawerBoardPayload | null {
    if (typeof contents !== "string" || !contents.trim()) return null;
    if (contents.length > 262144) throw new Error("remote plan unavailable");
    let m: Record<string, unknown>;
    try {
      m = JSON.parse(contents) as Record<string, unknown>;
    } catch {
      throw new Error("remote plan unavailable");
    }
    const isClear = m?.cleared === true;
    const isUnavail = m?.unavailable === true;
    if (
      m?.schemaVersion !== 1 ||
      String(m.threadId || "") !== threadId ||
      typeof projectRoot !== "string" ||
      m.projectRoot !== projectRoot ||
      !Array.isArray(m.steps) ||
      !Number.isFinite(Date.parse(String(m.updatedAt || ""))) ||
      (isClear && (isUnavail || m.source !== "hub-clear")) ||
      (isUnavail && m.source !== "hub-unavailable") ||
      (!isClear && !isUnavail && m.source !== "hub-mcp")
    ) {
      throw new Error("remote plan unavailable");
    }
    const steps: NormalizedBoardStep[] =
      isClear || isUnavail
        ? []
        : (m.steps as Array<Record<string, unknown> | null>).slice(0, 300).map((s, i) => {
            const rs = String(s?.status || "pending").toLowerCase().replace(/_/g, "-");
            return {
              id: String(s?.id ?? i).slice(0, 120),
              text: String(s?.text || "").slice(0, 2000),
              status: ["completed", "done", "success", "succeeded"].includes(rs) ? "completed" : ["running", "active", "started", "in-progress"].includes(rs) ? "in-progress" : "pending",
            };
          });
    return {
      remote: true,
      environmentId,
      threadId,
      source: isUnavail ? "hub-mirror-unavailable" : "hub-mirror",
      planStatus: "active",
      planMarkdown: "",
      steps,
      updatedAt: String(m.updatedAt),
      cleared: isClear,
      unavailable: isUnavail,
      subagents: [],
      artifacts: [],
    };
  }

  function newestRemotePlan(nativePlan: DrawerBoardPayload | null, mirroredPlan: DrawerBoardPayload | null): DrawerBoardPayload | null {
    if (!mirroredPlan) return nativePlan;
    if (!nativePlan) return mirroredPlan;
    const nu = Date.parse(nativePlan.updatedAt || "") || 0;
    const mu = Date.parse(mirroredPlan.updatedAt || "") || 0;
    if (mu > nu) return mirroredPlan;
    if (nu > mu) return nativePlan;
    return nativePlan.cleared === true && !mirroredPlan.cleared ? nativePlan : mirroredPlan.cleared || mirroredPlan.unavailable ? mirroredPlan : nativePlan;
  }

  function hasActualPlan(board: NormalizedBoard | DrawerBoardPayload | null = boardData()): boolean {
    return (Array.isArray(board?.steps) && board.steps.length > 0) || !!String(board?.planMarkdown || "").trim();
  }

  function isTransientBoardError(err: unknown): boolean {
    if (!err) return false;
    let code = "";
    const parts: string[] = [];
    const push = (v: unknown): void => {
      if (typeof v === "string" || typeof v === "number") {
        const s = String(v).trim();
        if (s && !parts.includes(s)) parts.push(s);
      }
    };
    if (typeof err === "string") push(err);
    else if (typeof err === "object") {
      const rec = err as Record<string, unknown>;
      const nested = rec.error && typeof rec.error === "object" ? (rec.error as Record<string, unknown>) : null;
      const rawCode = rec.code ?? nested?.code;
      if (typeof rawCode === "string" || typeof rawCode === "number") code = String(rawCode).trim();
      if (typeof rec.name === "string" && rec.name !== "Error") push(rec.name);
      for (const v of [rec.code, rec.message, typeof rec.error === "string" ? rec.error : undefined, typeof nested?.name === "string" && nested.name !== "Error" ? nested.name : undefined, nested?.code, nested?.message]) push(v);
    }
    if (code === "board_thread_mismatch") return false;
    const text = parts.join(" ").trim();
    if (!text || /(?:forbidden|unauthorized|permission|denied|not\s+found|mismatch|invalid|401|403)/i.test(text)) return false;
    if (text.toLowerCase() === "remote plan unavailable") return false;
    return /(?:timeout|timed\s*out|deadline|not\s+connected|offline|abort|disconnect|reconnect|closed|socket|network|fetch|econn|etimedout|ehostunreach|epipe|broken\s+pipe|unavailable|busy|locked|rpc_failed|bridge|502|503|504)/i.test(text);
  }

  function buildPlanPopoverHtml(board: NormalizedBoard, planProgress: PlanStepProgress): string {
    const summaryHtml = !planProgress.total
      ? ""
      : planProgress.done
        ? `<div class="hub-plan-summary"><strong>${esc(tr(`已完成 · ${planProgress.total}/${planProgress.total}`, `Complete · ${planProgress.total}/${planProgress.total}`))}</strong></div>`
        : `<div class="hub-plan-summary"><strong>${esc(planProgress.label)}</strong><span>${esc(tr(`已完成 ${planProgress.completed} 项`, `${planProgress.completed} completed`))}</span></div>`;
    return `<div class="hub-plan-popover" role="region" aria-label="${esc(tr("当前会话计划进度", "Current conversation plan progress"))}">${summaryHtml}${board.steps.length ? `<ol class="hub-plan-steps">${board.steps.map((s) => `<li class="hub-board-step is-${esc(s.status)}"><span class="hub-step-icon" aria-hidden="true">${s.status === "completed" ? "✓" : s.status === "in-progress" ? "•" : ""}</span><span class="hub-step-text">${esc(s.text)}</span></li>`).join("")}</ol>` : `<div class="hub-plan-document">${esc(String(board.planMarkdown || "").trim().slice(0, 1800))}</div>`}</div>`;
  }

  function renderPlanPopoverContent(board: NormalizedBoard = boardData()): void {
    const liveBoard = rt.liveBoard;
    if (!liveBoard || rt.disposed) return;
    const nextHtml = buildPlanPopoverHtml(board, planStepProgress(board));
    if (nextHtml !== rt.planPopoverSig) {
      rt.planPopoverSig = nextHtml;
      liveBoard.innerHTML = nextHtml;
    }
  }

  function renderLiveBoard(): void {
    const { liveBoard, planHandle } = rt;
    if (!liveBoard || rt.disposed) return;
    const board = boardData();
    const hasPlan = (state.connected || remotePlanContextReady()) && !boardProblem() && !boardMismatch() && hasActualPlan(board);
    const planProgress = planStepProgress(board);
    liveBoard.dataset.threadId = state.threadId || "";
    if (planHandle) {
      const statusText = planProgress.total ? (planProgress.done ? tr("已完成", "Done") : tr("待处理", "Pending")) : tr("计划", "Plan");
      const countHtml = planProgress.total ? `<span class="hub-plan-count">${planProgress.completed}/${planProgress.total}</span>` : "";
      const pillHtml = `<span class="hub-plan-indicator" aria-hidden="true"><span class="hub-plan-icon">${icon("listChecks", 14)}</span><span class="hub-plan-status">${esc(statusText)}</span>${countHtml}</span>`;
      const ariaLabel = planProgress.total
        ? tr(`当前会话计划：${statusText} ${planProgress.completed}/${planProgress.total}`, `Current conversation plan: ${statusText} ${planProgress.completed}/${planProgress.total}`)
        : tr("查看当前会话计划", "View current conversation plan");
      const nextPillSig = `${pillHtml}\0${ariaLabel}\0${planProgress.label}`;
      if (nextPillSig !== rt.planPillSig) {
        rt.planPillSig = nextPillSig;
        planHandle.innerHTML = pillHtml;
        planHandle.setAttribute("aria-label", ariaLabel);
        planHandle.title = planProgress.label;
      }
      planHandle.setAttribute("aria-expanded", String(!!state.planOpen));
    }
    if (!hasPlan && rt.planPopoverSig) {
      rt.planPopoverSig = "";
      liveBoard.innerHTML = "";
    } else if (hasPlan && state.planOpen) {
      renderPlanPopoverContent(board);
    }
    positionConversationTools();
  }

  function setPlanPopover(open: boolean, pinned = false): void {
    state.planOpen = !!open;
    state.planPinned = !!open && !!pinned;
    if (!state.planOpen) state.planHovering = false;
    renderLiveBoard();
  }

  function deferPlanPopoverClose(): void {
    later(() => {
      if (!state.planPinned && !state.planHovering && document.activeElement !== rt.planHandle) setPlanPopover(false);
    }, 90);
  }

  function handlePlanPointerDown(e: PointerEvent): void {
    state.planActivationPointerType = String(e?.pointerType || "").toLowerCase();
  }

  function handlePlanPointerEnter(e: PointerEvent): void {
    if (String(e?.pointerType || "").toLowerCase() === "touch") return;
    state.planHovering = true;
    setPlanPopover(true);
    void pollBoard().then(renderLiveBoard);
  }

  function handlePlanPointerLeave(e: PointerEvent): void {
    const rel = e?.relatedTarget as Node | null;
    if (rel && (rt.planHandle?.contains(rel) || rt.liveBoard?.contains(rel))) return;
    state.planHovering = false;
    deferPlanPopoverClose();
  }

  function handlePlanClick(e: MouseEvent): void {
    e?.preventDefault?.();
    e?.stopPropagation?.();
    if (rt.planHandle?.hidden) return;
    const activation = state.planActivationPointerType || (e?.detail === 0 ? "keyboard" : "");
    state.planActivationPointerType = "";
    setPlanPopover(state.planPinned ? false : true, activation === "touch" || activation === "keyboard" || !state.planHovering);
    if (state.planOpen) void pollBoard().then(renderLiveBoard);
  }

  async function pollRemotePlan(environmentId: string): Promise<boolean> {
    if (rt.boardLoading || !environmentId) return false;
    const threadId = rt.currentThreadId();
    if (!threadId || threadId === "__NEW__" || threadId.startsWith("__ROUTE_")) return false;
    const route = rt.routeKey();
    const scopeVer = rt.boardScopeVersion;
    const version = ++rt.boardVersion;
    const isCurrent = (): boolean =>
      !rt.disposed && version === rt.boardVersion && scopeVer === rt.boardScopeVersion && route === rt.routeKey() && environmentId === remotePlanEnvironmentId() && threadId === rt.currentThreadId();
    const sameRemoteBoard = (): boolean =>
      cache.board?.remote === true &&
      String(cache.board.environmentId || "").toLowerCase() === environmentId.toLowerCase() &&
      String(cache.board.threadId || "") === threadId;
    rt.boardLoading = true;
    if (cache.board && !sameRemoteBoard()) {
      cache.board = null;
      rt.boardSignature = "";
      rt.planPopoverSig = "";
      state.planOpen = false;
      state.planPinned = false;
      state.planHovering = false;
      if (rt.planHandle) rt.planHandle.hidden = true;
      if (rt.planDock) rt.planDock.hidden = true;
      if (rt.liveBoard) {
        rt.liveBoard.hidden = true;
        rt.liveBoard.innerHTML = "";
      }
    }
    try {
      if (typeof window.__t3HudRemoteRpc !== "function") throw new Error("remote plan unavailable");
      let projectionErr: unknown = null;
      let projectionMismatch = false;
      let projectionHardErr = false;
      let mirrorTransientErr = false;
      let mirrorHardErr = false;
      const response = (await window.__t3HudRemoteRpc(environmentId, "orchestration.getThreadProjection", { threadId }, 4500)) as RemoteRpcWithErr | null | undefined;
      if (!isCurrent()) return false;
      const projectRoot = remotePlanProject(environmentId, threadId)?.projectRoot || "";
      let nativePlan: DrawerBoardPayload | null = null;
      let mirroredPlan: DrawerBoardPayload | null = null;
      if (response?.ok && response.value) {
        try {
          nativePlan = normalizeRemoteThreadPlan(response.value, environmentId, threadId, projectRoot);
        } catch {
          projectionMismatch = true;
          projectionHardErr = true;
        }
      } else {
        projectionErr = response?.error ?? (!response?.ok && response ? response : "");
        projectionHardErr = !isTransientBoardError(projectionErr);
      }
      const relativePath = projectRoot ? await planMirrorRelativePath(threadId).catch(() => null) : null;
      if (!isCurrent()) return false;
      if (relativePath) {
        let mRes: RemoteRpcWithErr;
        try {
          mRes = await window.__t3HudRemoteRpc(environmentId, "projects.readFile", { cwd: projectRoot, relativePath, allowMissing: true }, 4500);
        } catch (err) {
          mRes = { ok: false, error: err };
        }
        if (!mRes?.ok) {
          mirrorTransientErr = isTransientBoardError(mRes?.error ?? mRes);
          mirrorHardErr = !mirrorTransientErr;
        } else {
          const container = mRes.value ?? mRes.data ?? mRes;
          try {
            mirroredPlan = normalizeRemotePlanMirror(typeof container.contents === "string" ? container.contents : "", environmentId, threadId, projectRoot);
          } catch {
            mirrorHardErr = true;
          }
        }
      }
      if (!isCurrent()) return false;
      const canKeepCachedPlan = !projectionMismatch && !projectionHardErr && !mirrorHardErr;
      if (canKeepCachedPlan && mirrorTransientErr && !mirroredPlan && sameRemoteBoard() && cache.board?.source === "hub-mirror" && hasActualPlan(boardData()) && (!nativePlan || !hasActualPlan(nativePlan))) {
        return false;
      }
      if (!nativePlan && !mirroredPlan) {
        const unavailErr: Error & { transient?: boolean } = new Error("remote plan unavailable");
        unavailErr.transient = canKeepCachedPlan && (isTransientBoardError(projectionErr) || mirrorTransientErr);
        throw unavailErr;
      }
      const data = newestRemotePlan(nativePlan, mirroredPlan);
      const recovered = !!errors.board;
      const sig = JSON.stringify(data);
      cache.board = data;
      delete errors.board;
      if (recovered || sig !== rt.boardSignature) {
        rt.boardSignature = sig;
        renderLiveBoard();
        rt.renderChrome();
      }
      return true;
    } catch (e) {
      if (isCurrent()) {
        const carried = e && typeof e === "object" && "transient" in e ? (e as { transient?: unknown }).transient : undefined;
        const isTransient = typeof carried === "boolean" ? carried : isTransientBoardError(e);
        if (isTransient === true && sameRemoteBoard() && hasActualPlan(boardData())) return false;
        cache.board = { remote: true, environmentId, threadId, steps: [], artifacts: [], subagents: [] };
        errors.board = new Error("remote plan unavailable");
        renderLiveBoard();
      }
      return false;
    } finally {
      if (version === rt.boardVersion) rt.boardLoading = false;
    }
  }

  async function pollBoard(): Promise<boolean> {
    if (rt.disposed || document.hidden || rt.boardLoading) return false;
    const remoteEnv = remotePlanEnvironmentId();
    if (remoteEnv) return pollRemotePlan(remoteEnv);
    if (rt.contextLoading || !state.connected) return false;
    if (cache.board?.remote === true && verifiedLocalPlanContext()) {
      cache.board = null;
      delete errors.board;
      rt.boardSignature = "";
      renderLiveBoard();
    }
    if (boardMismatch()) {
      renderLiveBoard();
      return false;
    }
    rt.boardLoading = true;
    const version = ++rt.boardVersion;
    const projectRoot = state.projectRoot;
    const threadId = state.threadId || "__NEW__";
    const scopeVer = rt.boardScopeVersion;
    const route = rt.routeKey();
    const isCurrent = (): boolean =>
      !rt.disposed && version === rt.boardVersion && scopeVer === rt.boardScopeVersion && route === rt.routeKey() && projectRoot === state.projectRoot && threadId === state.threadId && !remotePlanEnvironmentId();
    try {
      const data = await request<DrawerBoardPayload>("board:get", {
        projectRoot,
        threadId: threadId || undefined,
        environmentId: state.context?.environmentId || state.context?.environment?.id || undefined,
        strictThreadMatch: true,
        excludeSubagentInference: true,
      });
      if (!isCurrent()) return false;
      if ((Object.hasOwn(data, "threadId") && String(data.threadId || "") !== threadId) || (Object.hasOwn(data, "projectRoot") && data.projectRoot !== projectRoot)) {
        const err = new Error("board session mismatch") as Error & { code?: string };
        err.code = "board_thread_mismatch";
        throw err;
      }
      const recovered = !!errors.board;
      const sig = JSON.stringify(data);
      cache.board = data;
      delete errors.board;
      if (recovered || sig !== rt.boardSignature) {
        rt.boardSignature = sig;
        renderLiveBoard();
        rt.renderChrome();
      }
      return true;
    } catch (e) {
      if (isCurrent()) {
        const code = (e as { code?: string } | null)?.code;
        if (code !== "board_thread_mismatch" && isTransientBoardError(e) && cache.board && cache.board.remote !== true && !boardMismatch() && hasActualPlan(boardData())) {
          return false;
        }
        errors.board = e;
        renderLiveBoard();
      }
      return false;
    } finally {
      if (version === rt.boardVersion) rt.boardLoading = false;
    }
  }

  function scheduleBoardPoll(): void {
    cancelTimer(rt.boardTimer);
    rt.boardTimer = later(() => {
      void pollBoard().then(() => {
        if (!rt.disposed) scheduleBoardPoll();
      });
    }, 3500);
  }

  return {
    ...layout,
    positionConversationTools,
    boardMismatch,
    boardProblem,
    boardData,
    planStepProgress,
    activePlanRouteIdentity,
    remotePlanEnvironmentId,
    remotePlanContextReady,
    normalizeRemoteThreadPlan,
    planMirrorRelativePath,
    normalizeRemotePlanMirror,
    newestRemotePlan,
    renderLiveBoard,
    setPlanPopover,
    deferPlanPopoverClose,
    handlePlanPointerDown,
    handlePlanPointerEnter,
    handlePlanPointerLeave,
    handlePlanClick,
    pollBoard,
    scheduleBoardPoll,
  };
}
