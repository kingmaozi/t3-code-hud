import { renderPassBPanel } from "./passb-panel";
// Monitor & Loop view: live supervision + 3 core weapons + Fleet loop & 5 circuit breakers.
import { renderHealthPanel } from "./health-panel";
import type { FleetLoopMode, FleetLoopViewState } from "./types";

type Tr = (zh: string, en: string) => string;
type Esc = (value: unknown) => string;

export interface LoopControlInput {
  readonly health?: import("./health-types").HealthState;
  readonly supervising: boolean;
  readonly remote: boolean;
  readonly fleetState: FleetLoopViewState | null;
  readonly errorText?: string;
  readonly busy?: boolean;
  readonly toastText?: string;
}

const LOOP_MODES: readonly (readonly [FleetLoopMode, string, string])[] = [
  ["off", "关闭", "Off"],
  ["bounded", "边界托管", "Bounded"],
  ["red_hunter", "红方找 Bug", "Red hunter"],
  ["blue_solver", "蓝方修 Issue", "Blue solver"],
];

const CORE_WEAPONS: readonly (readonly [string, string, string])[] = [
  ["/grill", "需求互搏 · 逐题拍板", "Grill me item by item"],
  ["/scout", "GitHub 找更优方案", "Scout open-source options"],
  ["/redteam", "上线前红队审查", "Pre-release red-team review"],
];

function modeHint(mode: FleetLoopMode, paused: boolean, tr: Tr): string {
  if (paused) return tr("全部后台巡检与工单派发已冻结，需手动点击「恢复全部」才会继续。", "All background sweeps and dispatches are frozen until resumed.");
  switch (mode) {
    case "bounded": return tr("仅拦截越界与空转，关键决策弹 Needs You 卡片等你拍板。", "Guards boundaries and stalls; surfaces Needs You cards for decisions.");
    case "red_hunter": return tr("5s 巡检代码增量，发现真实缺陷后向红蓝总线派发挑刺工单。", "Sweeps diffs every 5s and files bug issues to the Work Bus.");
    case "blue_solver": return tr("认领已验证 Bug 单，走隔离自检并在提交前过五道断路器。", "Claims verified issues and runs isolated checks behind 5 breakers.");
    default: return tr("仅保留手动架构图与旁听建议，后台零巡检。", "Manual graph and side-chat advice only; zero background sweeps.");
  }
}

function renderDiagnostics(state: FleetLoopViewState | null, disabled: boolean, tr: Tr, esc: Esc): string {
  const stall = state?.stall, budget = state?.autoloop;
  if (!stall && !budget) return "";
  let diagnosis = "", inspection = "";
  if (stall) {
    const stuck = stall.severity === "stuck", warn = stall.severity === "warn";
    const label = stuck ? tr("疑似打转", "Possible stall") : warn ? tr("预警", "Warning") : tr("正常", "Normal");
    const advice = {
      continue: tr("继续推进", "Continue"),
      watch: tr("观察下一回合", "Watch next turn"),
      surface_needs_you: tr("请你拍板", "Ask for a decision"),
      switch_approach: tr("换一种方法", "Switch approach"),
    }[stall.suggestedAction];
    const fill = stuck || warn
      ? `<button type="button" class="t3-wv-btn is-soft" data-bubble-action="wv-stall-fill" data-stall-thread="${esc(state?.stallThreadId ?? "")}"` +
        ` data-stall-summary="${esc(stall.spinningOn)}" data-stall-action="${esc(stall.suggestedAction)}"${disabled ? " disabled" : ""}>${esc(tr("填入纠偏草稿", "Fill correction draft"))}</button>` : "";
    diagnosis = `<div class="t3-wv-signals"><span class="t3-wv-badge ${stuck ? "is-red" : warn ? "is-amber" : "is-green"}">${esc(label)}</span>` +
      `<span>${esc(tr("重复工具", "Repeated tools"))} ${esc(stall.repeatToolCount)}</span><span>${esc(tr("重复报错", "Repeated errors"))} ${esc(stall.repeatErrorCount)}</span>` +
      `<span>${esc(tr("零变更回合", "No-change turns"))} ${esc(stall.zeroDiffTurns)}</span><strong>${esc(advice)}</strong>${fill}</div>` +
      (stall.spinningOn ? `<p class="t3-wv-summary">${esc(stall.spinningOn)}</p>` : "");
  }
  if (budget) {
    const full = budget.globalDispatchUsed >= budget.globalDispatchCap;
    inspection = `<div class="t3-wv-signals"><strong>${esc(tr("24h 全局派发预算", "24h global dispatch budget"))} ${esc(budget.globalDispatchUsed)} / ${esc(budget.globalDispatchCap)}</strong>` +
      (full ? `<span class="t3-wv-badge is-red">${esc(tr("24h 预算已达上限", "24h budget exhausted"))}</span>` : "") +
      `<span>${esc(tr("阻断缺陷：", "Blocking defects: "))}${esc(budget.openBlockerDefects ?? "—")}</span>` +
      `<span>${esc(tr("依赖环：", "Dependency cycles: "))}${esc(budget.codegraphCycles ?? "—")}</span></div>`;
  }
  return `<section class="t3-wv-card"><div class="t3-wv-phead"><h3>${esc(tr("防打转诊断 & Autoloop 预算", "Stall diagnostics & Autoloop budget"))}</h3></div>${diagnosis}${inspection}</section>`;
}

export function renderLoopControlPageHtml(input: LoopControlInput, tr: Tr, esc: Esc): string {
  const { supervising, remote, fleetState } = input;
  const supDis = remote ? " disabled" : "";
  const weaponDis = input.busy === true ? " disabled" : "";
  const errBanner = input.errorText ? `<p class="t3-comp-bubble-error" role="alert">${esc(input.errorText)}</p>` : "";
  const toastHtml = input.toastText
    ? `<div class="t3-wv-toast" role="status"><span>${esc(input.toastText)}</span><button type="button" class="t3-wv-link" data-bubble-action="wv-toast-dismiss">${esc(tr("关闭", "Dismiss"))}</button></div>`
    : "";

  const weaponsHtml = CORE_WEAPONS.map(([cmd, zh, en]) =>
    `<div class="t3-wv-weapon-row"><code class="t3-wv-weapon-cmd">${esc(cmd)}</code><span class="t3-wv-weapon-desc">${esc(tr(zh, en))}</span>` +
    `<button type="button" class="t3-wv-weapon-btn" data-bubble-action="wv-weapon" data-weapon-cmd="${esc(cmd)}"${weaponDis}>${esc(tr("触发 →", "Run →"))}</button></div>`).join("");

  const monitorSection = `<section class="t3-wv-card"><div class="t3-wv-phead"><div><h3>${esc(tr("👀 实时监工", "👀 Live monitor"))}</h3>` +
    `<p>${esc(tr("只读旁听主会话进展，3 条方向建议与草稿始终「只填不发」", "Read-only watch over main chat; drafts are always fill-only"))}</p></div>` +
    `<div class="t3-wv-head-acts"><span class="t3-wv-badge ${supervising ? "is-green" : "is-muted"}">${esc(supervising ? tr("监工中", "Watching") : tr("待机中", "Standby"))}</span>` +
    `<button type="button" class="t3-wv-btn${supervising ? "" : " is-primary"}" data-bubble-action="toggle-supervise"${supDis}>${esc(supervising ? tr("停止监工", "Stop watch") : tr("开启监工", "Start watch"))}</button></div></div>` +
    `<div class="t3-wv-monitor-grid"><div class="t3-wv-subbox"><h5>${esc(tr("3 把核心重武器（一键送入侧聊）", "3 core weapons (side-chat)"))}</h5><div class="t3-wv-weapon-list">${weaponsHtml}</div></div>` +
    `<div class="t3-wv-subbox"><h5>${esc(tr("3 条建议预览提示", "3 suggestion styles"))}</h5>` +
    `<div class="t3-wv-tip-list">` +
    `<div><i class="t3-wv-dot is-wip"></i><span>${esc(tr("推进：沿着当前主线补齐下一步闭环", "Next: advance current milestone"))}</span></div>` +
    `<div><i class="t3-wv-dot is-done"></i><span>${esc(tr("优化：收拢冗余逻辑与交互细节", "Polish: simplify redundant paths"))}</span></div>` +
    `<div><i class="t3-wv-dot is-risk"></i><span>${esc(tr("探讨：动工前先核对边界与潜在风险", "Discuss: check redlines before edits"))}</span></div>` +
    `</div><p class="t3-wv-card-text is-muted">${esc(tr("实时建议会同步浮现在小人旁白扇形与「侧聊 → 建议与拍板」托盘。", "Live suggestions appear on the mascot fan and Side-chat tray."))}</p></div></div></section>`;

  const fleetEnabled = fleetState?.enabled === true;
  const scopeReady = fleetState?.scopeReady === true;
  const fleetRemote = remote || fleetState?.remoteReadonly === true;
  const paused = fleetState?.globalPaused === true;
  const mode: FleetLoopMode = fleetState?.threadMode ?? "off";
  const ctrlDisabled = !fleetEnabled || !scopeReady || fleetRemote;
  const modeDis = ctrlDisabled || paused || fleetState?.busyMode === true ? " disabled" : "";
  const pauseDis = ctrlDisabled || fleetState?.busyGlobal === true ? " disabled" : "";

  let statusBanner = "";
  if (!fleetEnabled) {
    statusBanner = `<div class="t3-wv-banner" role="status">${esc(tr("后台自动循环未启用（仅本机守护进程开启 fleet 时可用），当前为只读预览。", "Fleet loop is disabled on this daemon; showing read-only preview."))}</div>`;
  } else if (fleetRemote) {
    statusBanner = `<div class="t3-wv-banner" role="status">${esc(tr("远端只读：仅查看循环与工单状态，所有写操作已禁用。", "Remote read-only: controls are disabled."))}</div>`;
  } else if (!scopeReady) {
    statusBanner = `<div class="t3-wv-banner" role="status">${esc(tr("等待当前会话作用域同步，写操作暂不可用。", "Waiting for thread scope sync."))}</div>`;
  } else if (paused) {
    statusBanner = `<div class="t3-wv-banner is-amber" role="status">${esc(tr("已全局急停：所有后台托管与自动派单已暂停。", "Globally paused: all loops are frozen."))}</div>`;
  }
  const fleetErr = fleetState?.errorText
    ? `<p class="t3-comp-bubble-error" role="alert">${esc(fleetState.errorText)}</p>` : "";

  const modeSeg = `<div class="t3-wv-seg" role="group" aria-label="${esc(tr("本窗监督模式", "Loop mode"))}">` +
    LOOP_MODES.map(([k, zh, en]) =>
      `<button type="button" class="t3-wv-seg-btn${mode === k ? " is-active" : ""}" data-bubble-action="wv-fleet-mode" data-fleet-mode="${esc(k)}" aria-pressed="${esc(String(mode === k))}"${modeDis}>${esc(tr(zh, en))}</button>`).join("") +
    `</div>`;

  const pauseLabel = paused ? tr("▶ 恢复全部", "▶ Resume all") : tr("⏸ 一键急停全部", "⏸ Pause all");
  const pauseBtn = `<button type="button" class="t3-wv-btn${paused ? " is-amber" : " is-danger"}" data-bubble-action="wv-fleet-pause" aria-pressed="${esc(String(paused))}"${pauseDis}>${esc(pauseLabel)}</button>`;

  const pipeActive = fleetEnabled && !paused && mode !== "off";
  const stepCls = (dispatchOnly = false): string =>
    paused ? " is-paused" : pipeActive && (!dispatchOnly || mode === "red_hunter" || mode === "blue_solver") ? " is-active" : "";
  const pipeline = `<div class="t3-wv-pipe">` +
    `<div class="t3-wv-pipe-step${stepCls()}"><strong>${esc(tr("5s 巡检", "5s sweep"))}</strong><span>${esc(tr("轻量状态读取", "Lightweight poll"))}</span></div><span class="t3-wv-pipe-arr">→</span>` +
    `<div class="t3-wv-pipe-step${stepCls()}"><strong>${esc(tr("零增量门", "Diff gate"))}</strong><span>${esc(tr("无差异不唤醒", "Skip if clean"))}</span></div><span class="t3-wv-pipe-arr">→</span>` +
    `<div class="t3-wv-pipe-step${stepCls()}"><strong>${esc(tr("五断路器", "5 breakers"))}</strong><span>${esc(tr("红线与熔断校验", "Guard checks"))}</span></div><span class="t3-wv-pipe-arr">→</span>` +
    `<div class="t3-wv-pipe-step${stepCls(true)}"><strong>${esc(tr("派发 / Needs You", "Dispatch / NY"))}</strong><span>${esc(tr("工单或人工拍板", "Bus or human"))}</span></div></div>`;

  const circuitTripped = fleetState?.fleetState === "paused_circuit";
  const breakers: readonly (readonly [string, string, string, string])[] = [
    [tr("空转熔断", "Stall break"), tr("3 轮无增量", "3 idle turns"), paused ? "is-paused" : (fleetState?.idleStallCount ?? 0) >= 3 ? "is-risk" : pipeActive ? "is-ok" : "is-muted",
      paused ? tr("已暂停", "Paused") : `${fleetState?.idleStallCount ?? 0} / 3`],
    [tr("连败熔断", "Fail break"), tr("连续 5 次", "5 failures"), paused ? "is-paused" : (fleetState?.boostReworkCount ?? 0) >= 5 ? "is-risk" : pipeActive ? "is-ok" : "is-muted",
      paused ? tr("已暂停", "Paused") : `${fleetState?.boostReworkCount ?? 0} / 5`],
    [tr("未知态升级", "Unknown 90s"), tr("90s 超时", "90s timeout"), paused ? "is-paused" : circuitTripped ? "is-risk" : pipeActive ? "is-ok" : "is-muted",
      paused ? tr("已暂停", "Paused") : circuitTripped ? tr("已熔断", "Tripped") : pipeActive ? tr("守门中", "Guarding") : tr("待机", "Idle")],
    [tr("高危红线", "Redline gate"), tr("硬拦截拍板", "Hard block"), paused ? "is-paused" : pipeActive ? "is-ok" : "is-muted",
      paused ? tr("已暂停", "Paused") : pipeActive ? tr("守门中", "Guarding") : tr("待机", "Idle")],
    [tr("周期体检", "Periodic check"), tr("/grill & 节流", "/grill throttle"), paused ? "is-paused" : fleetState?.holdReason ? "is-risk" : pipeActive ? "is-ok" : "is-muted",
      paused ? tr("已暂停", "Paused") : fleetState?.holdReason ? fleetState.holdReason : pipeActive ? tr("守门中", "Guarding") : tr("待机", "Idle")],
  ];
  const breakerHtml = `<div class="t3-wv-breakers">${breakers.map(([name, th, cls, st]) =>
    `<div class="t3-wv-breaker ${cls}"><div class="t3-wv-breaker-top"><strong>${esc(name)}</strong><i class="t3-wv-light ${cls}"></i></div>` +
    `<small>${esc(th)}</small><span class="t3-wv-breaker-st">${esc(st)}</span></div>`).join("")}</div>`;

  const bs = fleetState?.workBusStats ?? { open: 0, leased: 0, prReady: 0, deferredHuman: 0, closed: 0 };
  const ny = fleetState?.needsYouCount ?? 0;
  const kpiHtml = `<div class="t3-wv-kpi-row">` +
    `<div class="t3-wv-kpi"><span>${esc(tr("待认领", "Open"))}</span><strong>${esc(bs.open)}</strong></div>` +
    `<div class="t3-wv-kpi"><span>${esc(tr("进行中", "Leased"))}</span><strong>${esc(bs.leased)}</strong></div>` +
    `<div class="t3-wv-kpi"><span>${esc(tr("待合并 PR", "PR ready"))}</span><strong>${esc(bs.prReady)}</strong></div>` +
    `<div class="t3-wv-kpi"><span>${esc(tr("已结案", "Closed"))}</span><strong>${esc(bs.closed)}</strong></div>` +
    `<div class="t3-wv-kpi${ny > 0 ? " is-alert" : ""}"><span>${esc(tr("需拍板", "Needs You"))}</span><strong>${esc(ny)}</strong></div></div>`;

  const loopSection = `<section class="t3-wv-card"><div class="t3-wv-phead"><div><h3>${esc(tr("🔁 自动循环与断路器", "🔁 Auto loop & breakers"))}</h3>` +
    `<p>${esc(modeHint(mode, paused, tr))}</p></div><div class="t3-wv-head-acts">${pauseBtn}</div></div>` +
    `${statusBanner}${fleetErr}<div class="t3-wv-loop-bar">${modeSeg}</div>${pipeline}${breakerHtml}${kpiHtml}</section>`;

  return `<div class="t3-comp-page t3-wv-page">${errBanner}${toastHtml}${monitorSection}${renderDiagnostics(fleetState, ctrlDisabled || input.busy === true, tr, esc)}${renderHealthPanel(input, esc)}${renderPassBPanel(input, esc)}${loopSection}</div>`;
}
