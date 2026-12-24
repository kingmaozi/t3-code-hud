import type { GraphReport, HealthRpc, HealthScope, HealthState, HealthTab } from "./health-types";

type RecordData = Record<string, unknown>;
function record(value: unknown): RecordData {
  return value && typeof value === "object" ? value as RecordData : {};
}
function rows(value: unknown): RecordData[] {
  return Array.isArray(value) ? value.map(record) : [];
}
function count(value: unknown): number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : 0;
}
function list(value: unknown): string {
  return Array.isArray(value) ? value.join(" → ") : "";
}

export async function healthRequest(rpc: HealthRpc | undefined, action: string, payload: RecordData): Promise<RecordData> {
  const fallback = typeof window === "undefined" ? undefined : (window as Window & { __t3HubRpc?: HealthRpc }).__t3HubRpc;
  const call = rpc ?? fallback;
  if (typeof call !== "function") throw new Error("未连接体检服务");
  const raw = record(await call(action, payload));
  const result = raw.ok === false || raw.success === false ? raw : record(raw.data ?? raw.result ?? raw);
  if (result.ok === false || result.success === false || (!result.ok && !result.state && raw.ok !== true)) {
    throw new Error(String(result.error || result.message || "请求失败"));
  }
  return result;
}

export function graphReport(result: RecordData): GraphReport {
  const status = record(result.status), bloat = record(result.bloat);
  const files = rows(bloat.oversizedFiles), cycles = rows(bloat.moduleCycles), functions = rows(bloat.oversizedFunctions);
  const hotspots = [
    ...files.slice(0, cycles.length ? 2 : 5).map(f => `${f.relPath} · ${count(f.lineCount)} 行`),
    ...cycles.map(c => `循环依赖 · ${list(c.modules)}`),
    ...functions.map(f => `${f.relPath}:${count(f.lineStart)} · ${f.qualifiedName} (${count(f.lineSpan)} 行)`),
    ...files.slice(cycles.length ? 2 : 5).map(f => `${f.relPath} · ${count(f.lineCount)} 行`),
  ];
  return {
    indexed: result.indexed === true, stale: status.stale === true,
    metrics: [count(status.fileCount), count(status.symbolCount), count(status.cycleCount ?? cycles.length),
      files.length, functions.length, rows(bloat.duplicateWheels).length],
    hotspots: hotspots.slice(0, 5),
  };
}

function scopedProjectPayload(binding: HealthScope, extra: RecordData = {}): RecordData {
  const payload: RecordData = { projectRoot: binding.projectRoot, ...extra };
  const s = record(binding.scope);
  for (const key of ["environmentId", "projectId", "worktreeId", "threadId"]) {
    if (typeof s[key] === "string" && s[key]) payload[key] = s[key];
  }
  return payload;
}

export async function loadHealth(rpc: HealthRpc | undefined, binding: HealthScope, graph?: GraphReport): Promise<Partial<HealthState>> {
  const { projectRoot, scope } = binding;
  if (binding.remote || !projectRoot) return {};
  const result: Partial<HealthState> = { graph };
  const errors: string[] = [];
  async function read(label: string, action: string, payload: RecordData, accept: (r: RecordData) => void) {
    try { accept(await healthRequest(rpc, action, payload)); }
    catch { errors.push(label); }
  }
  await Promise.all([
    graph ? undefined : read("代码图", "codegraph:health", scopedProjectPayload(binding), r => { result.graph = graphReport(r); }),
    read("Pass A", "companion:dream:status", { scope }, r => {
      const s = record(r.state ?? r);
      result.dream = { enabled: s.autoEnabled === true, merged: count(s.lastMergedCount), queued: count(s.lastConflictsQueued) };
    }),
    read("欠债", "memory:defects", scopedProjectPayload(binding, { action: "list", includeResolved: false }), r => {
      result.defects = rows(r.defects).map(d => ({
        id: String(d.id ?? ""), title: String(d.title ?? ""), detail: String(d.severity ?? "未定级"), blocker: d.releaseBlocker === true,
      }));
    }),
    read("冲突", "companion:dream:conflicts", { scope, openOnly: true }, r => {
      result.conflicts = rows(r.conflicts).map(c => ({
        id: String(c.id ?? ""), title: `旧 · ${c.existingTitle} → 新 · ${c.proposedTitle}`, detail: String(c.conflictReason ?? c.summary ?? ""),
      }));
    }),
    read("待审候选", "memory:candidateReview", scopedProjectPayload(binding, { action: "list" }), r => {
      result.candidates = rows(r.items).map(c => ({
        id: String(c.id ?? ""), title: String(c.title ?? ""), detail: String(c.module ?? c.subsystem ?? ""),
      }));
    }),
    read("锚点漂移", "memory:driftScan", scopedProjectPayload(binding), r => {
      result.driftCount = count(r.driftedCount ?? rows(r.items).length);
      result.drift = rows(r.items).map(d => ({
        id: String(d.recordId ?? ""), title: String(d.title ?? ""), detail: [list(d.missingPaths), list(d.staleSymbols)].filter(Boolean).join(" · "),
      }));
    }),
  ]);
  result.error = errors.length ? `${errors.join("、")} 加载失败，请刷新体检` : "";
  return result;
}

export function healthMutation(action: string, target: HTMLElement, state: HealthState, binding: HealthScope): [string, RecordData] | null {
  const { projectRoot, scope } = binding;
  if (binding.remote || !projectRoot) return null;
  const attr = (key: string) => target.getAttribute("data-" + key) ?? "";
  const id = attr("id"), value = attr("value");
  const valid = (tab: HealthTab) => id && state[tab]?.some(row => row.id === id);
  switch (action) {
    case "wv-health-cg-refresh": return ["codegraph:refresh", scopedProjectPayload(binding)];
    case "wv-health-dream-toggle": return state.dream ? ["companion:dream:toggle", { scope, autoEnabled: !state.dream.enabled }] : null;
    case "wv-health-dream-run": return ["companion:dream:run", { scope, force: true }];
    case "wv-health-defect-mark":
      if (valid("defects") && ["fixed", "wontfix"].includes(value)) return ["memory:defects", scopedProjectPayload(binding, { action: "mark", id, defectState: value })];
      break;
    case "wv-health-candidate-act":
      if (valid("candidates") && ["approve", "reject"].includes(value)) return ["memory:candidateReview", scopedProjectPayload(binding, { action: value, id })];
      break;
    case "wv-health-conflict-resolve":
      if (valid("conflicts") && ["keep_old", "accept_new", "dismiss"].includes(value)) return ["companion:dream:resolve", { scope, conflictId: id, resolution: value }];
      break;
    case "wv-promote-rule": {
      const ruleId = attr("rule-id"), title = attr("rule-title"), content = attr("rule-content");
      if (ruleId && title.trim() && content.trim()) return ["companion:memory:promoteRule", { scope, ruleId, title, content, module: "constraints" }];
    }
  }
  return null;
}
