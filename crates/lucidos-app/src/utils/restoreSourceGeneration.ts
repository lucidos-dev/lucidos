import type { RestoreGeneration } from '../store/restoreGeneration';
import { workspaceState } from '../store/workspaceState';

export interface RestoreSourceOrigin { sourceGeneration?: RestoreGeneration }
const observed = workspaceState<RestoreGeneration>(() => null);
const admitted = workspaceState(() => false);
const firstAdmitted = workspaceState<RestoreGeneration>(() => null);

export function sourceGeneration(): RestoreGeneration { return observed.current; }
export function observeSourceGeneration(generation: RestoreGeneration, sinceLoad = true): void {
  if (!admitted.current) firstAdmitted.current = sinceLoad ? generation : null;
  observed.current = generation;
  admitted.current = true;
}

export function bindSourceGeneration(): () => RestoreGeneration {
  if (!admitted.current) return () => firstAdmitted.current;
  const bound = observed.current;
  return () => bound;
}

export function isHistoricalRestoreSource(record: RestoreSourceOrigin): boolean {
  return (record.sourceGeneration ?? null) !== observed.current;
}
