
import type { ListedWorkspace } from '../api/client/control';

export type WorkspaceState = 'healthy' | 'booting' | 'stopped' | 'unhealthy';

export function workspaceState(w: Pick<ListedWorkspace, 'health' | 'last_error'>): WorkspaceState {
  if (w.health === 'healthy') return 'healthy';
  if (w.health === 'booting' || w.health === 'restoring') return 'booting';
  return w.last_error === 'not started' ? 'stopped' : 'unhealthy';
}

export const WORKSPACE_STATE_LABEL: Record<WorkspaceState, string> = {
  healthy: 'Ready',
  booting: 'Starting…',
  stopped: 'Stopped',
  unhealthy: 'Unhealthy',
};

export function workspaceStateLabel(w: ListedWorkspace): string {
  if (w.health === 'restoring') return w.last_error || 'Restoring…';
  const state = workspaceState(w);
  return state === 'healthy' ? WORKSPACE_STATE_LABEL.healthy : w.last_error || WORKSPACE_STATE_LABEL[state];
}

export function workspaceFaultNote(w: ListedWorkspace): string | null {
  const state = workspaceState(w);
  if (state === 'unhealthy') return workspaceStateLabel(w);
  return state === 'healthy' ? w.last_error || null : null;
}
