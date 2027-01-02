import { workspaceSignal } from './workspaceState';

export const workspaceRefused = workspaceSignal(() => false);

export function refuseWorkspace(): void {
  workspaceRefused.value = true;
}
