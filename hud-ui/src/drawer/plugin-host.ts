import { copyText, esc, escIdentity, items, redact, storageGet, storageSet } from "./helpers";
import type {
  DrawerRuntime,
  DrawerSnapshot,
  HubPluginHost,
  PluginActionHandlerEntry,
  PluginContext,
  PluginDrawerApp,
  PluginEventEntry,
  PluginFactory,
  PluginInstance,
  PluginRecord,
  PluginSettingsTab,
} from "./types";

export interface PluginHostModule {
  readonly pluginFactories: Map<string, PluginFactory>;
  readonly mountedPlugins: Map<string, PluginRecord>;
  readonly drawerApps: Map<string, PluginDrawerApp>;
  readonly settingsTabs: Map<string, PluginSettingsTab>;
  readonly pluginActionHandlers: PluginActionHandlerEntry[];
  readonly pluginEvents: Map<string, Set<PluginEventEntry>>;
  readonly pluginHost: HubPluginHost;
  emitPluginEvent: (eventName: string, detail: unknown) => void;
  ensurePluginSettingsPane: (tabId: string, pluginId: string) => HTMLElement | null;
  consumePendingPlugins: () => void;
  tryMountLocalPlugin: (id: string) => boolean;
  pluginSettingsTabId: (pluginId: string) => string;
  collectPluginSnapshots: (snap: DrawerSnapshot) => void;
}

export function createPluginHost(rt: DrawerRuntime): PluginHostModule {
  const pluginFactories = new Map<string, PluginFactory>();
  const mountedPlugins = new Map<string, PluginRecord>();
  const drawerApps = new Map<string, PluginDrawerApp>();
  const settingsTabs = new Map<string, PluginSettingsTab>();
  const pluginActionHandlers: PluginActionHandlerEntry[] = [];
  const pluginEvents = new Map<string, Set<PluginEventEntry>>();

  function emitPluginEvent(eventName: string, detail: unknown): void {
    const entries = pluginEvents.get(eventName);
    if (!entries) return;
    for (const entry of Array.from(entries)) {
      try {
        entry.fn(detail);
      } catch {
        // isolate plugin callback errors
      }
    }
  }

  function ensurePluginSettingsPane(tabId: string, pluginId: string): HTMLElement | null {
    const host = rt.settingsPanel?.querySelector?.("#t3-hub-settings-plugin-panes") as HTMLElement | null;
    if (!host) return null;
    const paneId = `t3-hub-settings-plugin-pane-${tabId}`;
    let pane = (host.querySelector?.(`#${paneId}`) || rt.root?.querySelector?.(`#${paneId}`)) as HTMLElement | null;
    if (!pane && typeof document.createElement === "function") {
      pane = document.createElement("div");
      pane.id = paneId;
      pane.className = "hub-set-pane";
      pane.dataset.pluginId = pluginId;
      pane.hidden = true;
      host.appendChild?.(pane);
    }
    return pane;
  }

  function createPluginContext(record: PluginRecord): PluginContext {
    const pid = record.id;
    return {
      pluginId: pid,
      titleSlot: record.titleSlotEl,
      initial: rt.initial,
      isTestHarness: Boolean(rt.opts.__testHarness),
      get root() {
        return rt.root;
      },
      get content() {
        return rt.content;
      },
      get settingsPanel() {
        return rt.settingsPanel;
      },
      injectStyle: (css: string) => {
        const sid = `t3-hub-plugin-style-${pid}`;
        try {
          document.getElementById?.(sid)?.remove?.();
        } catch {
          // ignore
        }
        if (typeof document.createElement !== "function" || !document.head?.appendChild) return null;
        const el = document.createElement("style");
        el.id = sid;
        el.textContent = String(css || "");
        document.head.appendChild(el);
        return (record.styleEl = el);
      },
      registerDrawerApp: (app: PluginDrawerApp) => {
        if (!app?.id?.trim?.()) return () => {};
        const aid = app.id.trim();
        drawerApps.set(aid, { ...app, id: aid, pluginId: pid });
        record.drawerAppIds.push(aid);
        if (!drawerApps.has(rt.state.tab)) {
          rt.state.tab = aid;
          storageSet("t3-hub-tab", aid);
        }
        rt.renderChrome();
        if (rt.state.open && rt.state.tab === aid) rt.renderTab();
        return () => {
          drawerApps.delete(aid);
        };
      },
      registerSettingsTab: (tab: Omit<PluginSettingsTab, "paneEl">) => {
        if (!tab?.id?.trim?.()) return () => {};
        const tid = tab.id.trim();
        settingsTabs.set(tid, { ...tab, id: tid, pluginId: tab.pluginId || pid, paneEl: null });
        record.settingsTabIds.push(tid);
        if (rt.state.hubSettingsOpen) rt.renderHubSettingsPanel();
        return () => {
          settingsTabs.delete(tid);
        };
      },
      registerActions: (handlers = {}) => {
        const entry: PluginActionHandlerEntry = {
          pluginId: pid,
          click: handlers.click || null,
          input: handlers.input || null,
          change: handlers.change || null,
          keydown: handlers.keydown || null,
        };
        pluginActionHandlers.push(entry);
        record.actionHandlers.push(entry);
        return () => {
          const i = pluginActionHandlers.indexOf(entry);
          if (i >= 0) pluginActionHandlers.splice(i, 1);
        };
      },
      openDrawer: (appId?: string) => {
        if (appId && drawerApps.has(appId)) {
          rt.state.tab = appId;
          storageSet("t3-hub-tab", appId);
        }
        rt.setOpen(true);
      },
      closeDrawer: () => rt.setOpen(false),
      refreshTitleControls: () => rt.placeTitleControls(),
      refreshChrome: () => rt.renderChrome(),
      refreshSettings: () => {
        if (rt.state.hubSettingsOpen) rt.renderHubSettingsPanel();
      },
      hubRpc: rt.hubRpc,
      request: rt.request,
      state: rt.state,
      cache: rt.cache,
      errors: rt.errors,
      drafts: rt.drafts,
      tr: rt.tr,
      esc,
      escIdentity,
      icon: rt.icon,
      spinner: rt.spinner,
      toast: rt.toast,
      busy: rt.busy,
      button: rt.button,
      empty: rt.empty,
      loading: rt.loading,
      inlineError: rt.inlineError,
      items,
      redact,
      errorText: rt.errorText,
      copyText,
      projectTitle: rt.projectTitle,
      projectWriteReady: rt.projectWriteReady,
      storageGet,
      storageSet,
      openSettings: (tab = "general") => rt.setHubSettingsOpen(true, tab),
      closeSettings: () => rt.setHubSettingsOpen(false),
      routeKey: rt.routeKey,
      currentThreadId: rt.currentThreadId,
      boardMismatch: rt.boardMismatch,
      projectContextReady: rt.projectContextReady,
      contextIdentityToken: rt.contextIdentityToken,
      getContextVersion: rt.getContextVersion,
      isDisposed: () => rt.disposed || record.unmounted,
      on: (event: string, fn: (detail: unknown) => void) => {
        if (typeof event !== "string" || typeof fn !== "function") return () => {};
        let set = pluginEvents.get(event);
        if (!set) {
          set = new Set();
          pluginEvents.set(event, set);
        }
        const entry: PluginEventEntry = { pluginId: pid, event, fn };
        set.add(entry);
        record.eventListeners.push(entry);
        return () => {
          set.delete(entry);
        };
      },
      later: (fn: () => void, delay: number) => {
        const tid = setTimeout(() => {
          record.timers.delete(tid);
          if (!rt.disposed && !record.unmounted) fn();
        }, delay);
        record.timers.add(tid);
        return tid;
      },
      cancelTimer: (tid: ReturnType<typeof setTimeout>) => {
        clearTimeout(tid);
        record.timers.delete(tid);
      },
      listen: (target, ev, cb, options) => {
        if (!target?.addEventListener) return () => {};
        target.addEventListener(ev, cb, options);
        const off = () => {
          try {
            target.removeEventListener(ev, cb, options);
          } catch {
            // ignore
          }
        };
        record.disposers.push(off);
        return off;
      },
    };
  }

  const pluginHost: HubPluginHost = {
    mountedFactory: (id) => mountedPlugins.has(id) ? pluginFactories.get(id) : null,
    register(id: string, factory: PluginFactory): PluginInstance | null {
      if (rt.disposed || typeof id !== "string" || !id.trim() || typeof factory !== "function") return null;
      const pid = id.trim();
      if (mountedPlugins.has(pid)) pluginHost.unmount(pid);
      pluginFactories.set(pid, factory);
      return pluginHost.mount(pid);
    },
    mount(id: string): PluginInstance | null {
      if (rt.disposed || typeof id !== "string" || !id.trim()) return null;
      const pid = id.trim();
      const existing = mountedPlugins.get(pid);
      if (existing) return existing.instance;
      const factory = pluginFactories.get(pid);
      if (typeof factory !== "function") return null;
      const titleSlot = rt.titleSlot;
      let slotEl: HTMLElement | null = titleSlot || null;
      if (titleSlot && typeof document.createElement === "function" && typeof titleSlot.appendChild === "function") {
        slotEl = document.createElement("span");
        slotEl.className = "hub-plugin-title-item";
        slotEl.dataset.pluginId = pid;
        titleSlot.appendChild(slotEl);
      }
      const record: PluginRecord = {
        id: pid,
        unmounted: false,
        titleSlotEl: slotEl,
        styleEl: null,
        drawerAppIds: [],
        settingsTabIds: [],
        eventListeners: [],
        actionHandlers: [],
        timers: new Set(),
        disposers: [],
        instance: null,
      };
      mountedPlugins.set(pid, record);
      try {
        record.instance = factory(createPluginContext(record)) || {};
      } catch (err) {
        pluginHost.unmount(pid);
        try {
          console.error("[t3-hub-plugin-mount]", pid, err);
        } catch {
          // ignore
        }
        return null;
      }
      delete rt.state.pluginLoadErrors[pid];
      rt.renderChrome();
      rt.placeTitleControls();
      if (rt.state.hubSettingsOpen) rt.renderHubSettingsPanel();
      return record.instance;
    },
    unmount(id: string): boolean {
      if (typeof id !== "string" || !id.trim()) return false;
      const pid = id.trim();
      const record = mountedPlugins.get(pid);
      if (!record) {
        try {
          document.getElementById?.(`t3-hub-plugin-style-${pid}`)?.remove?.();
        } catch {
          // ignore
        }
        return false;
      }
      record.unmounted = true;
      const disposeEntries = pluginEvents.get("dispose");
      if (disposeEntries) {
        for (const entry of Array.from(disposeEntries)) {
          if (entry.pluginId === pid) {
            try {
              entry.fn({ pluginId: pid });
            } catch {
              // ignore
            }
          }
        }
      }
      try {
        record.instance?.dispose?.();
      } catch {
        // ignore
      }
      try {
        record.instance?.unmount?.();
      } catch {
        // ignore
      }
      for (const aid of record.drawerAppIds) {
        try {
          drawerApps.get(aid)?.onClose?.();
        } catch {
          // ignore
        }
        drawerApps.delete(aid);
        if (rt.state.tab === aid) rt.state.tab = [...drawerApps.keys()][0] || "";
      }
      for (const tid of record.settingsTabIds) {
        const tab = settingsTabs.get(tid);
        if (tab?.paneEl) {
          tab.paneEl.innerHTML = "";
          try {
            tab.paneEl.remove?.();
          } catch {
            // ignore
          }
        }
        try {
          document.getElementById?.(`t3-hub-settings-plugin-pane-${tid}`)?.remove?.();
          rt.settingsPanel?.querySelector?.(`#t3-hub-settings-plugin-pane-${tid}`)?.remove?.();
        } catch {
          // ignore
        }
        settingsTabs.delete(tid);
        if (rt.state.hubSettingsTab === tid) rt.state.hubSettingsTab = "plugins";
      }
      for (const entry of record.eventListeners) pluginEvents.get(entry.event)?.delete(entry);
      for (const entry of record.actionHandlers) {
        const i = pluginActionHandlers.indexOf(entry);
        if (i >= 0) pluginActionHandlers.splice(i, 1);
      }
      record.timers.forEach((tid) => {
        clearTimeout(tid);
        clearInterval(tid as unknown as ReturnType<typeof setInterval>);
      });
      record.timers.clear();
      record.disposers.splice(0).forEach((fn) => {
        try {
          fn();
        } catch {
          // ignore
        }
      });
      if (record.titleSlotEl) {
        const titleSlot = rt.titleSlot;
        if (record.titleSlotEl === titleSlot) {
          record.titleSlotEl.innerHTML = "";
        } else {
          try {
            record.titleSlotEl.remove?.();
          } catch {
            // ignore
          }
          try {
            const slotAny = titleSlot as unknown as { children?: unknown[] } | null;
            if (slotAny && Array.isArray(slotAny.children)) {
              slotAny.children = slotAny.children.filter((c) => c !== record.titleSlotEl);
            }
          } catch {
            // ignore
          }
        }
        record.titleSlotEl = null;
      }
      try {
        record.styleEl?.remove?.();
        document.getElementById?.(`t3-hub-plugin-style-${pid}`)?.remove?.();
      } catch {
        // ignore
      }
      record.styleEl = null;
      mountedPlugins.delete(pid);
      if (!rt.disposed) {
        rt.renderChrome();
        if (rt.state.open) rt.renderTab();
        rt.placeTitleControls();
        if (rt.state.hubSettingsOpen) rt.renderHubSettingsPanel();
      }
      return true;
    },
    isMounted: (id: string) => mountedPlugins.has(String(id || "").trim()),
    listMounted: () => [...mountedPlugins.keys()],
    getPlugin: (id: string) => mountedPlugins.get(String(id || "").trim())?.instance || null,
  };

  window.__t3HubPluginHost = pluginHost;

  function consumePendingPlugins(): void {
    const queue = window.__t3HubPendingPlugins;
    if (queue && typeof queue === "object") {
      for (const [id, factory] of Object.entries(queue)) {
        delete queue[id];
        if (typeof factory === "function") pluginHost.register(id, factory);
      }
    }
  }

  function tryMountLocalPlugin(id: string): boolean {
    if (!id || rt.disposed) return false;
    consumePendingPlugins();
    if (!pluginHost.isMounted(id)) pluginHost.mount(id);
    return pluginHost.isMounted(id);
  }

  function pluginSettingsTabId(pluginId: string): string {
    for (const [tid, tab] of settingsTabs.entries()) {
      if (tab.pluginId === pluginId) return tid;
    }
    return "";
  }

  function collectPluginSnapshots(snap: DrawerSnapshot): void {
    for (const rec of mountedPlugins.values()) {
      try {
        const extra = rec.instance?.snapshot?.();
        if (extra && typeof extra === "object") Object.assign(snap, extra);
      } catch {
        // ignore
      }
    }
  }

  return {
    pluginFactories,
    mountedPlugins,
    drawerApps,
    settingsTabs,
    pluginActionHandlers,
    pluginEvents,
    pluginHost,
    emitPluginEvent,
    ensurePluginSettingsPane,
    consumePendingPlugins,
    tryMountLocalPlugin,
    pluginSettingsTabId,
    collectPluginSnapshots,
  };
}
