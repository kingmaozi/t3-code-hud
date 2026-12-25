import { canRepair, type HealthState, type PassBKind } from "./health-types";

type Escape = (value: unknown) => string;
const labels: Record<PassBKind, string> = {
  supersede: "取代", retire: "退役", merge: "合并", resolve_conflict: "解决冲突",
};

export function renderPassBPanel(input: { health?: HealthState; remote: boolean; busy?: boolean }, esc: Escape): string {
  const health = !input.remote && input.health?.loaded ? input.health : undefined;
  const locked = !health || health.busy || input.busy;
  const preview = health?.passBPreview, report = health?.reconcileState;
  const button = (action: string, text: string, disabled = false) =>
    `<button type="button" class="t3-wv-btn" data-bubble-action="wv-${esc(action)}"${locked || disabled ? " disabled" : ""}>${esc(text)}</button>`;
  const error = (message?: string) => message ? `<p role="alert" class="t3-comp-bubble-error">${esc(message)}</p>` : "";
  const status = input.remote ? "远端只读" : !health ? (input.health?.busy ? "正在读取项目…" : "等待确认本地项目") : "";
  let suggestions = "";
  if (preview?.lastApplied) {
    suggestions = `<p role="status" class="t3-wv-card-text">已应用 ${esc(preview.lastApplied.applied)} 条建议。</p>`;
  } else if (preview) {
    const selected = new Set(preview.selectedIds);
    const rows = preview.previewId && preview.proposals.map(p => {
      const content = p.mergedContent ? `<details><summary>查看合并内容</summary><div>${esc(p.mergedContent)}</div></details>` : "";
      return `<li><label><input type="checkbox" data-bubble-action="wv-passb-toggle" data-id="${esc(p.proposalId)}"${selected.has(p.proposalId) ? " checked" : ""}${locked ? " disabled" : ""}>
        <span class="t3-wv-badge is-blue">${esc(labels[p.kind])}</span>
        ${p.protected ? '<span class="t3-wv-badge is-red">受保护</span>' : ""}
        <strong>${esc(p.summary)}</strong><small>${esc(p.targetIds.length)} 条记录</small></label>
        <p>${esc(p.reason)}</p>${content}</li>`;
    }).join("");
    const list = rows ? `<div class="t3-wv-head-acts">${button("passb-all", "全选非受保护项")}${button("passb-clear", "清空")}</div>
      <ul class="t3-wv-proposals">${rows}</ul>` : '<p role="status" class="t3-wv-card-text">当前记忆库无需语义整合。</p>';
    suggestions = `${list}${preview.skippedBlocked ? `<p class="t3-wv-card-text is-muted">已按策略跳过 ${esc(preview.skippedBlocked)} 条记录。</p>` : ""}
      <div class="t3-wv-head-acts">${rows ? button("passb-apply", `应用已选 (${selected.size})`, !selected.size) : ""}${button("passb-discard", "放弃预览")}</div>`;
  }
  let counts = "";
  if (report) {
    const groups = [["缺失", report.missing], ["过期", report.stale], ["孤儿", report.orphan], ["策略拦截", report.blocked]] as const;
    counts = `<div class="t3-wv-boundary">${groups.map(([title, ids]) => {
      const label = `${esc(title)} ${esc(ids.length)}`;
      return ids.length ? `<details><summary>${label}</summary><div>${ids.map(id => esc(id)).join("<br>")}</div></details>` : `<span>${label}</span>`;
    }).join("")}</div>`;
    if (!report.dryRun) counts += `<p class="t3-wv-card-text" role="status">已修复 ${esc(report.repaired)} 条，请重新检查对账。</p>`;
  }
  return `<section class="t3-wv-card t3-wv-manual"><div class="t3-wv-phead"><div>
      <h3>语义整合 · 手动 Pass B</h3><p>仅手动预览，勾选确认后才会写入 Vault A。绝不自动执行。</p>
      ${status ? `<p role="status">${esc(status)}</p>` : ""}</div>${button("passb-preview", "预览整合建议")}</div>
      ${error(health?.passBError)}${suggestions}</section>
    <section class="t3-wv-card t3-wv-manual"><div class="t3-wv-phead"><div><h3>边界对账 · Companion ↔ Vault A</h3>
      <p>检查仅供查看，修复时才会写入。</p></div><div class="t3-wv-head-acts">${button("reconcile-dry", "检查对账")}
      ${!locked && canRepair(report) ? button("reconcile-fix", "一键修复对齐") : ""}</div></div>${error(health?.reconcileError)}${counts}</section>`;
}
