(() => {
  "use strict";

  const PLUGIN_ID = "t3-hub-memory";

  const MEMORY_PLUGIN_CSS = [
    `#t3-hub-memory-health{padding:10px 12px;margin:10px 0;font-size:12px;overflow-wrap:anywhere}#t3-hub-memory-health .hub-row{flex-wrap:wrap;gap:6px}#t3-hub-memory-health .hub-row+.hub-row{margin-top:8px}#t3-hub-memory-health [aria-pressed=true]{color:var(--hub-active);border-color:currentColor}`,
    `.hub-memory-combo{display:inline-flex;align-items:center;height:27px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg);color:var(--hub-ink);overflow:hidden;pointer-events:auto;-webkit-app-region:no-drag;box-shadow:0 1px 2px rgba(0,0,0,.04);transition:border-color .12s}.hub-memory-combo:hover{border-color:var(--hub-border-hover,var(--hub-border))}.hub-memory-combo>button{display:inline-flex;align-items:center;justify-content:center;gap:4px;min-width:0;height:100%;padding:0 9px;border:0;border-radius:0;background:transparent;color:var(--hub-ink);font:550 10.5px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;white-space:nowrap;cursor:pointer;pointer-events:auto;-webkit-app-region:no-drag;transition:background-color .12s,color .12s}.hub-memory-combo>button:hover,.hub-memory-combo>button:focus-visible{background:var(--hud-hover)}.hub-memory-combo>#t3-hub-memory-toggle{order:-1;border-left:0;padding:0 4px 0 9px;background:transparent}.hub-memory-combo>#t3-hub-memory-handle{padding:0 10px 0 4px}#t3-hub-memory-toggle:disabled{opacity:.55;cursor:wait}.hub-memory-dot{display:inline-block;width:7px;height:7px;border-radius:50%;flex:none;background:var(--hub-muted);transition:background-color .18s,box-shadow .18s}#t3-hub-memory-toggle[aria-checked="true"] .hub-memory-dot{background:#10b981;box-shadow:0 0 0 0 rgba(16,185,129,.52),0 0 6px rgba(16,185,129,.42);animation:hub-mem-breath 2.2s ease-in-out infinite}#t3-hub-memory-toggle[aria-checked="true"][data-state="pending"] .hub-memory-dot{background:#f59e0b;box-shadow:0 0 0 0 rgba(245,158,11,.48),0 0 6px rgba(245,158,11,.36);animation:hub-mem-breath-amber 2.2s ease-in-out infinite}#t3-hub-memory-toggle[aria-checked="false"] .hub-memory-dot{background:transparent;border:1.5px solid var(--hub-muted);box-shadow:none;animation:none}#t3-hub-memory-toggle[aria-checked="mixed"] .hub-memory-dot{background:var(--hub-border-hover,var(--hub-muted));opacity:.7;box-shadow:none;animation:none}.hub-sr-only{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}@keyframes hub-mem-breath{0%,100%{box-shadow:0 0 0 0 rgba(16,185,129,.52),0 0 6px rgba(16,185,129,.42);transform:scale(1);opacity:1}50%{box-shadow:0 0 0 4px rgba(16,185,129,0),0 0 10px rgba(16,185,129,.22);transform:scale(1.08);opacity:.82}}@keyframes hub-mem-breath-amber{0%,100%{box-shadow:0 0 0 0 rgba(245,158,11,.48),0 0 6px rgba(245,158,11,.36);transform:scale(1);opacity:1}50%{box-shadow:0 0 0 4px rgba(245,158,11,0),0 0 10px rgba(245,158,11,.18);transform:scale(1.08);opacity:.82}}@media(prefers-reduced-motion:reduce){#t3-hub-memory-toggle .hub-memory-dot{animation:none!important}}`,
    `.hub-new-memory{padding:16px;background:var(--hub-bg-subtle);border:1px solid var(--hub-border);border-radius:12px;margin:14px 0}.hub-editor-actions{display:flex;align-items:center;gap:7px;flex-wrap:wrap;margin-top:12px}.hub-confirm-delete{border:1px solid var(--hub-border);padding:10px 12px;border-radius:9px;background:var(--hub-bg-subtle);font-size:10.5px;margin-top:10px}.hub-confirm-delete .hub-row{margin-top:8px}`,
    `.hub-engine{background:var(--hub-bg);border:1px solid var(--hub-border);border-radius:12px;padding:16px 18px;margin:0 0 12px}.hub-engine-label{font-size:9.5px;letter-spacing:.08em;font-weight:600;color:var(--hub-muted)}.hub-engine-status{display:flex;gap:6px;align-items:center;font-size:11.5px;font-weight:560;margin:11px 0 6px;flex-wrap:wrap;color:var(--hub-ink)}.hub-engine-model{font-size:10.5px;color:var(--hub-secondary);overflow-wrap:anywhere;margin-bottom:14px}.hub-engine-controls{display:flex;align-items:stretch;gap:7px}.hub-engine-controls>.hub-select{flex:1}.hub-engine-controls>.hub-btn{font-size:10.5px!important}#t3-hub-drawer.is-compact .hub-engine-controls{flex-wrap:wrap}#t3-hub-drawer.is-compact .hub-engine-controls .hub-select{flex-basis:100%}.hub-engine-memory{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:8px;margin:11px 0 7px;padding-top:10px;border-top:1px solid var(--hub-border)}.hub-engine-memory-values{min-width:0;flex:1 1 200px;font-size:11px;font-variant-numeric:tabular-nums;overflow-wrap:anywhere}.hub-engine-memory-values>span{display:block;font-weight:560}.hub-engine-memory-values>small{display:block;margin-top:2px;font-size:9.5px;color:var(--hub-secondary)}.hub-progress-label{display:flex;justify-content:space-between;font-size:10px;color:var(--hub-secondary);margin:12px 0 6px}.hub-progress-track{height:4px;background:var(--hub-border);border-radius:5px;overflow:hidden}.hub-progress-fill{height:100%;background:var(--hub-active);border-radius:5px;transition:width .3s}.indeterminate .hub-progress-fill{animation:hub-pulse 1.4s ease infinite}`,
    `.hub-worktree-bar{margin:15px 0}.hub-worktree-bar .hub-segments{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:3px}.hub-worktree-bar .hub-segments>button{flex:none;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.hub-worktree-caption{display:flex;gap:8px;align-items:center;justify-content:space-between;margin-top:8px;color:var(--hub-secondary);font-size:10px}.hub-project-picker{display:flex;gap:8px;align-items:center;margin:12px 0}.hub-project-picker .hub-select{flex:1}.hub-memory-toolbar{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin-bottom:12px}.hub-memory-card{padding:0}.hub-memory-open{display:block;width:100%;text-align:left;padding:14px;border:0;background:transparent;border-radius:11px}.hub-memory-open:hover{background:var(--hud-hover)}.hub-memory-detail{padding:14px;border-top:1px solid var(--hub-border)}.hub-memory-date{margin-left:auto;font-size:9px;color:var(--hub-muted);white-space:nowrap;font-variant-numeric:tabular-nums}.hub-memory-hits{font-size:9px;color:var(--hub-secondary)}.hub-detail-meta{display:flex;gap:7px;align-items:center;flex-wrap:wrap;font-size:9px;color:var(--hub-secondary);margin-top:8px}.hub-memory-history{padding:0 14px 12px}.hub-history-toggle{border:0;background:transparent;font-size:10px!important;color:var(--hub-secondary)}.hub-history-entry{padding:9px 0;border-top:1px solid var(--hub-border);font-size:10px}.hub-history-agent{font-size:9px;color:var(--hub-secondary)}`,
    `.hub-connection-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,360px),1fr));gap:8px;margin:12px 0}.hub-connection-agent{min-width:0;padding:12px 14px;border:1px solid var(--hub-border);border-radius:12px;background:var(--hub-bg)}.hub-connection-agent h3{margin:0 0 8px;font-size:11.5px;font-weight:600;color:var(--hub-ink)}.hub-connection-fields{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:6px}.hub-connection-cell{min-width:0;padding:8px;border:1px solid var(--hub-border);border-radius:8px;background:var(--hub-bg-subtle)}.hub-connection-cell>span,.hub-connection-cell>strong,.hub-connection-cell>small{display:block;min-width:0;overflow-wrap:anywhere}.hub-connection-cell>span{font-size:9px;color:var(--hub-muted)}.hub-connection-cell>strong{margin-top:2px;font-size:9.5px;font-weight:560}.hub-connection-cell>small{margin-top:3px;color:var(--hub-secondary);font-size:8.5px;line-height:1.45}.hub-connection-cell>strong[data-status="configured"]{color:#16a34a}.hub-connection-cell>strong[data-status="missing"]{color:var(--hub-secondary)}.hub-connection-cell>strong[data-status="unsupported"]{color:var(--hub-muted)}.hub-connection-cell>strong[data-status="unknown"]{color:#b45309}.hub-connection-note{align-items:center;flex-wrap:wrap}.hub-connection-error{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:9px 11px;border:1px solid var(--hub-border);border-radius:8px;color:var(--hub-secondary);font-size:10px}`,
    `.hub-memory-access-switch{display:flex;align-items:center;gap:8px;min-width:0;font-size:12px;font-weight:560;color:var(--hub-ink)}.hub-memory-access-switch input{flex:none;width:15px;height:15px;accent-color:var(--hub-active)}.hub-memory-access-state{font-size:10.5px;color:var(--hub-secondary);white-space:normal;text-align:right}.hub-memory-access-actions{display:flex;gap:6px;flex-wrap:wrap;margin-top:10px}.hub-memory-access-summary{display:flex;flex-wrap:wrap;gap:6px;margin-top:9px}.hub-memory-access-summary>span{padding:2px 8px;border:1px solid var(--hub-border);border-radius:999px;background:var(--hub-bg-subtle);font-size:9.5px;color:var(--hub-secondary)}.hub-memory-access-providers{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,180px),1fr));gap:6px;margin-top:10px}.hub-memory-access-provider{min-width:0;padding:9px 11px;border:1px solid var(--hub-border);border-radius:9px;background:var(--hub-bg-subtle);font-size:9.5px}.hub-memory-access-provider strong,.hub-memory-access-provider small{display:block;overflow-wrap:anywhere}.hub-memory-access-provider small{margin-top:2px;color:var(--hub-secondary)}.hub-memory-access-prompt{margin-top:10px;font:10px/1.65 ui-monospace,SFMono-Regular,Menlo,monospace!important;min-height:120px;resize:vertical;white-space:pre-wrap}`,
    `.hub-memory-runtime-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,210px),1fr));gap:8px;margin-top:10px}.hub-memory-runtime-cell{min-width:0;padding:9px 11px;border:1px solid var(--hub-border);border-radius:9px;background:var(--hub-bg-subtle)}.hub-memory-runtime-cell>span,.hub-memory-runtime-cell>strong,.hub-memory-runtime-cell>small{display:block;min-width:0;overflow-wrap:anywhere}.hub-memory-runtime-cell>span{font-size:9.5px;color:var(--hub-muted)}.hub-memory-runtime-cell>strong{margin-top:3px;font-size:10.5px;font-weight:560;color:var(--hub-ink)}.hub-memory-runtime-cell>small{margin-top:3px;color:var(--hub-secondary);font-size:9px}.hub-memory-mcp{display:flex;justify-content:space-between;align-items:center;gap:10px;flex-wrap:wrap;margin-top:12px;padding-top:11px;border-top:1px solid var(--hub-border)}.hub-memory-mcp>div{display:flex;flex-direction:column;gap:4px;min-width:0}.hub-memory-mcp strong{font-size:10.5px;font-weight:560;color:var(--hub-ink)}.hub-memory-mcp code{font:9.5px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--hub-secondary);overflow-wrap:anywhere}.hub-memory-mcp-config{margin-top:10px;min-height:100px;font:10px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace!important;white-space:pre-wrap;resize:vertical}.hub-memory-runtime-hints-input{margin-top:6px;min-height:74px;font:10px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace!important;resize:vertical;white-space:pre-wrap}.hub-memory-runtime-hints-meta{display:flex;align-items:center;justify-content:space-between;gap:8px}.hub-memory-runtime-hints-count{font-size:9.5px;color:var(--hub-muted);font-variant-numeric:tabular-nums}.hub-memory-vector-test{margin-top:12px;padding-top:11px;border-top:1px solid var(--hub-border);display:flex;flex-direction:column;gap:6px;align-items:flex-start}`,
  ].join("\n");

  function createMemoryPlugin(ctx) {
    const {
      hubRpc, request, state, cache, errors, drafts, tr, esc, icon, toast, busy, button,
      empty, loading, inlineError, items, redact, errorText, copyText, projectTitle,
      projectWriteReady, projectContextReady, contextIdentityToken, storageGet, storageSet,
      openSettings, closeSettings, openDrawer, refreshChrome, refreshTitleControls,
      later, cancelTimer, listen, on, getContextVersion, isDisposed,
    } = ctx;

    const initial = ctx.initial || null;
    let embedTimer = null, searchTimer = null;
    let memoryVersion = 0, memoryAccessVersion = 0, memoryAccessLoading = null;
    let memoryRuntimeHintsVersion = 0, memoryRuntimeHintsLoading = null, embedVersion = 0, embedProjectKey = "";
    let memoryHandle = null, memoryToggle = null, settingsPaneEl = null;

    // Initialize memory state & cache on shared host objects (backward-compatible with host state & tests)
    const initScope = initial?.scope || storageGet("t3-hub-scope") || "global";
    const initMemoryProject = initial?.memoryProject || "current";
    const initMemoryScope = initial?.memoryScope;
    const migrateMemoryScope = initScope !== "project" || initMemoryProject !== "current" || !["smart", "project", "worktree"].includes(initMemoryScope || "smart");
    Object.assign(state, {
      memoryScope: ["smart", "project", "worktree"].includes(initMemoryScope) ? initMemoryScope : "smart",
      scope: "project",
      memoryProject: "current",
      memoryModule: initial?.memoryModule || state.memoryModule || "all",
      memoryQuery: initial?.memoryQuery || state.memoryQuery || "",
      selectedMemory: initial?.selectedMemory ?? state.selectedMemory ?? null,
      historyExpanded: initial?.historyExpanded || state.historyExpanded || {},
      supersedeItems: [],
      supersedeLoading: false,
      memoryAgentAccessUpdating: false,
      memoryRuntimeHintsUpdating: false,
      memoryRuntimeHintsReading: false,
      memoryRuntimeHintsDraft: null,
      memoryRuntimeHintsNotice: "",
      memorySetupPromptVisible: false,
      memoryMcpConfigVisible: false,
      memorySetupNotice: "",
      providerMemoryPrompt: null,
      embedTrimming: false,
      memoryVectorTestRunning: false,
      memoryVectorTest: null,
      modelChoice: "",
      customModel: "",
      useMirror: false,
      embedInitialized: false,
      embedReadyDeadline: 0,
    });
    if (drafts.__new?.scope === "global") { drafts.__new.scope = "project"; drafts.__new.migratedFromGlobal = true; }
    if (migrateMemoryScope) storageSet("t3-hub-scope", "project");
    for (const k of ["connections", "agentAccess", "runtimeHints", "overview", "memory", "worktree", "embed"]) {
      if (!(k in cache)) cache[k] = null;
    }

    ctx.injectStyle(MEMORY_PLUGIN_CSS);

    function findNode(sel) {
      return ctx.root?.querySelector?.(sel) || ctx.settingsPanel?.querySelector?.(sel) || settingsPaneEl?.querySelector?.(sel) || null;
    }

    async function requestMemoryAccess(action, payload = {}) {
      const raw = await hubRpc(action, payload), value = raw?.data ?? raw?.result ?? raw ?? {};
      const hasStatus = (r) => r && typeof r === "object" && (Object.hasOwn(r, "setupSummary") || Object.hasOwn(r, "access") || ["enabled", "disabled", "unknown"].includes(r.state));
      if ((raw?.ok === false && !hasStatus(raw)) || raw?.success === false || (value?.ok === false && !hasStatus(value))) {
        const error = new Error(raw?.error?.message || raw?.error || value?.error?.message || value?.error || raw?.message || value?.message || tr("本机记忆接入检查未完成", "Local memory access could not be completed"));
        error.code = raw?.error?.code || raw?.code || value?.error?.code || value?.code;
        throw error;
      }
      return value;
    }

    function memoryProjectReady() { return state.memoryProject === "current" && projectContextReady(); }
    function selectedMemoryRoot() { return memoryProjectReady() ? state.projectRoot : null; }
    function selectedMemoryProject() {
      if (!memoryProjectReady()) return null;
      const projects = items(cache.overview, ["projects", "items"]);
      return projects.find((p) => p.slug === cache.overview?.currentProjectSlug) || projects.find((p) => p.projectRoot === state.projectRoot || p.root === state.projectRoot || p.path === state.projectRoot);
    }
    function memoryWriteReady(scope = "project") {
      if (!["project", "worktree"].includes(scope)) { toast(tr("记忆只支持当前项目范围", "Memory is limited to the current project"), true); return false; }
      return memoryProjectReady() || projectWriteReady("project");
    }
    function memoryPayload() {
      return { projectRoot: selectedMemoryRoot(), scope: "project", scopeFilter: state.memoryScope === "smart" ? "default" : state.memoryScope === "project" ? "shared" : state.memoryScope, module: state.memoryModule === "all" ? undefined : state.memoryModule, query: state.memoryQuery.trim(), limit: 500 };
    }
    function memoryRecords() { return items(cache.memory, ["items", "memories", "results"]); }
    function memoryId(item) { return String(item.id ?? item.key ?? item.path ?? ""); }
    function memoryBody(item) { return item.content ?? item.body ?? item.markdown ?? item.text ?? ""; }
    function memoryDraftKey(id) { return `${selectedMemoryRoot() || "unconfirmed"}\u0000${id}`; }
    function memorySelection() { return JSON.stringify([state.memoryProject, selectedMemoryRoot(), getContextVersion(), contextIdentityToken()]); }
    function memoryTabCount() {
      if (!memoryProjectReady()) return null;
      const project = selectedMemoryProject();
      return cache.memory?.total ?? project?.total ?? (cache.memory ? memoryRecords().length : null);
    }
    function moduleOptions() { return [["all", tr("全部", "All"), ""], ["constraints", tr("铁律", "Rules"), ""], ["pitfalls", tr("踩坑", "Pitfalls"), ""], ["architecture", tr("架构", "Architecture"), ""], ["topics", tr("专题", "Topics"), ""]]; }
    function normalizeModule(m) { return ({ constraint: "constraints", rule: "constraints", rules: "constraints", pitfall: "pitfalls", experience: "pitfalls", topic: "topics", "topic-memory": "topics", memory: "constraints" })[m] || m || "topics"; }
    function formatExactTime(value, seconds = false) {
      if (value == null || value === "") return "";
      const d = new Date(value); if (!Number.isFinite(d.getTime())) return tr("未知", "Unknown");
      const p = (n) => String(n).padStart(2, "0");
      return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}${seconds ? `:${p(d.getSeconds())}` : ""}`;
    }
    function exactTimeMarkup(value) { return `<time title="${esc(formatExactTime(value, true))}">${esc(formatExactTime(value))}</time>`; }

    // --- Title-bar combo pill ---
    function memoryAccessIssues(summary = {}) { return ["missing", "conflict", "unsupported", "unknown", "pending"].some((k) => Number(summary[k]) > 0); }
    function memoryAccessHeaderState() {
      const access = cache.agentAccess || {}, summary = access.setupSummary || {};
      if (errors.agentAccess || access.enabled == null) return { checked: "mixed", label: tr("未知", "Unknown"), detail: tr("无法确认本机记忆接入开关状态", "Local memory access state is unknown") };
      if (access.enabled === false) return { checked: "false", label: tr("关", "Off"), detail: tr("本机 T3 Agent 记忆访问已关闭，记忆内容会保留", "Local T3 Agent memory access is off; stored memories are kept") };
      const pendingSetup = memoryAccessIssues(summary) || !Array.isArray(summary.providers) || summary.providers.length === 0;
      return { checked: "true", pending: pendingSetup, label: pendingSetup ? tr("待处理", "Pending") : tr("开", "On"), detail: pendingSetup ? tr("本机访问已开启，仍有配置待处理；当前会话未验证", "Local access is on; setup has pending items and current session is unverified") : tr("本机访问已开启；当前会话是否加载尚未验证", "Local access is on; current session loading is unverified") };
    }
    function mountTitleControls() {
      if (ctx.titleSlot) {
        ctx.titleSlot.innerHTML = `<span class="hub-memory-combo" role="group" aria-label="本机记忆与开关"><button type="button" id="t3-hub-memory-handle" data-action="open-memory" aria-controls="t3-hub-drawer">${icon("memory", 13)}<span>${esc(tr("记忆", "Memory"))}</span></button><button type="button" id="t3-hub-memory-toggle" role="switch" aria-checked="mixed" data-state="unknown" aria-label="允许本机 T3 Agent 使用记忆"><span class="hub-memory-dot" aria-hidden="true"></span><span class="hub-sr-only">${esc(tr("未知", "Unknown"))}</span></button></span>`;
        memoryHandle = ctx.titleSlot.querySelector?.("#t3-hub-memory-handle") || findNode("#t3-hub-memory-handle");
        memoryToggle = ctx.titleSlot.querySelector?.("#t3-hub-memory-toggle") || findNode("#t3-hub-memory-toggle");
      } else {
        memoryHandle = findNode("#t3-hub-memory-handle");
        memoryToggle = findNode("#t3-hub-memory-toggle");
      }
      if (memoryHandle) listen(memoryHandle, "click", openMemoryFromTitle);
      if (memoryToggle) listen(memoryToggle, "click", toggleMemoryAccessFromTitle);
      renderMemoryTitleControls();
      refreshTitleControls();
    }
    function renderMemoryTitleControls() {
      const toggle = memoryToggle || findNode("#t3-hub-memory-toggle");
      const handle = memoryHandle || findNode("#t3-hub-memory-handle");
      if (toggle) {
        const status = memoryAccessHeaderState();
        toggle.setAttribute("aria-checked", status.checked);
        toggle.dataset.state = status.pending ? "pending" : status.checked === "true" ? "on" : status.checked === "false" ? "off" : "unknown";
        toggle.setAttribute("aria-label", `${tr("允许本机 T3 Agent 使用记忆", "Allow local T3 Agents to use memory")} · ${status.label}`);
        toggle.title = status.detail; toggle.disabled = state.memoryAgentAccessUpdating;
        toggle.innerHTML = `<span class="hub-memory-dot" aria-hidden="true"></span><span class="hub-sr-only">${esc(status.label)}</span>`;
      }
      if (handle) {
        handle.title = tr("打开本机记忆工作台", "Open local Memory workspace");
        handle.setAttribute("aria-label", handle.title);
      }
    }
    function openMemoryFromTitle() { if (!isDisposed()) openDrawer("memory"); }
    function toggleMemoryAccessFromTitle() { if (isDisposed() || state.memoryAgentAccessUpdating) return; return setMemoryAgentAccess(cache.agentAccess?.enabled !== true); }

    // --- Memory Access & Onboarding ---
    const memoryConnectionAgents = [{ id: "t3", label: "T3" }, { id: "codex", label: "Codex" }, { id: "muse", label: "Muse" }, { id: "agy", label: "AGY" }, { id: "claude", label: "Claude" }, { id: "pi", label: "Pi" }];
    const memorySetupPrompt = [
      "请帮我完成本机 T3 Agent 的记忆首次接入：",
      "0. 先确认本会话当前选中的 T3 项目与工作树；如果无法确认，停止记忆读取和写入。主 Agent 与子 Agent 每次记忆调用都传当前 T3 项目的绝对 projectRoot；如提示项目未绑定，不改传别的路径绕过，请报告缺口。每次调用都只绑定此项目/工作树，不查找或使用全局通用记忆，也不自行改成其他项目。",
      "1. 运行固定命令 `~/.t3/bin/t3-memory-setup status` 检查当前状态。",
      "2. 运行固定命令 `~/.t3/bin/t3-memory-setup setup` 完成本机接入。",
      "3. 调用可用的 `memory_status` 工具核验记忆状态；如果当前会话没有这个工具，请说明可能需要新会话后再次验证，不要重启 T3。",
      "只改 Hub MCP 接入，保留已有正确的 Magpie 记忆条目和其他 MCP；不要修改认证、模型或原生路由。遇到检查失败、冲突、未知或待处理项时如实报告，不要声称接入成功。关闭 Agent 访问时保留所有记忆内容和手工维护的配置。",
      "此外，可在 T3 Hub「设置 → 记忆与向量」的专属运行提示卡片中开关、编辑或恢复默认仅限 T3 Code 生效的 plan_update 打卡与 AGY 48KiB 截断 5 工具直连提示（不改动 AGENTS.md）。",
    ].join("\n");
    function memoryAccessIssueText(reason) {
      return ({ managed_by_magpie: tr("由 Magpie 管理，保留原条目并等待同步", "Magpie-managed; preserved and pending sync"), agy_native_helper_compatibility: tr("保留 AGY 原生兼容设置，暂列待处理", "Preserved for AGY compatibility; pending"), claude_home_not_ready: tr("Claude 配置目录尚未就绪，待创建后再接入", "Claude config directory not ready yet; pending"), selected_provider_disabled: tr("该实例已在 T3 设置中禁用，未执行自动接入", "Disabled in T3 settings; skipped"), json_duplicate_keys: tr("配置文件存在重复 JSON 键，未做自动改写", "Duplicate JSON keys detected; left untouched"), unsupported_driver: tr("自动写入暂不支持，可复制专属接入提示词交由该 Agent 配置", "Auto-write not supported; copy the tailored setup prompt for this Agent"), entry_missing: tr("尚未发现 Hub MCP", "Hub MCP not found"), unknown: tr("状态无法确认", "Status could not be confirmed") })[String(reason || "")] || tr("需要进一步检查", "Needs review");
    }
    function providerMemorySetupPrompt(providerId, displayName, meta = {}) {
      const idLow = String(providerId || "").toLowerCase(), hostLow = String(meta?.host || "").toLowerCase(), name = String(displayName || providerId || "Agent").trim();
      if (String(meta?.reason || "") === "selected_provider_disabled") {
        return tr(`${name} 当前已在 T3 设置中禁用，未执行自动接入。如需接入本项目记忆，请先在 T3 设置中启用该实例，然后重新点击「检查并接入」。`, `${name} is disabled in T3 settings, so automatic onboarding was skipped. To connect project memory, enable this instance in T3 settings first and run Check and set up again.`);
      }
      const caution = String(meta?.reason || "") === "managed_by_magpie"
        ? ["0. 检测到该实例当前由 Magpie 管理：请先保留原有 Magpie 配置及已有 `t3_hub` 条目，核对无冲突后再在 Magpie 侧或对应配置中同步调整，不要直接覆盖现有自定义项。"]
        : String(meta?.status || "") === "conflict"
          ? ["0. 检测到已有冲突的 `t3_hub` / `t3-hub` 条目：请先保留原条目并做好备份，核对自定义配置（如 env/type/禁用或重复条目）确认无冲突后再调整，不要直接覆盖现有自定义项。"] : [];
      const mcpBlock = (withType) => ['```json', '{', '  "mcpServers": {', '    "t3_hub": {', ...(withType ? ['      "type": "stdio",'] : []), '      "command": "/bin/sh",', '      "args": ["-c", "exec \\"$HOME/.t3/bin/t3-mcp-router\\" --memory-only"]', '    }', '  }', '}', '```'];
      if (hostLow === "claude" || (!hostLow && idLow.includes("claude"))) {
        const steps = meta?.customConfigDir
          ? ["1. 该实例使用自定义配置目录（`homePath` 或 `CLAUDE_CONFIG_DIR`），请勿在默认终端直接运行不带目录绑定的 `claude mcp add`；请先确认该实例对应的配置目录，备份并编辑该目录下的 `.claude.json`（或先显式绑定该实例目录后执行：`CLAUDE_CONFIG_DIR=\"<该实例配置目录>\" claude mcp add -s user -t stdio t3_hub -- \"$HOME/.t3/bin/t3-mcp-router\" --memory-only`）。", "2. 若手工编辑该实例配置目录下的 `.claude.json`，请在顶层 `mcpServers` 对象下仅新增或更新 `t3_hub` 条目（保持文件权限为 0600）："]
          : ["1. 方式 A（使用 Claude CLI）：运行固定命令仅注册用户级 stdio MCP：", '   `claude mcp add -s user -t stdio t3_hub -- "$HOME/.t3/bin/t3-mcp-router" --memory-only`', "2. 方式 B（手工编辑）：先备份 `~/.claude.json`，在顶层 `mcpServers` 对象下仅新增或更新 `t3_hub` 条目（保持文件权限为 0600）："];
        return [`请帮我为 ${name} 配置本机 T3 Hub 项目记忆 MCP（仅修改记忆 MCP，不改动认证、模型、路由和其他 MCP）：`, ...caution, ...steps, ...mcpBlock(true), "3. 保留文件中所有其他顶层字段（如认证账号、项目记录）、已有 MCP、模型与原生路由设置，不要重启 T3。", "4. 在新会话或重新加载 MCP 后调用 `memory_status` 核验当前项目绑定与向量服务状态；每次读写记忆都只绑定当前确认项目，不读写全局记忆。"].join("\n");
      }
      if (hostLow === "opencode" || (!hostLow && idLow.includes("opencode"))) {
        return [`请帮我为 ${name} 配置本机 T3 Hub 项目记忆 MCP（仅修改记忆 MCP，不改动认证、模型、插件和其他 MCP）：`, ...caution, "1. 打开 `~/.config/opencode/opencode.json`（先备份原文件），在顶层 `mcp` 对象下仅新增或更新 `t3_hub` 条目：", '```json', '{', '  "mcp": {', '    "t3_hub": {', '      "type": "local",', '      "command": ["/bin/sh", "-c", "exec \\"$HOME/.t3/bin/t3-mcp-router\\" --memory-only"],', '      "enabled": true', '    }', '  }', '}', '```', "2. 保留文件中所有其他字段、已有 MCP、模型与插件配置，不要重启 T3。", "3. 在新会话或重新加载 MCP 后调用 `memory_status` 核验当前项目绑定与向量服务状态；每次读写记忆都只绑定当前确认项目，不读写全局记忆。"].join("\n");
      }
      if (hostLow === "devin" || (!hostLow && idLow.includes("devin"))) {
        return [`请帮我为 ${name} 配置本机 T3 Hub 项目记忆 MCP（仅修改记忆 MCP，不改动认证、模型、插件和其他 MCP）：`, ...caution, "1. 打开 `~/.config/devin/mcp_config.json`（先备份原文件），在顶层 `mcpServers` 对象下仅新增或更新 `t3_hub` 条目：", ...mcpBlock(false), "2. 保留文件中所有其他 MCP 与本机配置，不要重启 T3。", "3. 在新会话或重连 MCP 后调用 `memory_status` 核验当前项目绑定与向量服务状态；每次读写记忆都只绑定当前确认项目，不读写全局记忆。"].join("\n");
      }
      return [`请帮我为 ${name} 配置本机 T3 Hub 项目记忆 MCP（仅修改记忆 MCP，不改动认证、模型与其他 MCP）：`, ...caution, `1. 检查 ${name} 的本机原生 MCP 配置文件并先做好备份。`, "2. 仅新增或更新名为 `t3_hub` 的本机 stdio MCP 服务，启动命令为：", '   `command: "/bin/sh"`, `args: ["-c", "exec \\"$HOME/.t3/bin/t3-mcp-router\\" --memory-only"]`', "3. 保留原有所有 MCP、模型、认证与路由设置，不要重启 T3。", "4. 配置完成后调用 `memory_status` 核验当前项目记忆是否就绪；若当前会话尚未加载新 MCP，请提示在新会话中再核验。"].join("\n");
    }
    async function copyProviderMemorySetupPrompt(providerId, displayName, meta = {}) {
      const providers = Array.isArray(cache.agentAccess?.setupSummary?.providers) ? cache.agentAccess.setupSummary.providers : [];
      const matched = providers.find((item) => String(item?.instanceId || "") === String(providerId || ""));
      const resolved = { host: meta?.host || matched?.host || "", status: meta?.status || matched?.status || "", reason: meta?.reason || matched?.reason || "", customConfigDir: meta?.customConfigDir !== undefined ? Boolean(meta.customConfigDir) : Boolean(matched?.customConfigDir) };
      const label = String(displayName || providerId || "Agent").trim(), text = providerMemorySetupPrompt(providerId, label, resolved);
      state.providerMemoryPrompt = { id: String(providerId || label), label, text };
      try { await copyText(text); renderMemoryAgentAccess(); toast(tr(`已复制 ${label} 专属接入提示词`, `Copied setup prompt for ${label}`)); }
      catch { renderMemoryAgentAccess(); toast(tr(`无法自动复制；已展开 ${label} 专属接入提示词供手动复制`, `Clipboard unavailable; showing ${label} setup prompt to copy`), true); }
    }
    async function refreshMemoryAgentAccess(force = false) {
      if (isDisposed() || (cache.agentAccess && !force)) return cache.agentAccess;
      if (memoryAccessLoading && !force) return memoryAccessLoading;
      const version = ++memoryAccessVersion; delete errors.agentAccess; refreshChrome();
      const task = (async () => {
        try {
          const data = await requestMemoryAccess("memory:agentAccess:get");
          if (isDisposed() || version !== memoryAccessVersion) return cache.agentAccess;
          cache.agentAccess = data; delete errors.agentAccess;
        } catch (error) { if (!isDisposed() && version === memoryAccessVersion) errors.agentAccess = error; }
        finally {
          if (!isDisposed() && version === memoryAccessVersion) { renderMemoryTitleControls(); refreshChrome(); if (state.tab === "memory" || state.hubSettingsOpen) renderMemoryAgentAccess(); }
        }
        return cache.agentAccess;
      })();
      memoryAccessLoading = task;
      try { return await task; } finally { if (memoryAccessLoading === task) memoryAccessLoading = null; }
    }
    function connectionStatusLabel(status) { return ({ configured: tr("已配置", "Configured"), missing: tr("未配置", "Not configured"), conflict: tr("冲突", "Conflict"), pending: tr("待处理", "Pending"), unsupported: tr("不支持", "Unsupported"), unknown: tr("无法确认", "Unknown") })[status] || tr("无法确认", "Unknown"); }
    function renderMemoryAgentAccess() {
      const node = findNode("#t3-hub-memory-access"); if (!node) return;
      const access = cache.agentAccess || {}, summary = access.setupSummary || {}, providers = Array.isArray(summary.providers) ? summary.providers : [];
      const enabled = access.enabled === true, updating = state.memoryAgentAccessUpdating;
      const status = errors.agentAccess ? tr("无法读取本机状态", "Local status unavailable") : state.memorySetupNotice === "incomplete" ? tr("检查未完成", "Check incomplete") : enabled ? !Array.isArray(summary.providers) ? tr("已允许 · 接入状态待检查", "Allowed · setup status not checked") : summary.providers.length === 0 ? tr("已允许 · 未发现可接入 Agent", "Allowed · no eligible agent found") : memoryAccessIssues(summary) ? tr("已允许 · 有待处理项", "Allowed · some agents are pending") : tr("已允许 · 配置就绪，会话加载未验证", "Allowed · configured, session loading unverified") : access.enabled === false ? tr("已关闭", "Disabled") : tr("无法确认", "Unknown");
      const counts = [["configured", tr("配置就绪", "Configured")], ["pending", tr("待处理", "Pending")], ["missing", tr("缺少接入", "Missing")], ["conflict", tr("冲突", "Conflict")], ["unknown", tr("无法确认", "Unknown")], ["unsupported", tr("不支持", "Unsupported")]].filter(([k]) => Number(summary[k]) > 0).map(([k, lbl]) => `<span>${esc(lbl)} ${esc(Number(summary[k]))}</span>`).join("");
      const providerHtml = providers.map((p) => {
        const st = ["configured", "missing", "conflict", "unsupported", "unknown", "pending"].includes(p?.status) ? p.status : "unknown", lbl = p?.displayName || p?.instanceId || tr("Agent", "Agent");
        const detail = st === "configured" ? tr("已找到 Hub MCP 配置", "Hub MCP configuration found") : memoryAccessIssueText(p?.reason);
        const btn = st !== "configured" && String(p?.reason || "") !== "selected_provider_disabled" ? `<div style="margin-top:6px"><button type="button" class="hub-arc-btn" data-action="copy-provider-memory-prompt" data-provider-id="${esc(p?.instanceId || lbl)}" data-provider-name="${esc(lbl)}" data-provider-host="${esc(p?.host || "")}" data-provider-status="${esc(st)}" data-provider-reason="${esc(p?.reason || "")}" data-provider-custom-dir="${p?.customConfigDir ? "true" : "false"}">${esc(tr("复制接入提示词", "Copy setup prompt"))}</button></div>` : "";
        return `<div class="hub-memory-access-provider"><strong data-status="${st}">${esc(lbl)} · ${esc(connectionStatusLabel(st))}</strong><small>${esc(detail)}</small>${btn}</div>`;
      }).join("");
      const promptBox = state.providerMemoryPrompt ? `<div style="margin-top:10px;padding:10px;border:1px solid var(--hub-border);border-radius:9px;background:var(--hub-bg-subtle)"><div class="hub-row" style="margin-bottom:6px"><strong style="font-size:11px">${esc(tr(`${state.providerMemoryPrompt.label} 专属接入提示词`, `${state.providerMemoryPrompt.label} setup prompt`))}</strong><span class="hub-grow"></span><button type="button" class="hub-arc-btn" data-action="close-provider-memory-prompt">${esc(tr("收起", "Hide"))}</button></div><textarea class="hub-input hub-memory-access-prompt" style="margin-top:0" readonly spellcheck="false">${esc(state.providerMemoryPrompt.text)}</textarea></div>` : "";
      const errHtml = errors.agentAccess ? `<p class="hub-hint" role="status">${esc(tr("暂时无法核验本机 T3 Agent 的记忆接入状态。", "Could not verify local T3 Agent memory access."))}</p>` : state.memorySetupNotice === "incomplete" ? `<p class="hub-hint" role="status">${esc(tr("接入检查未完成，仍有 Agent 待处理或无法确认；请勿将其视为已全部接入。", "Setup is incomplete. Some agents remain pending or unverified; access is not confirmed for all agents."))}</p>` : state.memorySetupNotice === "checked" ? `<p class="hub-hint" role="status">${esc(tr("本机配置检查完成；当前会话是否已加载仍未验证。", "Local configuration was checked; current session loading remains unverified."))}</p>` : "";
      node.innerHTML = `<section class="hub-card hub-memory-access"><div class="hub-row"><label class="hub-memory-access-switch"><input type="checkbox" name="memoryAgentAccess" aria-label="${esc(tr("允许本机 T3 Agent 使用记忆", "Allow local T3 Agents to use memory"))}" aria-checked="${access.enabled == null ? "mixed" : String(enabled)}" ${enabled ? "checked" : ""} ${updating ? "disabled" : ""}><span>${esc(tr("允许本机 T3 Agent 使用记忆", "Allow local T3 Agents to use memory"))}</span></label><span class="hub-grow"></span><span class="hub-memory-access-state" data-status="${errors.agentAccess || access.enabled == null ? "unknown" : state.memorySetupNotice === "incomplete" || enabled && memoryAccessIssues(summary) ? "pending" : enabled ? "configured" : "missing"}">${esc(status)}</span></div><p class="hub-card-description">${esc(tr("这是本机设置，不用于 Connect 远端会话。关闭访问会保留记忆内容和手工配置。开关会即时控制 Hub MCP 接入；已加载 MCP 的旧会话需自然重连后更新，不会由这里强制结束。当前会话可用 memory_status 验证。", "This is a local setting and does not apply to Connect remote chats. Disabling access keeps saved memories and manual configuration. The switch immediately controls Hub MCP access; an existing session that already loaded the MCP updates after it naturally reconnects. This does not force that session to close. Verify the current session with memory_status."))}</p><div class="hub-memory-access-actions">${button("memory-access-setup", tr("检查并接入", "Check and set up"), { primary: true, small: true, icon: "check", disabled: updating })}${button("memory-access-copy-prompt", tr("复制首次接入提示词", "Copy setup prompt"), { small: true, disabled: updating })}${button("memory-access-refresh", tr("刷新状态", "Refresh status"), { small: true, icon: "refresh", disabled: updating })}</div>${counts ? `<div class="hub-memory-access-summary">${counts}</div>` : ""}${providerHtml ? `<div class="hub-memory-access-providers">${providerHtml}</div>` : ""}${promptBox}${errHtml}${state.memorySetupPromptVisible ? `<label class="hub-field" style="margin-top:10px">${esc(tr("首次接入提示词（可手动复制）", "First setup prompt (copy manually)"))}<textarea class="hub-input hub-memory-access-prompt" readonly spellcheck="false">${esc(memorySetupPrompt)}</textarea></label>` : ""}</section>`;
      renderMemoryTitleControls(); renderMemoryRuntime();
    }
    async function commitMemoryAccess(action, payload, { checkIncomplete = false, notify = false } = {}) {
      if (isDisposed() || state.memoryAgentAccessUpdating) return;
      memoryAccessVersion++; state.memoryAgentAccessUpdating = true; state.memorySetupNotice = ""; delete errors.agentAccess;
      renderMemoryAgentAccess(); renderMemoryTitleControls(); refreshChrome();
      try {
        const result = await requestMemoryAccess(action, payload);
        cache.agentAccess = result.access || result;
        if (result.setupSummary && !cache.agentAccess.setupSummary) cache.agentAccess = { ...cache.agentAccess, setupSummary: result.setupSummary };
        const incomplete = result.ok === false || result.setupOk === false || memoryAccessIssues(cache.agentAccess.setupSummary || {});
        if (checkIncomplete && incomplete) { state.memorySetupNotice = "incomplete"; if (notify) toast(tr("检查未完成，请查看待处理或冲突项", "Setup is incomplete. Review pending or conflicting agents."), true); }
        else if (checkIncomplete) { state.memorySetupNotice = "checked"; if (notify) toast(tr("本机接入配置已检查；当前会话仍需单独验证", "Local access was checked; verify current session separately")); }
        delete errors.agentAccess;
      } catch (error) { errors.agentAccess = error; if (notify) toast(tr("接入检查失败，未确认完成", "Setup failed; completion was not confirmed"), true); }
      finally { state.memoryAgentAccessUpdating = false; renderMemoryAgentAccess(); renderMemoryTitleControls(); refreshChrome(); }
    }
    function setMemoryAgentAccess(enabled) { if (typeof enabled === "boolean") return commitMemoryAccess("memory:agentAccess:set", { enabled }, { checkIncomplete: enabled }); }
    function runMemorySetup() { return commitMemoryAccess("memory:setup", {}, { checkIncomplete: true, notify: true }); }
    async function copyMemorySetupPrompt() {
      try { await copyText(memorySetupPrompt); state.memorySetupPromptVisible = false; renderMemoryAgentAccess(); toast(tr("首次接入提示词已复制", "Setup prompt copied")); }
      catch { state.memorySetupPromptVisible = true; renderMemoryAgentAccess(); toast(tr("无法自动复制；已显示提示词供手动复制", "Clipboard unavailable; the prompt is shown for manual copy"), true); }
    }

    // --- T3 Code Runtime Hints ---
    const RUNTIME_HINTS_MAX_CHARS = 2000;
    const RUNTIME_HINTS_FIELDS = [["planUpdateHint", "dirtyPlanUpdate"], ["acp48kFallbackHint", "dirtyAcp48k"]];
    function runtimeHintsUntrusted(data) { return Boolean(data && typeof data === "object" && (data.trusted === false || data.corrupted === true || data.fallback === true)); }
    function runtimeHintsValid(data) { return Boolean(data && typeof data === "object" && !Array.isArray(data) && data.ok === true && typeof data.enabled === "boolean" && typeof data.planUpdateHint === "string" && typeof data.acp48kFallbackHint === "string"); }
    function runtimeHintsEditable() { return !isDisposed() && !errors.runtimeHintsLoad && !state.memoryRuntimeHintsReading && !state.memoryRuntimeHintsUpdating && runtimeHintsValid(cache.runtimeHints) && !runtimeHintsUntrusted(cache.runtimeHints); }
    function runtimeHintsResettable() { return !isDisposed() && !errors.runtimeHintsLoad && !state.memoryRuntimeHintsReading && !state.memoryRuntimeHintsUpdating && runtimeHintsValid(cache.runtimeHints); }
    function runtimeHintsDirtyPayload() { const draft = state.memoryRuntimeHintsDraft, p = {}; for (const [f, flag] of RUNTIME_HINTS_FIELDS) if (draft?.[flag]) p[f] = String(draft[f] ?? ""); return p; }
    function runtimeHintsInvalidResponse() { return new Error(tr("本机设置返回的数据结构无效", "Local settings returned an invalid response")); }
    function syncMemoryRuntimeHintsDraft(data, clearDirty = []) {
      const usable = runtimeHintsValid(data) && !runtimeHintsUntrusted(data);
      const next = { planUpdateHint: "", acp48kFallbackHint: "", dirtyPlanUpdate: false, dirtyAcp48k: false, ...(state.memoryRuntimeHintsDraft || {}) };
      for (const [f, flag] of RUNTIME_HINTS_FIELDS) {
        if (clearDirty.includes(f) || (usable && next[flag] && String(next[f] ?? "") === data[f])) next[flag] = false;
        if (!next[flag]) next[f] = usable ? data[f] : "";
      }
      state.memoryRuntimeHintsDraft = next;
    }
    async function refreshMemoryRuntimeHints(force = false) {
      if (isDisposed()) return cache.runtimeHints;
      if (cache.runtimeHints && !force && !errors.runtimeHintsLoad) return cache.runtimeHints;
      if (memoryRuntimeHintsLoading && !force) return memoryRuntimeHintsLoading;
      const version = ++memoryRuntimeHintsVersion; state.memoryRuntimeHintsReading = true; delete errors.runtimeHintsLoad; renderMemoryRuntimeHints();
      const task = (async () => {
        try {
          const data = await request("memory:runtimeHints:get", {});
          if (isDisposed() || version !== memoryRuntimeHintsVersion) return cache.runtimeHints;
          if (!runtimeHintsValid(data)) throw runtimeHintsInvalidResponse();
          cache.runtimeHints = data; syncMemoryRuntimeHintsDraft(data);
        } catch (error) { if (!isDisposed() && version === memoryRuntimeHintsVersion) errors.runtimeHintsLoad = error; }
        finally { if (!isDisposed() && version === memoryRuntimeHintsVersion) { state.memoryRuntimeHintsReading = false; if (state.tab === "memory" || state.hubSettingsOpen) renderMemoryRuntimeHints(); } }
        return cache.runtimeHints;
      })();
      memoryRuntimeHintsLoading = task;
      try { return await task; } finally { if (memoryRuntimeHintsLoading === task) memoryRuntimeHintsLoading = null; }
    }
    function renderMemoryRuntimeHints() {
      const node = findNode("#t3-hub-memory-runtime-hints"); if (!node) return;
      const saved = cache.runtimeHints, valid = runtimeHintsValid(saved), untrusted = runtimeHintsUntrusted(saved);
      if (valid && !state.memoryRuntimeHintsDraft) syncMemoryRuntimeHintsDraft(saved);
      const draft = state.memoryRuntimeHintsDraft, reading = Boolean(state.memoryRuntimeHintsReading), loadError = errors.runtimeHintsLoad;
      const editable = runtimeHintsEditable(), editingDisabled = !editable, saveDisabled = !editable || !Object.keys(runtimeHintsDirtyPayload()).length, resetDisabled = !runtimeHintsResettable();
      const enabled = valid && !untrusted && saved.enabled === true;
      const planUpdateHint = draft ? String(draft.planUpdateHint ?? "") : "", acp48kFallbackHint = draft ? String(draft.acp48kFallbackHint ?? "") : "";
      const maxLength = Number.isInteger(saved?.maxLength) && saved.maxLength > 0 ? saved.maxLength : RUNTIME_HINTS_MAX_CHARS;
      const statusLabel = reading ? tr("正在读取…", "Loading…") : loadError ? tr("读取失败", "Load failed") : untrusted ? tr("配置异常 · 已暂停下发", "Invalid config · delivery paused") : errors.runtimeHintsSave ? tr("无法保存本机设置", "Save failed") : !valid ? tr("正在读取…", "Loading…") : enabled ? tr("已启用", "Enabled") : tr("已关闭", "Disabled");
      const statusAttr = reading || loadError ? "unknown" : untrusted ? "pending" : errors.runtimeHintsSave || !valid ? "unknown" : enabled ? "configured" : "missing";
      const feedbackHtml = !reading && loadError ? `<p class="hub-hint" role="alert">${esc(tr("无法读取本机设置（为避免旧缓存或空草稿覆盖原配置，已禁止编辑、切换、保存与恢复默认；请点击重试）：", "Could not read local settings (editing, toggling, saving, and resetting are disabled to avoid overwriting existing config with stale or empty values; please retry): "))}${esc(errorText(loadError))} ${button("memory-runtime-hints-refresh", tr("重试", "Retry"), { small: true, icon: "refresh", disabled: state.memoryRuntimeHintsUpdating })}</p>` : untrusted ? `<p class="hub-hint" role="alert">${esc(tr(`检测到运行提示配置损坏或权限不安全（${saved?.warning || "invalid_config"}），已按 fail-closed 暂停下发；请点击「恢复默认」重写干净的 0600 配置。`, `Runtime hints config is corrupted or has unsafe permissions (${saved?.warning || "invalid_config"}). Delivery is paused (fail-closed); click Reset to defaults to rewrite a clean 0600 file.`))}</p>` : errors.runtimeHintsSave ? `<p class="hub-hint" role="alert">${esc(tr("无法保存本机设置：", "Could not save local settings: "))}${esc(errorText(errors.runtimeHintsSave))}</p>` : state.memoryRuntimeHintsNotice ? `<p class="hub-hint" role="status">${esc(state.memoryRuntimeHintsNotice)}</p>` : "";
      node.innerHTML = `<section class="hub-card hub-memory-runtime-hints"><div class="hub-row"><label class="hub-memory-access-switch"><input type="checkbox" name="memoryRuntimeHintsEnabled" aria-label="${esc(tr("T3 Code 专属运行提示（仅限 T3 Code 本机生效 · 不改动 AGENTS.md）", "T3 Code-only runtime hints (local T3 Code only · never edits AGENTS.md)"))}" aria-checked="${editable ? String(enabled) : "mixed"}" ${enabled ? "checked" : ""} ${editingDisabled ? "disabled" : ""}><span>${esc(tr("T3 Code 专属运行提示（仅限 T3 Code 本机生效 · 不改动 AGENTS.md）", "T3 Code-only runtime hints (local T3 Code only · never edits AGENTS.md)"))}</span></label><span class="hub-grow"></span><span class="hub-memory-access-state" data-status="${esc(statusAttr)}">${esc(statusLabel)}</span></div><p class="hub-card-description">${esc(tr("仅在 T3 Code 宿主环境下通过记忆 MCP 的 initialize.instructions 与 memory_status 注入；不会修改 AGENTS.md、AGY 原生配置或项目记忆库，也不对独立 Codex/AGY/Muse 或 Connect 远端生效。", "Injected only in T3 Code host sessions via Memory MCP initialize.instructions and memory_status. Never alters AGENTS.md, AGY native config, or project memory databases, and does not apply outside T3 Code or on Connect remote sessions."))}</p><label class="hub-field"><span class="hub-memory-runtime-hints-meta"><span>${esc(tr("AGY 顶栏 plan_update 打卡提示", "AGY top-bar plan_update hint"))}</span><span id="t3-hub-runtime-hints-plan-count" class="hub-memory-runtime-hints-count">${esc(`${planUpdateHint.length}/${maxLength}`)}</span></span><textarea class="hub-input hub-memory-runtime-hints-input" name="memoryRuntimeHintsPlanUpdate" maxlength="${esc(maxLength)}" spellcheck="false" ${editingDisabled ? "disabled" : ""}>${esc(planUpdateHint)}</textarea></label><label class="hub-field"><span class="hub-memory-runtime-hints-meta"><span>${esc(tr("AGY 48KiB 截断 5 个 t3-code 工具直连兜底提示", "AGY 48KiB truncated 5 t3-code tools direct fallback hint"))}</span><span id="t3-hub-runtime-hints-acp-count" class="hub-memory-runtime-hints-count">${esc(`${acp48kFallbackHint.length}/${maxLength}`)}</span></span><textarea class="hub-input hub-memory-runtime-hints-input" name="memoryRuntimeHintsAcp48k" maxlength="${esc(maxLength)}" spellcheck="false" ${editingDisabled ? "disabled" : ""}>${esc(acp48kFallbackHint)}</textarea></label><div class="hub-row hub-memory-access-actions">${button("memory-runtime-hints-save", tr("保存", "Save"), { primary: true, small: true, icon: "check", disabled: saveDisabled })}${button("memory-runtime-hints-reset", tr("恢复默认", "Reset to defaults"), { small: true, icon: "refresh", disabled: resetDisabled })}</div>${feedbackHtml}</section>`;
    }
    async function commitRuntimeHints(payload, clearDirty, notice, toastMsg, clearLoadError = false) {
      memoryRuntimeHintsVersion++; state.memoryRuntimeHintsReading = false; state.memoryRuntimeHintsUpdating = true; state.memoryRuntimeHintsNotice = ""; delete errors.runtimeHintsSave;
      renderMemoryRuntimeHints();
      try {
        const data = await request("memory:runtimeHints:set", payload);
        if (isDisposed()) return;
        if (!runtimeHintsValid(data)) throw runtimeHintsInvalidResponse();
        memoryRuntimeHintsVersion++; state.memoryRuntimeHintsReading = false; cache.runtimeHints = data;
        if (clearLoadError) delete errors.runtimeHintsLoad;
        syncMemoryRuntimeHintsDraft(data, clearDirty);
        state.memoryRuntimeHintsNotice = notice; toast(toastMsg);
      } catch (error) { if (!isDisposed()) { errors.runtimeHintsSave = error; toast(errorText(error), true); } }
      finally { state.memoryRuntimeHintsUpdating = false; if (!isDisposed()) renderMemoryRuntimeHints(); }
    }
    async function toggleMemoryRuntimeHintsEnabled(nextEnabled) {
      if (typeof nextEnabled !== "boolean" || !runtimeHintsEditable()) { if (!isDisposed()) renderMemoryRuntimeHints(); return; }
      return commitRuntimeHints({ enabled: nextEnabled }, [], nextEnabled ? tr("已启用 T3 Code 专属运行提示（新会话或重连 MCP 后生效）", "Enabled T3 Code runtime hints (applies on new session or MCP reconnect)") : tr("已关闭 T3 Code 专属运行提示（已保留提示文本，新会话或重连 MCP 后停止下发）", "Disabled T3 Code runtime hints (hint text preserved; delivery stops on new session or MCP reconnect)"), nextEnabled ? tr("T3 Code 运行提示已启用", "T3 Code runtime hints enabled") : tr("T3 Code 运行提示已关闭", "T3 Code runtime hints disabled"));
    }
    async function saveMemoryRuntimeHints() {
      if (!runtimeHintsEditable()) return;
      const payload = runtimeHintsDirtyPayload(), fields = Object.keys(payload);
      if (!fields.length) return;
      if (fields.some((f) => payload[f].length > RUNTIME_HINTS_MAX_CHARS)) {
        const msg = tr(`单条运行提示不能超过 ${RUNTIME_HINTS_MAX_CHARS} 字符`, `Each runtime hint must be at most ${RUNTIME_HINTS_MAX_CHARS} characters`);
        state.memoryRuntimeHintsNotice = msg; renderMemoryRuntimeHints(); toast(msg, true); return;
      }
      return commitRuntimeHints(payload, fields, tr("已保存（仅对 T3 Code 本机生效；新会话或重连 MCP 后读取）", "Saved (T3 Code local only; applies on new session or MCP reconnect)"), tr("T3 Code 运行提示已保存", "T3 Code runtime hints saved"));
    }
    async function resetMemoryRuntimeHints() {
      if (!runtimeHintsResettable()) return;
      return commitRuntimeHints({ reset: true }, RUNTIME_HINTS_FIELDS.map(([f]) => f), tr("已恢复默认提示", "Reset to default hints"), tr("已恢复 T3 Code 默认运行提示", "T3 Code runtime hints reset to defaults"), true);
    }

    // --- Connections, Runtime & Vector Engine ---
    function renderMemoryConnections() {
      const node = findNode("#t3-hub-memory-connections"); if (!node) return;
      const agents = Array.isArray(cache.connections?.agents) ? cache.connections.agents : [];
      const byId = new Map(agents.map((a) => [String(a.id || "").toLowerCase(), a]));
      const domains = [["mcp", "MCP"], ["skill", tr("技能", "Skills")], ["hook", "Hook"]];
      const errorHint = errors.connections ? `<div class="hub-connection-error" role="status">${esc(tr("暂时无法读取接入状态。", "Connection status is temporarily unavailable."))} ${button("refresh-memory-connections", tr("重试", "Retry"), { small: true, icon: "refresh" })}</div>` : "";
      node.innerHTML = `${errorHint}<div class="hub-connection-grid" aria-label="${esc(tr("Agent 记忆接入状态", "Agent memory connection status"))}">${memoryConnectionAgents.map(({ id, label }) => {
        const agent = byId.get(id) || {};
        const cells = domains.map(([key, title]) => { const r = agent[key] || { status: "unknown", summary: tr("尚无配置证据", "No configuration evidence") }; return `<div class="hub-connection-cell"><span>${esc(title)}</span><strong data-status="${["configured", "missing", "unsupported", "unknown"].includes(r.status) ? r.status : "unknown"}">${esc(connectionStatusLabel(r.status))}</strong><small>${esc(r.summary || "")}</small></div>`; }).join("");
        const rt = agent.runtime || { status: "unverified", summary: tr("当前会话未验证", "Current session not verified") };
        return `<article class="hub-connection-agent"><h3>${esc(agent.label || label)}</h3><div class="hub-connection-fields">${cells}<div class="hub-connection-cell"><span>${esc(tr("当前会话", "Runtime"))}</span><strong data-status="unknown">${esc(rt.status === "verified" ? tr("已验证", "Verified") : tr("未验证", "Unverified"))}</strong><small>${esc(rt.summary || tr("当前会话未验证", "Current session not verified"))}</small></div></div></article>`;
      }).join("")}</div><p class="hub-hint hub-connection-note">${esc(tr("这些状态来自本机配置检查，不代表当前对话已加载。Hook 属于可选能力，不是记忆读写的前提。", "These statuses come from local configuration checks and do not prove the current chat loaded them. Hooks are optional and are not required for memory access."))} ${button("refresh-memory-connections", tr("刷新状态", "Refresh status"), { small: true, icon: "refresh" })}</p>`;
    }
    function memoryMcpConfigText() { return JSON.stringify({ mcpServers: { t3_hub: { command: "/bin/sh", args: ["-c", 'exec "$HOME/.t3/bin/t3-mcp-router" --memory-only'] } } }, null, 2); }
    async function runMemoryVectorTest() {
      if (isDisposed() || state.memoryVectorTestRunning) return;
      state.memoryVectorTestRunning = true; state.memoryVectorTest = { status: "running" }; renderMemoryRuntime();
      try {
        const res = await request("embed:test", {});
        if (isDisposed()) return;
        if (res?.ok !== true) throw new Error(res?.message || res?.error || tr("向量模型测试失败", "Vector model test failed"));
        state.memoryVectorTest = { status: "success", modelId: res.modelId, dimensions: res.dimensions, latencyMs: res.latencyMs };
      } catch (error) { if (!isDisposed()) state.memoryVectorTest = { status: "error", message: errorText(error) }; }
      finally { state.memoryVectorTestRunning = false; if (!isDisposed() && (state.tab === "memory" || state.hubSettingsOpen)) renderMemoryRuntime(); }
    }
    function renderMemoryRuntime() {
      const node = findNode("#t3-hub-memory-runtime"); if (!node) return;
      const data = cache.embed, port = Number(data?.port), address = Number.isInteger(port) && port > 0 && port < 65536 ? `http://127.0.0.1:${port}` : "";
      const configuredModel = typeof data?.configuredModelId === "string" && data.configuredModelId.trim() ? data.configuredModelId.trim() : "";
      const activeModel = typeof data?.activeModelId === "string" && data.activeModelId.trim() ? data.activeModelId.trim() : "";
      const running = data?.running === true, mode = String(data?.mode || "").toLowerCase();
      const modelStatus = !data ? tr("无法确认", "Unknown") : running ? tr("运行中", "Running") : /^(fts5|keyword|none)$/.test(mode) ? tr("关键词模式", "Keyword mode") : data.running === false ? tr("未运行", "Not running") : tr("无法确认", "Unknown");
      const access = cache.agentAccess || {}, summary = access.setupSummary || {}, providers = Array.isArray(summary.providers) ? summary.providers : [];
      const cnt = (k) => Number.isFinite(Number(summary[k])) ? Math.max(0, Math.trunc(Number(summary[k]))) : 0;
      const configuredCount = cnt("configured"), conflictCount = cnt("conflict"), pendingCount = cnt("pending") + cnt("unknown") + cnt("missing") + cnt("unsupported");
      const setupKnown = !errors.agentAccess && Object.keys(summary).length > 0;
      const mcpLabel = !setupKnown ? tr("无法确认", "Unknown") : conflictCount || pendingCount ? tr(`配置 ${configuredCount} · 待处理 ${conflictCount + pendingCount}`, `Configured ${configuredCount} · ${conflictCount + pendingCount} pending`) : configuredCount ? tr(`已配置 ${configuredCount} 个 Agent`, `${configuredCount} agents configured`) : tr("尚无配置项", "No configured providers");
      const providerSummary = [tr(`已配置 ${configuredCount}，冲突 ${conflictCount}，待处理 ${pendingCount}`, `Configured ${configuredCount}, conflicts ${conflictCount}, pending ${pendingCount}`), providers.map((p) => `${p.displayName || p.instanceId || tr("Agent", "Agent")} · ${connectionStatusLabel(p.status || "unknown")}`).join("；")].filter(Boolean).join("；");
      const rtState = String(summary.runtime || "").toLowerCase();
      const rtLabel = rtState === "verified" ? tr("已验证", "Verified") : rtState === "pending" ? tr("待处理", "Pending") : tr("未验证", "Unverified");
      const rtDetail = rtState === "verified" ? tr("本机 Agent 会话已验证", "Local Agent session verified") : tr("当前会话是否已加载尚未验证", "Current session loading has not been verified");
      const accessLabel = cache.agentAccess?.enabled === true ? tr("已开启", "Enabled") : cache.agentAccess?.enabled === false ? tr("已关闭", "Disabled") : tr("无法确认", "Unknown");
      const configuredText = configuredModel || (/^(fts5|keyword|none)$/.test(mode) ? tr("不适用（关键词模式）", "Not applicable (keyword mode)") : tr("尚未配置", "Not configured"));
      const errorHtml = errors.embed ? `<p class="hub-hint" role="status">${esc(tr("暂时无法读取本机向量服务状态。", "Could not read local vector service status."))} ${button("refresh-memory-runtime", tr("重试", "Retry"), { small: true, icon: "refresh" })}</p>` : "";
      const copyArea = state.memoryMcpConfigVisible ? `<textarea class="hub-input hub-memory-mcp-config" readonly spellcheck="false" aria-label="${esc(tr("MCP 配置 JSON", "MCP config JSON"))}">${esc(memoryMcpConfigText())}</textarea>` : "";
      const vt = state.memoryVectorTest;
      const testOut = !vt ? "" : vt.status === "running" ? `<p class="hub-hint" role="status">${esc(tr("正在测试向量模型…", "Testing the vector model…"))}</p>` : vt.status === "success" ? `<p class="hub-hint" role="status" data-status="success">${esc(tr("测试成功", "Test passed"))} · ${esc(vt.modelId || tr("模型未知", "Model unknown"))} · ${esc(vt.dimensions ?? tr("维度未知", "dimensions unknown"))} ${esc(tr("维度", "dimensions"))} · ${esc(vt.latencyMs ?? tr("耗时未知", "latency unknown"))} ms</p>` : `<p class="hub-hint" role="alert" data-status="error">${esc(tr("测试失败", "Test failed"))} · ${esc(vt.message || tr("无法确认原因", "Reason unavailable"))}</p>`;
      const vectorTestMarkup = `<div class="hub-memory-vector-test">${button("test-memory-vector", state.memoryVectorTestRunning ? tr("测试中…", "Testing…") : tr("测试向量模型", "Test vector model"), { small: true, icon: "check", disabled: state.memoryVectorTestRunning })}${testOut}<p class="hub-hint">${esc(tr("本机独立 MLX 服务，无需打开 oMLX；是否可用以测试结果为准。", "The local MLX service runs independently; oMLX does not need to be open. Use the test result to confirm availability."))}</p></div>`;
      node.innerHTML = `<section class="hub-card hub-memory-runtime"><div class="hub-section-heading"><span>${esc(tr("本机记忆服务", "Local memory services"))}</span><span class="hub-badge">${esc(tr("仅本机", "Local only"))}</span></div><div class="hub-memory-runtime-grid"><div class="hub-memory-runtime-cell"><span>${esc(tr("向量状态", "Vector status"))}</span><strong>${esc(modelStatus)}</strong></div><div class="hub-memory-runtime-cell"><span>${esc(tr("运行中的向量模型", "Active vector model"))}</span><strong>${esc(running ? activeModel || tr("无法确认", "Unknown") : tr("未运行", "Not running"))}</strong></div><div class="hub-memory-runtime-cell"><span>${esc(tr("已配置模型", "Configured model"))}</span><strong>${esc(configuredText)}</strong></div><div class="hub-memory-runtime-cell"><span>${esc(tr("本机服务地址", "Local service address"))}</span><strong>${esc(address || tr("无法确认", "Unknown"))}</strong></div><div class="hub-memory-runtime-cell"><span>${esc(tr("Agent 记忆开关", "Agent memory access"))}</span><strong>${esc(accessLabel)}</strong></div><div class="hub-memory-runtime-cell"><span>${esc(tr("Hub MCP 配置（Agent 汇总）", "Hub MCP config (agent summary)"))}</span><strong data-status="${setupKnown ? conflictCount || pendingCount ? "pending" : configuredCount ? "configured" : "unknown" : "unknown"}">${esc(mcpLabel)}</strong><small>${esc(redact(providerSummary || tr("本机配置状态未确认", "Local config status is unknown")))}</small></div><div class="hub-memory-runtime-cell"><span>${esc(tr("当前会话运行时", "Current session runtime"))}</span><strong>${esc(rtLabel)}</strong><small>${esc(rtDetail)}</small></div></div><div class="hub-memory-mcp"><div><strong>${esc(tr("连接方式：本机 stdio（由宿主启动）", "Connection: local stdio (started by the host)"))}</strong><code>${esc(tr("自动使用当前用户的 T3 路径", "Uses the current user's T3 path"))}</code></div>${button("copy-memory-mcp-config", tr("复制 MCP 配置", "Copy MCP config"), { small: true, icon: "terminal" })}</div><p class="hub-hint">${esc(tr("MCP 由宿主通过本机 stdio 启动，配置会自动使用当前宿主的 HOME 定位 T3 路由器；无需替换路径。它不是 HTTP 地址，也不包含真实 HOME 或令牌。", "The host starts the MCP over local stdio. The config uses the current host's HOME to locate the T3 router automatically, so no path replacement is needed. It is not an HTTP endpoint and contains no real HOME path or token."))}</p>${copyArea}${errorHtml}${vectorTestMarkup}</section>`;
    }
    async function copyMemoryMcpConfig() {
      try { await copyText(memoryMcpConfigText()); state.memoryMcpConfigVisible = false; renderMemoryRuntime(); toast(tr("MCP 配置已复制", "MCP config copied")); }
      catch { state.memoryMcpConfigVisible = true; renderMemoryRuntime(); toast(tr("无法自动复制；已显示配置供手动复制", "Clipboard unavailable; the config is shown for manual copy"), true); }
    }

    function curatedModels() {
      const models = items(cache.embed, ["models", "presets", "availableModels"]);
      const defaults = [
        { id: "mlx-community/Qwen3-Embedding-4B-4bit-DWQ", name: "Qwen3 Embedding 4B · 4-bit DWQ (40亿参数旗舰)", sizeMb: 2080, estRamMb: 2150, ceilingMb: 2932, dim: 2560, idealRamTier: "flagship", description: "多语言高精度检索 · 96GB 旗舰首选" },
        { id: "Qwen/Qwen3-Embedding-0.6B", name: "Qwen3 Embedding 0.6B · BF16 (原生满血无损)", sizeMb: 1150, estRamMb: 1200, ceilingMb: 1716, dim: 1024, idealRamTier: "flagship" },
        { id: "mlx-community/bge-m3-mlx-fp16", name: "BGE-M3 · FP16 (原生满血无损)", sizeMb: 1100, estRamMb: 1160, ceilingMb: 1665, dim: 1024, idealRamTier: "workstation" },
        { id: "mlx-community/Qwen3-Embedding-0.6B-8bit", name: "Qwen3 Embedding 0.6B · 8-bit", sizeMb: 604, estRamMb: 680, ceilingMb: 1050, dim: 1024, idealRamTier: "workstation" },
        { id: "mlx-community/Qwen3-Embedding-0.6B-4bit-DWQ", name: "Qwen3 Embedding 0.6B · 4-bit DWQ", sizeMb: 320, estRamMb: 380, ceilingMb: 666, dim: 1024, idealRamTier: "standard" },
        { id: "mlx-community/bge-m3-mlx-8bit", name: "BGE-M3 · 8-bit", sizeMb: 576, estRamMb: 650, ceilingMb: 1012, dim: 1024, idealRamTier: "workstation" },
        { id: "mlx-community/bge-m3-mlx-4bit", name: "BGE-M3 · 4-bit", sizeMb: 305, estRamMb: 360, ceilingMb: 641, dim: 1024, idealRamTier: "standard" },
        { id: "mlx-community/embeddinggemma-300m-8bit", name: "EmbeddingGemma 300M · 8-bit", sizeMb: 312, estRamMb: 370, ceilingMb: 654, dim: 768, idealRamTier: "standard" },
        { id: "mlx-community/embeddinggemma-300m-4bit", name: "EmbeddingGemma 300M · 4-bit", sizeMb: 165, estRamMb: 220, ceilingMb: 462, dim: 768, idealRamTier: "compact" },
        { id: "mlx-community/snowflake-arctic-embed-l-v2.0-8bit", name: "Arctic Embed L v2 · 8-bit", sizeMb: 576, estRamMb: 650, ceilingMb: 1012, dim: 1024, idealRamTier: "workstation" },
        { id: "mlx-community/LFM2.5-Embedding-350M-4bit", name: "LFM2.5 Embedding 350M · 4-bit", sizeMb: 190, estRamMb: 250, ceilingMb: 500, dim: 1024, idealRamTier: "compact" },
        { id: "mlx-community/nomicai-modernbert-embed-base-bf16", name: "Nomic ModernBERT · BF16", sizeMb: 284, estRamMb: 340, ceilingMb: 615, dim: 768, idealRamTier: "standard" },
        { id: "mlx-community/embeddinggemma-2-8bit", name: "EmbeddingGemma 2 · 8-bit (Google 2026最新)", sizeMb: 1177, estRamMb: 1220, ceilingMb: 1742, dim: 768, idealRamTier: "workstation" },
      ];
      return (models.length ? models : defaults).map((m) => typeof m === "string" ? { id: m, name: m.split("/").pop() } : { ...m, id: m.id || m.modelId, name: m.name || m.label || (m.id || m.modelId || "").split("/").pop() }).filter((m) => m.id && !/^(keyword|fts5-zero-ram)$/.test(m.id) && !/keyword|fts/.test(m.mode || ""));
    }
    function engineMode() { return cache.embed?.mode || cache.embed?.engine?.mode || (cache.embed?.enabled === false ? "keyword" : "local"); }
    function engineModel() { return cache.embed?.activeModelId || cache.embed?.modelId || cache.embed?.currentModel?.id || cache.embed?.model?.id || cache.embed?.engine?.modelId || (typeof cache.embed?.model === "string" ? cache.embed.model : ""); }
    function renderEngine() {
      const node = findNode("#t3-hub-engine"); if (!node) return;
      if (!cache.embed) { node.innerHTML = errors.embed ? inlineError(errors.embed, "refresh-embed") : loading(); return; }
      const data = cache.embed, keyword = /keyword|fts|none/.test(engineMode()), modelId = engineModel(), known = curatedModels();
      if (!state.modelChoice) state.modelChoice = keyword ? "keyword" : modelId || known[0]?.id || "keyword";
      if (!known.some((m) => m.id === state.modelChoice) && !["keyword", "custom"].includes(state.modelChoice)) { state.customModel = state.modelChoice; state.modelChoice = "custom"; }
      const vs = data.vectorStats || null, mv = (k) => data[k] ?? vs?.[k] ?? data.engine?.[k] ?? data.health?.[k];
      const mb = mv("activeMb") ?? data.rssMb ?? data.memoryMB ?? data.ramMB ?? data.engine?.memoryMB ?? (data.memoryBytes ? Math.round(data.memoryBytes / 1048576) : null);
      const runPreset = known.find((m) => m.id === modelId), ceiling = keyword ? 0 : mv("ceilingMb") ?? (runPreset?.ceilingMb || (runPreset?.estRamMb != null ? Math.round(runPreset.estRamMb * 1.28 + 180) : null));
      const fmtMb = (v) => v != null && Number.isFinite(Number(v)) ? Math.max(0, Math.round(Number(v))).toLocaleString(state.lang === "en" ? "en-US" : "zh-CN") : "—";
      const memLabel = tr(`显存 ${fmtMb(keyword ? 0 : mb)} MB / 上限 ${fmtMb(ceiling)} MB`, `VRAM ${fmtMb(keyword ? 0 : mb)} MB / cap ${fmtMb(ceiling)} MB`);
      const memDetails = [mv("baseActiveMb") != null ? tr(`基础 ${fmtMb(mv("baseActiveMb"))} MB`, `Base ${fmtMb(mv("baseActiveMb"))} MB`) : "", mv("cacheMb") != null ? tr(`缓存 ${fmtMb(mv("cacheMb"))} MB`, `Cache ${fmtMb(mv("cacheMb"))} MB`) : ""].filter(Boolean).join(" · ");
      const active = data.downloadJob?.active === true, ready = data.ready ?? data.running ?? data.engine?.ready ?? null;
      const status = keyword ? tr("纯关键词零内存模式 · 0 MB", "Keyword-only · 0 MB") : ready === true ? tr("本地向量运行中", "Local vectors running") : active ? tr("正在准备本地向量模型", "Preparing local vector model") : tr("本地向量引擎 · 待就绪", "Local vector engine · Not ready");
      const selected = known.find((m) => m.id === state.modelChoice), switchOnly = state.modelChoice === "keyword" || selected?.downloaded || selected?.installed || selected?.cached;
      const hw = data.hardware || null, syncText = vs && (vs.totalMemories > 0 || vs.syncedVectors > 0) ? (vs.reindexing ? `正在重算向量索引 ${vs.syncedVectors}/${vs.totalMemories}…` : `向量索引 ${vs.syncedVectors}/${vs.totalMemories} 已同步`) : "";
      const hwBanner = hw ? `<div class="hub-hint" id="t3-hub-engine-hardware" style="margin-bottom:12px">${icon("display", 13)}<span>${esc(hw.recommendReason || [hw.chipModel, hw.totalRamGb != null ? `${hw.totalRamGb} GB 内存` : ""].filter(Boolean).join(" · "))}</span></div>` : "";
      const tierLbl = (m) => ({ compact: "省内存档", standard: "标准档", workstation: "工作站档", flagship: "旗舰档", any: "任意档" }[m?.idealRamTier] || m?.idealRamTier || "");
      const detailText = state.modelChoice === "keyword" ? tr("0 MB 常驻 · SQLite FTS5 内置检索", "0 MB resident · SQLite FTS5 内置检索") : selected ? `${selected.desc || selected.description || ""}${selected.estRamMb != null ? ` · 常驻约 ${selected.estRamMb} MB` : ""}${tierLbl(selected) ? ` · ${tierLbl(selected)}` : ""}${selected.dim ? ` · ${selected.dim}d` : ""}` : "";
      node.innerHTML = `<div class="hub-card hub-engine">${hwBanner}<div class="hub-row"><span class="hub-engine-label">VECTOR ENGINE</span><span class="hub-grow"></span><span class="hub-badge">${icon("bolt", 10)}${esc(tr("轻量记忆", "Lightweight"))}</span></div><div id="t3-hub-engine-status" class="hub-engine-status">${icon(keyword ? "bolt" : "memory", 13)}<span>${esc(syncText ? `${status} · ${syncText}` : status)}</span></div><div class="hub-engine-memory"><div class="hub-engine-memory-values"><span>${esc(memLabel)}</span><small>${esc(tr("（随模型封顶）", "(model-dependent cap)"))}${memDetails ? ` · ${esc(memDetails)}` : ""}</small></div>${button("trim-embed", state.embedTrimming ? tr("释放中…", "Releasing…") : tr("释放缓存", "Release cache"), { small: true, disabled: keyword || ready !== true || active || state.embedTrimming })}</div><div class="hub-engine-model">${esc(keyword ? tr("不加载模型，全文检索依然可用。", "No model loaded. Full-text search stays available.") : modelId || tr("选择一个适合你的本地模型", "Choose your local model"))}</div><div class="hub-engine-controls"><select class="hub-select" name="embed-model" aria-label="${esc(tr("向量模型", "Embedding model"))}" ${active ? "disabled" : ""}>${known.map((m) => { const b = /Qwen3-Embedding-4B-4bit-DWQ$/.test(m.id) && Number(hw?.totalRamGb) >= 96 ? tr("★ 96GB 旗舰首选", "★ 96GB flagship choice") : m.recommendBadge || (m.recommended ? tr("★ 本机首选", "★ Recommended") : ""); const l = `${b ? b + " " : ""}${m.name}${m.sizeMb != null && m.dim ? ` (~${m.sizeMb} MB · ${m.dim}d)` : ""}${m.downloaded || m.installed || m.cached ? ` [${esc(tr("已下载", "Downloaded"))}]` : ""}`; return `<option value="${esc(m.id)}" ${state.modelChoice === m.id ? "selected" : ""}>${esc(l)}</option>`; }).join("")}<option value="keyword" ${state.modelChoice === "keyword" ? "selected" : ""}>${esc(tr("纯关键词零内存模式 0MB", "Keyword-only · 0 MB"))}</option><option value="custom" ${state.modelChoice === "custom" ? "selected" : ""}>${esc(tr("自定义模型…", "Custom model…"))}</option></select>${button("switch-embed", active ? tr("下载中", "Loading") : switchOnly ? tr("切换", "Switch") : tr("下载并启用", "Download & use"), { primary: true, icon: active ? undefined : switchOnly ? "bolt" : "download", disabled: active })}</div>${detailText ? `<div class="hub-hint" id="t3-hub-engine-detail" style="margin-top:8px">${esc(detailText)}</div>` : ""}${state.modelChoice === "custom" ? `<input class="hub-input" style="margin-top:8px" name="customModel" value="${esc(state.customModel)}" placeholder="HuggingFace ID / ${esc(tr("本地路径", "local path"))}" aria-label="${esc(tr("自定义模型地址", "Custom model ID or path"))}" spellcheck="false">` : ""}<label class="hub-checkbox"><input type="checkbox" name="useMirror" ${state.useMirror ? "checked" : ""} ${active ? "disabled" : ""}>${esc(tr("国内镜像加速 (hf-mirror)", "Use hf-mirror download accelerator"))}</label><div id="t3-hub-download-progress"></div>${data.downloadJob?.error ? `<div class="hub-hint" style="color:var(--hud-red);margin-top:9px">${esc(errorText(data.downloadJob.error))}</div>` : ""}</div>`;
      renderDownloadProgress();
    }
    function renderDownloadProgress() {
      const node = findNode("#t3-hub-download-progress"); if (!node) return;
      const job = cache.embed?.downloadJob; if (!job?.active) { node.innerHTML = ""; return; }
      const raw = job.percent ?? job.progress, pct = raw == null ? null : Math.max(0, Math.min(100, Number(raw) * (job.percent == null && Number(raw) <= 1 ? 100 : 1)));
      const dl = job.downloadedMB ?? job.downloadedMb ?? job.receivedMB ?? ((job.downloadedBytes ?? job.bytesDownloaded) != null ? Math.round((job.downloadedBytes ?? job.bytesDownloaded) / 1048576) : null);
      const tot = job.totalMB ?? (job.totalBytes != null ? Math.round(job.totalBytes / 1048576) : null);
      node.innerHTML = `<div class="hub-progress-label"><span>${esc(tr("下载中", "Downloading"))}${pct == null ? "…" : ` ${Math.round(pct)}%`}${dl == null ? "" : ` · ${Math.round(dl)} MB`}</span><span>${tot == null ? "" : `${Math.round(tot)} MB`}</span></div><div class="hub-progress-track ${pct == null ? "indeterminate" : ""}" role="progressbar" aria-label="${esc(tr("模型下载进度", "Model download progress"))}" aria-valuemin="0" aria-valuemax="100" ${pct == null ? "" : `aria-valuenow="${Math.round(pct)}"`}><div class="hub-progress-fill" style="width:${pct == null ? 40 : pct}%"></div></div>`;
    }
    async function trimEmbedCache(element) {
      if (state.embedTrimming) return;
      state.embedTrimming = true;
      try {
        await busy("trim-embed", element, async () => {
          await request("embed:trim", {});
          if (isDisposed()) return;
          await refreshEmbed(false, true);
          if (!isDisposed() && errors.embed) throw new Error(tr("缓存已释放，但读数刷新失败，请刷新状态重试", "Cache released, but readings could not refresh. Refresh the status to retry."));
          if (!isDisposed()) toast(tr("向量缓存已释放，读数已刷新", "Vector cache released; readings refreshed"));
        });
      } finally { state.embedTrimming = false; if (!isDisposed() && (state.tab === "memory" || state.hubSettingsOpen)) renderEngine(); }
    }
    async function refreshEmbed(render = true, force = false, projectRoot = memoryProjectReady() ? state.projectRoot : null) {
      const scopedRoot = memoryProjectReady() && projectRoot === state.projectRoot ? projectRoot : null, projectKey = scopedRoot || "";
      if (cache.embed && embedProjectKey === projectKey && !force && !cache.embed.downloadJob?.active && !cache.embed.vectorStats?.reindexing) return;
      const version = ++embedVersion, ctxVer = getContextVersion(), identity = contextIdentityToken();
      try {
        const res = await request("embed:status", scopedRoot ? { projectRoot: scopedRoot } : {});
        if (isDisposed() || version !== embedVersion || ctxVer !== getContextVersion() || identity !== contextIdentityToken() || (scopedRoot && (state.projectRoot !== scopedRoot || !memoryProjectReady()))) return;
        const data = { ...res }; if (!scopedRoot) { delete data.vectorStats; delete data.vectorStatsError; }
        embedProjectKey = projectKey;
        const hadEmbed = Boolean(cache.embed), wasActive = cache.embed?.downloadJob?.active, prevVs = cache.embed?.vectorStats;
        const memSig = (d, vs) => [d?.activeMb, d?.ceilingMb, d?.cacheMb, d?.rssMb, vs?.activeMb, vs?.ceilingMb, vs?.cacheMb].join("/");
        const prevMem = memSig(cache.embed, prevVs), nextMem = memSig(data, data.vectorStats);
        const prevSig = prevVs ? `${prevVs.syncedVectors}/${prevVs.totalMemories}:${prevVs.reindexing}` : cache.embed?.vectorStatsError || "";
        const nextSig = data.vectorStats ? `${data.vectorStats.syncedVectors}/${data.vectorStats.totalMemories}:${data.vectorStats.reindexing}` : data.vectorStatsError || "";
        const wasWaiting = state.embedReadyDeadline > 0;
        cache.embed = data;
        if (state.tab === "memory" || state.hubSettingsOpen) renderMemoryRuntime();
        if (!state.embedInitialized) { state.useMirror = !!data.useMirror; state.embedInitialized = true; }
        if (data.downloadJob?.active) state.embedReadyDeadline = Date.now() + 60000;
        if (data.vectorStats?.reindexing) state.embedReadyDeadline = Date.now() + 300000;
        const ready = data.ready ?? data.running ?? data.engine?.ready, keyword = /keyword|fts|none/.test(data.mode || data.engine?.mode || "");
        if ((ready === true || keyword) && !data.vectorStats?.reindexing) state.embedReadyDeadline = 0;
        delete errors.embed;
        if (render && (state.tab === "memory" || state.hubSettingsOpen)) {
          if (!hadEmbed || !!wasActive !== !!data.downloadJob?.active || prevSig !== nextSig || prevMem !== nextMem || (wasWaiting && ready === true)) renderEngine();
          else renderDownloadProgress();
        }
        if ((wasActive || wasWaiting) && ready === true && !data.downloadJob?.active && !data.downloadJob?.error) { state.modelChoice = ""; if (state.tab === "memory" || state.hubSettingsOpen) renderEngine(); toast(tr("向量模型已就绪", "Vector model is ready")); }
        if (state.embedReadyDeadline && Date.now() > state.embedReadyDeadline) { state.embedReadyDeadline = 0; toast(tr("模型尚未就绪，请刷新状态后重试", "The model is not ready yet. Refresh its status to retry."), true); }
      } catch (e) { if (!isDisposed() && version === embedVersion) { errors.embed = e; if (state.tab === "memory" || state.hubSettingsOpen) renderMemoryRuntime(); if (render && state.tab === "memory") toast(errorText(e), true); } }
    }
    function scheduleEmbedPoll() { cancelTimer(embedTimer); embedTimer = null; if (!isDisposed() && ((state.open && state.tab === "memory") || (state.hubSettingsOpen && state.hubSettingsTab === "memory")) && (cache.embed?.downloadJob?.active || state.embedReadyDeadline || cache.embed?.vectorStats?.reindexing)) embedTimer = later(pollEmbed, 1000); }
    async function pollEmbed() { if (isDisposed() || (!((state.open && state.tab === "memory") || (state.hubSettingsOpen && state.hubSettingsTab === "memory"))) || (ctx.root?.ownerDocument || document).hidden) return; await refreshEmbed(true, true); scheduleEmbedPoll(); }
    async function switchEmbed(element) {
      const modelId = state.modelChoice === "custom" ? state.customModel.trim() : state.modelChoice;
      if (!modelId) { toast(tr("请填写模型 ID 或本地路径", "Enter a model ID or local path"), true); return; }
      await busy("embed-switch", element, async () => {
        const res = await request("embed:switch", { mode: modelId === "keyword" ? "fts5" : "mlx", modelId: modelId === "keyword" ? "fts5-zero-ram" : modelId, useMirror: state.useMirror });
        if (isDisposed()) return;
        state.embedReadyDeadline = modelId === "keyword" ? 0 : Date.now() + 60000;
        if (res.downloadJob || res.mode) cache.embed = { ...cache.embed, ...res };
        await refreshEmbed(false, true);
        if (isDisposed()) return;
        if (state.tab === "memory" || state.hubSettingsOpen) renderEngine();
        scheduleEmbedPoll();
        toast(cache.embed?.downloadJob?.active ? tr("已开始下载，可继续浏览记忆", "Download started. Keep browsing your memories.") : tr("记忆引擎已切换", "Memory engine switched"));
      });
    }

    // --- Memory Drawer Workbench ---
    const governanceLabels = { defects: "欠债", conflicts: "冲突", candidates: "待审候选", drift: "锚点漂移" };
    let governance = null;
    function governanceContext() {
      const c = state.context || {};
      const remote = c.remote || c.isRemote || c.environment?.remote || state.remote || state.isRemote;
      const locked = remote || c.readOnly || state.readOnly || c.environment?.readOnly || !memoryProjectReady();
      const key = JSON.stringify([memorySelection(), c.environmentId || c.environment?.id, c.projectId, c.worktreeId, !!locked]);
      return { key, projectRoot: state.projectRoot, locked, remote };
    }
    async function governanceRequest(action, payload) {
      const projectScoped =
        action.startsWith("memory:passA:") ||
        action === "memory:defects" ||
        action === "memory:candidateReview" ||
        action === "memory:driftScan";
      if (!projectScoped) return request(action, payload);
      // Project-level governance RPCs bypass drawer chat-route threadId injection (e.g. draft "__NEW__").
      const raw = await hubRpc(action, payload);
      const value = raw?.data ?? raw?.result ?? raw;
      if (!value || raw.ok === false || raw.success === false || value.ok === false || value.success === false) {
        const error = raw?.error || value?.error;
        throw new Error(error?.message || error || raw?.message || value?.message || "治理请求失败");
      }
      return value;
    }
    function renderGovernance() {
      const node = findNode("#t3-hub-memory-health");
      if (!node || isDisposed()) return;
      const { key, locked, remote } = governanceContext();
      if (governance?.key !== key) governance = { key, open: false, busy: false, tab: "defects", lists: {} };
      const g = governance;
      const control = (op, label, attrs = "", disabled = false) =>
        button("memory-health", label, { small: true, disabled: !!(locked || g.busy || disabled), attrs: `data-op="${esc(op)}" ${attrs}` });
      const summary = remote ? "远端只读" : locked ? "项目未确认或只读" : g.busy ? "读取中…" :
        g.dream ? `Pass A · 上次合并 ${g.dream.lastMergedCount ?? 0} · 冲突 ${g.dream.lastConflictsQueued ?? 0}` : "Pass A";
      const header = `<div class="hub-row">${control("expand", (g.open ? "▾ " : "▸ ") + "记忆健康与治理", `aria-expanded="${g.open}"`)}
        <span class="hub-card-meta" role="status">${esc(summary)}</span><span class="hub-grow"></span>
        ${control("run", "立即整理")}${g.open ? control("reload", "刷新") : ""}</div>`;
      if (!g.open) { node.innerHTML = header; return; }
      const tabs = Object.entries(governanceLabels).map(([tab, name]) => {
        const n = tab === "drift" ? g.driftCount : g.lists[tab]?.length;
        return control("tab", `${name} (${n ?? "—"})`, `data-tab="${esc(tab)}" aria-pressed="${g.tab === tab}"`);
      }).join("");
      const entries = g.lists[g.tab];
      const rows = entries?.map(item => {
        const act = (op, label) => control(op, label, `data-id="${esc(item.id)}"`, !item.id);
        let title = item.title, detail = item.module ?? item.subsystem, actions = "";
        if (g.tab === "defects") {
          detail = [item.releaseBlocker ? "阻断" : "", item.severity].filter(Boolean).join(" · ");
          actions = act("fixed", "标记已修") + act("wontfix", "豁免");
        } else if (g.tab === "conflicts") {
          title = `旧 · ${item.existingTitle} → 新 · ${item.proposedTitle}`;
          detail = item.conflictReason;
          actions = act("keep_old", "保留旧版") + act("accept_new", "采纳新版") + act("dismiss", "忽略");
        } else if (g.tab === "candidates") {
          actions = act("approve", "批准入库") + act("reject", "驳回");
        } else {
          detail = [item.missingPaths, item.staleSymbols].flat().filter(Boolean).join(" · ");
        }
        return `<div class="hub-row"><div class="hub-grow"><strong>${esc(title)}</strong><div class="hub-card-meta">${esc(detail || "")}</div></div>${actions}</div>`;
      }).join("");
      node.innerHTML = header + `<div class="hub-row" role="group" aria-label="治理分类">${tabs}</div>
        ${g.error ? `<p role="alert">${esc(g.error)}</p>` : ""}
        ${g.tab === "drift" ? control("reload", "重新扫描") : ""}
        ${rows || `<p class="hub-card-meta">${g.busy ? "读取中…" : entries ? "暂无待处理项" : "暂无数据"}</p>`}`;
    }
    async function handleGovernance(target) {
      const { key, projectRoot, locked } = governanceContext(), g = governance;
      if (locked || !g || g.key !== key || g.busy || isDisposed()) return;
      const current = () => !isDisposed() && governance === g && governanceContext().key === key;
      const { op, tab, id } = target.dataset;
      if (op === "tab") {
        if (Object.hasOwn(governanceLabels, tab)) g.tab = tab;
        renderGovernance();
        return;
      }
      if (op === "expand" && g.open) { g.open = false; renderGovernance(); return; }
      let write;
      if (op === "run") write = ["memory:passA:run", { projectRoot, force: true }];
      else if (op !== "expand" && op !== "reload") {
        if (!id || !g.lists[g.tab]?.some(item => item.id === id)) return;
        if (g.tab === "defects" && ["fixed", "wontfix"].includes(op)) write = ["memory:defects", { projectRoot, action: "mark", id, defectState: op }];
        else if (g.tab === "conflicts" && ["keep_old", "accept_new", "dismiss"].includes(op)) write = ["memory:passA:resolve", { projectRoot, conflictId: id, resolution: op }];
        else if (g.tab === "candidates" && ["approve", "reject"].includes(op)) write = ["memory:candidateReview", { projectRoot, action: op, id }];
        else return;
      }
      g.open = g.busy = true;
      g.error = "";
      renderGovernance();
      try {
        if (write) {
          await governanceRequest(...write);
          if (!current()) return;
          void loadMemories();
        }
        const failed = [], lists = {};
        async function read(label, action, payload) {
          try { return await governanceRequest(action, payload); }
          catch { failed.push(label); return null; }
        }
        const [dream, defects, conflicts, candidates, drift] = await Promise.all([
          read("Pass A", "memory:passA:status", { projectRoot }),
          read("欠债", "memory:defects", { projectRoot, action: "list", includeResolved: false }),
          read("冲突", "memory:passA:conflicts", { projectRoot, openOnly: true }),
          read("待审候选", "memory:candidateReview", { projectRoot, action: "list" }),
          read("锚点漂移", "memory:driftScan", { projectRoot }),
        ]);
        if (!current()) return;
        for (const [name, data] of Object.entries({ defects: defects?.defects, conflicts: conflicts?.conflicts, candidates: candidates?.items, drift: drift?.items })) {
          if (Array.isArray(data)) lists[name] = data.filter(item => item && typeof item === "object");
        }
        g.lists = lists;
        g.dream = dream?.state;
        g.driftCount = drift?.driftedCount ?? lists.drift?.length;
        if (failed.length) g.error = failed.join("、") + " 加载失败，请刷新";
      } catch (e) {
        if (current()) g.error = errorText(e);
      } finally {
        if (current()) { g.busy = false; renderGovernance(); }
      }
    }
    function renderMemory() {
      const contentEl = ctx.content; if (!contentEl || isDisposed()) return;
      contentEl.innerHTML = `<div class="hub-section-heading"><span>${esc(tr("记忆工作台", "Memory workspace"))}</span><span style="display:inline-flex;align-items:center;gap:8px;flex:none"><span class="hub-count" id="t3-hub-memory-total"></span><button type="button" class="hub-btn hub-small" data-action="open-hub-memory-settings" style="white-space:nowrap">${icon("settings", 12)}<span>${esc(tr("记忆设置", "Memory settings"))}</span></button></span></div><p class="hub-description">${esc(tr("只读取和维护当前确认项目的共享经验与工作树便签；本机记忆接入与向量模型配置已整合至「设置」。", "Read and maintain shared knowledge and worktree notes for the confirmed project. Local access and vector model settings live under Settings."))}</p><div id="t3-hub-worktree"></div><div id="t3-hub-memory-nav"></div><section id="t3-hub-memory-health" class="hub-card"></section><div id="t3-hub-new-memory"></div><div class="hub-search">${icon("search", 14)}<input class="hub-input" name="memoryQuery" aria-label="${esc(tr("搜索记忆", "Search memories"))}" placeholder="${esc(tr("搜索记忆", "Search memories"))}" value="${esc(state.memoryQuery)}" ${memoryProjectReady() ? "" : "disabled"}></div><div id="t3-hub-memory-filters" class="hub-filters hub-memory-filters"></div><div id="t3-hub-memory-list"></div>`;
      renderGovernance(); renderMemoryAgentAccess(); renderMemoryRuntimeHints(); renderMemoryRuntime(); renderEngine(); renderMemoryConnections(); renderWorktreeScopes(); renderMemoryNav(); renderMemoryList(); renderNewMemory();
    }
    function renderWorktreeScopes() {
      const node = findNode("#t3-hub-worktree"); if (!node) return;
      const info = cache.worktree || {}, ready = memoryProjectReady();
      const caption = ready ? info.branch || info.branchName || info.worktreeName || tr("本项目共享经验与工作树便签", "Shared project knowledge and worktree notes") : tr("请先在 T3 中打开并确认一个项目，再读取或维护项目记忆。", "Open and confirm a project in T3 before reading or maintaining project memories.");
      node.innerHTML = `<div class="hub-worktree-bar"><div class="hub-segments" role="group" aria-label="${esc(tr("项目记忆范围", "Project memory scope"))}">${[["smart", tr("智能默认（本项目共享 + 当前工作树）", "Smart · This project + current tree")], ["project", tr("本项目共享", "Shared in this project")], ["worktree", tr("当前工作树便签", "Current worktree notes")]].map(([scope, lbl]) => `<button type="button" class="${state.memoryScope === scope ? "is-active" : ""}" data-action="memory-scope-filter" data-scope="${scope}" aria-pressed="${state.memoryScope === scope}" ${ready ? "" : "disabled"}>${esc(lbl)}</button>`).join("")}</div><div class="hub-worktree-caption"><span>${esc(caption)}</span>${button("open-memory-folder", tr("打开记忆文件夹", "Open memory folder"), { small: true, icon: "folder", disabled: !ready })}</div></div>`;
      if (errors.worktree) node.insertAdjacentHTML("beforeend", `<p class="hub-hint">${esc(errorText(errors.worktree))}</p>`);
    }
    async function setMemoryScope(scope) {
      if (!["smart", "project", "worktree"].includes(scope)) return;
      state.memoryScope = scope; state.memoryProject = "current"; state.selectedMemory = null; cache.memory = null; memoryVersion++;
      renderWorktreeScopes(); renderMemoryNav(); renderMemoryList();
      if (memoryProjectReady()) await loadMemories();
    }
    function renderMemoryNav() {
      const node = findNode("#t3-hub-memory-nav"); if (!node) return;
      const ready = memoryProjectReady(), current = ready ? projectTitle() : tr("尚未确认项目", "No confirmed project"), project = ready ? selectedMemoryProject() : null, total = project?.total ?? cache.memory?.total;
      const prompt = ready ? "" : `<p class="hub-hint" role="status">${esc(tr("请先在 T3 中打开并确认当前项目；记忆只会读取和写入这个项目。", "Open and confirm the current project in T3 first. Memory reads and writes are limited to that project."))}</p>`;
      node.innerHTML = `<div class="hub-project-picker"><select class="hub-select" name="memoryProject" aria-label="${esc(tr("当前记忆项目", "Current memory project"))}" disabled><option value="current" selected>${esc(current)}${total == null ? "" : ` · ${esc(total)}`}</option></select>${button("new-memory", tr("新建 / 演进记忆", "New / evolve memory"), { icon: "plus", small: true, disabled: !ready })}</div><div class="hub-memory-toolbar">${button("consolidate-memory", tr("一键再记忆整理", "Consolidate memories"), { small: true, disabled: !ready, attrs: `title="${esc(!ready ? tr("请先确认当前项目", "Confirm the current project first") : tr("合并重复经验，整理过时记忆", "Merge duplicates and outdated memories"))}"` })}<span class="hub-hint">${esc(tr("去重 · 演进 · 保留历史", "Deduplicate · Evolve · Keep history"))}</span></div>${prompt}`;
      if (errors.overview) node.insertAdjacentHTML("beforeend", inlineError(errors.overview));
    }
    function renderMemoryList() {
      if (state.tab !== "memory" || isDisposed()) return;
      const node = findNode("#t3-hub-memory-list"), totalNode = findNode("#t3-hub-memory-total"), filterNode = findNode("#t3-hub-memory-filters");
      if (!node) return;
      if (!memoryProjectReady()) {
        if (totalNode) totalNode.textContent = ""; if (filterNode) filterNode.innerHTML = "";
        node.innerHTML = empty(tr("请先确认当前项目", "Confirm the current project first"), tr("为了避免不同项目的记忆混在一起，请在 T3 中打开一个项目并等待连接确认。", "To keep project memories separate, open a project in T3 and wait for its context to be confirmed."), "folder");
        return;
      }
      const records = memoryRecords(), project = selectedMemoryProject(), moduleCounts = cache.memory?.moduleCounts || cache.memory?.counts || project?.byModule || {}, total = cache.memory?.total ?? project?.total ?? records.length;
      if (totalNode) totalNode.textContent = tr(`${total} 条记忆`, `${total} memories`);
      if (filterNode) filterNode.innerHTML = moduleOptions().map(([k, lbl, em]) => { const c = k === "all" ? total : moduleCounts[k]; return `<button type="button" class="hub-pill ${state.memoryModule === k ? "is-active" : ""}" data-action="memory-module" data-module="${k}" aria-pressed="${state.memoryModule === k}">${em ? `${em} ` : ""}${esc(lbl)}${c == null ? "" : `<span class="hub-pill-count">${c}</span>`}</button>`; }).join("");
      node.innerHTML = errors.memory ? inlineError(errors.memory, "refresh-memory") : !cache.memory ? loading() : !records.length ? empty(tr("这里还没有匹配的记忆", "No memories found here"), tr("换一个项目、模块或关键词，也可以新建一条。", "Try another project, module, or search. Or add a memory."), "memory") : records.map((item) => {
        const id = memoryId(item), selected = state.selectedMemory === id, mod = normalizeModule(item.module || item.category || item.type), src = item.sourceAgent || item.agent || item.source || "migrated", draft = drafts[memoryDraftKey(id)], modLabel = moduleOptions().find(([k]) => k === mod)?.[1] || mod;
        return `<article class="hub-card hub-memory-card ${selected ? "is-selected" : ""}" data-memory-id="${esc(id)}"><button type="button" class="hub-memory-open" data-action="open-memory" data-id="${esc(id)}" aria-expanded="${selected}"><div class="hub-card-top"><span class="hub-asset-icon ${mod === "constraints" ? "accent" : ""}" style="width:27px;height:27px;font-size:13px">${icon(mod === "constraints" ? "pin" : "memory", 14)}</span><div class="hub-grow"><div class="hub-card-name">${esc(item.title || item.name || memoryBody(item).split("\n")[0].replace(/^#+\s*/, "") || tr("未命名记忆", "Untitled memory"))}</div><div class="hub-card-meta"><span class="hub-badge">${esc(modLabel)}</span><span class="hub-badge">${esc(src)}</span>${Number(item.version) > 1 ? `<span class="hub-badge"> v${esc(item.version)}</span>` : ""}${Number(item.hitCount) > 0 ? `<span class="hub-memory-hits"> ${esc(item.hitCount)}</span>` : ""}${item.lastRecalledAt ? `<span class="hub-memory-hits">${esc(tr("召回", "Recalled"))} ${exactTimeMarkup(item.lastRecalledAt)}</span>` : ""}<span class="hub-memory-date">${exactTimeMarkup(item.updatedAt || item.updated_at || item.createdAt)}</span></div></div><span style="color:var(--hud-muted);transform:rotate(${selected ? 90 : 0}deg)">${icon("chevron", 12)}</span></div>${selected ? "" : `<p class="hub-card-description">${esc(item.summary || memoryBody(item).replace(/[#*`>]/g, "").slice(0, 210))}</p>`}</button>${selected ? `<div class="hub-memory-detail"><label class="hub-field">${esc(tr("标题", "Title"))}<input class="hub-input" name="memory-title" data-id="${esc(id)}" value="${esc(draft?.title ?? item.title ?? item.name ?? "")}"></label><label class="hub-field">Markdown<textarea class="hub-editor" name="memory-content" data-id="${esc(id)}" spellcheck="false" aria-label="${esc(tr("记忆内容", "Memory content"))}">${esc(draft?.content ?? memoryBody(item))}</textarea></label><div class="hub-detail-meta"><span class="hub-badge">${esc(src)}</span><span>${esc(tr("更新于", "Updated"))} ${exactTimeMarkup(item.updatedAt || item.updated_at || item.createdAt)}</span></div>${item.lastRecalledAt ? `<div class="hub-detail-meta">${esc(tr("最近召回", "Last recalled"))} ${exactTimeMarkup(item.lastRecalledAt)}</div>` : ""}<div class="hub-editor-actions">${button("save-memory", tr("保存修改", "Save"), { primary: true, icon: "save", attrs: `data-id="${esc(id)}"` })}${button("pin-memory", tr("置顶到 AGENTS.md", "Pin to AGENTS.md"), { icon: "pin", disabled: !selectedMemoryRoot(), attrs: `data-id="${esc(id)}" title="${esc(!selectedMemoryRoot() ? tr("请选择要写入的项目", "Choose a project to pin into") : "")}"` })}${button("delete-memory", tr("删除", "Delete"), { icon: "trash", danger: true, attrs: `data-id="${esc(id)}"` })}</div><div data-delete-confirm hidden class="hub-confirm-delete">${esc(tr("确定删除这条记忆？此操作无法撤销。", "Delete this memory? This cannot be undone."))}<div class="hub-row">${button("confirm-delete-memory", tr("确认删除", "Delete memory"), { danger: true, small: true, attrs: `data-id="${esc(id)}"` })}${button("cancel-delete-memory", tr("取消", "Cancel"), { small: true })}</div></div></div>` : ""}${item.scope === "worktree" || item.memoryScope === "worktree" ? `<div style="padding:0 14px 12px">${button("promote-memory", tr("↑ 提炼为长期共享", "↑ Promote to shared memory"), { small: true, attrs: `data-id="${esc(id)}"` })}</div>` : ""}${renderMemoryHistory(item)}</article>`;
      }).join("");
    }
    function renderMemoryHistory(item) {
      const history = items(item, ["history"]); if (!history.length) return "";
      const id = memoryId(item), key = memoryDraftKey(id), open = !!state.historyExpanded[key];
      return `<div class="hub-memory-history"><button type="button" class="hub-history-toggle" data-action="memory-history" data-id="${esc(id)}" aria-expanded="${open}">${icon("chevron", 11)}${esc(tr(`查看演进历史 (${history.length} 次修订)`, `Evolution history (${history.length} revisions)`))}</button><div class="hub-history-list" ${open ? "" : "hidden"}>${history.map((e, i) => { const v = e.version ?? e.targetVersion ?? i + 1; return `<div class="hub-history-entry"><div class="hub-row"><strong>v${esc(v)}</strong><span>${exactTimeMarkup(e.timestamp || e.updatedAt || e.createdAt)}</span></div><div class="hub-history-agent">${esc(e.agent || e.sourceAgent || tr("未知来源", "Unknown agent"))}</div><p>${esc(e.content || e.text || e.oldText || e.body || "")}</p>${button("rollback-memory", tr("↩ 回滚到此版本", "↩ Restore this version"), { small: true, attrs: `data-id="${esc(id)}" data-version="${esc(v)}" data-revision-id="${esc(e.revisionId || "")}"` })}</div>`; }).join("")}</div></div>`;
    }
    function supersedeOptions() { return `<option value="">${esc(tr("不覆盖 · 新建独立记忆", "New independent memory"))}</option>${state.supersedeItems.map((item) => `<option value="${esc(memoryId(item))}" ${drafts.__new?.supersedes === memoryId(item) ? "selected" : ""}>${esc(item.title || memoryBody(item).slice(0, 64))}${Number(item.version) > 1 ? ` · v${esc(item.version)}` : ""}</option>`).join("")}`; }
    async function openNewMemory() {
      if (!memoryWriteReady()) return;
      const payload = memoryPayload(), selection = memorySelection(); if (!payload.projectRoot) return;
      drafts.__new = { ...(drafts.__new || { module: state.memoryModule === "all" ? "topics" : state.memoryModule }), open: true };
      if (!drafts.__new.projectRoot && drafts.__new.migratedFromGlobal) { drafts.__new.projectRoot = payload.projectRoot; delete drafts.__new.migratedFromGlobal; }
      if (drafts.__new.projectRoot !== payload.projectRoot) drafts.__new = { open: true, projectRoot: payload.projectRoot, module: state.memoryModule === "all" ? "topics" : state.memoryModule };
      if (!["project", "worktree"].includes(drafts.__new.scope)) drafts.__new.scope = state.memoryScope === "worktree" ? "worktree" : "project";
      state.supersedeLoading = true; state.supersedeItems = []; renderNewMemory();
      findNode('[name="new-memory-title"]')?.focus?.();
      try {
        const data = await request("memory:list", { ...payload, module: undefined, query: "", limit: 500 });
        if (isDisposed() || selection !== memorySelection() || memoryPayload().projectRoot !== payload.projectRoot) return;
        state.supersedeItems = items(data, ["items", "memories", "results"]);
      } catch (error) { if (!isDisposed()) toast(errorText(error), true); }
      finally {
        if (!isDisposed() && selection === memorySelection() && memoryPayload().projectRoot === payload.projectRoot) {
          state.supersedeLoading = false;
          const sel = ctx.content?.querySelector?.('[name="new-memory-supersedes"]');
          if (sel) { sel.innerHTML = supersedeOptions(); sel.disabled = false; }
        }
      }
    }
    function renderNewMemory() {
      const node = findNode("#t3-hub-new-memory"), draft = drafts.__new; if (!node) return;
      if (!draft?.open || !memoryProjectReady()) { node.innerHTML = ""; return; }
      const projectRoot = selectedMemoryRoot();
      if (draft.projectRoot !== projectRoot) {
        if (!draft.projectRoot && draft.migratedFromGlobal) { draft.projectRoot = projectRoot; delete draft.migratedFromGlobal; }
        else { node.innerHTML = ""; return; }
      }
      if (!["project", "worktree"].includes(draft.scope)) draft.scope = state.memoryScope === "worktree" ? "worktree" : "project";
      node.innerHTML = `<div class="hub-new-memory"><div class="hub-section-heading">${esc(tr("记录一条可复用的经验", "Write something worth remembering"))}</div><label class="hub-field">${esc(tr("标题", "Title"))}<input class="hub-input" name="new-memory-title" value="${esc(draft.title || "")}" placeholder="${esc(tr("一句话说清这条记忆", "A short, clear title"))}"></label><label class="hub-field">${esc(tr("保存范围", "Save scope"))}<select class="hub-select" name="new-memory-scope">${[["project", tr("本项目共享", "Shared in this project")], ["worktree", tr("当前工作树便签", "Current worktree note")]].map(([s, l]) => `<option value="${s}" ${draft.scope === s ? "selected" : ""}>${esc(l)}</option>`).join("")}</select></label><label class="hub-field">${esc(tr("模块", "Module"))}<select class="hub-select" name="new-memory-module">${moduleOptions().filter(([k]) => k !== "all").map(([k, l, em]) => `<option value="${k}" ${draft.module === k ? "selected" : ""}>${em} ${esc(l)}</option>`).join("")}</select></label><label class="hub-field">${esc(tr("覆盖旧记忆 (Supersede) · 可选", "Supersede an existing memory · optional"))}<select class="hub-select" name="new-memory-supersedes" ${state.supersedeLoading ? "disabled" : ""}>${supersedeOptions()}</select></label><textarea class="hub-editor" name="new-memory-content" spellcheck="false" aria-label="${esc(tr("新记忆内容", "New memory content"))}" placeholder="${esc(tr("写下背景、结论与验证过的经验…", "Context, conclusions, and verified lessons…"))}">${esc(draft.content || "")}</textarea><div class="hub-editor-actions">${button("create-memory", tr("保存记忆", "Save memory"), { primary: true, icon: "save" })}${button("cancel-new-memory", tr("取消", "Cancel"))}</div></div>`;
    }

    // --- Memory Data Loaders & Mutations ---
    async function loadMemories(render = true) {
      const version = ++memoryVersion; delete errors.memory;
      if (!memoryProjectReady()) { cache.memory = null; if (!isDisposed() && render && state.tab === "memory") renderMemoryList(); return false; }
      const payload = memoryPayload(), projectRoot = payload.projectRoot, ctxVer = getContextVersion(), identity = contextIdentityToken();
      try {
        if (!projectRoot) return false;
        const data = await request(payload.query ? "memory:search" : "memory:list", payload);
        if (isDisposed() || version !== memoryVersion || ctxVer !== getContextVersion() || projectRoot !== state.projectRoot || !memoryProjectReady() || identity !== contextIdentityToken()) return false;
        cache.memory = data;
      } catch (e) { if (!isDisposed() && version === memoryVersion && ctxVer === getContextVersion() && projectRoot === state.projectRoot && memoryProjectReady()) errors.memory = e; }
      if (!isDisposed() && render && state.tab === "memory") { renderMemoryList(); refreshChrome(); }
      return true;
    }
    async function refreshMemoryOverview() {
      if (!memoryProjectReady()) { cache.overview = null; return; }
      const projectRoot = state.projectRoot, ctxVer = getContextVersion(), identity = contextIdentityToken();
      try { const d = await request("memory:overview", { projectRoot }); if (!isDisposed() && ctxVer === getContextVersion() && identity === contextIdentityToken() && memoryProjectReady() && state.projectRoot === projectRoot) { cache.overview = d; delete errors.overview; if (state.tab === "memory") renderMemoryNav(); } }
      catch (e) { if (!isDisposed() && ctxVer === getContextVersion() && identity === contextIdentityToken() && memoryProjectReady() && state.projectRoot === projectRoot) { errors.overview = e; if (state.tab === "memory") renderMemoryNav(); } }
    }
    async function loadMemoryTab(force = false, meta = {}) {
      const isCurrent = typeof meta?.isCurrent === "function" ? meta.isCurrent : () => !isDisposed();
      const load = async (key, action, payload) => {
        if (cache[key] && !force) return;
        delete errors[key];
        try { const d = await request(action, payload); if (isCurrent()) cache[key] = d; } catch (e) { if (isCurrent()) errors[key] = e; }
      };
      const confirmedRoot = memoryProjectReady() ? state.projectRoot : null;
      const tasks = [load("connections", "memory:connections", {}), refreshMemoryAgentAccess(force), refreshMemoryRuntimeHints(force), refreshEmbed(false, force, confirmedRoot)];
      if (confirmedRoot) tasks.push(load("overview", "memory:overview", { projectRoot: confirmedRoot }), load("worktree", "memory:worktreeInfo", { projectRoot: confirmedRoot }));
      else for (const k of ["overview", "memory", "worktree"]) { cache[k] = null; delete errors[k]; }
      await Promise.all(tasks);
      if (isCurrent() && confirmedRoot && memoryProjectReady() && state.projectRoot === confirmedRoot) await loadMemories(false);
      if (isCurrent()) renderMemoryRuntime();
    }
    async function ensureMemorySettingsLoaded(force = false) {
      const confirmedRoot = memoryProjectReady() ? state.projectRoot : null;
      const tasks = [refreshMemoryAgentAccess(force), refreshMemoryRuntimeHints(force), refreshEmbed(true, force, confirmedRoot)];
      if (!cache.connections || force) tasks.push((async () => { try { const d = await request("memory:connections", {}); if (!isDisposed()) { cache.connections = d; delete errors.connections; } } catch (e) { if (!isDisposed()) errors.connections = e; } })());
      await Promise.all(tasks);
      if (!isDisposed()) { renderMemoryAgentAccess(); renderMemoryRuntimeHints(); renderMemoryRuntime(); renderEngine(); renderMemoryConnections(); }
    }
    async function promoteMemory(id, element) {
      if (!memoryWriteReady()) return;
      const selection = memorySelection(), payload = memoryPayload();
      await busy(`memory-promote:${id}`, element, async () => {
        await request("memory:promote", { projectRoot: payload.projectRoot, id, scope: "project" });
        if (isDisposed() || selection !== memorySelection()) return;
        await loadMemories(); toast(tr("已提炼为项目长期共享记忆", "Promoted to shared project memory"));
      });
    }
    async function consolidateMemory(element) {
      if (!memoryWriteReady()) return;
      const projectRoot = selectedMemoryRoot(), selection = memorySelection(); if (!projectRoot) return;
      await busy(`consolidate:${projectRoot}`, element, async () => {
        const res = await request("memory:consolidate", { projectRoot, dryRun: false });
        if (isDisposed() || selection !== memorySelection()) return;
        const st = res.stats || res.summary || res, cnt = (v) => Array.isArray(v) ? v.length : typeof v === "number" ? v : null;
        const merged = cnt(st.mergedCount ?? st.merged ?? st.duplicatesMerged ?? st.duplicates), outdated = cnt(st.outdatedCount ?? st.outdated ?? st.supersededCount);
        const detail = [merged == null ? "" : tr(`合并重复 ${merged} 条`, `${merged} duplicates merged`), outdated == null ? "" : tr(`整理过时 ${outdated} 条`, `${outdated} outdated memories updated`)].filter(Boolean).join(" · ");
        if (state.tab === "memory") { await refreshMemoryOverview(); await loadMemories(); }
        refreshChrome(); toast(detail || res.message || tr("再记忆整理完成，历史版本已保留", "Consolidation complete; version history preserved"));
      });
    }
    async function rollbackMemory(id, targetVersion, revisionId, element) {
      if (!Number.isInteger(targetVersion) || targetVersion < 1 || !memoryWriteReady()) return;
      const selection = memorySelection(), projectRoot = selectedMemoryRoot(), key = memoryDraftKey(id); if (!projectRoot) return;
      if (drafts[key]) { toast(tr("请先保存这条记忆的修改，再回滚", "Save your memory edits before restoring a version"), true); return; }
      await busy(`rollback:${id}`, element, async () => {
        await request("memory:rollback", { projectRoot, id, targetVersion, revisionId: revisionId || undefined });
        if (isDisposed() || selection !== memorySelection()) return;
        if (state.tab === "memory") { await refreshMemoryOverview(); await loadMemories(); }
        refreshChrome(); toast(tr(`已回滚到 v${targetVersion}，演进历史已保留`, `Restored v${targetVersion}; history preserved`));
      });
    }
    async function saveMemory(id, element) {
      if (!memoryWriteReady()) return;
      const payload = memoryPayload(), selection = memorySelection(); if (!payload.projectRoot) return;
      const rec = memoryRecords().find((i) => memoryId(i) === id), draft = id == null ? { ...drafts.__new } : { title: rec?.title || rec?.name || "", content: memoryBody(rec || {}), ...drafts[memoryDraftKey(id)] };
      if (!draft.title?.trim() || !draft.content?.trim()) { toast(tr("请填写标题和记忆内容", "Enter a title and memory content"), true); return; }
      const key = id == null ? null : memoryDraftKey(id);
      await busy(`memory-save:${id || "new"}`, element, async () => {
        const reqScope = id == null ? draft.scope || (state.memoryScope === "worktree" ? "worktree" : payload.scope) : rec?.scope || payload.scope, saveScope = reqScope === "worktree" ? "worktree" : "project";
        if (!memoryWriteReady(saveScope)) return;
        const res = await request("memory:save", { ...payload, scope: saveScope, id: id || undefined, title: draft.title.trim(), content: draft.content, module: draft.module || rec?.module || rec?.category || "topics", ...(id == null && draft.supersedes ? { supersedesId: draft.supersedes } : {}) });
        if (isDisposed()) return;
        if (id == null && drafts.__new?.projectRoot === payload.projectRoot) delete drafts.__new;
        else if (drafts[key]?.content === draft.content) delete drafts[key];
        if (selection === memorySelection()) {
          state.selectedMemory = res.item?.id || res.memory?.id || res.id || id;
          if (id == null && saveScope === "worktree") state.memoryScope = "worktree";
          else if (id == null && state.memoryScope === "worktree") state.memoryScope = "project";
          if (state.tab === "memory") { renderMemory(); await refreshMemoryOverview(); await loadMemories(); }
        }
        toast(tr("记忆已保存", "Memory saved"));
      });
    }
    async function deleteMemory(id, element) {
      if (!memoryWriteReady()) return;
      const payload = memoryPayload(), selection = memorySelection(); if (!payload.projectRoot) return;
      const key = memoryDraftKey(id);
      await busy(`memory-delete:${id}`, element, async () => {
        await request("memory:delete", { id, projectRoot: payload.projectRoot, scope: payload.scope });
        if (!isDisposed() && selection === memorySelection()) { delete drafts[key]; if (state.selectedMemory === id) state.selectedMemory = null; if (state.tab === "memory") { await refreshMemoryOverview(); await loadMemories(); } toast(tr("记忆已删除", "Memory deleted")); }
      });
    }

    // --- Settings Tab Renderer ---
    const MEMORY_SETTINGS_SKELETON = `<div id="t3-hub-settings-memory-pane" class="hub-set-pane"><div id="t3-hub-settings-memory-quickbar"></div><div id="t3-hub-memory-access"></div><div id="t3-hub-memory-runtime-hints"></div><div id="t3-hub-memory-runtime"></div><div id="t3-hub-engine"></div><div id="t3-hub-memory-connections"></div></div>`;
    function renderMemorySettingsPane(paneEl) {
      settingsPaneEl = paneEl || settingsPaneEl;
      if (settingsPaneEl && !settingsPaneEl.dataset?.memoryInit) {
        settingsPaneEl.innerHTML = MEMORY_SETTINGS_SKELETON;
        if (settingsPaneEl.dataset) settingsPaneEl.dataset.memoryInit = "1";
      }
      const quickbar = findNode("#t3-hub-settings-memory-quickbar");
      if (quickbar) {
        quickbar.innerHTML = `<section class="hub-set-sec" style="margin-bottom:2px"><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("项目记忆与演进历史文件", "Project memories & version history files"))}</strong><small>${esc(tr("浏览、搜索、编辑与回滚记忆版本请打开「记忆工作台」，或直接在 Finder 中打开本地 Markdown 历史文件夹。", "Open Memory Workspace to browse/rollback history, or reveal the local Markdown memory folder in Finder."))}</small></div><div style="display:flex;gap:6px;flex:none"><button type="button" class="hub-arc-btn is-primary" data-action="open-memory-from-settings">${esc(tr("查看记忆与历史", "Memory & History"))}</button><button type="button" class="hub-arc-btn" data-action="open-memory-folder" ${memoryProjectReady() ? "" : "disabled"}>${esc(tr("打开记忆文件夹", "Open folder"))}</button></div></div></section>`;
      }
      renderMemoryAgentAccess(); renderMemoryRuntimeHints(); renderMemoryRuntime(); renderEngine(); renderMemoryConnections();
    }

    // --- Register Slots, Actions & Events ---
    mountTitleControls();
    ctx.registerDrawerApp({
      id: "memory",
      title: "Hub Studio",
      kicker: () => tr("一个工作台，连接所有 AI 搭档。", "One workspace for all your agents."),
      label: () => tr("记忆", "Memory"),
      icon: "memory",
      count: () => memoryTabCount(),
      render: () => renderMemory(),
      onOpen: (force, meta) => loadMemoryTab(force, meta),
      onClose: () => { cancelTimer(embedTimer); embedTimer = null; },
    });
    ctx.registerSettingsTab({
      id: "memory",
      pluginId: PLUGIN_ID,
      label: () => tr("记忆与向量", "Memory & Vector"),
      icon: "memory",
      render: (paneEl) => renderMemorySettingsPane(paneEl),
      onActivate: () => ensureMemorySettingsLoaded(false),
    });
    ctx.registerActions({
      click: {
        "open-hub-memory-settings": () => openSettings("memory"),
        "open-memory-from-settings": () => { closeSettings(); openMemoryFromTitle(); },
        "copy-provider-memory-prompt": (t) => copyProviderMemorySetupPrompt(t.dataset.providerId, t.dataset.providerName, { host: t.dataset.providerHost || "", status: t.dataset.providerStatus || "", reason: t.dataset.providerReason || "", customConfigDir: t.dataset.providerCustomDir === "true" }),
        "close-provider-memory-prompt": () => { state.providerMemoryPrompt = null; renderMemoryAgentAccess(); },
        "memory-health": handleGovernance,
        "memory-scope-filter": (t) => setMemoryScope(t.dataset.scope),
        "open-memory-folder": (t) => { if (memoryWriteReady()) busy("memory-folder", t, () => request("memory:openFolder", { projectRoot: selectedMemoryRoot() })); },
        "promote-memory": (t, id) => promoteMemory(id, t),
        "trim-embed": (t) => trimEmbedCache(t),
        "memory-history": (_t, id) => { const k = memoryDraftKey(id); state.historyExpanded[k] = !state.historyExpanded[k]; renderMemoryList(); },
        "rollback-memory": (t, id) => rollbackMemory(id, Number(t.dataset.version), t.dataset.revisionId, t),
        "consolidate-memory": (t) => consolidateMemory(t),
        "switch-embed": (t) => switchEmbed(t),
        "refresh-embed": () => { refreshEmbed(true, true).then(() => { if (!isDisposed()) renderEngine(); }); },
        "memory-module": (t) => { state.memoryModule = t.dataset.module; state.selectedMemory = null; cache.memory = null; renderMemoryList(); loadMemories(); },
        "refresh-memory": () => loadMemories(),
        "refresh-memory-connections": () => { cache.connections = null; ensureMemorySettingsLoaded(true); },
        "memory-access-setup": () => runMemorySetup(),
        "memory-access-copy-prompt": () => copyMemorySetupPrompt(),
        "memory-access-refresh": () => refreshMemoryAgentAccess(true),
        "memory-runtime-hints-save": () => saveMemoryRuntimeHints(),
        "memory-runtime-hints-reset": () => resetMemoryRuntimeHints(),
        "memory-runtime-hints-refresh": () => refreshMemoryRuntimeHints(true),
        "copy-memory-mcp-config": () => copyMemoryMcpConfig(),
        "test-memory-vector": () => runMemoryVectorTest(),
        "refresh-memory-runtime": () => refreshEmbed(true, true),
        "open-memory": (_t, id) => { if (!id) openMemoryFromTitle(); else { state.selectedMemory = state.selectedMemory === id ? null : id; renderMemoryList(); } },
        "new-memory": () => openNewMemory(),
        "cancel-new-memory": () => { if (drafts.__new) drafts.__new.open = false; renderNewMemory(); },
        "create-memory": (t) => saveMemory(null, t),
        "save-memory": (t, id) => saveMemory(id, t),
        "pin-memory": (t, id) => { if (!memoryWriteReady()) return; const projectRoot = selectedMemoryRoot(), sel = memorySelection(); busy(`pin:${id}`, t, async () => { const r = await request("memory:pinToAgentsMd", { id, projectRoot }); if (!isDisposed() && sel === memorySelection()) toast(r.message || tr("已置顶到项目 AGENTS.md", "Pinned to project AGENTS.md")); }); },
        "delete-memory": (t) => { t.closest(".hub-memory-detail").querySelector("[data-delete-confirm]").hidden = false; },
        "cancel-delete-memory": (t) => { t.closest("[data-delete-confirm]").hidden = true; },
        "confirm-delete-memory": (t, id) => deleteMemory(id, t),
      },
      input: (event) => {
        const input = event.target, name = input?.name;
        if (name === "customModel") { state.customModel = input.value; return true; }
        if (name === "memoryQuery") { state.memoryQuery = input.value; cancelTimer(searchTimer); memoryVersion++; searchTimer = later(() => { if (!isDisposed()) { cache.memory = null; renderMemoryList(); loadMemories(); } }, 120); return true; }
        if (name === "memory-content" || name === "memory-title") { const id = input.dataset.id, rec = memoryRecords().find((i) => memoryId(i) === id), k = memoryDraftKey(id); drafts[k] ||= { title: rec?.title || rec?.name || "", content: memoryBody(rec || {}) }; drafts[k][name === "memory-title" ? "title" : "content"] = input.value; return true; }
        if (name?.startsWith("new-memory-")) { drafts.__new ||= {}; drafts.__new[name.slice(11)] = input.value; return true; }
        if (name === "memoryRuntimeHintsPlanUpdate" || name === "memoryRuntimeHintsAcp48k") {
          if (!runtimeHintsEditable()) return true;
          const saved = cache.runtimeHints; if (!state.memoryRuntimeHintsDraft) syncMemoryRuntimeHintsDraft(saved);
          const [field, flag] = RUNTIME_HINTS_FIELDS[name === "memoryRuntimeHintsPlanUpdate" ? 0 : 1];
          state.memoryRuntimeHintsDraft[field] = input.value; state.memoryRuntimeHintsDraft[flag] = input.value !== saved[field]; state.memoryRuntimeHintsNotice = "";
          const counter = findNode(name === "memoryRuntimeHintsPlanUpdate" ? "#t3-hub-runtime-hints-plan-count" : "#t3-hub-runtime-hints-acp-count");
          if (counter) counter.textContent = `${input.value.length}/${RUNTIME_HINTS_MAX_CHARS}`;
          const saveBtn = findNode('#t3-hub-memory-runtime-hints [data-action="memory-runtime-hints-save"]');
          if (saveBtn) saveBtn.disabled = !Object.keys(runtimeHintsDirtyPayload()).length;
          return true;
        }
        return false;
      },
      change: (event) => {
        const input = event.target, name = input?.name;
        if (name === "memoryAgentAccess") { setMemoryAgentAccess(!!input.checked); return true; }
        if (name === "memoryRuntimeHintsEnabled") { toggleMemoryRuntimeHintsEnabled(!!input.checked); return true; }
        if (name === "new-memory-scope") { drafts.__new ||= {}; drafts.__new.scope = ["project", "worktree"].includes(input.value) ? input.value : "project"; return true; }
        if (name === "new-memory-supersedes") { drafts.__new ||= {}; drafts.__new.supersedes = input.value; return true; }
        if (name === "embed-model") { state.modelChoice = input.value; renderEngine(); return true; }
        if (name === "useMirror") { state.useMirror = input.checked; return true; }
        if (name === "memoryProject") { state.memoryProject = "current"; if (drafts.__new) drafts.__new.supersedes = ""; state.supersedeItems = []; state.supersedeLoading = false; renderNewMemory(); state.selectedMemory = null; cache.memory = null; memoryVersion++; renderMemoryList(); if (memoryProjectReady()) loadMemories(); if (drafts.__new?.open && memoryProjectReady()) openNewMemory(); return true; }
        if (name === "new-memory-module") { drafts.__new ||= {}; drafts.__new.module = input.value; return true; }
        return false;
      },
    });

    on("project-reset", () => {
      governance = null;
      memoryVersion++; embedVersion++; embedProjectKey = "";
      for (const k of ["connections", "overview", "memory", "worktree"]) { cache[k] = null; delete errors[k]; }
      state.scope = "project"; state.memoryProject = "current";
      if (cache.embed) { const { vectorStats, vectorStatsError, ...serviceStatus } = cache.embed; cache.embed = serviceStatus; }
      state.supersedeItems = []; state.selectedMemory = null;
      if (drafts.__new && !drafts.__new.migratedFromGlobal && drafts.__new.projectRoot !== state.projectRoot) delete drafts.__new;
      if (state.open && state.tab === "memory" && ctx.content) renderMemory();
    });
    on("context", () => {
      if (state.open && state.tab === "memory") renderGovernance();
      if (!state.projectRoot) { state.scope = "project"; state.memoryProject = "current"; }
      renderMemoryTitleControls();
    });
    on("lang", () => { renderMemoryTitleControls(); });
    on("visible", () => { if ((state.open && state.tab === "memory") || (state.hubSettingsOpen && state.hubSettingsTab === "memory")) pollEmbed(); });
    on("dispose", () => {
      cancelTimer(embedTimer); embedTimer = null;
      cancelTimer(searchTimer); searchTimer = null;
      memoryVersion++; memoryAccessVersion++; memoryRuntimeHintsVersion++; embedVersion++;
      memoryAccessLoading = null; memoryRuntimeHintsLoading = null;
      memoryHandle = null; memoryToggle = null; settingsPaneEl = null;
      for (const k of ["connections", "agentAccess", "runtimeHints", "overview", "memory", "worktree", "embed"]) { delete cache[k]; delete errors[k]; }
    });

    if (!ctx.isTestHarness) refreshMemoryAgentAccess(false);

    return {
      id: PLUGIN_ID,
      memorySetupPrompt,
      snapshot: () => ({ memoryScope: state.memoryScope, scope: state.scope, historyExpanded: state.historyExpanded, memoryProject: state.memoryProject, memoryModule: state.memoryModule, memoryQuery: state.memoryQuery, selectedMemory: state.selectedMemory }),
      dispose: () => { cancelTimer(embedTimer); cancelTimer(searchTimer); },
      renderMemory, renderMemoryConnections, renderMemoryList, renderMemoryHistory, renderWorktreeScopes, renderMemoryNav, renderNewMemory,
      renderMemoryAgentAccess, setMemoryAgentAccess, runMemorySetup, copyMemorySetupPrompt, providerMemorySetupPrompt, copyProviderMemorySetupPrompt,
      renderMemoryRuntime, memoryMcpConfigText, copyMemoryMcpConfig, refreshMemoryAgentAccess, openMemoryFromTitle, toggleMemoryAccessFromTitle, renderMemoryTitleControls,
      ensureMemorySettingsLoaded, refreshMemoryRuntimeHints, renderMemoryRuntimeHints, toggleMemoryRuntimeHintsEnabled, saveMemoryRuntimeHints, resetMemoryRuntimeHints,
      renderEngine, refreshEmbed, trimEmbedCache, switchEmbed, runMemoryVectorTest,
      memoryPayload, memoryProjectReady, selectedMemoryRoot, selectedMemoryProject, loadMemories, refreshMemoryOverview, memorySelection, formatExactTime,
      saveMemory, deleteMemory, promoteMemory, consolidateMemory, rollbackMemory,
    };
  }

  if (window.__t3HubPluginHost && typeof window.__t3HubPluginHost.register === "function") {
    window.__t3HubPluginHost.register(PLUGIN_ID, createMemoryPlugin);
  } else {
    window.__t3HubPendingPlugins = window.__t3HubPendingPlugins || {};
    window.__t3HubPendingPlugins[PLUGIN_ID] = createMemoryPlugin;
  }
})();
