import type {
  HudGuardianStatusResponse,
  HudOfficialTelemetryStatusResponse,
  HudPluginsListResponse,
  HudProviderResourcesListResponse,
} from "../generated/protocol";
import { esc, rpcFailureError, sanitizeHttpsUrl } from "./helpers";
import { createHudUpdater, type HudUpdaterModule } from "./hud-updater";
import type {
  DrawerProviderResourceGroup,
  DrawerProviderResourceItem,
  DrawerRuntime,
  HubPluginMutationResponse,
  PromptConfig,
  PromptOption,
  PromptSettings,
  ProviderResourceKind,
  ProviderResourceToggleResponse,
} from "./types";

export interface SettingsPanelModule extends HudUpdaterModule {
  loadPromptSettings: () => Promise<void>;
  updatePromptSettings: (field: keyof PromptConfig | "recover", value?: string) => Promise<void>;
  resolveSettingsTab: (tab?: string | null) => string;
  setHubSettingsOpen: (open: boolean, tab?: string | null) => void;
  activateSettingsTab: (tab: string) => void;
  loadProviderResources: (force?: boolean) => Promise<void>;
  toggleProviderResourceItem: (element: HTMLElement) => Promise<void>;
  loadGuardianStatus: () => Promise<void>;
  toggleGuardian: () => Promise<void>;
  loadHubPlugins: (force?: boolean) => Promise<void>;
  installHubPlugin: (payload: { id?: string; sourcePath?: string }, element: HTMLElement | null) => Promise<void>;
  installHubPluginFromInput: (element: HTMLElement | null) => Promise<void> | void;
  toggleHubPluginEnabled: (id: string, enabled: boolean, element: HTMLElement | null, verbZh?: string, verbEn?: string) => Promise<void> | void;
  retryHubPluginLoad: (id: string, element: HTMLElement | null) => Promise<void> | void;
  uninstallHubPlugin: (id: string, element: HTMLElement | null) => Promise<void> | void;
  refreshOfficialTelemetry: (patch?: { disableOfficialTelemetry: boolean }) => Promise<void>;
  renderResourcesListOnly: () => void;
  renderPluginsCatalogOnly: () => void;
  renderHubSettingsPanel: () => void;
}

export function createSettingsPanel(rt: DrawerRuntime): SettingsPanelModule {
  const { state, cache, errors, officialTelemetry, pending, tr, icon, spinner, button, loading, inlineError, toast, busy, errorText, hubRpc, request } = rt;

  const updater = createHudUpdater(rt, {
    renderHubSettingsPanel: () => renderHubSettingsPanel(),
    setHubSettingsOpen: (open, tab = null) => setHubSettingsOpen(open, tab),
  });

  let prompt: PromptSettings | null = null;
  let promptBusy = false;
  let promptError = false;

  const thinkingOptions = [
    { id: "auto", labelZh: "自动", labelEn: "Auto" },
    { id: "off", labelZh: "关闭 · 最快", labelEn: "Off · Fastest" },
    { id: "low", labelZh: "Low · 低", labelEn: "Low" },
    { id: "medium", labelZh: "Medium · 中", labelEn: "Medium" },
    { id: "high", labelZh: "High · 高", labelEn: "High" },
    { id: "xhigh", labelZh: "XHigh · 超高", labelEn: "XHigh" },
    { id: "max", labelZh: "Max · 最大", labelEn: "Max" },
  ] as const;

  function thinkingLevel(value?: string): PromptConfig["thinking"] | undefined {
    return value === "on" ? "high" : thinkingOptions.find(p => p.id === value)?.id;
  }

  async function readPromptSettings(source?: PromptConfig["source"]): Promise<PromptSettings> {
    const data = await request<PromptSettings>("promptSuggestion:config:get", source ? { source } : {});
    if (typeof data.config?.enabled !== "boolean" || !Array.isArray(data.sources) || !Array.isArray(data.models) ||
        !data.sources.some(p => p.id === (source ?? data.config.source)) ||
        !data.models.some(p => p.id === "auto") || (!source && !data.models.some(p => p.id === data.config.model))) throw new Error();
    const thinking = thinkingLevel(data.config.thinking);
    if (!thinking) throw new Error();
    return { ...data, config: { ...data.config, thinking } };
  }

  async function loadPromptSettings(): Promise<void> {
    if (rt.disposed || promptBusy) return;
    promptBusy = true;
    promptError = false;
    if (state.hubSettingsOpen) renderHubSettingsPanel();
    try {
      prompt = await readPromptSettings();
    } catch {
      promptError = true;
    } finally {
      promptBusy = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  async function updatePromptSettings(field: keyof PromptConfig | "recover", value?: string): Promise<void> {
    if (rt.disposed || !prompt || promptBusy) return;
    const next = { ...prompt.config };
    if (field === "enabled") next.enabled = !next.enabled;
    else if (field === "source") {
      if ((value !== "claude_code" && value !== "ollama") || !prompt.sources.some(p => p.id === value)) return;
      next.source = value;
      next.model = "auto";
    } else if (field === "model") {
      if (!value || !prompt.models.some(p => p.id === value)) return;
      next.model = value;
    } else if (field === "thinking") {
      const level = thinkingLevel(value);
      if (!level) return;
      next.thinking = level;
    } else if (field !== "recover" || !prompt.recovered) return;
    promptBusy = true;
    renderHubSettingsPanel();
    try {
      const preview = field === "source" ? await readPromptSettings(next.source) : prompt;
      if (rt.disposed) return;
      const { config } = await request<{ config: PromptConfig }>("promptSuggestion:config:set", next);
      if (rt.disposed) return;
      if (config?.enabled !== next.enabled || config.model !== next.model || config.source !== next.source ||
          config.thinking !== next.thinking) throw new Error();
      prompt = { ...preview, config, recovered: false };
      promptError = false;
      window.dispatchEvent(new CustomEvent("t3-hub-prompt-suggestion-config", { detail: config }));
    } catch {
      if (!rt.disposed) toast(tr("无法保存提示词建议设置", "Could not save prompt settings"), true);
    } finally {
      promptBusy = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  function renderPromptSettings(): string {
    const title = esc(tr("AGY 建议下一条提示词", "AGY next prompt suggestions"));
    const description = esc(tr(
      "没有原生建议时，将最近对话发送至本机回环网关（127.0.0.1）预测，不消耗 AGY 额度。按 Tab 采纳。",
      "When native suggestions are unavailable, recent messages are sent to the local loopback gateway (127.0.0.1) for prediction. This uses no AGY quota. Press Tab to accept.",
    ));
    const disabled = promptBusy || !prompt ? "disabled" : "";
    const levels = thinkingOptions.map(fallback => prompt?.thinkingLevels?.find(p => p.id === fallback.id) ?? fallback);
    const current = prompt?.resolvedModel;
    const auto = current ? tr(`自动选择（当前：${current}）`, `Auto (Current: ${current})`)
      : tr("自动选择（未检测到可用本地模型）", "Auto (No local model detected)");
    const status = promptError ? tr("读取失败，请刷新重试。", "Could not load settings. Refresh to retry.")
      : prompt?.gatewayReachable === false ? tr("暂时无法连接网关，仍可切换来源或刷新模型。", "Gateway unavailable. Switch sources or refresh the models.") : "";
    function select(field: "source" | "model" | "thinking", name: string, label: string, options?: PromptOption[], extra = ""): string {
      const items = options?.map(p => {
        const text = field === "model" && p.id === "auto" ? auto : tr(p.labelZh, p.labelEn);
        return `<option value="${esc(p.id)}" ${prompt?.config[field] === p.id ? "selected" : ""}>${esc(text)}</option>`;
      }).join("");
      return `<div class="hub-set-row"><label class="hub-set-meta" for="hub-prompt-${field}"><strong>${esc(label)}</strong></label>
        <div style="display:flex;align-items:center;gap:6px;max-width:76%"><select id="hub-prompt-${field}" class="hub-select" style="min-width:0;width:auto;max-width:100%" name="${name}" ${disabled}>${items || "<option>…</option>"}</select>${extra}</div></div>`;
    }
    const refresh = `<button type="button" class="hub-btn" data-action="refresh-prompt-models" ${promptBusy ? "disabled" : ""}>${esc(tr("刷新", "Refresh"))}</button>`;
    return `<section class="hub-set-sec" aria-labelledby="hub-prompt-title">
      <div class="hub-set-sec-title"><span id="hub-prompt-title">${title}</span></div>
      <div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("开启 AGY 主会话建议", "Enable suggestions in AGY main chats"))}</strong><small>${description}</small></div>
      <button type="button" role="switch" class="hub-switch" data-action="toggle-prompt-suggestion" aria-checked="${prompt?.config.enabled ?? true}" ${disabled} aria-label="${title}"><span></span></button></div>
      ${select("source", "promptSuggestionSource", tr("预测来源（Agent）", "Prediction source (Agent)"), prompt?.sources)}
      ${select("model", "promptSuggestionModel", tr("预测模型", "Prediction model"), prompt?.models, refresh)}
      ${status ? `<div class="hub-set-meta" role="status"><small>${esc(status)}</small></div>` : ""}
      ${select("thinking", "promptSuggestionThinking", tr("深度思考", "Thinking"), levels)}
      ${prompt?.recovered ? `<div class="hub-set-row"><div class="hub-set-meta"><small>${esc(tr("配置损坏，已显示默认值。保存后恢复预测。", "Invalid settings. Save the defaults to resume predictions."))}</small></div>
      <button type="button" class="hub-btn" data-action="recover-prompt-settings" ${disabled}>${esc(tr("保存默认值", "Save defaults"))}</button></div>` : ""}
    </section>`;
  }

  function resolveSettingsTab(tab?: string | null): string {
    if (!tab) return state.hubSettingsTab || "general";
    if (["general", "resources", "plugins"].includes(tab) || rt.settingsTabs().has(tab)) {
      state.pluginHighlightId = "";
      return tab;
    }
    if (tab === "memory") {
      state.pluginHighlightId = "t3-hub-memory";
      return "plugins";
    }
    return "general";
  }

  function setHubSettingsOpen(open: boolean, tab: string | null = null): void {
    rt.imeComposing = false;
    state.hubSettingsOpen = Boolean(open);
    if (tab != null) state.hubSettingsTab = resolveSettingsTab(tab);
    else if (!["general", "resources", "plugins"].includes(state.hubSettingsTab) && !rt.settingsTabs().has(state.hubSettingsTab)) state.hubSettingsTab = "general";
    if (state.hubSettingsOpen && state.open) rt.setOpen(false, false);
    if (rt.settingsPanel) rt.settingsPanel.hidden = !state.hubSettingsOpen;
    rt.renderArtifactDock();
    if (state.hubSettingsOpen) {
      renderHubSettingsPanel();
      activateSettingsTab(state.hubSettingsTab);
    }
  }

  function activateSettingsTab(tab: string): void {
    if (tab === "general") {
      void loadPromptSettings();
      void refreshOfficialTelemetry();
      if (!state.autoHotUpdateLoaded) void updater.loadHudUpdateConfig();
      if (!cache.guardian && !state.guardianLoading) void loadGuardianStatus();
    } else if (tab === "resources") {
      if (!cache.providerResources && !state.providerResLoading) void loadProviderResources();
    } else if (tab === "plugins") {
      if (!cache.hubPlugins && !state.hubPluginsLoading) void loadHubPlugins();
    } else if (rt.settingsTabs().has(tab)) {
      try {
        rt.settingsTabs().get(tab)?.onActivate?.();
      } catch {
        // ignore plugin activation error
      }
    }
  }

  async function loadProviderResources(force = false): Promise<void> {
    if (rt.disposed || (state.providerResLoading && !force)) return;
    state.providerResLoading = true;
    delete errors.providerResources;
    if (state.hubSettingsOpen) renderHubSettingsPanel();
    try {
      const d = await request<HudProviderResourcesListResponse>("providerResources:list", {});
      if (!rt.disposed) {
        cache.providerResources = d;
        delete errors.providerResources;
      }
    } catch (e) {
      if (!rt.disposed) errors.providerResources = e;
    } finally {
      state.providerResLoading = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  async function toggleProviderResourceItem(element: HTMLElement): Promise<void> {
    const { provider, kind, id, sourceFile, sourceDir } = element.dataset;
    const nextEnabled = element.getAttribute("aria-checked") !== "true";
    const syncAllProviders = kind === "skills" && state.skillSyncAllProviders === true;
    await busy(`prov-res:${provider}:${kind}:${id}`, element, async () => {
      const res = await request<ProviderResourceToggleResponse>("providerResources:toggle", {
        provider,
        kind,
        id,
        enabled: nextEnabled,
        sourceFile: sourceFile || undefined,
        sourceDir: sourceDir || undefined,
        syncAllProviders,
      });
      if (rt.disposed) return;
      await loadProviderResources(true);
      const synced = Array.isArray(res?.syncedProviders) ? res.syncedProviders : [];
      const nFiles = Array.isArray(res?.syncedFiles) ? res.syncedFiles.length : Number.isInteger(res?.syncedFiles) ? (res.syncedFiles as number) : 0;
      if (syncAllProviders && synced.length > 1) {
        toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"} · 已同步 ${synced.length} 端 (${synced.join("、")})`, `${id} ${nextEnabled ? "enabled" : "disabled"} · synced across ${synced.length} providers (${synced.join(", ")})`));
      } else if (nFiles > 1) {
        toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"} · 已同步 ${nFiles} 份配置`, `${id} ${nextEnabled ? "enabled" : "disabled"} · synced ${nFiles} config files`));
      } else {
        toast(tr(`${id} 已${nextEnabled ? "开启" : "关闭"}`, `${id} ${nextEnabled ? "enabled" : "disabled"}`));
      }
    });
  }

  async function loadGuardianStatus(): Promise<void> {
    if (rt.disposed || state.guardianLoading) return;
    state.guardianLoading = true;
    try {
      const d = await request<HudGuardianStatusResponse>("guardian:status", {});
      if (!rt.disposed) {
        cache.guardian = d;
        delete errors.guardian;
      }
    } catch (e) {
      if (!rt.disposed) errors.guardian = e;
    } finally {
      state.guardianLoading = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  async function toggleGuardian(): Promise<void> {
    if (rt.disposed || state.guardianUpdating) return;
    const nextEnabled = cache.guardian?.enabled !== true;
    state.guardianUpdating = true;
    if (state.hubSettingsOpen) renderHubSettingsPanel();
    try {
      const res = await request<HudGuardianStatusResponse>("guardian:set", { enabled: nextEnabled });
      if (!rt.disposed) {
        cache.guardian = res;
        toast(nextEnabled ? tr("T3 升级自动防掉线守护已开启", "Upgrade anti-drop guardian enabled") : tr("T3 升级防掉线守护已关闭", "Upgrade anti-drop guardian disabled"));
      }
    } catch (e) {
      if (!rt.disposed) toast(errorText(e), true);
    } finally {
      state.guardianUpdating = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  async function loadHubPlugins(force = false): Promise<void> {
    if (rt.disposed || (state.hubPluginsLoading && !force)) return;
    state.hubPluginsLoading = true;
    delete errors.hubPlugins;
    if (state.hubSettingsOpen) renderHubSettingsPanel();
    try {
      const d = await request<HudPluginsListResponse>("hubPlugins:list", {});
      if (!rt.disposed) {
        cache.hubPlugins = d;
        delete errors.hubPlugins;
      }
    } catch (e) {
      if (!rt.disposed) errors.hubPlugins = e;
    } finally {
      state.hubPluginsLoading = false;
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  function tryMountLocalPlugin(id: string): boolean {
    if (!id || rt.disposed) return false;
    rt.consumePendingPlugins();
    const host = rt.pluginHost();
    if (!host.isMounted(id)) host.mount(id);
    return host.isMounted(id);
  }

  function isLocalInstallAdminError(v: unknown): boolean {
    const rec = (v && typeof v === "object" ? v : null) as Record<string, unknown> | null;
    const errObj = (rec?.error && typeof rec.error === "object" ? rec.error : null) as Record<string, unknown> | null;
    const c = rec?.code || errObj?.code || (typeof rec?.error === "string" ? rec.error : "");
    const m = typeof rec?.message === "string" ? rec.message : typeof errObj?.message === "string" ? errObj.message : "";
    return c === "LOCAL_INSTALL_REQUIRES_ADMIN" || /LOCAL_INSTALL_REQUIRES_ADMIN/.test(m);
  }

  function isPluginBusy(id: string): boolean {
    const pid = String(id || "").trim();
    return Boolean(pid && pending.has(`plugin-op:${pid}`));
  }

  function anyPluginBusy(): boolean {
    for (const k of pending) if (k.startsWith("plugin-op:")) return true;
    return false;
  }

  async function runPluginMutation(id: string, element: HTMLElement | null, work: () => Promise<void>): Promise<void> {
    const lockId = String(id || "").trim() || "install";
    const key = `plugin-op:${lockId}`;
    if (pending.has(key) || rt.disposed) return;
    state.hubPluginBusyId = lockId;
    try {
      await busy(key, element, async () => {
        if (state.hubSettingsOpen) renderHubSettingsPanel();
        await work();
      });
    } finally {
      if (state.hubPluginBusyId === lockId) state.hubPluginBusyId = "";
      if (!rt.disposed && state.hubSettingsOpen) renderHubSettingsPanel();
    }
  }

  async function finishPluginLoad(
    pid: string,
    res: HubPluginMutationResponse | null | undefined,
    verbZh: string,
    verbEn: string,
  ): Promise<boolean> {
    const localMounted = pid ? tryMountLocalPlugin(pid) : false;
    const name = res?.plugin?.displayName || res?.plugin?.name || pid || tr("插件", "Plugin");
    const hasUi = res?.hotReload !== "not_required" && res?.plugin?.hasUi !== false;
    const restartRequired = res?.hotReload === "restart_required";
    const explicitFail = hasUi && !restartRequired && (res?.ok === false || res?.mounted === false || Boolean(res?.injectError));
    const mountedOk = hasUi && !restartRequired && !explicitFail && localMounted;
    const reason = String(res?.injectError || "").trim() || tr("热加载未完成", "Hot-reload did not complete");
    if (pid) {
      if (mountedOk || !hasUi || restartRequired) delete state.pluginLoadErrors[pid];
      else state.pluginLoadErrors[pid] = reason;
    }
    await loadHubPlugins(true);
    rt.renderChrome();
    rt.placeTitleControls();
    if (state.hubSettingsOpen) renderHubSettingsPanel();
    if (restartRequired) {
      toast(tr(`${name} 已${verbZh}，需重启 T3 或刷新窗口生效`, `${name} ${verbEn.toLowerCase()}; restart T3 or reload the window to take effect`));
      return true;
    }
    if (mountedOk) {
      toast(tr(`已${verbZh}并热加载 ${name}`, `${verbEn} & hot-loaded ${name}`));
      return true;
    }
    if (!hasUi) {
      toast(tr(`已${verbZh} ${name}`, `${verbEn} ${name}`));
      return true;
    }
    toast(tr(`${name} 已${verbZh}，但热加载失败：${reason}`, `${name} ${verbEn.toLowerCase()}, but hot-reload failed: ${reason}`), true);
    return false;
  }

  function installHubPlugin(payload: { id?: string; sourcePath?: string }, element: HTMLElement | null): Promise<void> {
    const k = payload?.id || payload?.sourcePath || "install";
    const adminMsg = tr("请从官方市场一键安装，或通过本机可信 CLI 安装自定义目录插件", "Install from the official marketplace, or use the trusted local CLI for custom plugin folders");
    return runPluginMutation(k, element, async () => {
      let res: HubPluginMutationResponse | null;
      try {
        res = (await hubRpc("hubPlugins:install", payload as Record<string, unknown>)) as HubPluginMutationResponse | null;
      } catch (e) {
        if (isLocalInstallAdminError(e)) {
          toast(adminMsg, true);
          return;
        }
        throw e;
      }
      if (rt.disposed) return;
      if (isLocalInstallAdminError(res)) {
        toast(adminMsg, true);
        return;
      }
      if ((res?.ok === false || res?.success === false) && res?.installed !== true) {
        throw rpcFailureError(res, tr("安装插件失败", "Failed to install plugin"));
      }
      const pid = res?.id || res?.plugin?.id || payload?.id || "";
      if (pid && state.pluginHighlightId === pid) state.pluginHighlightId = "";
      if (payload?.sourcePath) state.hubPluginInstallInput = "";
      await finishPluginLoad(pid, res, "安装", "Installed");
    });
  }

  function installHubPluginFromInput(element: HTMLElement | null): Promise<void> | void {
    const raw = String(state.hubPluginInstallInput || "").trim();
    if (!raw) {
      toast(tr("请输入本地插件文件夹路径或插件 ID", "Enter a local plugin folder path or plugin ID"), true);
      return;
    }
    if (/^(?:~\/|\.{1,2}\/|\/|[A-Za-z]:[\\/])/.test(raw) || raw.includes("/") || raw.includes("\\")) {
      return installHubPlugin({ sourcePath: raw }, element);
    }
    const low = raw.toLowerCase();
    const matched = (Array.isArray(cache.hubPlugins?.catalog) ? cache.hubPlugins.catalog : []).find((p) =>
      [p.id, p.name, p.displayName].some((v) => String(v || "").toLowerCase() === low),
    );
    return installHubPlugin(matched ? { id: matched.id } : { sourcePath: raw }, element);
  }

  function toggleHubPluginEnabled(
    id: string,
    enabled: boolean,
    element: HTMLElement | null,
    verbZh = "启用",
    verbEn = "Enabled",
  ): Promise<void> | void {
    if (!id || rt.disposed) return;
    return runPluginMutation(id, element, async () => {
      const res = (await hubRpc("hubPlugins:setEnabled", { id, enabled: Boolean(enabled) })) as HubPluginMutationResponse | null;
      if (rt.disposed) return;
      if ((res?.ok === false || res?.success === false) && res?.enabled !== Boolean(enabled)) {
        throw rpcFailureError(res, tr("切换插件状态失败", "Failed to update plugin state"));
      }
      if (!enabled) {
        rt.pluginHost().unmount(id);
        delete state.pluginLoadErrors[id];
        await loadHubPlugins(true);
        rt.renderChrome();
        rt.placeTitleControls();
        if (state.hubSettingsOpen) renderHubSettingsPanel();
        toast(tr(`已停用 ${res?.plugin?.displayName || res?.plugin?.name || id}，内存已释放（数据已保留）`, `Disabled ${res?.plugin?.displayName || res?.plugin?.name || id}; memory freed (data preserved)`));
        return;
      }
      await finishPluginLoad(id, res, verbZh, verbEn);
    });
  }

  function retryHubPluginLoad(id: string, element: HTMLElement | null): Promise<void> | void {
    return toggleHubPluginEnabled(id, true, element, "加载", "Loaded");
  }

  function uninstallHubPlugin(id: string, element: HTMLElement | null): Promise<void> | void {
    if (!id || rt.disposed) return;
    return runPluginMutation(id, element, async () => {
      await request("hubPlugins:uninstall", { id });
      if (rt.disposed) return;
      rt.pluginHost().unmount(id);
      rt.pluginFactories().delete(id);
      delete state.pluginLoadErrors[id];
      await loadHubPlugins(true);
      rt.renderChrome();
      rt.placeTitleControls();
      if (state.hubSettingsOpen) renderHubSettingsPanel();
      toast(tr(`已卸载 ${id}，本地数据已完整保留`, `Uninstalled ${id}; local data preserved`));
    });
  }

  async function refreshOfficialTelemetry(patch?: { disableOfficialTelemetry: boolean }): Promise<void> {
    if (officialTelemetry.busy) return;
    officialTelemetry.busy = true;
    officialTelemetry.error = "";
    renderHubSettingsPanel();
    try {
      officialTelemetry.status = await request<HudOfficialTelemetryStatusResponse>(
        patch ? "settings:officialTelemetry:update" : "settings:officialTelemetry:get",
        patch as Record<string, unknown> | undefined,
      );
    } catch (e) {
      if (!patch) officialTelemetry.status = null;
      const msg = e instanceof Error ? e.message : String(e);
      officialTelemetry.error = `${patch ? tr("保存失败", "Save failed") : tr("读取失败", "Could not read status")} (${msg})`;
    } finally {
      officialTelemetry.busy = false;
      if (!rt.disposed) renderHubSettingsPanel();
    }
  }

  function renderOfficialTelemetry(): string {
    const { status, busy: isBusy, error } = officialTelemetry;
    const config = status?.configurationError ? null : status?.config;
    const enabled = config?.disableOfficialTelemetry;
    const runtime = status?.runtime;
    const unknown = tr("未核实", "Unverified");
    const rtLabels: Record<string, string> = {
      applied: tr("关闭设置已生效", "Opt-out active"),
      partial: tr("部分关闭（启动环境）", "Partly disabled (launch environment)"),
      "not-enabled": tr("启动时未启用拦截", "Launch opt-out inactive"),
      "not-running": tr("T3 未运行", "T3 is not running"),
    };
    const pfLabels: Record<string, string> = {
      managed: tr("已写入托管块", "Managed block present"),
      manual: tr("检测到手动配置", "Manual setting detected"),
      unconfigured: tr("未配置", "Unconfigured"),
      unreadable: tr("无法读取或托管块异常", "Unreadable or invalid managed block"),
    };
    const plLabels: Record<string, string> = {
      "locked-off": tr("策略锁定关闭产品遥测和 Relay 追踪", "Policy disables product telemetry and relay traces"),
      missing: tr("未找到策略文件", "No policy file"),
      "not-enforced": tr("策略未要求关闭", "Policy does not disable telemetry"),
      invalid: tr("策略文件无效", "Invalid policy file"),
      unreadable: tr("无法读取策略文件", "Policy file unreadable"),
    };
    const applied = runtime?.state === "applied" && !runtime?.restartRequired;
    const pendingRestart = runtime?.restartRequired === true;
    const rtLabel = pendingRestart ? tr("待重启生效", "Pending restart") : (runtime?.state ? rtLabels[runtime.state] : undefined) || unknown;
    const toggleLabel = tr("关闭官方遥测与账号追踪", "Disable official telemetry & account tracking");
    const restart = pendingRestart ? `<p class="hub-hint" style="margin:0">${esc(tr("当前任务结束后，完全退出 T3，再打开 T3 Code HUD 即可应用。", "After your current work finishes, quit T3 and reopen T3 Code HUD to apply."))}</p>` : "";
    const directPending = enabled && status?.profile === "unconfigured" ? `<p class="hub-hint" style="margin:0">${esc(tr("通过 HUD 启动时，会自动补齐直接打开官方 App 的设置。", "Starting through the HUD will also set up the opt-out for direct app launches."))}</p>` : "";
    const statusError = error || (status?.configurationError ? tr("HUD 配置无法读取", "HUD configuration is unreadable") : "");
    return `<section class="hub-set-sec" aria-labelledby="t3-hub-telemetry-title"><div class="hub-set-sec-title"><span id="t3-hub-telemetry-title">${esc(tr("T3 官方遥测", "Official Telemetry"))}</span><button type="button" class="hub-arc-btn" data-action="refresh-official-telemetry" ${isBusy ? "disabled" : ""}>${esc(tr("刷新", "Refresh"))}</button></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(toggleLabel)}</strong><small>${esc(tr("一次设置同时用于 HUD 启动和直接打开官方 App。多台电脑的用量汇总照常显示。", "Applies to HUD launches and direct launches of the official app. Usage totals across your connected devices remain available."))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-official-telemetry" aria-label="${esc(toggleLabel)}" aria-checked="${config ? enabled === true : "mixed"}" ${isBusy || !config ? "disabled" : ""}><span></span></button></div><div class="hub-set-foot"><div role="status"><span class="hub-badge"><span aria-hidden="true" style="color:${applied ? "#16a34a" : pendingRestart ? "#b45309" : "inherit"}">${applied || pendingRestart ? "●" : "○"}</span>${esc(rtLabel)}</span></div>${restart}${directPending}${statusError ? `<p class="hub-error" role="alert">${esc(statusError)}</p>` : ""}<details><summary>${esc(tr("查看详细状态", "View status details"))}</summary><p class="hub-hint">${esc(tr("直开官方 App", "Direct app launch"))} · ${esc((status?.profile ? pfLabels[status.profile] : undefined) || unknown)}<br>${esc(tr("系统策略文件", "System policy file"))} · ${esc((status?.policy ? plLabels[status.policy] : undefined) || unknown)}</p><p class="hub-hint">${esc(tr("运行状态依据本机桌面进程的关闭设置。HUD 启动会关闭官方遥测上报、账号哈希归因、本机 Relay 和 OTLP 导出。模型请求、手机活动通知和其他设备的 Relay 追踪走各自的通道。", "Runtime status is based on opt-out flags verified in this desktop process. HUD launches disable official telemetry reporting, hashed account attribution, local Relay tracing and OTLP export. Model requests, mobile activity notifications and Relay traces on other devices use separate channels."))}</p></details></div></section>`;
  }

  function activeProviderResourceContext(): { providers: readonly DrawerProviderResourceGroup[]; activeProv: DrawerProviderResourceGroup | null } {
    const providers = (Array.isArray(cache.providerResources?.providers) ? cache.providerResources.providers : []) as DrawerProviderResourceGroup[];
    const activeProv = providers.find((p) => p.id === state.providerResProvider) || providers[0] || null;
    if (activeProv && activeProv.id !== state.providerResProvider) state.providerResProvider = activeProv.id;
    return { providers, activeProv };
  }

  function renderResourcesListHtml(): string {
    const { providers, activeProv } = activeProviderResourceContext();
    const rawList: DrawerProviderResourceItem[] = activeProv && Array.isArray(activeProv[state.providerResKind]) ? activeProv[state.providerResKind] : [];
    const q = String(state.providerResQuery || "").trim().toLowerCase();
    const activeList = q ? rawList.filter((item) => `${item.name || ""} ${item.id || ""} ${item.description || ""}`.toLowerCase().includes(q)) : rawList;
    if (state.providerResLoading && !providers.length) {
      return `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(tr("正在读取本机提供方配置…", "Reading local provider configs…"))}</p></div>`;
    }
    if (errors.providerResources) {
      return `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(errorText(errors.providerResources))} ${button("refresh-provider-resources", tr("重试", "Retry"), { small: true })}</p></div>`;
    }
    if (!activeList.length) {
      return `<div class="hub-res-row"><p class="hub-hint" style="margin:0">${esc(q ? tr("没有匹配的资源条目。", "No matching resource items.") : tr("当前提供方暂无此类型配置条目。", "No configured items for this provider and category."))}</p></div>`;
    }
    return activeList
      .map((item) => {
        const syncFilesCount = Array.isArray(item.syncedFiles) ? item.syncedFiles.length : Number.isInteger(item.fileCount) ? (item.fileCount as number) : 0;
        const syncBadge = syncFilesCount > 1 ? `<span class="hub-badge">${esc(tr(`${syncFilesCount} 份配置`, `${syncFilesCount} files`))}</span>` : "";
        return `<div class="hub-res-row"><div class="hub-set-meta"><strong>${esc(item.name || item.id)}</strong>${item.description ? `<small class="hub-res-desc" title="${esc(item.description)}">${esc(item.description)}</small>` : ""}</div>${syncBadge}${item.readonly ? `<span class="hub-badge">${esc(tr("只读", "Read-only"))}</span>` : `<button type="button" role="switch" class="hub-switch" data-action="toggle-provider-resource" data-provider="${esc(item.provider)}" data-kind="${esc(item.kind)}" data-id="${esc(item.id)}" ${item.sourceFile ? `data-source-file="${esc(item.sourceFile)}"` : ""} ${item.sourceDir ? `data-source-dir="${esc(item.sourceDir)}"` : ""} aria-checked="${item.enabled === true}" aria-label="${esc(item.name || item.id)}"><span></span></button>`}</div>`;
      })
      .join("");
  }

  function renderResourcesListOnly(): void {
    const el = rt.settingsPanel?.querySelector?.("#t3-hub-resources-list");
    if (el) el.innerHTML = renderResourcesListHtml();
  }

  function renderResourcesPane(): string {
    const { providers, activeProv } = activeProviderResourceContext();
    const kinds: ReadonlyArray<[ProviderResourceKind, string]> = [
      ["mcp", "MCP"],
      ["skills", "Skills"],
      ["plugins", tr("插件", "Plugins")],
    ];
    const skillSyncRowHtml =
      state.providerResKind === "skills"
        ? `<div class="hub-set-sec"><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("同名 Skill 跨端同步开关", "Sync same-name skills across providers"))}</strong><small>${esc(tr("开启后，切换任一技能时会同步更新 Codex / OpenCode / Antigravity / Claude / Muse / Devin 中已安装的同名技能（未安装的端不新建文件）", "When on, toggling a skill syncs existing same-name copies across Codex, OpenCode, Antigravity, Claude, Muse, and Devin"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-skill-sync-all" aria-checked="${state.skillSyncAllProviders === true}" aria-label="${esc(tr("同名 Skill 跨端同步开关", "Sync same-name skills across providers"))}"><span></span></button></div></div>`
        : "";
    return `<p class="hub-plug-subtitle">${esc(tr("独立读取 6 端提供方原生 CLI 配置，双向联动启停，不负责新增或删除。", "Reads native local CLI configs across 6 providers directly; toggle on/off without altering unrelated files."))}</p><div class="hub-res-toolbar"><div class="hub-set-pills">${providers
      .map((p) => {
        const total = (p.counts?.mcp || 0) + (p.counts?.skills || 0) + (p.counts?.plugins || 0);
        return `<button type="button" class="hub-set-pill ${p.id === state.providerResProvider ? "is-active" : ""}" data-action="provider-res-tab" data-provider="${esc(p.id)}">${esc(p.label)} (${total})</button>`;
      })
      .join("")}</div><div class="hub-res-controls"><div class="hub-res-seg" role="group" aria-label="${esc(tr("资源类型", "Resource category"))}">${kinds.map(([k, lbl]) => `<button type="button" class="${k === state.providerResKind ? "is-active" : ""}" data-action="provider-res-kind" data-kind="${esc(k)}">${esc(lbl)} (${activeProv?.counts?.[k] ?? 0})</button>`).join("")}</div><div class="hub-res-search">${icon("search", 13)}<input class="hub-input" name="providerResQuery" data-action="provider-res-search" value="${esc(state.providerResQuery)}" placeholder="${esc(tr("搜索资源名称或路径…", "Search resources by name or path…"))}" aria-label="${esc(tr("搜索资源", "Search resources"))}"></div></div></div>${skillSyncRowHtml}<div id="t3-hub-resources-list" class="hub-set-sec">${renderResourcesListHtml()}</div>`;
  }

  function renderPluginsCatalogHtml(): string {
    const data = cache.hubPlugins;
    const catalog = Array.isArray(data?.catalog) ? data.catalog : [];
    const rawQuery = String(state.hubPluginSearchQuery || "").trim().toLowerCase();
    const filteredCatalog = rawQuery
      ? catalog.filter((p) => `${p.displayName || ""} ${p.name || ""} ${p.id || ""} ${p.author || ""} ${p.category || ""} ${p.description || ""} ${p.descriptionEn || ""}`.toLowerCase().includes(rawQuery))
      : catalog;
    if (state.hubPluginsLoading && !data) return loading();
    if (!filteredCatalog.length) {
      return `<p class="hub-hint">${esc(rawQuery ? tr("没有匹配的市场插件。", "No matching marketplace plugins.") : tr("暂无可发现的官方插件。", "No marketplace plugins available."))}</p>`;
    }
    return `<div class="hub-plug-grid">${filteredCatalog
      .map((p) => {
        const desc = state.lang === "en" ? p.descriptionEn || p.description : p.description || p.descriptionEn;
        const safeRepo = sanitizeHttpsUrl(p.repoUrl);
        const isBusy = isPluginBusy(p.id);
        const highlighted = state.pluginHighlightId === p.id;
        const actionBtn = p.installed
          ? p.enabled
            ? `<button type="button" class="hub-arc-btn" disabled>${esc(tr("已安装", "Installed"))}</button>`
            : `<button type="button" class="hub-arc-btn hub-plug-install-btn" data-action="hub-plugin-enable" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("启用", "Enable"))}</button>`
          : `<button type="button" class="hub-arc-btn hub-plug-install-btn" data-action="hub-plugin-install" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${isBusy ? spinner() : ""}${esc(tr("安装", "Install"))}</button>`;
        return `<article class="hub-plug-card ${highlighted ? "is-highlighted" : ""}" data-catalog-plugin="${esc(p.id)}"><div><div class="hub-plug-card-head"><span class="hub-plug-icon">${icon(p.icon || "puzzle", 16)}</span><div class="hub-grow"><div class="hub-plug-name">${esc(p.displayName || p.name || p.id)}</div><div class="hub-plug-tags">${p.author ? `<span class="hub-badge">${esc(p.author)}</span>` : ""}${p.category ? `<span class="hub-badge">${esc(p.category)}</span>` : ""}</div></div></div>${desc ? `<p class="hub-plug-desc" style="margin-top:9px">${esc(desc)}</p>` : ""}</div><div class="hub-plug-foot">${safeRepo ? `<a class="hub-plug-repo" href="${esc(safeRepo)}" target="_blank" rel="noopener noreferrer">${esc(tr("源码 ↗", "Source ↗"))}</a>` : "<span></span>"}${actionBtn}</div></article>`;
      })
      .join("")}</div>`;
  }

  function renderPluginsCatalogOnly(): void {
    const el = rt.settingsPanel?.querySelector?.("#t3-hub-plugins-market-grid");
    if (el) el.innerHTML = renderPluginsCatalogHtml();
  }

  function renderPluginsPane(): string {
    const data = cache.hubPlugins;
    const installed = Array.isArray(data?.installed) ? data.installed : [];
    const host = rt.pluginHost();
    const highlightBanner =
      state.pluginHighlightId && !host.isMounted(state.pluginHighlightId)
        ? `<div class="hub-plug-banner" role="status"><span>${esc(tr("需要「T3 Hub 记忆引擎」插件：请点击下方卡片上的「安装」，零重启即时加载。", "Requires the T3 Hub Memory plugin: click Install below for zero-restart hot reload."))}</span></div>`
        : "";
    const installedHtml =
      state.hubPluginsLoading && !data
        ? `<p class="hub-hint">${esc(tr("正在读取插件状态…", "Loading plugins…"))}</p>`
        : errors.hubPlugins
          ? inlineError(errors.hubPlugins, "hub-plugins-refresh")
          : !installed.length
            ? `<div class="hub-plug-empty-box"><strong>${esc(tr("还没有已安装插件", "No plugins installed yet"))}</strong><span>${esc(tr("从下方官方市场一键安装，或输入本地插件目录路径安装。", "Install with one click from the official marketplace below, or enter a local plugin folder path."))}</span></div>`
            : `<div class="hub-plug-installed-list">${installed
                .map((p) => {
                  const desc = state.lang === "en" ? p.descriptionEn || p.description : p.description || p.descriptionEn;
                  const isMounted = host.isMounted(p.id);
                  const tabId = p.enabled && isMounted ? rt.pluginSettingsTabId(p.id) : "";
                  const isBusy = isPluginBusy(p.id);
                  const loadErr = isMounted ? "" : state.pluginLoadErrors[p.id] || (p.enabled && p.hasUi ? tr("热加载未完成", "Hot-reload did not complete") : "");
                  const errHtml = loadErr ? `<div class="hub-plug-err" role="alert">${icon("info", 12)}<span>${esc(loadErr)}</span></div>` : "";
                  const retryBtn = loadErr ? `<button type="button" class="hub-arc-btn is-primary" data-action="retry-hub-plugin" data-plugin-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("重试加载", "Retry load"))}</button>` : "";
                  return `<article class="hub-plug-installed-card" data-plugin-id="${esc(p.id)}"><div class="hub-plug-installed-main"><span class="hub-plug-icon">${icon(p.icon || "puzzle", 16)}</span><div class="hub-grow"><div class="hub-plug-name">${esc(p.displayName || p.name || p.id)}</div><div class="hub-plug-tags"><span class="hub-badge is-mono">v${esc(p.version || "0.0.0")}</span>${p.author ? `<span class="hub-badge">${esc(p.author)}</span>` : ""}${p.category ? `<span class="hub-badge">${esc(p.category)}</span>` : ""}${p.official ? `<span class="hub-badge">${esc(tr("官方", "Official"))}</span>` : ""}</div>${desc ? `<p class="hub-plug-desc" style="margin-top:6px">${esc(desc)}</p>` : ""}${errHtml}</div></div><div class="hub-plug-installed-actions">${retryBtn}${tabId ? `<button type="button" class="hub-arc-btn" data-action="hub-plugin-open-settings" data-tab="${esc(tabId)}" ${isBusy ? "disabled" : ""}>${esc(tr("打开设置", "Open settings"))}</button>` : ""}<button type="button" role="switch" class="hub-switch" data-action="hub-plugin-toggle" data-id="${esc(p.id)}" aria-checked="${p.enabled === true}" aria-label="${esc(tr(`启用或停用 ${p.displayName || p.name || p.id}`, `Toggle ${p.displayName || p.name || p.id}`))}" ${isBusy ? "disabled" : ""}><span></span></button><button type="button" class="hub-arc-btn is-danger" data-action="hub-plugin-uninstall" data-id="${esc(p.id)}" ${isBusy ? "disabled" : ""}>${esc(tr("卸载", "Uninstall"))}</button></div></article>`;
                })
                .join("")}</div>`;
    return `${highlightBanner}<p class="hub-plug-subtitle">${esc(tr("T3 Hub 核心与插件分离，按需安装并热加载；停用或卸载即时释放内存，绝不删除本地数据。", "T3 Hub separates core and plugins for on-demand hot reload. Disabling or uninstalling frees memory immediately without deleting local data."))}</p><div class="hub-plug-install-bar"><div class="hub-plug-install-wrap">${icon("search", 13)}<input class="hub-input" name="hubPluginInstallInput" value="${esc(state.hubPluginInstallInput)}" placeholder="${esc(tr("输入本地含 plugin.json 的文件夹路径，或搜索市场插件", "Enter local plugin folder path with plugin.json, or plugin ID"))}" aria-label="${esc(tr("本地插件路径或 ID", "Local plugin path or ID"))}"></div><button type="button" class="hub-btn hub-primary" data-action="hub-plugin-install-input" ${anyPluginBusy() ? "disabled" : ""}>${esc(tr("安装插件", "Install plugin"))}</button></div><div class="hub-plug-sec-head"><h3>${esc(tr("已安装", "Installed"))} <span class="hub-badge">${installed.length}</span></h3></div>${installedHtml}<div class="hub-plug-sec-head" style="margin-top:6px"><h3>${esc(tr("发现", "Discover"))}</h3><span class="hub-plug-sec-sub">${esc(tr("T3 Hub 官方市场", "T3 Hub Official Marketplace"))}</span></div><div class="hub-search" style="margin:0">${icon("search", 13)}<input class="hub-input" name="hubPluginSearchQuery" data-action="plugin-market-search" value="${esc(state.hubPluginSearchQuery)}" placeholder="${esc(tr("搜索市场插件名称、作者或描述…", "Search marketplace plugins…"))}" aria-label="${esc(tr("搜索市场插件", "Search marketplace plugins"))}"></div><div id="t3-hub-plugins-market-grid">${renderPluginsCatalogHtml()}</div>`;
  }

  function renderHubSettingsPanel(): void {
    const settingsPanel = rt.settingsPanel;
    if (!settingsPanel || rt.disposed) return;
    settingsPanel.hidden = !state.hubSettingsOpen;
    if (!state.hubSettingsOpen) return;
    const activeTab = state.hubSettingsTab;
    const ver = updater.currentHudVersion();
    const pluginNavEntries = [...rt.settingsTabs().values()];
    const activePluginTab = rt.settingsTabs().get(activeTab) || null;
    const tabTitles: Record<string, string> = { general: tr("常规设置", "General"), resources: tr("资源库", "Resources"), plugins: tr("插件", "Plugins") };
    const currentTitle = activePluginTab ? (typeof activePluginTab.label === "function" ? activePluginTab.label() : activePluginTab.label || activePluginTab.id) : tabTitles[activeTab] || tabTitles.general || "";
    const sidebarHtml = `<div class="hub-set-brand"><span class="hub-set-brand-mark">${icon("hub", 14)}</span><div class="hub-set-brand-row"><div class="hub-set-brand-name">T3 Hub</div><span class="hub-set-brand-ver">${esc(ver ? `v${ver}` : "v3")}</span></div></div><div class="hub-set-nav-group"><div class="hub-set-nav-label">${esc(tr("使用", "USE"))}</div><button type="button" class="hub-set-nav-item ${activeTab === "general" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="general">${icon("settings", 14)}<span>${esc(tr("常规设置", "General"))}</span></button><button type="button" class="hub-set-nav-item ${activeTab === "resources" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="resources">${icon("layers", 14)}<span>${esc(tr("资源库", "Resources"))}</span></button></div><div class="hub-set-nav-group"><div class="hub-set-nav-label">${esc(tr("扩展", "EXTENSIONS"))}</div><button type="button" class="hub-set-nav-item ${activeTab === "plugins" ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="plugins">${icon("puzzle", 14)}<span>${esc(tr("插件", "Plugins"))}</span></button>${pluginNavEntries
      .map((t) => {
        const lbl = typeof t.label === "function" ? t.label() : t.label || t.id;
        return `<button type="button" class="hub-set-nav-item ${activeTab === t.id ? "is-active" : ""}" data-action="hub-settings-tab" data-tab="${esc(t.id)}" data-plugin-nav="${esc(t.pluginId)}">${icon(t.icon || "puzzle", 14)}<span>${esc(lbl)}</span><span class="hub-set-nav-dot" aria-hidden="true"></span></button>`;
      })
      .join("")}</div>`;
    const topActions =
      activeTab === "plugins"
        ? `<button type="button" class="hub-arc-btn" data-action="hub-plugins-open-dir">${icon("folder", 12)}<span>${esc(tr("插件目录", "Plugins folder"))}</span></button><button type="button" class="hub-arc-btn" data-action="hub-plugins-refresh">${icon("refresh", 12)}<span>${esc(tr("刷新", "Refresh"))}</span></button><button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>`
        : activeTab === "resources"
          ? `<button type="button" class="hub-arc-btn" data-action="refresh-provider-resources">${icon("refresh", 12)}<span>${esc(tr("刷新", "Refresh"))}</span></button><button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>`
          : `<button type="button" class="hub-arc-btn" data-action="close-hub-settings">${esc(tr("关闭", "Close"))}</button>`;
    const topbarHtml = `<div class="hub-set-crumb"><span>${esc(tr("设置", "Settings"))}</span><span>/</span><strong>${esc(currentTitle)}</strong></div><div class="hub-set-top-actions">${topActions}</div>`;
    const controlsHtml = `<section class="hub-set-sec"><div class="hub-set-sec-title"><span>${esc(tr("桌面控件与升级守护", "Desktop controls & upgrade guardian"))}</span></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("右侧详情栏交付物", "Sidebar artifacts"))}</strong><small>${esc(tr("在 T3 原生右侧详情栏底部内嵌显示当前会话产物，支持直接打开与选择打开方式", "Show current session artifacts inline at the bottom of the native T3 sidebar, with Open & Open With"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-artifact-dock-setting" aria-checked="${state.artifactDockEnabled === true}" aria-label="${esc(tr("右侧详情栏交付物", "Sidebar artifacts"))}"><span></span></button></div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(tr("T3 升级自动防掉线守护", "T3 upgrade auto-reattach guardian"))}</strong><small>${esc(tr("零 CPU 监听 T3 升级与冷启动，仅空闲冷启动时自动重挂 HUD，绝不中断对话", "Zero-CPU WatchPaths guard; auto-reattaches only on idle cold boot"))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-guardian" aria-checked="${cache.guardian?.enabled === true}" ${state.guardianUpdating ? "disabled" : ""} aria-label="${esc(tr("T3 升级自动防掉线守护", "T3 upgrade auto-reattach guardian"))}"><span></span></button></div></section>`;
    const sidebarNode = settingsPanel.querySelector?.("#t3-hub-settings-sidebar");
    const topbarNode = settingsPanel.querySelector?.("#t3-hub-settings-topbar");
    const generalPane = settingsPanel.querySelector?.("#t3-hub-settings-general-pane") as HTMLElement | null;
    const resourcesPane = settingsPanel.querySelector?.("#t3-hub-settings-resources-pane") as HTMLElement | null;
    const pluginsPane = settingsPanel.querySelector?.("#t3-hub-settings-plugins-pane") as HTMLElement | null;
    if (sidebarNode) sidebarNode.innerHTML = sidebarHtml;
    if (topbarNode) topbarNode.innerHTML = topbarHtml;
    if (generalPane) {
      generalPane.hidden = activeTab !== "general";
      if (activeTab === "general") generalPane.innerHTML = renderOfficialTelemetry() + renderPromptSettings() + updater.renderHudUpdateSection() + controlsHtml;
    }
    if (resourcesPane) {
      resourcesPane.hidden = activeTab !== "resources";
      if (activeTab === "resources") resourcesPane.innerHTML = renderResourcesPane();
    }
    if (pluginsPane) {
      pluginsPane.hidden = activeTab !== "plugins";
      if (activeTab === "plugins") pluginsPane.innerHTML = renderPluginsPane();
    }
    for (const [tid, tab] of rt.settingsTabs().entries()) {
      const pane = tab.paneEl || rt.ensurePluginSettingsPane(tid, tab.pluginId);
      if (pane) {
        tab.paneEl = pane;
        pane.hidden = activeTab !== tid;
        if (activeTab === tid) {
          try {
            tab.render?.(pane);
          } catch {
            // ignore plugin render error
          }
        }
      }
    }
  }

  return {
    ...updater,
    loadPromptSettings,
    updatePromptSettings,
    resolveSettingsTab,
    setHubSettingsOpen,
    activateSettingsTab,
    loadProviderResources,
    toggleProviderResourceItem,
    loadGuardianStatus,
    toggleGuardian,
    loadHubPlugins,
    installHubPlugin,
    installHubPluginFromInput,
    toggleHubPluginEnabled,
    retryHubPluginLoad,
    uninstallHubPlugin,
    refreshOfficialTelemetry,
    renderResourcesListOnly,
    renderPluginsCatalogOnly,
    renderHubSettingsPanel,
  };
}
