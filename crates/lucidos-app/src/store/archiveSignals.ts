import { workspaceSignal } from './workspaceState';

export const INITIAL_ARCHIVE_SIZE = 500;

export const revealedArchiveIds = workspaceSignal<ReadonlySet<string>>(() => new Set());

export function setArchiveReveal(id: string, revealed: boolean): void {
  const current = revealedArchiveIds.peek();
  if (current.has(id) === revealed) return;
  const next = new Set(current);
  if (revealed) next.add(id);
  else next.delete(id);
  revealedArchiveIds.value = next;
}
