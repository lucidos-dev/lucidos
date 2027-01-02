import { pageState } from '../store/workspaceState';
const abortActiveWarmers = pageState<(() => void) | null>(null);

export function registerRemoteWarmAborter(abort: () => void): void {
  abortActiveWarmers.current = abort;
}

export function abortWarmRemoteWorkspaces(): void {
  abortActiveWarmers.current?.();
}
