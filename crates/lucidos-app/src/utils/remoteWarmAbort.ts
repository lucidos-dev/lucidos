let abortActiveWarmers: (() => void) | null = null;

export function registerRemoteWarmAborter(abort: () => void): void {
  abortActiveWarmers = abort;
}

export function abortWarmRemoteWorkspaces(): void {
  abortActiveWarmers?.();
}
