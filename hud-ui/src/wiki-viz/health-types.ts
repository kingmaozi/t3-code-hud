export type HealthRpc = (action: string, payload: Record<string, unknown>) => Promise<unknown>;
export interface HealthScope {
  scope: object;
  remote: boolean;
  projectRoot: string;
}
export interface HealthDeps {
  hubRpc?: HealthRpc;
  getHealthScope: () => HealthScope | null;
  isDisposed: () => boolean;
  repaint: () => void;
}
export const healthTabs = ["defects", "conflicts", "candidates", "drift"] as const;
export type HealthTab = typeof healthTabs[number];
export interface HealthRow {
  id: string;
  title: string;
  detail: string;
  blocker?: boolean;
}
export interface GraphReport {
  indexed: boolean;
  stale: boolean;
  metrics: number[];
  hotspots: string[];
}
export interface HealthState {
  busy: boolean;
  passBPreview?: PassBPreviewState;
  reconcileState?: BoundaryReconcileState;
  passBError?: string;
  reconcileError?: string;
  loaded: boolean;
  tab: HealthTab;
  error: string;
  graph?: GraphReport;
  dream?: { enabled: boolean; merged: number; queued: number };
  defects?: HealthRow[];
  conflicts?: HealthRow[];
  candidates?: HealthRow[];
  driftCount?: number;
  drift?: HealthRow[];
}
export function emptyHealth(): HealthState {
  return { busy: false, loaded: false, tab: "defects", error: "" };
}

export type PassBKind = "supersede" | "retire" | "merge" | "resolve_conflict";
export interface PassBProposal {
  proposalId: string;
  kind: PassBKind;
  targetIds: string[];
  summary: string;
  mergedContent?: string | null;
  reason: string;
  protected: boolean;
}
export interface PassBPreviewState {
  previewId: string;
  expiresAtMs: number;
  recordGenSnapshot: number;
  scopeKey: string;
  proposals: PassBProposal[];
  skippedBlocked: number;
  selectedIds: string[];
  lastApplied?: { applied: number; newRecordGen: number } | null;
}
export interface BoundaryReconcileState {
  dryRun: boolean;
  missing: string[];
  stale: string[];
  orphan: string[];
  blocked: string[];
  repaired: number;
}

function objectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function natural(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function identifier(value: unknown): value is string {
  return typeof value === "string" && value.trim().length > 0;
}
function proposal(value: unknown): PassBProposal | null {
  if (!objectRecord(value)) return null;
  const { proposalId, kind, targetIds, summary, reason, mergedContent } = value;
  if (!identifier(proposalId) || typeof value.protected !== "boolean" ||
      (kind !== "supersede" && kind !== "retire" && kind !== "merge" && kind !== "resolve_conflict") ||
      !Array.isArray(targetIds) || !targetIds.every(identifier) ||
      typeof summary !== "string" || typeof reason !== "string" ||
      (mergedContent != null && typeof mergedContent !== "string")) return null;
  return { proposalId, kind, targetIds, summary, reason, mergedContent, protected: value.protected };
}
export function narrowPassBPreview(raw: unknown): PassBPreviewState | null {
  if (!objectRecord(raw)) return null;
  const { previewId, expiresAtMs, recordGenSnapshot, scopeKey, skippedBlocked } = raw;
  if (!Array.isArray(raw.proposals) || !identifier(scopeKey) || !natural(expiresAtMs) ||
      !natural(recordGenSnapshot) || !natural(skippedBlocked)) return null;
  if (!identifier(previewId) && !(previewId === "" && raw.proposals.length === 0)) return null;
  const proposals: PassBProposal[] = [], seen = new Set<string>();
  for (const item of raw.proposals) {
    const p = proposal(item);
    if (!p) continue;
    if (seen.has(p.proposalId)) return null;
    seen.add(p.proposalId);
    proposals.push(p);
  }
  return { previewId, expiresAtMs, recordGenSnapshot, scopeKey, proposals, skippedBlocked, lastApplied: null,
    selectedIds: proposals.filter(p => !p.protected).map(p => p.proposalId) };
}
export function narrowBoundaryReconcile(raw: unknown): BoundaryReconcileState | null {
  if (!objectRecord(raw)) return null;
  const { dryRun, missing, stale, orphan, blocked, repaired } = raw;
  if (typeof dryRun !== "boolean" || !natural(repaired) || !Array.isArray(missing) ||
      !Array.isArray(stale) || !Array.isArray(orphan) || !Array.isArray(blocked)) return null;
  return { dryRun, missing: missing.filter(identifier), stale: stale.filter(identifier),
    orphan: orphan.filter(identifier), blocked: blocked.filter(identifier), repaired };
}
export function canRepair(state?: BoundaryReconcileState): boolean {
  return !!state?.dryRun && !!(state.missing.length || state.stale.length || state.orphan.length);
}
