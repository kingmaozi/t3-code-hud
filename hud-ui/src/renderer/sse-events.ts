// Renderer SSE client for the hub bridge GET /events proxy.
// The bridge token travels only in the X-T3-Hud-Token header (never the URL),
// and Last-Event-ID resumes the Rust daemon EventBus ring after a reconnect.

export interface HudSseEvent {
  id: string;
  event: string;
  data: unknown;
  rawData: string;
}

export interface HudSseClientOptions {
  getConfig?: () => { url?: string; token?: string } | null | undefined;
  isDisposed?: () => boolean;
  isHidden?: () => boolean;
  onTelemetryChanged: () => void;
  onQuotaUpdated: () => void;
  onEvent?: (ev: HudSseEvent) => void;
  throttleMs?: number;
  retryBaseMs?: number;
  retryMaxMs?: number;
  fetchFn?: typeof fetch;
}

export interface HudSseClient {
  isConnected: () => boolean;
  onVisible: () => void;
  dispose: () => void;
}

export interface SseFrameParser {
  feed: (chunk: string) => void;
  flush: () => void;
  reset: () => void;
  getLastEventId: () => string;
  setLastEventId: (id: string) => void;
}

export function createSseFrameParser(onEvent: (ev: HudSseEvent) => void): SseFrameParser {
  let lineBuf = "";
  let lastEventId = "";
  let pendingId: string | null = null;
  let pendingEvent = "";
  let dataLines: string[] = [];

  const dispatch = (): void => {
    if (!pendingEvent && dataLines.length === 0) {
      pendingId = null;
      return;
    }
    if (pendingId != null) lastEventId = pendingId;
    pendingId = null;
    const rawData = dataLines.join("\n");
    let data: unknown = rawData;
    if (rawData) {
      try { data = JSON.parse(rawData); } catch { data = rawData; }
    }
    const ev: HudSseEvent = {
      id: lastEventId,
      event: pendingEvent || "message",
      data,
      rawData,
    };
    pendingEvent = "";
    dataLines = [];
    onEvent(ev);
  };

  const processLine = (line: string): void => {
    if (line === "") { dispatch(); return; }
    if (line.startsWith(":")) return;
    const colon = line.indexOf(":");
    const field = colon >= 0 ? line.slice(0, colon) : line;
    let value = colon >= 0 ? line.slice(colon + 1) : "";
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "id") {
      if (!value.includes("\0")) pendingId = value;
    } else if (field === "event") {
      pendingEvent = value;
    } else if (field === "data") {
      dataLines.push(value);
    }
  };

  const feed = (chunk: string): void => {
    let text = lineBuf + chunk;
    lineBuf = "";
    for (;;) {
      let idx = -1;
      let termLen = 0;
      for (let i = 0; i < text.length; i++) {
        const ch = text[i];
        if (ch === "\n") { idx = i; termLen = 1; break; }
        if (ch === "\r") {
          if (i === text.length - 1) { idx = -1; break; }
          idx = i;
          termLen = text[i + 1] === "\n" ? 2 : 1;
          break;
        }
      }
      if (idx < 0) break;
      const line = text.slice(0, idx);
      text = text.slice(idx + termLen);
      processLine(line);
    }
    lineBuf = text;
  };

  const reset = (): void => {
    lineBuf = "";
    pendingId = null;
    pendingEvent = "";
    dataLines = [];
  };

  // Strictly dispatch only on complete blank-line frames; EOF/abort/error
  // discards any buffered partial frame and never commits an uncommitted id.
  const flush = (): void => {
    reset();
  };

  return {
    feed,
    flush,
    reset,
    getLastEventId: () => lastEventId,
    setLastEventId: (id: string) => { lastEventId = String(id || ""); },
  };
}

function defaultHudBridgeConfig(): { url?: string; token?: string } | null {
  try {
    const w = window as unknown as {
      __t3HubSidecarBridge?: { url?: string; token?: string };
      __t3HudHttpConfig?: { url?: string; token?: string };
      __t3HudOverrideRpc?: { url?: string; token?: string };
    };
    return w.__t3HubSidecarBridge || w.__t3HudHttpConfig || w.__t3HudOverrideRpc || null;
  } catch {
    return null;
  }
}

export function startHudSseClient(opts: HudSseClientOptions): HudSseClient {
  const fetchFn: typeof fetch | null = opts.fetchFn || (typeof fetch === "function" ? fetch : null);
  const throttleMs = opts.throttleMs != null && opts.throttleMs >= 0 ? opts.throttleMs : 200;
  const retryBaseMs = opts.retryBaseMs != null && opts.retryBaseMs > 0 ? opts.retryBaseMs : 1000;
  const retryMaxMs = opts.retryMaxMs != null && opts.retryMaxMs >= retryBaseMs ? opts.retryMaxMs : 30000;
  let disposed = false;
  let stopped = false;
  let connected = false;
  let controller: AbortController | null = null;
  let reader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  let sleepTimer: ReturnType<typeof setTimeout> | null = null;
  let sleepResolve: (() => void) | null = null;
  let throttleTimer: ReturnType<typeof setTimeout> | null = null;
  let pendingKinds = new Set<string>();
  let lastEventId = "";

  const isGone = (): boolean => disposed || stopped || (opts.isDisposed ? opts.isDisposed() : false);
  const isHiddenNow = (): boolean => {
    try { return opts.isHidden ? opts.isHidden() : typeof document !== "undefined" && document.hidden; }
    catch { return false; }
  };

  const flushPending = (): void => {
    throttleTimer = null;
    const kinds = pendingKinds;
    pendingKinds = new Set<string>();
    if (isGone()) return;
    if (kinds.has("telemetry") || kinds.has("resync")) {
      try { opts.onTelemetryChanged(); } catch { /* ignore */ }
    }
    if (isGone()) return;
    if (kinds.has("quota") || kinds.has("resync")) {
      try { opts.onQuotaUpdated(); } catch { /* ignore */ }
    }
  };

  const schedule = (kind: string): void => {
    if (isGone()) return;
    pendingKinds.add(kind);
    if (!throttleTimer) throttleTimer = setTimeout(flushPending, throttleMs);
  };

  const handleEvent = (ev: HudSseEvent): void => {
    if (isGone()) return;
    lastEventId = ev.id;
    try { opts.onEvent?.(ev); } catch { /* ignore */ }
    if (isGone()) return;
    try {
      if (typeof window !== "undefined" && typeof CustomEvent === "function") {
        window.dispatchEvent(new CustomEvent("t3-hub-sse-event", { detail: ev }));
      }
    } catch { /* ignore */ }
    if (isGone()) return;
    if (ev.event === "telemetry:changed") schedule("telemetry");
    else if (ev.event === "quota:updated") schedule("quota");
    else if (ev.event === "resync") schedule("resync");
  };

  const wakeSleep = (): void => {
    if (sleepTimer) { clearTimeout(sleepTimer); sleepTimer = null; }
    const resolve = sleepResolve;
    sleepResolve = null;
    resolve?.();
  };

  const sleep = (ms: number): Promise<void> => new Promise((resolve) => {
    sleepResolve = resolve;
    sleepTimer = setTimeout(() => {
      sleepTimer = null;
      sleepResolve = null;
      resolve();
    }, ms);
  });

  const run = async (): Promise<void> => {
    let attempt = 0;
    while (!isGone()) {
      const cfg = opts.getConfig ? opts.getConfig() : defaultHudBridgeConfig();
      if (!fetchFn || !cfg?.url || !cfg.token) {
        stopped = true;
        break;
      }
      let connParser: SseFrameParser | null = null;
      controller = typeof AbortController === "function" ? new AbortController() : null;
      try {
        const headers: Record<string, string> = {
          Accept: "text/event-stream",
          "X-T3-Hud-Token": cfg.token,
        };
        if (lastEventId) headers["Last-Event-ID"] = lastEventId;
        const res = await fetchFn(cfg.url.replace(/\/+$/, "") + "/events", {
          headers,
          ...(controller ? { signal: controller.signal } : {}),
        });
        if (isGone()) break;
        // Older bridges have no /events route and wrong tokens never recover:
        // stop permanently and let the polling fallback carry the HUD.
        if (res.status === 404 || res.status === 403) {
          stopped = true;
          break;
        }
        if (!res.ok) throw new Error(`HUD SSE /events HTTP ${res.status}`);
        const body = (res as { body?: ReadableStream<Uint8Array> | null }).body;
        if (!body || typeof body.getReader !== "function") throw new Error("HUD SSE /events body unavailable");
        connected = true;
        attempt = 0;
        connParser = createSseFrameParser(handleEvent);
        connParser.setLastEventId(lastEventId);
        reader = body.getReader();
        const decoder = typeof TextDecoder === "function" ? new TextDecoder() : null;
        for (;;) {
          const part = await reader.read();
          if (isGone()) break;
          if (part.done) break;
          const chunk = decoder
            ? decoder.decode(part.value, { stream: true })
            : String(part.value ?? "");
          if (chunk && !isGone()) connParser.feed(chunk);
          if (isGone()) break;
        }
      } catch {
        if (isGone()) break;
      } finally {
        connParser?.reset();
        connParser = null;
        connected = false;
        try { reader?.releaseLock(); } catch { /* ignore */ }
        reader = null;
        controller = null;
      }
      if (isGone()) break;
      const backoff = Math.min(retryMaxMs, retryBaseMs * 2 ** attempt);
      attempt++;
      const jitter = Math.floor(Math.random() * 250);
      const delay = isHiddenNow() ? Math.max(backoff + jitter, 5000) : backoff + jitter;
      await sleep(delay);
    }
  };
  void run();

  return {
    isConnected: () => connected && !isGone(),
    onVisible: () => { if (!isGone()) wakeSleep(); },
    dispose: () => {
      if (disposed) return;
      disposed = true;
      connected = false;
      if (throttleTimer) { clearTimeout(throttleTimer); throttleTimer = null; }
      pendingKinds.clear();
      wakeSleep();
      try { controller?.abort(); } catch { /* ignore */ }
      controller = null;
      try { void reader?.cancel()?.catch(() => {}); } catch { /* ignore */ }
      reader = null;
    },
  };
}
