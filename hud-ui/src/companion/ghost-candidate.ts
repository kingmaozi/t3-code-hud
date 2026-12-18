// Candidate store for inline ghost-text prompt suggestions.
// Tracks auto (sequence-scoped) vs manual (exchange-scoped) validity and suspend state.

export type SuggestionSource = "auto" | "manual";

export interface SuggestionCandidateInput {
  readonly text: string;
  readonly scopeSignature: string;
  readonly sourceSequence?: number | null;
  readonly exchangeId?: string | null;
  readonly source: SuggestionSource;
}

export interface SuggestionCandidate {
  readonly id: string;
  readonly text: string;
  readonly scopeSignature: string;
  readonly sourceSequence: number | null;
  readonly exchangeId: string | null;
  readonly source: SuggestionSource;
  readonly generation: number;
}

export interface GhostCandidateQuery {
  readonly sourceSequence?: number | null;
  readonly exchangeId?: string | null;
  readonly scopeSignature: string;
}

export function isCandidateCurrentFor(
  candidate: SuggestionCandidate | null,
  q: GhostCandidateQuery,
): boolean {
  if (!candidate) return false;
  if (candidate.scopeSignature !== q.scopeSignature) return false;
  if (candidate.source === "auto") {
    return candidate.sourceSequence !== null && candidate.sourceSequence === (q.sourceSequence ?? null);
  }
  return candidate.exchangeId !== null && candidate.exchangeId === (q.exchangeId ?? null);
}

export interface GhostCandidateStore {
  set(input: SuggestionCandidateInput): SuggestionCandidate;
  current(): SuggestionCandidate | null;
  suspend(): void;
  resume(): void;
  isSuspended(): boolean;
  invalidate(): void;
  generation(): number;
  isCurrentFor(q: GhostCandidateQuery): boolean;
}

export function createGhostCandidateStore(): GhostCandidateStore {
  let candidate: SuggestionCandidate | null = null;
  let generation = 0;
  let suspended = false;
  return {
    set(input: SuggestionCandidateInput): SuggestionCandidate {
      generation += 1;
      candidate = {
        id: `cand-${generation}`,
        text: input.text,
        scopeSignature: input.scopeSignature,
        sourceSequence: input.sourceSequence ?? null,
        exchangeId: input.exchangeId ? String(input.exchangeId) : null,
        source: input.source,
        generation,
      };
      suspended = false;
      return candidate;
    },
    current(): SuggestionCandidate | null {
      return candidate;
    },
    suspend(): void {
      suspended = true;
    },
    resume(): void {
      suspended = false;
    },
    isSuspended(): boolean {
      return suspended;
    },
    invalidate(): void {
      candidate = null;
      suspended = false;
      generation += 1;
    },
    generation(): number {
      return generation;
    },
    isCurrentFor(q: GhostCandidateQuery): boolean {
      return isCandidateCurrentFor(candidate, q);
    },
  };
}
