import type {
  ComputedQuotaAndContext,
  FallbackCwdInfo,
  HudLang,
  LiveT3State,
  LiveUsageState,
  QuotaRingProviderItem,
  RendererCommitDetail,
  RendererSingleProviderQuota,
  StatsSnapshot,
} from "./types";

export interface HudForwardTable {
  hudLocalQuotaEnvironmentId: string;
  hudLang: HudLang | null;
  latestStats: StatsSnapshot | null;
  drawerOpen: boolean;
  selectedCommitDetail: RendererCommitDetail | null;
  popover: HTMLElement;
  currentPopoverMode: string;
  onRouteMaybeChanged: () => boolean;
  applyLangToDom: () => void;
  hideGitStatPopover: () => void;
  renderTopbarStats: (stats: StatsSnapshot) => void;
  renderGitGraphList: () => void;
  renderCommitDetail: (res: RendererCommitDetail) => void;
  renderContextRingPopover: () => void;
  renderStatsPopover: () => void;
  updateLangSwitchButtons: () => void;
  onExternalHudUpdateState: (event: Event) => void;
  readLiveT3State: () => LiveT3State;
  hudUsageSources: (usage: LiveUsageState | null | undefined) => unknown[];
  mergeUsageLimitProviders: (
    providers: RendererSingleProviderQuota[],
    sources: unknown[],
    externalProviders?: RendererSingleProviderQuota[],
  ) => RendererSingleProviderQuota[];
  computeQuotaAndContext: (stats: StatsSnapshot | null) => ComputedQuotaAndContext;
  renderQuotaRing: (
    providers: QuotaRingProviderItem[],
    activeQuotaRingId?: string,
    runningProviderIds?: Iterable<string> | string | null,
  ) => void;
  scheduleLayoutSync: () => void;
  renderQuotaRingPopover: (providerId: string | null) => void;
  resetSubagentPaneState: (hideDom?: boolean) => void;
  toggleDrawer: (forceState?: boolean) => void;
  syncSubagentPane: (mainShell?: Element | null, mainCol?: Element | null) => Element | null;
  resolveHudCacheDisplay: (stats: StatsSnapshot | null) => { kind: string; rate: number | null };
  refreshStats: ((routeChanged?: boolean) => Promise<void>) & {
    _observeSelection?: (live: LiveT3State | null) => string;
    _selectionSeq?: number;
    _lastSelectionSig?: string;
    _activeSelectionSig?: string;
    _activeSelectionSeq?: number;
    _mismatchKey?: string;
  };
  getFallbackCwd: () => FallbackCwdInfo | null;
  clearActiveStreamSamples: () => void;
  resetLiveStreamSampler: (route?: string) => void;
  refreshGitGraph: (force?: boolean) => Promise<void>;
  scheduleTrailingFastRefresh: () => void;
}

export const __fwd = {} as HudForwardTable;
