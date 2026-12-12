import type { DrawerSnapshot, PluginFactory, SidecarHubApi, TsrRouterLike } from "../drawer/types";
import { callBackend } from "./backend-rpc";
import { disposed } from "./ws-rpc";

interface PortalFiber {
  stateNode?: { current?: PortalFiber; containerInfo?: Element };
  child?: PortalFiber;
  sibling?: PortalFiber;
  memoizedProps?: {
    "data-chat-column"?: unknown;
    popout?: {
      name: string;
      window: Window;
      chat: Element;
      popups: Element;
      threadRef?: { environmentId: string; threadId: string };
    };
  };
}

interface ThreadPortal {
  pathname: string;
  environmentId: string;
  portal: PortalFiber;
  chat: Element;
}

interface ThreadSlot {
  chat: Element;
  pathname: string;
  root: { __reactContainer$portal: PortalFiber };
  router: TsrRouterLike;
  close: () => void;
  cleanup?: () => void;
  drawer?: SidecarHubApi;
  memoryFactory?: PluginFactory | null;
  callBackend: (method: string, ...args: unknown[]) => unknown;
  hubRpc: (action: string, payload?: Record<string, unknown>) => unknown;
}

export type ThreadSnapshots = WeakMap<Element, { pathname: string; snapshot: DrawerSnapshot }>;

declare global {
  // Bound by the named bundle wrapper in build.mjs.
  const popoutScope: ThreadSlot | null;
  function mountT3Hud(child: Window, doc: Document, history: History, scope: ThreadSlot): void;
}

export function getHudReactRoot(): object | null {
  return typeof popoutScope !== "undefined" && popoutScope ? popoutScope.root : document.getElementById("root");
}

// A window name alone is insufficient. Only follow the opener's committed portal.
function threadPortals(host: Window, root: object | null): Map<Window, ThreadPortal> {
  const key = root && Object.keys(root).find(k => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
  const entry = key && root ? (root as Record<string, PortalFiber>)[key] : undefined;
  const stack = [entry?.stateNode?.current];
  const seen = new Set<PortalFiber>();
  const found = new Map<Window, ThreadPortal>();
  while (stack.length && seen.size < 30000) {
    const fiber = stack.pop();
    if (!fiber || seen.has(fiber)) continue;
    seen.add(fiber);
    if (fiber.sibling) stack.push(fiber.sibling);
    const p = fiber.memoizedProps?.popout;
    if (!p?.threadRef) {
      if (fiber.child && fiber.memoizedProps?.["data-chat-column"] == null) stack.push(fiber.child);
      continue;
    }
    const { environmentId, threadId } = p.threadRef;
    const portal = fiber.child, child = p.window;
    if (!child || !p.chat || portal?.stateNode?.containerInfo !== p.chat ||
        typeof environmentId !== "string" || !environmentId || typeof threadId !== "string" || !threadId ||
        !/^t3-thread-popout:\d+$/.test(p.name)) continue;
    try {
      if (child === host || child.closed || child.opener !== host || child.location.href !== "about:blank" ||
          child.document !== p.chat.ownerDocument || !p.chat.isConnected || p.popups?.ownerDocument !== child.document) continue;
      const pathname = `/_t3_env_/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
      found.set(child, { pathname, portal, chat: p.chat, environmentId });
    } catch { /* Navigated or closed. */ }
  }
  return found;
}

export function watchThreadPortals(previous?: ThreadSnapshots): () => ThreadSnapshots {
  const mounted = new Map<Window, ThreadSlot>();
  function sync(): void {
    if (disposed) return;
    const current = threadPortals(window, document.getElementById("root"));
    for (const [child, slot] of mounted) {
      const next = current.get(child);
      if (next?.chat !== slot.chat || next.pathname !== slot.pathname) slot.close();
    }
    for (const [child, info] of current) {
      let slot = mounted.get(child);
      if (!slot) {
        const { chat, environmentId, pathname } = info;
        const doc = chat.ownerDocument;
        const active = () => {
          try {
            return !disposed && mounted.get(child) === slot && chat.isConnected && !child.closed &&
              child.opener === window && child.document === doc && child.location.href === "about:blank";
          } catch { return false; }
        };
        const close = () => {
          if (!slot || mounted.get(child) !== slot) return;
          mounted.delete(child);
          try { child.removeEventListener("pagehide", close); } catch {}
          try { slot.cleanup?.(); } catch {}
          try { slot.drawer?.destroy(); } catch {}
          try {
            if (child.__t3HudCleanup === slot.cleanup) delete child.__t3HudCleanup;
          } catch { /* The window may have navigated away. */ }
        };
        slot = {
          chat, pathname, close, root: { __reactContainer$portal: { child: info.portal.child } },
          router: { state: { location: { pathname } } },
          callBackend: (method, ...args) => active() ? callBackend(method, ...args) : { ok: false },
          hubRpc: (action, payload) => active() && window.__t3HubRpc ? window.__t3HubRpc(action, payload) : { ok: false },
        };
        mounted.set(child, slot);
        try {
          child.addEventListener("pagehide", close, { once: true });
          child.__t3HudReleaseVersion = window.__t3HudReleaseVersion;
          child.__t3HubDrawerEmbedded = true;
          child.__t3HudRemoteRpc = async (env, ...args) => active() && env === environmentId && window.__t3HudRemoteRpc
            ? window.__t3HudRemoteRpc(env, ...args) : { ok: false };
          mountT3Hud(child, doc, child.history, slot);
          slot.cleanup = child.__t3HudCleanup;
        } catch (error) {
          close();
          console.warn("[T3 HUD] Thread window mount failed", error);
          continue;
        }
      }
      slot.root.__reactContainer$portal = { child: info.portal.child };
      const hub = window.__t3SidecarHub;
      if (!slot.drawer && hub?.installThreadDrawer) {
        const pathname = info.pathname;
        const saved = previous?.get(info.chat);
        previous?.delete(info.chat);
        hub.installThreadDrawer(child, info.chat.ownerDocument, {
          pathname, search: "", hash: "", href: "t3code://app/#" + pathname,
        }, slot.router, saved?.pathname === pathname ? saved.snapshot : null);
        slot.drawer = child.__t3SidecarHub;
      }
      const id = "t3-hub-memory";
      const factory = hub?.pluginHost?.mountedFactory?.(id);
      if (slot.drawer && slot.memoryFactory !== factory) {
        if (factory) slot.drawer.pluginHost.register(id, factory);
        else slot.drawer.pluginHost.unmount(id);
        slot.memoryFactory = factory;
      }
    }
  }
  const timer = setInterval(sync, 1200);
  return () => {
    clearInterval(timer);
    const snapshots: ThreadSnapshots = new WeakMap();
    for (const slot of mounted.values()) {
      if (slot.drawer?.snapshot && slot.chat.isConnected) {
        snapshots.set(slot.chat, { pathname: slot.pathname, snapshot: slot.drawer.snapshot() });
      }
      slot.close();
    }
    return snapshots;
  };
}
