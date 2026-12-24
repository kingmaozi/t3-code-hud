import { emptyHealth, healthTabs, type HealthState } from "./health-types";

type Escape = (value: unknown) => string;

export function renderHealthPanel(input: { health?: HealthState; remote: boolean; busy?: boolean }, esc: Escape): string {
  const h = input.remote ? emptyHealth() : input.health ?? emptyHealth(), g = h.graph, d = h.dream;
  const locked = input.remote || input.busy || h.busy || !h.loaded;
  const button = (action: string, label: string, attrs = "", disabled = false) =>
    `<button type="button" class="t3-wv-btn" data-bubble-action="wv-health-${esc(action)}"${attrs}${locked || disabled ? " disabled" : ""}>${esc(label)}</button>`;
  const status = input.remote ? "远端只读" : !g ? (h.busy ? "读取中…" : "暂无数据") :
    !g.indexed ? "尚未索引" : g.stale ? "索引偏旧" : "已同步";
  const labels = ["文件", "符号", "循环依赖", "大文件 ≥600行", "巨函数", "重复轮子"];
  const metrics = labels.map((label, index) => {
    const n = g?.indexed ? g.metrics[index] : undefined;
    const cls = !n ? "" : index === 2 ? " is-cycle" : index === 3 ? " is-alert" : "";
    const capped = index >= 3 && n === 20;
    return `<div class="t3-wv-kpi${cls}"><span>${esc(label)}</span><strong>${esc(capped ? "20+" : n ?? "—")}</strong></div>`;
  }).join("");
  const hotspots = g?.indexed && !input.remote ? g.hotspots.map(text => `<li>${esc(text)}</li>`).join("") : "";
  const graph = `<section class="t3-wv-card"><div class="t3-wv-phead"><div><h3>🩺 代码架构体检</h3><span class="t3-wv-badge ${g?.indexed && !g.stale ? "is-green" : "is-muted"}">CodeGraph · ${esc(status)}</span></div>
    <div class="t3-wv-head-acts">${button("cg-refresh", "刷新索引")}${button("deslop-fill", "一键 /deslop 瘦身", "", !g?.indexed)}</div></div>
    <div class="t3-wv-kpi-row t3-wv-health-metrics">${metrics}</div>
    ${hotspots ? `<ol class="t3-wv-hotspots">${hotspots}</ol>` : g?.indexed && !g.metrics.slice(2).some(Boolean) ? "<p>未发现结构热点</p>" : ""}</section>`;

  const names = ["欠债", "冲突", "待审候选", "锚点漂移"];
  const tabs = healthTabs.map((key, i) => {
    const selected = key === h.tab;
    const total = key === "drift" ? h.driftCount : h[key]?.length;
    return `<button type="button" role="tab" id="t3-wv-health-${esc(key)}" aria-controls="t3-wv-health-content" aria-selected="${selected}" class="t3-wv-seg-btn${selected ? " is-active" : ""}" data-bubble-action="wv-health-tab" data-tab="${esc(key)}">${esc(names[i])} (${esc(total ?? "—")})</button>`;
  }).join("");
  const entries = h[h.tab];
  const rows = entries?.map(row => {
    const act = (action: string, label: string, value = "") =>
      button(action, label, ` data-id="${esc(row.id)}" data-value="${esc(value)}"`, !row.id);
    let actions = "";
    if (h.tab === "defects") actions = act("defect-mark", "标记已修", "fixed") + act("defect-mark", "豁免", "wontfix") + act("defect-fill", "填入修复草稿");
    if (h.tab === "conflicts") actions = act("conflict-resolve", "保留旧版", "keep_old") + act("conflict-resolve", "采纳新版", "accept_new") + act("conflict-resolve", "忽略", "dismiss");
    if (h.tab === "candidates") actions = act("candidate-act", "批准入库", "approve") + act("candidate-act", "驳回", "reject");
    const detail = h.tab === "defects" ? `<span class="t3-wv-badge ${row.blocker ? "is-red" : "is-amber"}">${row.blocker ? "阻断 · " : ""}${esc(row.detail)}</span>` : `<small>${esc(row.detail)}</small>`;
    return `<div class="t3-wv-health-item"><div><strong>${esc(row.title)}</strong> ${detail}</div><div class="t3-wv-head-acts">${actions}</div></div>`;
  }).join("");
  const summary = input.remote ? "远端只读" : d ? `上次合并 ${d.merged} · 冲突 ${d.queued}` : "暂无战报";
  return graph + `<section class="t3-wv-card" aria-busy="${h.busy}"><div class="t3-wv-phead"><div><h3>🧠 记忆健康与上线欠债</h3><p>Vault A · ${esc(summary)}</p></div>
    <div class="t3-wv-head-acts">${button("dream-toggle", "Pass A 自动整理 " + (d?.enabled ? "开" : "关"), ` aria-pressed="${!!d?.enabled}"`, !d)}
    ${button("dream-run", "立即整理")}${button("reload", "刷新体检")}</div></div>
    ${h.error ? `<p role="alert" class="t3-comp-bubble-error">${esc(h.error)}</p>` : ""}
    <div class="t3-wv-seg" role="tablist" aria-label="记忆治理">${tabs}</div>
    <div role="tabpanel" id="t3-wv-health-content" aria-labelledby="t3-wv-health-${esc(h.tab)}" class="t3-wv-health-list">${h.tab === "drift" ? button("drift-scan", "重新扫描") : ""}
    ${rows || `<p role="status">${input.remote ? "远端只读" : h.busy ? "读取中…" : entries ? "暂无待处理项" : "暂无数据"}</p>`}</div></section>`;
}
