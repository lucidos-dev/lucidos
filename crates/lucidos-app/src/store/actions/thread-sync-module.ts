import { inRun } from '../workspaceRun';
export function loadThreadSync() {
  return inRun(import('./thread-sync'));
}
