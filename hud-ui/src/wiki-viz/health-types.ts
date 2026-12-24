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
