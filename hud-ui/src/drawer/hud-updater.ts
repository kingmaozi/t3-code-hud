import type { HudUpdateCheckResponse } from "../generated/protocol";
import { copyText, esc, storageGet, storageSet } from "./helpers";
import type {
  DrawerRuntime,
  HudUpdateApplyResponse,
  HudUpdateBroadcastDetail,
  HudUpdateCacheEntry,
  HudUpdateConfigResponse,
} from "./types";

const HUD_UPDATE_STABLE_RE = /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/;
const HUD_UPDATE_RELEASE_URL_RE = /^https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases(?:\/|$)/;
const HUD_UPDATE_DEFAULT_RELEASES_URL = "https://github.com/kingmaozi/t3-code-hud/releases";
const HUD_UPDATE_MANUAL_CMD = "git pull --ff-only && cargo build --release --locked --manifest-path rust/Cargo.toml -p t3-cli && bash ./install.sh";
const HUD_UPDATE_BG_CHECK_KEY = "t3-hub-update-bg-check-v1";
const HUD_UPDATE_BG_DELAY_MS = 15000;
const HUD_UPDATE_BG_INTERVAL_MS = 21600000;
const HUD_UPDATE_BG_FAIL_BACKOFF_MS = 1800000;
const HUD_UPDATE_CACHE_STATUSES = new Set(["current", "available", "recoverable", "unsupported", "error"]);

export interface HudUpdaterDeps {
  readonly renderHubSettingsPanel: () => void;
  readonly setHubSettingsOpen: (open: boolean, tab?: string | null) => void;
}

export interface HudUpdaterModule {
  readHudUpdateCache: () => HudUpdateCacheEntry | null;
  restoreHudUpdateCache: () => HudUpdateCacheEntry | null;
  sanitizeHudReleaseUrl: (url: unknown) => string;
  currentHudVersion: () => string;
  onExternalHudUpdateState: (event: Event) => void;
  renderHudUpdatePill: () => void;
  renderHudUpdateSection: () => string;
  loadHudUpdateConfig: (opts?: { triggerAuto?: boolean }) => Promise<HudUpdateConfigResponse | null>;
  setAutoHotUpdate: (enabled: boolean) => Promise<void>;
  maybeTriggerAutoHotUpdate: () => Promise<HudUpdateApplyResponse | null>;
  checkHudUpdate: (opts?: { background?: boolean }) => Promise<HudUpdateCheckResponse | null>;
  applyHudUpdate: (expectedVersion: string, recovering?: boolean, opts?: { silent?: boolean; auto?: boolean }) => Promise<HudUpdateApplyResponse | null>;
  handleHudUpdatePillClick: () => Promise<HudUpdateApplyResponse | null> | void;
  copyHudUpdateCommand: () => Promise<void>;
  scheduleHudUpdateCheck: (initialCheck?: boolean, lastResult?: HudUpdateCheckResponse | null) => void;
}

export function createHudUpdater(rt: DrawerRuntime, deps: HudUpdaterDeps): HudUpdaterModule {
  const { state, tr, spinner, toast, errorText, later, cancelTimer, hubRpc } = rt;

  function sanitizeHudReleaseUrl(url: unknown): string {
    if (typeof url !== "string") return "";
    const t = url.trim();
    if (!t || /[\s"'<>\\]/.test(t) || !HUD_UPDATE_RELEASE_URL_RE.test(t)) return "";
    if (typeof URL === "function") {
      try {
        const p = new URL(t);
        return p.protocol === "https:" && p.hostname === "github.com" && !p.port && !p.username && !p.password && /^\/kingmaozi\/t3-code-hud\/releases(?:\/|$)/.test(p.pathname) ? p.href : "";
      } catch {
        return "";
      }
    }
    return !t.includes("..") && /^https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases(?:\/[^\s"'<>\\?#]*)?(?:\?[^\s"'<>\\#]*)?(?:#[^\s"'<>\\]*)?$/.test(t) ? t : "";
  }

  function currentHudVersion(): string {
    return typeof window.__t3HudReleaseVersion === "string" && window.__t3HudReleaseVersion.trim() ? window.__t3HudReleaseVersion.trim() : state.hudUpdateVersion || "";
  }

  function readHudUpdateCache(): HudUpdateCacheEntry | null {
    const raw = storageGet(HUD_UPDATE_BG_CHECK_KEY);
    if (!raw) return null;
    try {
      const p = JSON.parse(raw) as Record<string, unknown>;
      const checkedAt = Number(p?.checkedAt);
      if (!p || typeof p !== "object" || Array.isArray(p) || !Number.isFinite(checkedAt) || checkedAt <= 0 || typeof p.ok !== "boolean") return null;
      const installedVersion = typeof p.installedVersion === "string" && HUD_UPDATE_STABLE_RE.test(p.installedVersion) ? p.installedVersion : "";
      const status = typeof p.status === "string" && HUD_UPDATE_CACHE_STATUSES.has(p.status) ? p.status : p.ok ? "" : "error";
      const availableVersion = typeof p.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(p.availableVersion) ? p.availableVersion : "";
      if (!status || ((status === "available" || status === "recoverable") && !availableVersion)) return null;
      return { checkedAt, installedVersion, ok: p.ok, status, availableVersion, releaseUrl: sanitizeHudReleaseUrl(p.releaseUrl) };
    } catch {
      return null;
    }
  }

  function writeHudUpdateCache(e: Partial<HudUpdateCacheEntry>): void {
    storageSet(
      HUD_UPDATE_BG_CHECK_KEY,
      JSON.stringify({
        checkedAt: Number.isFinite(e.checkedAt) && (e.checkedAt as number) > 0 ? e.checkedAt : Date.now(),
        installedVersion: HUD_UPDATE_STABLE_RE.test(String(e.installedVersion || "")) ? String(e.installedVersion) : "",
        ok: e.ok === true,
        status: e.status && HUD_UPDATE_CACHE_STATUSES.has(e.status) ? e.status : e.ok ? "current" : "error",
        availableVersion: HUD_UPDATE_STABLE_RE.test(String(e.availableVersion || "")) ? String(e.availableVersion) : "",
        releaseUrl: sanitizeHudReleaseUrl(e.releaseUrl),
      }),
    );
  }

  function clearHudUpdateCache(): void {
    try {
      localStorage.removeItem(HUD_UPDATE_BG_CHECK_KEY);
    } catch {
      storageSet(HUD_UPDATE_BG_CHECK_KEY, "");
    }
  }

  function emitHudUpdateState(override: HudUpdateBroadcastDetail | null = null): void {
    if (typeof window.dispatchEvent !== "function" || typeof CustomEvent !== "function") return;
    try {
      window.dispatchEvent(
        new CustomEvent("t3-hud-update-state", {
          detail: override || {
            source: "drawer",
            status: state.hudUpdateStatus,
            busy: state.hudUpdateBusy,
            busyKind: state.hudUpdateBusyKind,
            currentVersion: currentHudVersion(),
            availableVersion: state.hudUpdateAvailableVersion,
            releaseUrl: state.hudUpdateReleaseUrl,
            errorCode: state.hudUpdateErrorCode,
            failedAction: state.hudUpdateFailedAction,
          },
        }),
      );
    } catch {
      // ignore
    }
  }

  function restoreHudUpdateCache(): HudUpdateCacheEntry | null {
    if (rt.disposed) return null;
    const c = readHudUpdateCache();
    const installed = currentHudVersion();
    const elapsed = c ? Date.now() - c.checkedAt : -1;
    if (!c || !installed || c.installedVersion !== installed || elapsed < 0) return null;
    if (c.ok === true && elapsed < HUD_UPDATE_BG_INTERVAL_MS) {
      state.hudUpdateStatus = c.status;
      state.hudUpdateAvailableVersion = c.status === "current" ? "" : c.availableVersion;
      state.hudUpdateReleaseUrl = c.status === "current" ? "" : c.releaseUrl;
      state.hudUpdateErrorCode = "";
      state.hudUpdateFailedAction = "";
      state.hudUpdateCheckedAt = c.checkedAt;
      renderHudUpdatePill();
      if (c.status !== "current") {
        if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
        emitHudUpdateState();
      }
      return c;
    }
    return c.ok === false && elapsed < HUD_UPDATE_BG_FAIL_BACKOFF_MS ? c : null;
  }

  function setStagedVersion(version: string): void {
    clearHudUpdateCache();
    state.hudUpdateStatus = "staged";
    state.hudUpdateAvailableVersion = version;
    state.hudUpdateReleaseUrl = "";
    state.hudUpdateErrorCode = "";
    state.hudUpdateFailedAction = "";
  }

  function onExternalHudUpdateState(event: Event): void {
    if (rt.disposed) return;
    const d = (event as CustomEvent<Record<string, unknown>>)?.detail;
    if (!d || typeof d !== "object" || d.source === "drawer") return;
    if (d.status === "staged" && (typeof d.availableVersion !== "string" || !HUD_UPDATE_STABLE_RE.test(d.availableVersion))) return;
    state.hudUpdateBusy = d.busy === true;
    state.hudUpdateBusyKind = state.hudUpdateBusy ? String(d.busyKind || "") : "";
    if (typeof d.currentVersion === "string" && d.currentVersion.trim()) state.hudUpdateVersion = d.currentVersion.trim();
    if (!state.hudUpdateBusy && typeof d.status === "string" && d.status) {
      state.hudUpdateStatus = d.status;
      state.hudUpdateAvailableVersion = typeof d.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(d.availableVersion) ? d.availableVersion : "";
      state.hudUpdateReleaseUrl = sanitizeHudReleaseUrl(d.releaseUrl);
      state.hudUpdateErrorCode = typeof d.errorCode === "string" ? d.errorCode : "";
      state.hudUpdateFailedAction = typeof d.failedAction === "string" ? d.failedAction : "";
      state.hudUpdateCheckedAt = Date.now();
      if (d.status === "staged") {
        setStagedVersion(state.hudUpdateAvailableVersion);
      } else if (d.status === "updated" || d.status === "recovered") {
        state.hudUpdateAvailableVersion = "";
        state.hudUpdateReleaseUrl = "";
        clearHudUpdateCache();
      } else if (["current", "available", "recoverable", "unsupported"].includes(d.status)) {
        writeHudUpdateCache({
          checkedAt: state.hudUpdateCheckedAt,
          installedVersion: currentHudVersion(),
          ok: true,
          status: d.status,
          availableVersion: d.status === "current" ? "" : state.hudUpdateAvailableVersion,
          releaseUrl: d.status === "current" ? "" : state.hudUpdateReleaseUrl,
        });
      }
    } else if (state.hudUpdateBusy && typeof d.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(d.availableVersion)) {
      state.hudUpdateAvailableVersion = d.availableVersion;
    }
    renderHudUpdatePill();
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
  }

  function renderHudUpdatePill(): void {
    const updateHandle = rt.updateHandle;
    if (!updateHandle || rt.disposed) return;
    const applying = state.hudUpdateBusy && (state.hudUpdateBusyKind === "apply" || state.hudUpdateBusyKind === "recover");
    const status = state.hudUpdateStatus;
    const av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "";
    const setPill = (cls: string, html: string, title: string, disabled = false): void => {
      updateHandle.hidden = false;
      updateHandle.setAttribute("aria-disabled", String(disabled));
      updateHandle.classList.add(cls);
      updateHandle.innerHTML = html;
      updateHandle.title = title;
      updateHandle.setAttribute("aria-label", title);
      rt.placeTitleControls();
    };
    updateHandle.classList.remove("is-available", "is-recoverable", "is-manual");
    if (applying) {
      const rec = state.hudUpdateBusyKind === "recover";
      const lbl = rec ? tr("恢复中...", "Recovering...") : tr("更新中...", "Updating...");
      setPill(rec ? "is-recoverable" : "is-available", `${spinner()}<span>${esc(lbl)}</span>`, lbl, true);
      return;
    }
    updateHandle.setAttribute("aria-disabled", "false");
    if (status === "available" && av) {
      setPill("is-available", `<span>${esc(`↑ v${av}`)}</span>`, tr(`点击零重启热更新至 v${av}`, `Click to hot-update to v${av} without restarting`));
      return;
    }
    if (status === "recoverable") {
      setPill("is-recoverable", `<span>${esc(tr("↻ 恢复更新", "↻ Recover update"))}</span>`, tr("点击恢复上次中断的 HUD 更新", "Click to recover the interrupted HUD update"));
      return;
    }
    if (status === "unsupported") {
      setPill("is-manual", `<span>${esc(av ? `↑ v${av}` : tr("↑ 新版本", "↑ Update"))}</span>`, tr("发现新版本（无热更包），点击打开设置查看升级指引", "New version available (no hot bundle); click for upgrade instructions"));
      return;
    }
    updateHandle.hidden = true;
    updateHandle.innerHTML = "";
    updateHandle.title = "";
    updateHandle.removeAttribute("aria-label");
    rt.placeTitleControls();
  }

  function hudUpdateStatusText(): string {
    const av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "";
    const ver = currentHudVersion();
    if (state.hudUpdateBusy) {
      return state.hudUpdateBusyKind === "recover"
        ? tr("正在恢复上次中断的更新…", "Recovering interrupted update…")
        : state.hudUpdateBusyKind === "apply"
          ? tr("正在执行零重启热加载更新…", "Applying zero-restart hot update…")
          : tr("正在检查更新…", "Checking for updates…");
    }
    const errTexts: Record<string, string> = {
      UPDATE_BUSY: tr("另一个更新正在进行，请稍后重试。", "Another update is in progress. Please try again shortly."),
      UPDATE_CHANGED: tr("可用版本已变更，请重新检查更新。", "The available release changed. Check for updates again."),
      UPDATE_INVALID: tr("更新包未通过校验，请重新检查更新。", "The update package failed verification. Check again."),
      HUD_UNAVAILABLE: tr("暂时无法连接或热更新 HUD，请稍后重试。", "HUD update service is currently unavailable. Try again later."),
      UPDATE_UNAVAILABLE: tr("暂时无法连接或热更新 HUD，请稍后重试。", "HUD update service is currently unavailable. Try again later."),
    };
    const byStatus: Record<string, string> = {
      available: av ? tr(`发现新版本 v${av}，支持零重启热加载。`, `New version v${av} is available for zero-restart hot reload.`) : tr("发现可用热更新版本。", "A hot-reload update is available."),
      recoverable: tr("检测到上次中断的更新，可一键恢复到先前版本。", "An interrupted update was detected and can be recovered safely."),
      unsupported: tr(`发现新版本${av ? ` v${av}` : ""}，但该版本暂无热更包；可通过下方命令或 GitHub Release 手动升级。`, `New version${av ? ` v${av}` : ""} has no hot-update package; upgrade via the CLI command or GitHub Releases below.`),
      current: tr("当前已是最新版本。", "You are on the latest version."),
      staged: tr(`已下载并暂存 v${av} 全量包，将在 T3 空闲时自动升级，无需手动操作。`, `The full v${av} package is downloaded and staged. It will install automatically when T3 is idle. No action is needed.`),
      updated: tr(`已热更新至${ver ? ` v${ver}` : "最新版本"}，无需重启 T3。`, `Hot-updated to${ver ? ` v${ver}` : " the latest version"} without restarting T3.`),
      recovered: tr("已恢复上次中断的更新。", "The interrupted update was recovered."),
      error: errTexts[state.hudUpdateErrorCode] || (state.hudUpdateFailedAction === "apply" ? tr("热更新未完成，原有文件已保留。", "Hot update did not complete; previous files were kept.") : tr("检查更新失败，请稍后重试。", "Could not check for updates. Please try again later.")),
    };
    return byStatus[state.hudUpdateStatus] || tr("尚未检查更新。", "Not checked yet.");
  }

  function renderHudUpdateSection(): string {
    const ver = currentHudVersion();
    const av = HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ? state.hudUpdateAvailableVersion : "";
    const safeUrl = sanitizeHudReleaseUrl(state.hudUpdateReleaseUrl) || HUD_UPDATE_DEFAULT_RELEASES_URL;
    const st = state.hudUpdateStatus;
    const toggleLabel = tr("发现热更版本时空闲自动热加载", "Auto hot-reload on idle when available");
    const btns: string[] = [];
    if (st === "available" && av) btns.push(`<button type="button" class="hub-arc-btn is-primary" data-action="hud-update-apply" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr(`立即热更新至 v${av}`, `Hot-update to v${av}`))}</button>`);
    else if (st === "recoverable") btns.push(`<button type="button" class="hub-arc-btn is-primary" data-action="hud-update-apply" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr("恢复更新", "Recover update"))}</button>`);
    else if (st === "unsupported") {
      btns.push(`<button type="button" class="hub-arc-btn" data-action="hud-update-copy-cmd">${esc(tr("复制升级命令", "Copy upgrade command"))}</button>`);
      btns.push(`<a class="hub-update-link" data-hud-update-release href="${esc(safeUrl)}" target="_blank" rel="noopener noreferrer">${esc(tr("查看 GitHub Release", "View GitHub Release"))}</a>`);
    }
    return `<section id="t3-hub-update-section" class="hub-set-sec" tabindex="-1" aria-labelledby="t3-hub-update-title"><div class="hub-set-sec-title"><span id="t3-hub-update-title">${esc(tr("HUD 版本与热更新", "HUD Version & Hot Reload"))}</span><div style="display:flex;align-items:center;gap:6px"><span class="hub-badge">${esc(ver ? `v${ver}` : tr("版本未知", "Unknown"))}</span><button type="button" class="hub-arc-btn" data-action="hud-update-check" ${state.hudUpdateBusy ? "disabled" : ""}>${esc(tr("检查更新", "Check for updates"))}</button></div></div><div class="hub-set-row"><div class="hub-set-meta"><strong role="status">${esc(hudUpdateStatusText())}</strong>${st === "unsupported" ? `<small><code>${esc(HUD_UPDATE_MANUAL_CMD)}</code></small>` : ""}</div>${btns.length ? `<div class="hub-update-actions">${btns.join("")}</div>` : ""}</div><div class="hub-set-row"><div class="hub-set-meta"><strong>${esc(toggleLabel)}</strong><small>${esc(tr("默认开启。仅在空闲（抽屉与设置均关闭、窗口可见）且新版本支持热更包时自动静默热加载，绝不重启 T3。", "On by default. Silently hot-reloads compatible updates only while idle (drawer and settings closed, window visible), never restarting T3."))}</small></div><button type="button" role="switch" class="hub-switch" data-action="toggle-auto-hot-update" aria-label="${esc(toggleLabel)}" aria-checked="${state.autoHotUpdate === true}" ${state.autoHotUpdateSaving ? "disabled" : ""}><span></span></button></div></section>`;
  }

  async function loadHudUpdateConfig({ triggerAuto = true } = {}): Promise<HudUpdateConfigResponse | null> {
    if (rt.disposed) return null;
    if (rt.hudUpdateConfigLoading) return rt.hudUpdateConfigLoading as Promise<HudUpdateConfigResponse | null>;
    const ver = rt.hudUpdateConfigVersion;
    let run: Promise<HudUpdateConfigResponse | null> | null = null;
    run = (async (): Promise<HudUpdateConfigResponse | null> => {
      try {
        const res = (await hubRpc("hub:update:config:get", {})) as HudUpdateConfigResponse | null;
        if (rt.disposed || ver !== rt.hudUpdateConfigVersion) return res || null;
        if (typeof res?.currentVersion === "string" && res.currentVersion.trim()) state.hudUpdateVersion = res.currentVersion.trim();
        if (res?.ok === true && typeof res.autoHotUpdate === "boolean") {
          state.autoHotUpdate = res.autoHotUpdate;
          state.autoHotUpdateLoaded = true;
          if (state.hudUpdateStatus === "idle") restoreHudUpdateCache();
          if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
          if (triggerAuto) void maybeTriggerAutoHotUpdate();
          return res;
        }
        state.autoHotUpdate = false;
        state.autoHotUpdateLoaded = false;
        if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
        return res || null;
      } catch {
        if (!rt.disposed && ver === rt.hudUpdateConfigVersion) {
          state.autoHotUpdate = false;
          state.autoHotUpdateLoaded = false;
          if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
        }
        return null;
      } finally {
        if (rt.hudUpdateConfigLoading === run) rt.hudUpdateConfigLoading = null;
      }
    })();
    rt.hudUpdateConfigLoading = run;
    return run;
  }

  async function setAutoHotUpdate(enabled: boolean): Promise<void> {
    if (rt.disposed || state.autoHotUpdateSaving) return;
    rt.hudUpdateConfigVersion++;
    state.autoHotUpdateSaving = true;
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
    try {
      const res = (await hubRpc("hub:update:config:set", { autoHotUpdate: Boolean(enabled) })) as HudUpdateConfigResponse | null;
      if (rt.disposed) return;
      if (res?.ok !== true) throw new Error(res?.error || tr("保存自动热加载设置失败", "Could not save auto hot-reload setting"));
      state.autoHotUpdate = res.autoHotUpdate === true;
      state.autoHotUpdateLoaded = true;
      toast(state.autoHotUpdate ? tr("已开启空闲自动热加载（绝不重启 T3）", "Idle auto hot-reload enabled (never restarts T3)") : tr("已关闭空闲自动热加载", "Idle auto hot-reload disabled"));
    } catch (e) {
      if (!rt.disposed) toast(errorText(e), true);
    } finally {
      state.autoHotUpdateSaving = false;
      if (!rt.disposed && state.hubSettingsOpen) deps.renderHubSettingsPanel();
    }
  }

  function canAutoHotUpdate(av = state.hudUpdateAvailableVersion): boolean {
    return (
      !rt.disposed &&
      state.autoHotUpdateLoaded === true &&
      state.autoHotUpdate === true &&
      !state.autoHotUpdateSaving &&
      state.hudUpdateStatus === "available" &&
      HUD_UPDATE_STABLE_RE.test(av) &&
      !state.open &&
      !state.hubSettingsOpen &&
      !document.hidden &&
      !state.hudUpdateBusy &&
      state.autoAttemptedVersion !== av
    );
  }

  async function maybeTriggerAutoHotUpdate(): Promise<HudUpdateApplyResponse | null> {
    if (
      rt.disposed ||
      rt.autoHotUpdateChecking ||
      state.autoHotUpdateSaving ||
      state.hudUpdateStatus !== "available" ||
      !HUD_UPDATE_STABLE_RE.test(state.hudUpdateAvailableVersion) ||
      state.open ||
      state.hubSettingsOpen ||
      document.hidden ||
      state.hudUpdateBusy ||
      state.autoAttemptedVersion === state.hudUpdateAvailableVersion
    ) {
      return null;
    }
    if (!state.autoHotUpdateLoaded) {
      rt.autoHotUpdateChecking = true;
      try {
        await loadHudUpdateConfig({ triggerAuto: false });
      } finally {
        rt.autoHotUpdateChecking = false;
      }
      if (rt.disposed) return null;
    }
    if (!canAutoHotUpdate()) return null;
    const version = state.hudUpdateAvailableVersion;
    state.autoAttemptedVersion = version;
    return applyHudUpdate(version, false, { silent: true, auto: true });
  }

  async function checkHudUpdate({ background = false } = {}): Promise<HudUpdateCheckResponse | null> {
    if (rt.disposed || state.hudUpdateBusy) return null;
    state.hudUpdateBusy = true;
    state.hudUpdateBusyKind = "check";
    state.hudUpdateErrorCode = "";
    state.hudUpdateFailedAction = "";
    renderHudUpdatePill();
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
    emitHudUpdateState();
    let res: HudUpdateCheckResponse | null = null;
    try {
      res = (await hubRpc("hub:update:check", { background: background === true })) as HudUpdateCheckResponse | null;
    } catch {
      res = { ok: false, code: "UPDATE_UNAVAILABLE" };
    }
    if (rt.disposed) return null;
    state.hudUpdateBusy = false;
    state.hudUpdateBusyKind = "";
    state.hudUpdateCheckedAt = Date.now();
    if (res?.ok === true) {
      if (typeof res.currentVersion === "string" && res.currentVersion.trim()) state.hudUpdateVersion = res.currentVersion.trim();
      const av = typeof res.availableVersion === "string" && HUD_UPDATE_STABLE_RE.test(res.availableVersion) ? res.availableVersion : "";
      state.hudUpdateReleaseUrl = sanitizeHudReleaseUrl(res.releaseUrl);
      state.hudUpdateErrorCode = "";
      state.hudUpdateFailedAction = "";
      if ((res.status === "available" || res.status === "recoverable") && av) {
        state.hudUpdateStatus = res.status;
        state.hudUpdateAvailableVersion = av;
      } else if (res.status === "unsupported") {
        state.hudUpdateStatus = "unsupported";
        state.hudUpdateAvailableVersion = av;
      } else if (res.status === "current") {
        state.hudUpdateStatus = "current";
        state.hudUpdateAvailableVersion = "";
      } else {
        state.hudUpdateStatus = "error";
        state.hudUpdateAvailableVersion = "";
        state.hudUpdateFailedAction = "check";
      }
      writeHudUpdateCache({
        checkedAt: state.hudUpdateCheckedAt,
        installedVersion: currentHudVersion(),
        ok: state.hudUpdateStatus !== "error",
        status: state.hudUpdateStatus,
        availableVersion: state.hudUpdateAvailableVersion,
        releaseUrl: state.hudUpdateReleaseUrl,
      });
    } else {
      state.hudUpdateStatus = "error";
      state.hudUpdateAvailableVersion = "";
      state.hudUpdateReleaseUrl = "";
      state.hudUpdateErrorCode = typeof res?.code === "string" ? res.code : "";
      state.hudUpdateFailedAction = "check";
      writeHudUpdateCache({
        checkedAt: state.hudUpdateCheckedAt,
        installedVersion: currentHudVersion(),
        ok: false,
        status: "error",
        availableVersion: "",
        releaseUrl: "",
      });
    }
    renderHudUpdatePill();
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
    emitHudUpdateState();
    if (background === true && state.hudUpdateStatus === "available") void maybeTriggerAutoHotUpdate();
    return res;
  }

  async function applyHudUpdate(
    expectedVersion: string,
    recovering = false,
    { silent = false, auto = false } = {},
  ): Promise<HudUpdateApplyResponse | null> {
    if (rt.disposed || state.hudUpdateBusy || !HUD_UPDATE_STABLE_RE.test(String(expectedVersion || ""))) return null;
    state.hudUpdateBusy = true;
    state.hudUpdateBusyKind = recovering ? "recover" : "apply";
    state.hudUpdateErrorCode = "";
    state.hudUpdateFailedAction = "";
    renderHudUpdatePill();
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
    emitHudUpdateState();
    let res: HudUpdateApplyResponse | null = null;
    try {
      res = (await hubRpc("hub:update:apply", auto === true ? { expectedVersion, auto: true } : { expectedVersion })) as HudUpdateApplyResponse | null;
    } catch {
      res = { ok: false, code: "UPDATE_UNAVAILABLE" };
    }
    const staged = res?.ok === true && res.status === "staged" && res.stagedVersion === expectedVersion;
    const confirmed = Boolean(res?.ok === true && res.currentVersion === expectedVersion && (res.status === "updated" || res.status === "current"));
    if (rt.disposed) {
      if (confirmed || staged) {
        clearHudUpdateCache();
        const st = staged ? "staged" : res?.status === "updated" ? "updated" : recovering ? "recovered" : "current";
        if (st !== "current") {
          emitHudUpdateState({
            source: "drawer-disposed",
            status: st,
            busy: false,
            busyKind: "",
            currentVersion: staged ? currentHudVersion() : expectedVersion,
            availableVersion: staged ? expectedVersion : "",
            releaseUrl: "",
            errorCode: "",
            failedAction: "",
          });
        }
      }
      return res;
    }
    state.hudUpdateBusy = false;
    state.hudUpdateBusyKind = "";
    if (staged) {
      setStagedVersion(expectedVersion);
      if (!silent) toast(hudUpdateStatusText());
    } else if (confirmed) {
      clearHudUpdateCache();
      state.hudUpdateVersion = expectedVersion;
      state.hudUpdateAvailableVersion = "";
      state.hudUpdateReleaseUrl = "";
      state.hudUpdateErrorCode = "";
      state.hudUpdateFailedAction = "";
      state.hudUpdateStatus = res?.status === "updated" ? "updated" : recovering ? "recovered" : "current";
      if (!silent) {
        toast(
          res?.status === "updated"
            ? tr(`已热更新至 v${expectedVersion}，界面正在刷新`, `Hot-updated to v${expectedVersion}; refreshing HUD`)
            : recovering
              ? tr("已恢复上次中断的更新", "Interrupted update recovered")
              : tr("当前已是最新版本", "Already up to date"),
        );
      }
    } else if (auto === true && (res?.code === "AUTO_UPDATE_DISABLED" || res?.code === "AUTO_UPDATE_ALREADY_ATTEMPTED")) {
      if (res.code === "AUTO_UPDATE_DISABLED") state.autoHotUpdate = false;
      state.hudUpdateStatus = "available";
      state.hudUpdateAvailableVersion = expectedVersion;
      state.hudUpdateErrorCode = "";
      state.hudUpdateFailedAction = "";
    } else {
      state.hudUpdateStatus = "error";
      state.hudUpdateAvailableVersion = "";
      state.hudUpdateErrorCode = typeof res?.code === "string" ? res.code : "";
      state.hudUpdateFailedAction = "apply";
      if (!silent) toast(hudUpdateStatusText(), true);
    }
    renderHudUpdatePill();
    if (state.hubSettingsOpen) deps.renderHubSettingsPanel();
    emitHudUpdateState();
    return res;
  }

  function handleHudUpdatePillClick(): Promise<HudUpdateApplyResponse | null> | void {
    if (rt.disposed || state.hudUpdateBusy || rt.updateHandle?.getAttribute?.("aria-disabled") === "true") return;
    if (state.hudUpdateStatus === "available" || state.hudUpdateStatus === "recoverable") {
      return applyHudUpdate(state.hudUpdateAvailableVersion, state.hudUpdateStatus === "recoverable");
    }
    if (state.hudUpdateStatus === "unsupported") {
      deps.setHubSettingsOpen(true, "general");
      const sec = rt.settingsPanel?.querySelector?.("#t3-hub-update-section") as HTMLElement | null;
      sec?.scrollIntoView?.({ block: "nearest" });
      sec?.focus?.({ preventScroll: true });
    }
  }

  async function copyHudUpdateCommand(): Promise<void> {
    try {
      await copyText(HUD_UPDATE_MANUAL_CMD);
      toast(tr("已复制升级命令", "Upgrade command copied"));
    } catch {
      toast(tr(`请手动运行：${HUD_UPDATE_MANUAL_CMD}`, `Run manually: ${HUD_UPDATE_MANUAL_CMD}`), true);
    }
  }

  function scheduleHudUpdateCheck(initialCheck = true, lastResult: HudUpdateCheckResponse | null = null): void {
    cancelTimer(rt.updateBgTimer);
    rt.updateBgTimer = null;
    if (rt.disposed) return;
    let delay = HUD_UPDATE_BG_INTERVAL_MS;
    if (initialCheck) {
      const c = restoreHudUpdateCache() || readHudUpdateCache();
      const installed = currentHudVersion();
      const elapsed = c && installed && c.installedVersion === installed ? Date.now() - c.checkedAt : -1;
      const windowMs = c?.ok === true ? HUD_UPDATE_BG_INTERVAL_MS : HUD_UPDATE_BG_FAIL_BACKOFF_MS;
      delay = elapsed >= 0 ? (elapsed < windowMs ? Math.max(HUD_UPDATE_BG_DELAY_MS, windowMs - elapsed) : HUD_UPDATE_BG_DELAY_MS) : HUD_UPDATE_BG_DELAY_MS;
    } else if (lastResult?.ok === false || state.hudUpdateStatus === "error") {
      delay = HUD_UPDATE_BG_FAIL_BACKOFF_MS;
    }
    rt.updateBgTimer = later(() => {
      rt.updateBgTimer = null;
      if (rt.disposed) return;
      void (document.hidden ? Promise.resolve(null) : checkHudUpdate({ background: true })).then((res) => {
        if (!rt.disposed) scheduleHudUpdateCheck(false, res);
      });
    }, delay);
  }

  return {
    readHudUpdateCache,
    restoreHudUpdateCache,
    sanitizeHudReleaseUrl,
    currentHudVersion,
    onExternalHudUpdateState,
    renderHudUpdatePill,
    renderHudUpdateSection,
    loadHudUpdateConfig,
    setAutoHotUpdate,
    maybeTriggerAutoHotUpdate,
    checkHudUpdate,
    applyHudUpdate,
    handleHudUpdatePillClick,
    copyHudUpdateCommand,
    scheduleHudUpdateCheck,
  };
}
