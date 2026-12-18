// Steward memory actions: pin/pin-all/forget ledger claims and edit strategy rules.

import { narrowChatHistory } from "./chat-history";
import { scopeSignatureOf, staleError, type CompanionClient, type LoadedScope } from "./companion-client";
import { companionErrorCode, type CompanionClaim } from "./types";

export interface StewardActionsDeps {
  readonly tr: (zh: string, en: string) => string;
  readonly client: CompanionClient;
  readonly getRenderedScopeSig: () => string | null;
  readonly isDisposed: () => boolean;
  readonly isConfigBusy: () => boolean;
  readonly isBusy: () => boolean;
  readonly toast: (msg: string) => void;
  readonly fail: (error: unknown) => void;
  readonly repaint: () => void;
  readonly preemptAutoAnalyze?: (alive: () => boolean) => Promise<boolean>;
  readonly onChatClearConfirmed?: () => void;
  readonly onChatCleared?: () => void;
}

export interface StewardActions {
  pinClaim(claimId: string): Promise<void>;
  pinAllClaims(): Promise<void>;
  forgetClaim(claimId: string): Promise<void>;
  dismissRule(ruleId: string): Promise<void>;
  addRule(text: string): Promise<boolean>;
  clearChatHistory(): Promise<void>;
  loadProjectChatHistory(): Promise<void>;
  isBusy(): boolean;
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

type RuleChange = { op: "add"; item: { kind: "redline" | "goal"; text: string } } | { op: "remove"; id: string };
export async function applyStrategyRule(client: CompanionClient, target: LoadedScope, change: RuleChange): Promise<void> {
  const card = client.state.strategyCard;
  if (!card || !client.isProtocolV3() || (change.op === "remove" && !card.items.some(item => item.id === change.id))) throw staleError();
  try {
    await client.callRpc("companion:strategy:apply", { ...change, baseRevision: card.revision }, { target });
  } catch (error) {
    if (companionErrorCode(error) === "REVISION_CONFLICT" && isLiveTarget(client, target)) await client.loadStrategy();
    throw error;
  }
}

export function claimRule(claim: CompanionClaim): { kind: "redline" | "goal"; text: string } {
  return { kind: claim.kind === "prohibition" || claim.polarity === "forbid" ? "redline" : "goal", text: claim.text };
}

export function createStewardActions(deps: StewardActionsDeps): StewardActions {
  const { tr, client } = deps;
  let busy = false;

  const sameTarget = (snap: LoadedScope): boolean => {
    if (deps.isDisposed() || client.epoch() !== snap.atEpoch) return false;
    const cur = client.scopeNow();
    return cur.ok && cur.remote === snap.remote && scopeSignatureOf(cur.scope) === snap.sig;
  };
  const snapshot = (): LoadedScope | null => {
    // The live session can change before the host sends its route event.
    const loaded = client.loadedScope();
    const renderedSig = deps.getRenderedScopeSig();
    if (loaded && renderedSig && renderedSig === loaded.sig && sameTarget(loaded)) return loaded;
    void client.loadThread();
    return null;
  };
  const hasClaim = (id: string): boolean => client.state.claims.some((claim) => claim.id === id);

  const confirmOnceWithRetry = async (claimId: string, snap: LoadedScope): Promise<boolean> => {
    if (!sameTarget(snap) || !hasClaim(claimId)) return false;
    const confirm = async () => {
      const claim = client.state.claims.find(c => c.id === claimId);
      if (!claim || !client.isProtocolV3() || !client.state.strategyCard) return false;
      await client.callRpc("companion:ledger:confirm", { id: claimId }, { op: "steward-pin", target: snap });
      return sameTarget(snap);
    };
    try {
      if (!(await confirm())) return false;
    } catch (error) {
      if (companionErrorCode(error) !== "REVISION_CONFLICT") throw error;
      if (!sameTarget(snap)) return false;
      await client.loadThread();
      if (!sameTarget(snap) || !hasClaim(claimId)) return false;
      if (!(await confirm())) return false;
    }
    const claim = client.state.claims.find(c => c.id === claimId);
    if (!claim || !sameTarget(snap)) return false;
    await applyStrategyRule(client, snap, { op: "add", item: claimRule(claim) });
    return sameTarget(snap);
  };

  const pinClaim = async (claimId: string): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    if (!claimId) return;
    const snap = snapshot();
    if (!snap || !hasClaim(claimId)) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!(await confirmOnceWithRetry(claimId, snap))) return;
      if (!sameTarget(snap)) return;
      await client.loadThread();
      if (!sameTarget(snap)) return;
      deps.toast(
        snap.remote
          ? tr("已在当前远端会话确认", "Confirmed in this remote session")
          : tr("已钉进项目红线，跨会话生效", "Pinned to project rules — applies across chats"),
      );
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const pinAllClaims = async (): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    const snap = snapshot();
    if (!snap) return;
    const ids = client.state.claims.filter((c) => c.status === "anchored").map((c) => c.id);
    if (ids.length === 0) return;
    busy = true;
    deps.repaint();
    let count = 0;
    try {
      if (!sameTarget(snap)) return;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      for (const id of ids) {
        if (!sameTarget(snap)) return;
        if (!(await confirmOnceWithRetry(id, snap))) return;
        count += 1;
      }
      if (!sameTarget(snap)) return;
      await client.loadThread();
      if (!sameTarget(snap)) return;
      deps.toast(
        snap.remote
          ? tr(`已在当前远端会话确认 ${count} 条`, `Confirmed ${count} items in this remote session`)
          : tr(`已将 ${count} 条全部沉淀进项目总管`, `Pinned all ${count} items to project steward`),
      );
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const forgetClaim = async (claimId: string): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    if (!claimId) return;
    const snap = snapshot();
    if (!snap || !hasClaim(claimId)) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!sameTarget(snap)) return;
      await client.callRpc("companion:ledger:forget", { id: claimId }, { op: "steward-forget", target: snap });
      if (!sameTarget(snap)) return;
      await client.loadThread();
      if (!sameTarget(snap)) return;
      deps.toast(tr("已撤回这条记忆", "Memory withdrawn"));
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const dismissRule = async (ruleId: string): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    if (!ruleId) return;
    const snap = snapshot();
    if (!snap || snap.remote || !client.state.strategyCard?.items.some((rule) => rule.id === ruleId)) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!sameTarget(snap)) return;
      await applyStrategyRule(client, snap, { op: "remove", id: ruleId });
      if (!sameTarget(snap)) return;
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const addRule = async (text: string): Promise<boolean> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return false;
    const trimmed = text.trim();
    if (!trimmed) return false;
    const snap = snapshot();
    if (!snap || snap.remote) return false;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return false;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return false;
      if (!sameTarget(snap)) return false;
      await applyStrategyRule(client, snap, { op: "add", item: { kind: "redline", text: trimmed } });
      if (!sameTarget(snap)) return false;
      deps.toast(tr("已记入跨会话项目红线", "Saved to cross-chat project rules"));
      deps.repaint();
      return true;
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
      return false;
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const clearChatHistory = async (): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    const snap = snapshot();
    if (!snap) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      deps.onChatClearConfirmed?.();
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!sameTarget(snap)) return;
      await client.callRpc("companion:chat:clear", {}, { op: "steward-chat-clear", target: snap });
      if (!sameTarget(snap)) return;
      client.state.chatTurns = [];
      client.state.projectChatTurns = [];
      client.state.projectChatLoaded = false;
      client.state.lastFinal = null;
      deps.onChatCleared?.();
      deps.toast(tr("已开启新话题（项目记忆和红线都保留着）", "Started a new topic (project memory and rules are kept)"));
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  const loadProjectChatHistory = async (): Promise<void> => {
    if (busy || deps.isDisposed() || deps.isConfigBusy() || deps.isBusy()) return;
    const snap = snapshot();
    if (!snap || snap.remote) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      if (deps.preemptAutoAnalyze && !(await deps.preemptAutoAnalyze(() => sameTarget(snap)))) return;
      if (!sameTarget(snap)) return;
      const res = await client.callRpc("companion:chat:history", { allThreads: true, limit: 30 }, { op: "steward-project-chat", target: snap });
      if (!sameTarget(snap)) return;
      client.state.projectChatTurns = narrowChatHistory(res["turns"]);
      client.state.projectChatLoaded = true;
      deps.repaint();
    } catch (error) {
      if (sameTarget(snap)) {
        deps.fail(error);
        deps.repaint();
      }
    } finally {
      busy = false;
      deps.repaint();
    }
  };

  return { pinClaim, pinAllClaims, forgetClaim, dismissRule, addRule, clearChatHistory, loadProjectChatHistory, isBusy: () => busy };
}
