// Steward memory actions: pin/pin-all/forget ledger claims and add/dismiss brief rules.

import { scopeSignatureOf, type CompanionClient, type LoadedScope } from "./companion-client";
import { narrowProjectBrief } from "./handoff-types";
import { companionErrorCode, isRecord } from "./types";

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
}

export interface StewardActions {
  pinClaim(claimId: string): Promise<void>;
  pinAllClaims(): Promise<void>;
  forgetClaim(claimId: string): Promise<void>;
  dismissRule(ruleId: string): Promise<void>;
  addRule(text: string): Promise<boolean>;
  isBusy(): boolean;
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

  const applyBrief = (res: Record<string, unknown>): void => {
    if (!isRecord(res["brief"])) return;
    client.state.brief = narrowProjectBrief(res["brief"]);
    if (typeof res["markdown"] === "string") client.state.briefMarkdown = res["markdown"];
  };

  const confirmOnceWithRetry = async (claimId: string, snap: LoadedScope): Promise<boolean> => {
    if (!sameTarget(snap) || !hasClaim(claimId)) return false;
    const confirm = () => client.callRpc("companion:ledger:confirm", { id: claimId }, { op: "steward-pin", target: snap });
    try {
      await confirm();
      return sameTarget(snap);
    } catch (error) {
      if (companionErrorCode(error) !== "REVISION_CONFLICT") throw error;
      if (!sameTarget(snap)) return false;
      await client.loadThread();
      if (!sameTarget(snap) || !hasClaim(claimId)) return false;
      await confirm();
      return sameTarget(snap);
    }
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
    if (!snap || snap.remote || !client.state.brief?.confirmedRules.some((rule) => rule.id === ruleId)) return;
    busy = true;
    deps.repaint();
    try {
      if (!sameTarget(snap)) return;
      const req = client.callRpc("companion:brief:dismiss", { id: ruleId }, { op: "steward-dismiss", target: snap });
      const writeSeq = client.briefWriteSeq();
      const res = await req;
      if (!sameTarget(snap) || writeSeq !== client.briefWriteSeq()) return;
      applyBrief(res);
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
      const req = client.callRpc("companion:brief:promote", { text: trimmed }, { op: "steward-add-rule", target: snap });
      const writeSeq = client.briefWriteSeq();
      const res = await req;
      if (!sameTarget(snap) || writeSeq !== client.briefWriteSeq()) return false;
      applyBrief(res);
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

  return { pinClaim, pinAllClaims, forgetClaim, dismissRule, addRule, isBusy: () => busy };
}
