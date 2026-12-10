import { icon } from "./styles";
import type { ButtonOptions, DrawerSnapshot, DrawerState, HubLang, HubThemeKey, HubThemeSpec } from "./types";

const TAB_ALIASES: Readonly<Record<string, string>> = {
  skills: "memory",
  mcp: "memory",
  plugins: "memory",
  hooks: "memory",
  subagents: "memory",
  settings: "memory",
  agents: "memory",
  board: "memory",
};

const ESC_MAP: Readonly<Record<string, string>> = {
  "&": "&amp;",
  "<": "&lt;",
  ">": "&gt;",
  '"': "&quot;",
  "'": "&#39;",
};

export const hubThemes: Readonly<Record<HubThemeKey, HubThemeSpec>> = {
  white: {
    label: "纯白",
    en: "White",
    bg: "#ffffff",
    subtle: "#f7f7f8",
    border: "#e6e6e8",
    ink: "#0a0a0a",
    secondary: "#52525b",
    muted: "#636369",
    accent: "#111111",
    onActive: "#ffffff",
    swatch: "#ffffff",
  },
  dark: {
    label: "深黑",
    en: "Dark",
    bg: "#111113",
    subtle: "#18181b",
    border: "#27272a",
    ink: "#fafafa",
    secondary: "#a1a1aa",
    muted: "#a1a1aa",
    accent: "#fafafa",
    onActive: "#0a0a0a",
    swatch: "#111113",
  },
  sky: {
    label: "云雾灰",
    en: "Mist",
    bg: "#f8f9fa",
    subtle: "#f1f3f5",
    border: "#e2e4e8",
    ink: "#111113",
    secondary: "#52525b",
    muted: "#636369",
    accent: "#18181b",
    onActive: "#ffffff",
    swatch: "#d4d4d8",
  },
  emerald: {
    label: "鼠尾草",
    en: "Sage",
    bg: "#f6f8f7",
    subtle: "#edf2ef",
    border: "#d8e0db",
    ink: "#111915",
    secondary: "#4b5951",
    muted: "#596860",
    accent: "#18181b",
    onActive: "#ffffff",
    swatch: "#a3b5aa",
  },
  violet: {
    label: "暖沙石",
    en: "Stone",
    bg: "#faf9f7",
    subtle: "#f3f1ed",
    border: "#e5e2dc",
    ink: "#18181b",
    secondary: "#57534e",
    muted: "#6b655e",
    accent: "#18181b",
    onActive: "#ffffff",
    swatch: "#d6d1c7",
  },
};

export function isHubThemeKey(value: unknown): value is HubThemeKey {
  return typeof value === "string" && Object.hasOwn(hubThemes, value);
}

export function storageGet(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function storageSet(key: string, value: string | number | boolean): void {
  try {
    localStorage.setItem(key, String(value));
  } catch {
    // ignore storage quota/privacy failures
  }
}

export function esc(value: unknown): string {
  return String(value ?? "").replace(/[&<>"']/g, (c) => ESC_MAP[c] ?? c);
}

export function escIdentity(value: unknown): string {
  return esc(String(value ?? "").trim());
}

export function items<T = Record<string, unknown>>(value: unknown, keys: readonly string[] = ["items"]): T[] {
  if (Array.isArray(value)) return value as T[];
  if (value && typeof value === "object") {
    const rec = value as Record<string, unknown>;
    for (const key of keys) {
      if (Array.isArray(rec[key])) return rec[key] as T[];
    }
  }
  return [];
}

export function redact(value: unknown): string {
  return String(value ?? "")
    .replace(/(https?:\/\/)[^\s/@:]+:[^\s/@]+@/gi, "$1•••@")
    .replace(/([?&](?:api[_-]?key|key|token|secret|password|authorization|access[_-]?token)=)[^&#\s]+/gi, "$1•••")
    .replace(/((?:--)?(?:api[_-]?key|token|secret|password|authorization)\s*[=: ]\s*)(["']?)[^\s,"'}]+/gi, "$1•••")
    .replace(/\b(?:sk-|ghp_|github_pat_)[A-Za-z0-9_-]{12,}/g, "•••")
    .replace(/(Bearer\s+)[^\s"']+/gi, "$1•••");
}

export async function copyText(text: string): Promise<void> {
  const clipboard = window.navigator?.clipboard;
  if (typeof clipboard?.writeText !== "function") throw new Error("clipboard_unavailable");
  await clipboard.writeText(text);
}

export function sanitizeHttpsUrl(url: unknown): string {
  if (typeof url !== "string") return "";
  const t = url.trim();
  if (!t || /[\s"'<>\\]/.test(t) || !/^https:\/\//i.test(t)) return "";
  if (typeof URL === "function") {
    try {
      const p = new URL(t);
      return p.protocol === "https:" && p.hostname && !p.port && !p.username && !p.password ? p.href : "";
    } catch {
      return "";
    }
  }
  return /^https:\/\/[A-Za-z0-9.-]+(?:\/[^\s"'<>\\]*)?$/.test(t) ? t : "";
}

export function formatArtifactBytes(bytes: unknown): string {
  if (bytes == null || !Number.isFinite(Number(bytes))) return "";
  const n = Number(bytes);
  return n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB` : `${(n / 1048576).toFixed(1)} MB`;
}

export function formatRuntimeMs(ms: unknown): string {
  const sec = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
  if (sec < 60) return `${sec}s`;
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = sec % 60;
  return sec < 3600 ? `${m}m ${String(s).padStart(2, "0")}s` : `${h}h ${String(m).padStart(2, "0")}m`;
}

export function detectLang(optsLang?: string): HubLang {
  const saved = storageGet("t3-hud-lang");
  if (saved === "zh" || saved === "en") return saved;
  if (optsLang === "zh" || optsLang === "en") return optsLang;
  const docLang = document.documentElement.lang.toLowerCase();
  if (/^(zh|en)/.test(docLang)) return docLang.slice(0, 2) as HubLang;
  const hostText = document.getElementById("root")?.innerText || "";
  const placeholder = (document.querySelector('[data-slot="composer-shell"] textarea') as HTMLTextAreaElement | null)?.placeholder || "";
  const score = (markers: readonly string[]): number =>
    markers.filter((m) => hostText.includes(m)).length + 2 * markers.filter((m) => placeholder.includes(m)).length;
  return score(["Ask anything", "Local working copy", "New thread", "Settings"]) >
    score(["想问什么", "本地工作副本", "新会话", "设置", "累计缓存", "本轮缓存", "图谱"])
    ? "en"
    : "zh";
}

export function readStyle(el: Element): Partial<CSSStyleDeclaration> {
  return (typeof getComputedStyle === "function" ? getComputedStyle(el) : null) || {};
}

export function rpcFailureError(res: unknown, fb: string): Error & { code?: string } {
  const rec = (res && typeof res === "object" ? res : null) as Record<string, unknown> | null;
  const errField = rec?.error;
  const errObj = (errField && typeof errField === "object" ? errField : null) as Record<string, unknown> | null;
  const msg =
    (typeof errObj?.message === "string" && errObj.message) ||
    (typeof errField === "string" && errField) ||
    (typeof rec?.message === "string" && rec.message) ||
    fb;
  const err = new Error(msg) as Error & { code?: string };
  const code = (typeof errObj?.code === "string" && errObj.code) || (typeof rec?.code === "string" && rec.code);
  if (code) err.code = code;
  return err;
}

export function errorMessageOf(error: unknown, fallback: string): string {
  if (error && typeof error === "object" && "message" in error) {
    const m = (error as { message?: unknown }).message;
    if (m) return redact(m);
  }
  return redact(error || fallback);
}

export function buildButtonHtml(action: string, label: string, options: ButtonOptions = {}): string {
  return `<button type="button" class="hub-btn ${options.primary ? "hub-primary" : ""} ${options.small ? "hub-small" : ""} ${options.danger ? "hub-danger" : ""}" data-action="${esc(action)}" ${options.disabled ? "disabled" : ""} ${options.attrs || ""}>${options.icon ? icon(options.icon, 14) : ""}<span>${esc(label)}</span></button>`;
}

export function buildEmptyHtml(title: string, detail = "", name = "search"): string {
  return `<div class="hub-empty">${icon(name, 27)}<strong>${esc(title)}</strong>${detail ? `<span>${esc(detail)}</span>` : ""}</div>`;
}

export function buildLoadingHtml(ariaLabel: string): string {
  return `<div class="hub-skeleton" aria-label="${esc(ariaLabel)}">${[1, 2, 3].map(() => "<div><i></i><i></i><i></i></div>").join("")}</div>`;
}

export function buildInlineErrorHtml(
  heading: string,
  detail: string,
  retryLabel: string,
  action = "refresh",
): string {
  return `<div class="hub-error" role="alert">${icon("info")}<div><strong>${esc(heading)}</strong><span>${esc(detail)}</span></div>${buildButtonHtml(action, retryLabel, { small: true })}</div>`;
}

export function buildThemeSwitcherHtml(
  currentTheme: HubThemeKey,
  tr: (zh: string, en: string) => string,
): string {
  return `<div class="hub-theme-switcher" role="group" aria-label="${esc(tr("外观主题", "Appearance theme"))}">${(Object.entries(hubThemes) as Array<[HubThemeKey, HubThemeSpec]>).map(([theme, v]) => `<button type="button" class="hub-theme-dot" data-action="set-theme" data-theme="${theme}" style="--hub-swatch:${v.swatch}" aria-label="${esc(tr(v.label, v.en))}" title="${esc(tr(v.label, v.en))}" aria-pressed="${currentTheme === theme}"></button>`).join("")}</div>`;
}

export function formatBoardSourceLabel(
  source: unknown,
  tr: (zh: string, en: string) => string,
): string {
  const obj = source && typeof source === "object" ? (source as Record<string, unknown>) : null;
  const name = obj ? String(obj.label || obj.kind || obj.type || "") : String(source || "");
  if (/plan[-_]?update/i.test(name)) return tr("Hub 打卡", "Hub plan");
  return /native|t3/i.test(name) ? tr("T3 原生", "T3 native") : /agy|brain|antigravity/i.test(name) ? "AGY Brain" : tr("Hub 打卡", "Hub plan");
}

export function createInitialDrawerState(initial: DrawerSnapshot | null): DrawerState {
  const storedTab = initial?.tab || storageGet("t3-hub-tab") || "memory";
  const normalizedTab = TAB_ALIASES[storedTab] || storedTab;
  const savedTheme = storageGet("t3-hub-theme") || "white";
  const initialTheme: HubThemeKey = isHubThemeKey(savedTheme) ? savedTheme : "white";
  if (storedTab !== normalizedTab) storageSet("t3-hub-tab", normalizedTab);
  return {
    open: initial?.open ?? false,
    tab: normalizedTab,
    width: Number(initial?.width || storageGet("t3-hub-width")) || 880,
    planOpen: false,
    planPinned: false,
    planHovering: false,
    planActivationPointerType: "",
    artifactDockEnabled: storageGet("t3-hub-artifact-dock-v1") !== "false",
    artifactDockOpen: false,
    artifactMenuIndex: null,
    artifactApps: {},
    artifactMenuLoading: false,
    dockPreview: null,
    hubSettingsOpen: false,
    hubSettingsTab: "general",
    providerResProvider: "codex",
    providerResKind: "mcp",
    providerResQuery: "",
    providerResLoading: false,
    guardianLoading: false,
    guardianUpdating: false,
    skillSyncAllProviders: storageGet("t3-hub-skill-sync-all-v1") === "true",
    hubPluginsLoading: false,
    hubPluginInstallInput: "",
    hubPluginSearchQuery: "",
    hubPluginBusyId: "",
    pluginHighlightId: "",
    pluginLoadErrors: {},
    lang: "zh",
    theme: initialTheme,
    dark: false,
    context: null,
    connected: false,
    threadId: null,
    contextError: "",
    projectRoot: null,
    refreshing: false,
    hudUpdateStatus: "idle",
    hudUpdateBusy: false,
    hudUpdateBusyKind: "",
    hudUpdateVersion: "",
    hudUpdateAvailableVersion: "",
    hudUpdateReleaseUrl: "",
    hudUpdateErrorCode: "",
    hudUpdateFailedAction: "",
    hudUpdateCheckedAt: 0,
    autoHotUpdate: true,
    autoHotUpdateLoaded: false,
    autoHotUpdateSaving: false,
    autoAttemptedVersion: "",
  };
}
