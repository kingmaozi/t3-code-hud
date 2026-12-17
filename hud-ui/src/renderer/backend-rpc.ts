import { __fwd } from "./forward";

// Distinct, clean Git swimlane colors that work well on both stock Light (#fff) and stock Dark (#000/#141414)
export const LANE_COLORS = ["var(--hud-fg)", "var(--hud-muted)", "#8e8e8e", "#b5b5b5", "#999999", "#666666"] as const;

export function laneColor(lane: number): string {
  return LANE_COLORS[Math.abs(lane) % LANE_COLORS.length] ?? "var(--hud-fg)";
}

export const GIT_GRAPH_ICON = `<svg class="t3-git-symbol" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" aria-hidden="true"><circle cx="3.5" cy="4" r="1.7"/><circle cx="3.5" cy="12" r="1.7"/><path d="M3.5 5.7V10.3M8 2.2V13.8"/><circle cx="12.5" cy="4.5" r="1.7"/><path d="M12.5 6.2C12.5 9.2 11.3 10.6 9.8 11.5"/></svg>`;
export const GIT_BRANCH_ICON = `<svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" aria-hidden="true"><circle cx="4" cy="12" r="2"/><circle cx="12" cy="4" r="2"/><path d="M4 2V10M4 10C4 4 10 8 10 4"/></svg>`;
export const REFRESH_ICON = `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 7V3M20 7H16M4 17V21M4 17H8M5.5 8A7.5 7.5 0 0 1 18 5.5L20 7M4 17L6 18.5A7.5 7.5 0 0 0 18.5 16"/></svg>`;
export const CLOSE_ICON = `<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><path d="M4 4L12 12M12 4L4 12"/></svg>`;

// Unified RPC caller: supports live hot-swap override RPC, Electron IPC preload bridge, and loopback HTTP
export async function callBackend<T = unknown>(method: string, ...args: unknown[]): Promise<T> {
  if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.callBackend(method, ...args) as Promise<T>;
  const isHubTunnel = method === "getGitGraph" && args[0] === "__HUB_RPC__";
  const hubAction = isHubTunnel ? String(args[1] || "") : "";
  const RPC_TIMEOUT_MS = 8000;
  const isMutatingBackendMethod = /^(?:set|save|update|delete|clear|write|reset|toggle)[A-Z]/.test(String(method || ""));
  const useReadDeadline = isHubTunnel
    ? hubAction === "quota:external" ||
      /^(?:[^:]+:)+(?:get|read|list|search|status|context|resolve|check|overview|health|stats|vectorStats|worktreeInfo|catalog|matrix|slashPrompt)(?:[A-Z:]|$)/.test(hubAction)
    : !isMutatingBackendMethod;
  const scheduleBackendTimer = typeof setTimeout === "function" ? setTimeout : null;
  const cancelBackendTimer = typeof clearTimeout === "function" ? clearTimeout : null;
  const controller = typeof AbortController === "function" ? new AbortController() : null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const transport = async (): Promise<T> => {
    const post = async (cfg: { url: string; token: string }): Promise<T> => {
      const res = await fetch(`${cfg.url}/rpc`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-T3-Hud-Token": cfg.token },
        body: JSON.stringify({ method, args }),
        ...(controller ? { signal: controller.signal } : {}),
      });
      return (await res.json()) as T;
    };
    const overrideCfg = window.__t3HudOverrideRpc;
    if (overrideCfg?.url && overrideCfg.token) {
      try {
        return await post(overrideCfg);
      } catch (error) {
        if (controller?.signal?.aborted) throw error;
      }
    }
    const bridgeFn = window.__t3HudBridge?.[method];
    if (typeof bridgeFn === "function") return (await bridgeFn(...args)) as T;
    const httpCfg = window.__t3HudHttpConfig;
    if (httpCfg?.url && httpCfg.token) return post(httpCfg);
    return { ok: false, error: "HUD bridge unavailable" } as T;
  };
  if (!useReadDeadline || !scheduleBackendTimer) return transport();
  try {
    return await Promise.race([
      transport(),
      new Promise<never>((_, reject) => {
        timer = scheduleBackendTimer(() => {
          reject(new Error(`HUD RPC timed out: ${method}`));
          controller?.abort();
        }, RPC_TIMEOUT_MS);
      }),
    ]);
  } finally {
    if (timer !== undefined && cancelBackendTimer) cancelBackendTimer(timer);
  }
}

// Keep Sidecar Hub on the same authenticated transport as the resident HUD.
export const callRpc = <T = unknown>(method: string, ...args: unknown[]): Promise<T> => callBackend<T>(method, ...args);

window.__t3HubRpc = async (action: string, payload?: Record<string, unknown>): Promise<unknown> => {
  if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.hubRpc(action, payload);
  // Keep this dispatcher self-contained for standalone sidecar/VM extraction.
  const HUB_RPC_TIMEOUT_MS = 8000;
  const bridge = window.__t3HubSidecarBridge;
  const normalizedPayload = payload || {};
  if (action === "hub:update:apply") {
    // Issue #44: a lost response can follow a successful update. Send exactly
    // once through the sidecar /hub-rpc bridge; never fall back or retry.
    const sidecarPortMatch =
      typeof bridge?.url === "string" ? /^http:\/\/127\.0\.0\.1:(\d{1,5})$/.exec(bridge.url) : null;
    const sidecarPort = sidecarPortMatch ? Number(sidecarPortMatch[1]) : NaN;
    if (
      !sidecarPortMatch ||
      !(sidecarPort >= 1 && sidecarPort <= 65535) ||
      typeof bridge?.token !== "string" ||
      bridge.token.trim().length === 0
    ) {
      return { ok: false, code: "HUD_UNAVAILABLE" };
    }
    const response = await fetch(bridge.url + "/hub-rpc", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
      body: JSON.stringify({ action, payload: normalizedPayload }),
      redirect: "error",
    });
    if (!response.ok) throw new Error("HUD update response unavailable");
    return response.json();
  }
  const scheduleTimer = typeof setTimeout === "function" ? setTimeout : null;
  const cancelTimer = typeof clearTimeout === "function" ? clearTimeout : null;
  // Legacy Dream clients use the sidecar exclusively, even if a reply is lost.
  if (typeof action === "string" && action.startsWith("memory:dream:")) {
    const english = typeof __fwd.hudLang !== "undefined" && __fwd.hudLang === "en";
    if (!bridge || !bridge.url || !bridge.token) {
      return {
        ok: false,
        status: "unavailable",
        error: english ? "Dream service is not connected. Try again later." : "梦境服务未连接，请稍后重试。",
      };
    }
    const failure = (status: string, detail: string, enMessage: string, zhMessage: string) => {
      if (action !== "memory:dream:run") {
        return { ok: false, status, error: english ? `${enMessage} (${detail}).` : `${zhMessage}（${detail}）。` };
      }
      return {
        ok: false,
        status: "unknown",
        error: english
          ? `Dream run result is not yet known. Check the latest record before deciding whether to retry. (${detail})`
          : `整理结果暂无法确认，请先查看最近记录，再决定是否重试。(${detail})`,
      };
    };
    let response: Response | undefined;
    let sidecarResult: unknown;
    let jsonReadFailed = false;
    const isDreamRead = action === "memory:dream:get" && Boolean(scheduleTimer);
    const dreamController = isDreamRead && typeof AbortController === "function" ? new AbortController() : null;
    let dreamTimer: ReturnType<typeof setTimeout> | undefined;
    let dreamTimedOut = false;
    try {
      const doDreamFetchAndParse = async (): Promise<void> => {
        response = await fetch(bridge.url + "/hub-rpc", {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
          body: JSON.stringify({ action, payload: normalizedPayload }),
          ...(dreamController ? { signal: dreamController.signal } : {}),
        });
        try {
          sidecarResult = await response.json();
        } catch (parseErr) {
          if (dreamTimedOut || dreamController?.signal?.aborted) throw parseErr;
          jsonReadFailed = true;
        }
      };
      if (isDreamRead && scheduleTimer) {
        await Promise.race([
          doDreamFetchAndParse(),
          new Promise<never>((_, reject) => {
            dreamTimer = scheduleTimer(() => {
              dreamTimedOut = true;
              const timeoutErr = new Error("HUD RPC timed out: memory:dream:get") as Error & { code?: string };
              timeoutErr.code = "TimeoutError";
              reject(timeoutErr);
              dreamController?.abort();
            }, HUB_RPC_TIMEOUT_MS);
          }),
        ]);
      } else {
        await doDreamFetchAndParse();
      }
    } catch (error) {
      const errObj = error as { code?: unknown; name?: unknown } | null;
      const kind = String(errObj?.code || errObj?.name || "NetworkError");
      const detail = /^[A-Za-z][A-Za-z0-9_]{0,39}$/.test(kind) ? kind : "NetworkError";
      return failure("unavailable", detail, "Dream service connection failed", "梦境服务连接失败");
    } finally {
      if (dreamTimer !== undefined && cancelTimer) cancelTimer(dreamTimer);
    }
    if (jsonReadFailed || !sidecarResult || typeof sidecarResult !== "object" || Array.isArray(sidecarResult)) {
      const reason = jsonReadFailed ? "invalid JSON" : "invalid response";
      const detail = `HTTP ${Number(response?.status) || 0}, ${reason}`;
      return failure("invalid_response", detail, "Dream service returned an unreadable response", "梦境服务返回了无法读取的响应");
    }
    if (!response?.ok) {
      const detail = `HTTP ${Number(response?.status) || 0}`;
      return failure("sidecar_error", detail, "Dream service request failed", "梦境服务请求失败");
    }
    return sidecarResult;
  }
  const actionStr = String(action || "");
  const isReadOnlyHub =
    Boolean(scheduleTimer) &&
    (actionStr === "quota:external" ||
      /^(?:[^:]+:)+(?:get|read|list|search|status|context|resolve|check|overview|health|stats|vectorStats|worktreeInfo|catalog|matrix|slashPrompt)(?:[A-Z:]|$)/.test(actionStr));
  if (actionStr.startsWith("companion:")) {
    const compUrl = typeof bridge?.url === "string" ? bridge.url : "";
    const compToken = typeof bridge?.token === "string" ? bridge.token : "";
    const compPortMatch = /^http:\/\/127\.0\.0\.1:(\d{1,5})$/.exec(compUrl);
    const compPort = compPortMatch ? Number(compPortMatch[1]) : NaN;
    if (compPortMatch && compPort >= 1 && compPort <= 65535 && compToken.trim().length > 0) {
      const compController = isReadOnlyHub && scheduleTimer && typeof AbortController === "function" ? new AbortController() : null;
      let compTimer: ReturnType<typeof setTimeout> | undefined;
      let compTimedOut = false;
      try {
        const doCompFetch = async (): Promise<unknown> => {
          const r = await fetch(compUrl + "/hub-rpc", {
            method: "POST",
            headers: { "Content-Type": "application/json", "X-T3-Hud-Token": compToken },
            body: JSON.stringify({ action, payload: normalizedPayload }),
            redirect: "error",
            ...(compController ? { signal: compController.signal } : {}),
          });
          let parsed: unknown;
          try {
            parsed = await r.json();
          } catch {
            if (compTimedOut || compController?.signal?.aborted) {
              throw new Error(`HUD RPC timed out: ${actionStr}`);
            }
            return { ok: false, code: "COMPANION_UNAVAILABLE", error: `HTTP ${Number(r.status) || 0}` };
          }
          if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) return parsed;
          return { ok: false, code: "COMPANION_UNAVAILABLE", error: `HTTP ${Number(r.status) || 0}` };
        };
        return isReadOnlyHub && scheduleTimer
          ? await Promise.race([
              doCompFetch(),
              new Promise<never>((_, reject) => {
                compTimer = scheduleTimer(() => {
                  compTimedOut = true;
                  reject(new Error(`HUD RPC timed out: ${actionStr}`));
                  compController?.abort();
                }, HUB_RPC_TIMEOUT_MS);
              }),
            ])
          : await doCompFetch();
      } catch (compErr) {
        if (compTimedOut || compController?.signal?.aborted) throw compErr;
        const errObj = compErr as { code?: unknown; name?: unknown; message?: unknown } | null;
        const rawMsg =
          typeof errObj?.message === "string" && errObj.message.trim()
            ? errObj.message
            : typeof errObj?.code === "string" && errObj.code.trim()
              ? errObj.code
              : typeof errObj?.name === "string" && errObj.name.trim()
                ? errObj.name
                : typeof compErr === "string"
                  ? compErr
                  : "NetworkError";
        const sanitized = rawMsg.split(compToken).join("[redacted]").replace(/[\r\n\t]+/g, " ").trim().slice(0, 160) || "NetworkError";
        return { ok: false, code: "COMPANION_UNAVAILABLE", error: sanitized };
      } finally {
        if (compTimer !== undefined && cancelTimer) cancelTimer(compTimer);
      }
    }
    return await callRpc<Record<string, unknown> | null>("getGitGraph", "__HUB_RPC__", action, payload || {});
  }
  const monoNow = (): number => {
    const ms =
      typeof performance === "object" && performance !== null && typeof performance.now === "function"
        ? performance.now()
        : NaN;
    return Number.isFinite(ms) ? ms : Date.now();
  };
  const hubRpcStartedAt = monoNow();
  const hubRpcWallStartedAt = Date.now();
  const res = await callRpc<Record<string, unknown> | null>("getGitGraph", "__HUB_RPC__", action, payload || {});
  if (res && (res.ok || !/Git|Unknown method|unknown action:/i.test(String(res.error || "")))) return res;
  if (bridge && bridge.url && bridge.token) {
    const monoElapsed = monoNow() - hubRpcStartedAt;
    const wallElapsed = Date.now() - hubRpcWallStartedAt;
    const remainingMs =
      HUB_RPC_TIMEOUT_MS -
      Math.max(0, Number.isFinite(monoElapsed) ? monoElapsed : 0, Number.isFinite(wallElapsed) ? wallElapsed : 0);
    if (isReadOnlyHub && remainingMs <= 0) {
      throw new Error(`HUD RPC timed out: ${actionStr}`);
    }
    const fbController = isReadOnlyHub && typeof AbortController === "function" ? new AbortController() : null;
    let fbTimer: ReturnType<typeof setTimeout> | undefined;
    let fbTimedOut = false;
    try {
      const doFallback = async (): Promise<unknown> => {
        const r = await fetch(bridge.url + "/hub-rpc", {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
          body: JSON.stringify({ action, payload: normalizedPayload }),
          ...(fbController ? { signal: fbController.signal } : {}),
        });
        return r.ok ? await r.json() : null;
      };
      const parsed =
        isReadOnlyHub && scheduleTimer
          ? await Promise.race([
              doFallback(),
              new Promise<never>((_, reject) => {
                fbTimer = scheduleTimer(() => {
                  fbTimedOut = true;
                  reject(new Error(`HUD RPC timed out: ${actionStr}`));
                  fbController?.abort();
                }, remainingMs);
              }),
            ])
          : await doFallback();
      if (parsed) return parsed;
    } catch (fbErr) {
      if (fbTimedOut) throw fbErr;
    } finally {
      if (fbTimer !== undefined && cancelTimer) cancelTimer(fbTimer);
    }
  }
  return res;
};
