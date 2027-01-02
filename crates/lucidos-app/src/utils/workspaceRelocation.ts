import type { WorkspaceStatus } from '../api/client/control';
import { workspaceState } from './workspaceState';

type RelocationRow = Pick<
  WorkspaceStatus,
  'name' | 'health' | 'last_error' | 'delete_interrupted' | 'relocation_pending' | 'relocation_skipped'
>;

function movesOnRestart(w: RelocationRow): boolean {
  return workspaceState(w) !== 'stopped' && !w.delete_interrupted;
}

export function relocationCardMessage(w: RelocationRow): string | null {
  if (!w.relocation_skipped || movesOnRestart(w)) return null;
  return `Workspace "${w.name}" could not move: ${w.relocation_skipped}`;
}

export function relocationNote(w: RelocationRow): string | null {
  if (!w.relocation_pending && !w.relocation_skipped) return null;
  const reason = w.relocation_skipped ? `Could not move: ${w.relocation_skipped}.` : 'Waiting to move.';
  return movesOnRestart(w) ? `${reason} It moves on its next restart.` : reason;
}
