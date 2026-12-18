import type { PluginContext } from "../drawer/types";
import type { CompanionClient, LoadedScope } from "./companion-client";
import { scopeSignatureOf } from "./protocol-v3";
import { extractRouteEnvId, isRecord, sameEnvironment, type CompanionScopeInput } from "./types";
import { projectionIdentity, type createRemoteProjectionReader } from "./remote-projection";

type Rec = Record<string, unknown>;
function rec(v: unknown): Rec { return isRecord(v) ? v : {}; }
function id(v: unknown): string { return typeof v === "string" ? v.trim() : ""; }

export function routeKey(ctx: PluginContext): string {
  try { return ctx.routeKey() || ""; } catch { return ""; }
}

export function resolveSession(ctx: PluginContext, read: ReturnType<typeof createRemoteProjectionReader>) {
  const context = rec(ctx.state?.context);
  const env = rec(context["environment"]);
  const project = rec(context["project"]);
  const routeEnvId = extractRouteEnvId(routeKey(ctx));
  const threadId = id(ctx.currentThreadId()) || id(ctx.state?.threadId) || id(context["threadId"]);
  const hostEnv = id(context["environmentId"]) || id(env["id"]);
  const localEnv = id(context["localEnvironmentId"]);
  const matching = (!context["threadId"] || context["threadId"] === threadId) &&
    (!routeEnvId || !hostEnv || sameEnvironment(routeEnvId, hostEnv));
  const remote = [context, env].some(s => s["remote"] === true || s["isRemote"] === true);
  const hostLocal = matching && !remote && context["ok"] !== false && Object.keys(context).length > 0 &&
    (!routeEnvId || sameEnvironment(routeEnvId, localEnv || hostEnv));
  const base = { threadId, routeEnvId };
  const pending = { input: { ...base, remote: true }, source: null };
  if (!threadId) return pending;
  if (hostLocal) {
    const input: CompanionScopeInput = {
      ...base, remote: false, environmentId: hostEnv || localEnv,
      projectId: id(context["projectId"]) || id(project["id"]),
      worktreeId: id(context["worktreeId"]) || id(rec(context["worktree"])["id"]),
      projectRoot: id(context["projectRoot"]) || id(project["root"]) || id(project["path"]) || id(ctx.state?.projectRoot),
      projectSlug: id(context["projectSlug"]),
    };
    return { input, source: null };
  }

  // A stale local context cannot supply project/worktree IDs for a Connect route.
  const trusted = matching && remote ? context : {};
  const expectedEnv = routeEnvId || (matching && remote ? hostEnv : "");
  const source = read(threadId, expectedEnv);
  const fiber = source && projectionIdentity(source, expectedEnv);
  if (fiber?.local) {
    if (remote || (routeEnvId && !sameEnvironment(routeEnvId, localEnv))) return pending;
    return { input: { ...base, remote: false, environmentId: fiber.environmentId }, source: null };
  }
  const host = projectionIdentity(trusted, expectedEnv);
  if (!host || (host.projectId && fiber?.projectId && host.projectId !== fiber.projectId) ||
      (host.worktreeId && fiber?.worktreeId && host.worktreeId !== fiber.worktreeId)) return pending;
  const input: CompanionScopeInput = {
    ...base, remote: true, environmentId: host.environmentId || fiber?.environmentId,
    projectId: host.projectId || fiber?.projectId, worktreeId: host.worktreeId || fiber?.worktreeId,
  };
  return { input, source };
}

export function isLiveTarget(client: CompanionClient, target: LoadedScope): boolean {
  const cur = client.scopeNow();
  return client.epoch() === target.atEpoch && cur.ok && cur.remote === target.remote && scopeSignatureOf(cur.scope) === target.sig;
}

export function liveTargetSnapshot(
  client: CompanionClient,
  renderedSig: string | null,
  hasTurns: boolean,
): LoadedScope | null {
  const loaded = client.loadedScope();
  const live = client.scopeNow();
  if (loaded === null && !hasTurns) {
    if (live.ok) {
      return { atEpoch: client.epoch(), remote: live.remote, sig: scopeSignatureOf(live.scope) };
    }
    void client.loadThread();
    return null;
  }
  if (
    loaded &&
    loaded.atEpoch === client.epoch() &&
    (renderedSig === null || renderedSig === loaded.sig) &&
    live.ok &&
    live.remote === loaded.remote &&
    scopeSignatureOf(live.scope) === loaded.sig
  ) {
    return { atEpoch: loaded.atEpoch, remote: live.remote, sig: scopeSignatureOf(live.scope) };
  }
  void client.loadThread();
  return null;
}
