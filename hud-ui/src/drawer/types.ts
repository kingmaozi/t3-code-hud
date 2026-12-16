import type {
  HudArtifactListAppsResponse,
  HudBoardArtifact,
  HudBoardSnapshot,
  HudGuardianStatusResponse,
  HudHubContextResponse,
  HudOfficialTelemetryStatusResponse,
  HudPlanStep,
  HudPluginInfo,
  HudPluginsListResponse,
  HudProviderResourceGroup,
  HudProviderResourceItem,
  HudProviderResourcesListResponse,
} from "../generated/protocol";

export type HubRpcFn = (action: string, payload?: Record<string, unknown>) => Promise<unknown>;

export interface HubRpcEnvelope<T = unknown> {
  readonly ok?: boolean;
  readonly success?: boolean;
  readonly code?: string;
  readonly error?: string | { readonly message?: string; readonly code?: string };
  readonly message?: string;
  readonly data?: T;
  readonly result?: T;
}

export type PromptConfig = {
  enabled: boolean;
  source: "claude_code" | "ollama";
  model: string;
  thinking: "auto" | "off" | "low" | "medium" | "high" | "xhigh" | "max";
};

export interface PromptOption {
  id: string;
  labelZh: string;
  labelEn: string;
}

export interface PromptSettings {
  config: PromptConfig;
  sources: PromptOption[];
  models: PromptOption[];
  thinkingLevels?: PromptOption[];
  resolvedModel: string | null;
  gatewayReachable: boolean;
  recovered: boolean;
}

export type ProviderResourceKind = "mcp" | "skills" | "plugins";

export interface DrawerContextData extends Partial<HudHubContextResponse> {
  readonly remote?: boolean;
  readonly workspaceId?: string;
  readonly projectName?: string;
  readonly threadTitle?: string;
  readonly title?: string;
  readonly activeCli?: string | { readonly id?: string; readonly name?: string };
  readonly cli?: string | { readonly id?: string; readonly name?: string };
  readonly provider?: string | { readonly id?: string; readonly name?: string };
  readonly providerInstanceId?: string | { readonly id?: string; readonly name?: string };
  readonly thread?: { readonly id?: string; readonly title?: string };
  readonly environment?: { readonly id?: string; readonly remote?: boolean };
  readonly project?: { readonly id?: string; readonly root?: string; readonly path?: string; readonly title?: string; readonly name?: string };
  readonly workspace?: { readonly id?: string };
}

export interface DrawerBoardStepInput extends Partial<Omit<HudPlanStep, "status">> {
  readonly status?: string;
  readonly state?: string;
  readonly completed?: boolean;
  readonly title?: string;
  readonly content?: string;
  readonly step?: string;
}

export interface DrawerBoardPayload
  extends Partial<Omit<HudBoardSnapshot, "steps" | "subagents" | "artifacts" | "progress">> {
  readonly steps?: Array<string | DrawerBoardStepInput>;
  readonly subagents?: unknown[];
  readonly artifacts?: HudBoardArtifact[];
  readonly progress?: Partial<HudBoardSnapshot["progress"]>;
  readonly board?: DrawerBoardPayload;
  readonly remote?: boolean;
  readonly environmentId?: string;
  readonly cleared?: boolean;
  readonly unavailable?: boolean;
}

export interface DrawerProviderResourceItem extends HudProviderResourceItem {
  readonly syncedFiles?: string[];
  readonly fileCount?: number;
}

export interface DrawerProviderResourceGroup extends Omit<HudProviderResourceGroup, "mcp" | "skills" | "plugins"> {
  readonly mcp: DrawerProviderResourceItem[];
  readonly skills: DrawerProviderResourceItem[];
  readonly plugins: DrawerProviderResourceItem[];
}

export interface HudUpdateConfigResponse {
  readonly ok?: boolean;
  readonly currentVersion?: string;
  readonly autoHotUpdate?: boolean;
  readonly error?: string;
}

export interface HudUpdateApplyResponse {
  readonly ok?: boolean;
  readonly status?: string;
  readonly currentVersion?: string;
  readonly stagedVersion?: string;
  readonly code?: string;
  readonly error?: string;
}

export interface HubPluginMutationResponse {
  readonly ok?: boolean;
  readonly success?: boolean;
  readonly id?: string;
  readonly installed?: boolean;
  readonly enabled?: boolean;
  readonly mounted?: boolean;
  readonly hotReload?: string;
  readonly injectError?: string;
  readonly code?: string;
  readonly error?: string | { readonly message?: string; readonly code?: string };
  readonly message?: string;
  readonly plugin?: Partial<HudPluginInfo>;
}

export interface ProviderResourceToggleResponse {
  readonly ok?: boolean;
  readonly syncedProviders?: string[];
  readonly syncedFiles?: string[] | number;
}

export type HubLang = "zh" | "en";
export type HubThemeKey = "white" | "dark" | "sky" | "emerald" | "violet";

export interface HubThemeSpec {
  readonly label: string;
  readonly en: string;
  readonly bg: string;
  readonly subtle: string;
  readonly border: string;
  readonly ink: string;
  readonly secondary: string;
  readonly muted: string;
  readonly accent: string;
  readonly onActive: string;
  readonly swatch: string;
}

export interface MountSidecarOptions {
  readonly hubRpc?: HubRpcFn;
  readonly lang?: HubLang;
  readonly __testHarness?: boolean;
  readonly root?: HTMLElement;
  readonly content?: HTMLElement;
  readonly storage?: unknown;
}

export interface TaskRuntimeState {
  isRunning: boolean;
  mainRunning: boolean;
  activeSubagentCount: number;
  startedAtMs: number | null;
  completedAtMs: number | null;
  elapsedMs: number | null;
}

/**
 * @deprecated Inline sidebar preview was removed; artifacts open in the T3 native side panel.
 * Kept for DrawerState shape compatibility only and is always null.
 */
export interface DockPreviewState {
  readonly name: string;
  readonly content: string;
}

export interface DrawerState {
  open: boolean;
  tab: string;
  width: number;
  planOpen: boolean;
  planPinned: boolean;
  planHovering: boolean;
  planActivationPointerType: string;
  artifactDockEnabled: boolean;
  artifactDockOpen: boolean;
  artifactMenuIndex: number | null;
  artifactApps: Record<string, HudArtifactListAppsResponse>;
  artifactMenuLoading: boolean;
  /** @deprecated Inline sidebar preview was removed; kept for state-shape compatibility and is always null. */
  dockPreview: DockPreviewState | null;
  hubSettingsOpen: boolean;
  hubSettingsTab: string;
  providerResProvider: string;
  providerResKind: ProviderResourceKind;
  providerResQuery: string;
  providerResLoading: boolean;
  guardianLoading: boolean;
  guardianUpdating: boolean;
  skillSyncAllProviders: boolean;
  hubPluginsLoading: boolean;
  hubPluginInstallInput: string;
  hubPluginSearchQuery: string;
  hubPluginBusyId: string;
  pluginHighlightId: string;
  pluginLoadErrors: Record<string, string>;
  lang: HubLang;
  theme: HubThemeKey;
  dark: boolean;
  context: DrawerContextData | null;
  connected: boolean;
  threadId: string | null;
  contextError: string;
  projectRoot: string | null;
  refreshing: boolean;
  hudUpdateStatus: string;
  hudUpdateBusy: boolean;
  hudUpdateBusyKind: string;
  hudUpdateVersion: string;
  hudUpdateAvailableVersion: string;
  hudUpdateReleaseUrl: string;
  hudUpdateErrorCode: string;
  hudUpdateFailedAction: string;
  hudUpdateCheckedAt: number;
  autoHotUpdate: boolean;
  autoHotUpdateLoaded: boolean;
  autoHotUpdateSaving: boolean;
  autoAttemptedVersion: string;
}

export interface DrawerCache {
  board: DrawerBoardPayload | null;
  providerResources: HudProviderResourcesListResponse | null;
  guardian: HudGuardianStatusResponse | null;
  hubPlugins: HudPluginsListResponse | null;
  [key: string]: unknown;
}

export interface DrawerErrors {
  board?: (Error & { code?: string }) | unknown;
  providerResources?: unknown;
  guardian?: unknown;
  hubPlugins?: unknown;
  [key: string]: unknown;
}

export interface OfficialTelemetryState {
  status: HudOfficialTelemetryStatusResponse | null;
  busy: boolean;
  error: string;
}

export interface DrawerSnapshot {
  width: number;
  open: boolean;
  tab: string;
  drafts: Record<string, unknown>;
  [key: string]: unknown;
}

export interface ButtonOptions {
  readonly primary?: boolean;
  readonly small?: boolean;
  readonly danger?: boolean;
  readonly disabled?: boolean;
  readonly icon?: string;
  readonly attrs?: string;
}

export interface NormalizedBoardStep {
  readonly id: string;
  readonly text: string;
  readonly status: "completed" | "in-progress" | "pending";
  readonly [key: string]: unknown;
}

export interface NormalizedBoard extends Omit<DrawerBoardPayload, "steps" | "progress" | "subagents" | "artifacts"> {
  readonly steps: NormalizedBoardStep[];
  readonly progress: { readonly completed: number; readonly total: number };
  readonly subagents: Record<string, unknown>[];
  readonly artifacts: HudBoardArtifact[];
}

export interface PlanStepProgress {
  readonly current: number;
  readonly total: number;
  readonly completed: number;
  readonly done: boolean;
  readonly percent: number;
  readonly label: string;
}

export interface PlanRouteIdentity {
  readonly environmentId: string;
  readonly threadId: string;
  readonly explicitEnvironment?: boolean;
}

export interface FloatingPillMetrics {
  readonly height: number;
  readonly offset: number;
  readonly fontSize: string;
  readonly paddingLeft: string;
  readonly paddingRight: string;
}

export interface HudUpdateCacheEntry {
  readonly checkedAt: number;
  readonly installedVersion: string;
  readonly ok: boolean;
  readonly status: string;
  readonly availableVersion: string;
  readonly releaseUrl: string;
}

export interface HudUpdateBroadcastDetail {
  readonly source: string;
  readonly status: string;
  readonly busy: boolean;
  readonly busyKind: string;
  readonly currentVersion: string;
  readonly availableVersion: string;
  readonly releaseUrl: string;
  readonly errorCode: string;
  readonly failedAction: string;
}

export interface PluginDrawerApp {
  readonly id: string;
  readonly pluginId?: string;
  readonly title?: string | (() => string);
  readonly kicker?: string | (() => string);
  readonly label?: string | (() => string);
  readonly icon?: string;
  readonly count?: () => number | string | null | undefined;
  readonly render?: (el: HTMLElement) => void;
  readonly onOpen?: (force: boolean, ctx: { isCurrent: () => boolean }) => Promise<void> | void;
  readonly onClose?: () => void;
}

export interface PluginSettingsTab {
  readonly id: string;
  readonly pluginId: string;
  readonly label?: string | (() => string);
  readonly icon?: string;
  paneEl: HTMLElement | null;
  readonly render?: (el: HTMLElement) => void;
  readonly onActivate?: () => void;
}

export type PluginClickHandler =
  | ((action: string, target: HTMLElement, id: string | undefined, event: Event) => boolean | void)
  | Record<string, (target: HTMLElement, id: string | undefined, event: Event) => void>;

export type PluginInputHandler =
  | ((event: Event) => boolean | void)
  | Record<string, (input: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, event: Event) => void>;

export interface PluginActionHandlerEntry {
  readonly pluginId: string;
  readonly click: PluginClickHandler | null;
  readonly input: PluginInputHandler | null;
  readonly change: PluginInputHandler | null;
  readonly keydown: ((event: KeyboardEvent) => boolean | void) | null;
}

export interface PluginEventEntry {
  readonly pluginId: string;
  readonly event: string;
  readonly fn: (detail: unknown) => void;
}

export interface PluginInstance {
  readonly dispose?: () => void;
  readonly unmount?: () => void;
  readonly snapshot?: () => Record<string, unknown> | null | undefined;
  readonly [key: string]: unknown;
}

export interface PluginRecord {
  readonly id: string;
  unmounted: boolean;
  titleSlotEl: HTMLElement | null;
  styleEl: HTMLStyleElement | null;
  readonly drawerAppIds: string[];
  readonly settingsTabIds: string[];
  readonly eventListeners: PluginEventEntry[];
  readonly actionHandlers: PluginActionHandlerEntry[];
  readonly timers: Set<ReturnType<typeof setTimeout>>;
  readonly disposers: Array<() => void>;
  instance: PluginInstance | null;
}

export interface PluginContext {
  readonly pluginId: string;
  readonly titleSlot: HTMLElement | null;
  readonly initial: DrawerSnapshot | null;
  readonly isTestHarness: boolean;
  readonly root: HTMLElement | null;
  readonly content: HTMLElement | null;
  readonly settingsPanel: HTMLElement | null;
  injectStyle: (css: string) => HTMLStyleElement | null;
  registerDrawerApp: (app: PluginDrawerApp) => () => void;
  registerSettingsTab: (tab: Omit<PluginSettingsTab, "paneEl">) => () => void;
  registerActions: (handlers?: Partial<Omit<PluginActionHandlerEntry, "pluginId">>) => () => void;
  openDrawer: (appId?: string) => void;
  closeDrawer: () => void;
  refreshTitleControls: () => boolean;
  refreshChrome: () => void;
  refreshSettings: () => void;
  hubRpc: HubRpcFn;
  request: <T = Record<string, unknown>>(action: string, payload?: Record<string, unknown>) => Promise<T>;
  state: DrawerState;
  cache: DrawerCache;
  errors: DrawerErrors;
  drafts: Record<string, unknown>;
  tr: (zh: string, en: string) => string;
  esc: (value: unknown) => string;
  escIdentity: (value: unknown) => string;
  icon: (name: string, size?: number) => string;
  spinner: () => string;
  toast: (message: string, error?: boolean) => void;
  busy: (key: string, element: HTMLElement | null | undefined, work: () => Promise<void> | void) => Promise<void>;
  button: (action: string, label: string, options?: ButtonOptions) => string;
  empty: (title: string, detail?: string, name?: string) => string;
  loading: () => string;
  inlineError: (error: unknown, action?: string) => string;
  items: <T = Record<string, unknown>>(value: unknown, keys?: readonly string[]) => T[];
  redact: (value: unknown) => string;
  errorText: (error: unknown) => string;
  copyText: (text: string) => Promise<void>;
  projectTitle: () => string;
  projectWriteReady: (scope?: string) => boolean;
  storageGet: (key: string) => string | null;
  storageSet: (key: string, value: string | number | boolean) => void;
  openSettings: (tab?: string) => void;
  closeSettings: () => void;
  routeKey: () => string;
  currentThreadId: () => string;
  boardMismatch: () => boolean;
  projectContextReady: () => boolean;
  contextIdentityToken: () => string;
  getContextVersion: () => number;
  isDisposed: () => boolean;
  on: (event: string, fn: (detail: unknown) => void) => () => void;
  later: (fn: () => void, delay: number) => ReturnType<typeof setTimeout>;
  cancelTimer: (tid: ReturnType<typeof setTimeout>) => void;
  listen: (target: EventTarget | null | undefined, ev: string, cb: EventListenerOrEventListenerObject, options?: AddEventListenerOptions | boolean) => () => void;
}

export type PluginFactory = (ctx: PluginContext) => PluginInstance | void;

export interface HubPluginHost {
  mountedFactory: (id: string) => PluginFactory | null | undefined;
  register: (id: string, factory: PluginFactory) => PluginInstance | null;
  mount: (id: string) => PluginInstance | null;
  unmount: (id: string) => boolean;
  isMounted: (id: string) => boolean;
  listMounted: () => string[];
  getPlugin: (id: string) => PluginInstance | null;
}

export type ThreadDrawerInstaller = (
  child: Window, doc: Document, route: Pick<Location, "pathname" | "search" | "hash" | "href">,
  router: TsrRouterLike, snapshot: DrawerSnapshot | null,
) => void;

export interface SidecarHubApi {
  promptPlan?: (threadId: string) => NormalizedBoardStep[];
  readonly installThreadDrawer: ThreadDrawerInstaller | null;
  readonly options: MountSidecarOptions;
  readonly pluginHost: HubPluginHost;
  open: () => void;
  close: () => void;
  toggle: () => void;
  openSettings: (tab?: string) => void;
  refresh: () => Promise<void>;
  selectTab: (tab: string) => void;
  snapshot: () => DrawerSnapshot;
  destroy: () => void;
}

export interface TsrRouterLike {
  readonly state?: { readonly location?: { readonly pathname?: string; readonly searchStr?: string } };
  subscribe?: (...args: unknown[]) => (() => void) | { unsubscribe?: () => void };
}

export interface RemoteProjectIdentity {
  readonly environmentId: string;
  readonly threadId: string;
}

export interface RemoteProjectInfo extends RemoteProjectIdentity {
  readonly projectRoot?: string;
}

export interface RemoteRpcResult {
  readonly ok?: boolean;
  readonly value?: Record<string, unknown>;
  readonly data?: Record<string, unknown>;
  readonly contents?: unknown;
}

export interface DrawerRuntime {
  readonly opts: MountSidecarOptions;
  readonly initial: DrawerSnapshot | null;
  readonly state: DrawerState;
  readonly cache: DrawerCache;
  readonly errors: DrawerErrors;
  readonly drafts: Record<string, unknown>;
  readonly officialTelemetry: OfficialTelemetryState;
  readonly pending: Set<string>;
  readonly UUID_RE: string;
  disposed: boolean;
  imeComposing: boolean;
  contextLoading: boolean;
  root: HTMLElement | null;
  drawer: HTMLElement | null;
  content: HTMLElement | null;
  planDock: HTMLElement | null;
  planHandle: HTMLElement | null;
  runtimePill: HTMLElement | null;
  titleControls: HTMLElement | null;
  titleSlot: HTMLElement | null;
  updateHandle: HTMLElement | null;
  settingsPanel: HTMLElement | null;
  artifactDock: HTMLElement | null;
  liveBoard: HTMLElement | null;
  cachedTitleAnchor: Element | null;
  cachedComposerShell: Element | null;
  cachedComposerSurface: Element | null;
  cachedNativePillRow: Element | null;
  matchedFloatingPill: FloatingPillMetrics | null;
  observedComposerSurface: Element | null;
  lastComposer: Element | null;
  hudComposerPopoverOpen: boolean;
  anchorResize: ResizeObserver | null;
  boardTimer: ReturnType<typeof setTimeout> | null;
  boardLoading: boolean;
  boardVersion: number;
  boardScopeVersion: number;
  boardSignature: string;
  planPillSig: string;
  planPopoverSig: string;
  runtimePillSig: string;
  runtimeTimer: ReturnType<typeof setInterval> | null;
  taskRuntime: TaskRuntimeState | null;
  updateBgTimer: ReturnType<typeof setTimeout> | null;
  hudUpdateConfigVersion: number;
  hudUpdateConfigLoading: Promise<unknown> | null;
  autoHotUpdateChecking: boolean;
  readonly getContextVersion: () => number;
  readonly hubRpc: HubRpcFn;
  readonly request: <T = Record<string, unknown>>(action: string, payload?: Record<string, unknown>) => Promise<T>;
  readonly tr: (zh: string, en: string) => string;
  readonly errorText: (error: unknown) => string;
  readonly icon: (name: string, size?: number) => string;
  readonly spinner: () => string;
  readonly button: (action: string, label: string, options?: ButtonOptions) => string;
  readonly empty: (title: string, detail?: string, name?: string) => string;
  readonly loading: () => string;
  readonly inlineError: (error: unknown, action?: string) => string;
  readonly toast: (message: string, error?: boolean) => void;
  readonly busy: (key: string, element: HTMLElement | null | undefined, work: () => Promise<void> | void) => Promise<void>;
  readonly later: (callback: () => void, delay: number) => ReturnType<typeof setTimeout>;
  readonly cancelTimer: (id: ReturnType<typeof setTimeout> | null) => void;
  readonly projectTitle: () => string;
  readonly projectContextReady: () => boolean;
  readonly projectWriteReady: (scope?: string) => boolean;
  readonly routeHint: () => string;
  readonly routeEnvironmentId: () => string;
  readonly routeKey: () => string;
  readonly currentThreadId: () => string;
  readonly contextIdentityToken: () => string;
  readonly setOpen: (open: boolean, focus?: boolean) => void;
  readonly renderChrome: () => void;
  readonly renderTab: () => void;
  readonly placeTitleControls: () => boolean;
  readonly renderHubSettingsPanel: () => void;
  readonly setHubSettingsOpen: (open: boolean, tab?: string | null) => void;
  readonly renderArtifactDock: () => void;
  readonly resetArtifactDockScope: () => void;
  readonly boardData: () => NormalizedBoard;
  readonly boardProblem: () => string;
  readonly boardMismatch: () => boolean;
  readonly remotePlanEnvironmentId: () => string;
  readonly pluginHost: () => HubPluginHost;
  readonly consumePendingPlugins: () => void;
  readonly ensurePluginSettingsPane: (tabId: string, pluginId: string) => HTMLElement | null;
  readonly pluginSettingsTabId: (pluginId: string) => string;
  readonly settingsTabs: () => Map<string, PluginSettingsTab>;
  readonly pluginFactories: () => Map<string, PluginFactory>;
}

declare global {
  const popoutRouter: TsrRouterLike | null;
  const popoutSnapshot: DrawerSnapshot | null;
  const installT3Drawer: ThreadDrawerInstaller;
  interface Window {
    __t3HubDrawerEmbedded?: boolean;
    __t3HubDrawerLoading?: boolean;
    __t3SidecarHub?: SidecarHubApi;
    __t3SidecarHubCleanup?: () => void;
    __t3MountSidecarHub?: (opts?: MountSidecarOptions) => SidecarHubApi;
    __t3HubPluginHost?: HubPluginHost;
    __t3HubPendingPlugins?: Record<string, PluginFactory>;
    __t3HubRpc?: HubRpcFn;
    __t3HudBridge?: Record<string, ((...args: unknown[]) => Promise<unknown>) | undefined>;
    __t3HudReleaseVersion?: string;
    __t3HudActiveInstanceId?: string | null;
    __t3HudLastTaskRuntime?: Record<string, unknown>;
    __t3HudRemoteProject?: (identity: RemoteProjectIdentity) => RemoteProjectInfo | null;
    __t3HudRemoteRpc?: (environmentId: string, tag: string, payload: Record<string, unknown>, timeoutMs?: number) => Promise<RemoteRpcResult>;
    __TSR_ROUTER__?: TsrRouterLike;
  }
}
