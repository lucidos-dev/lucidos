import { pageState } from './workspaceState';
const refresh = pageState<(() => void) | null>(null);

export function provideReleaseCheck(fn: () => void): void {
  refresh.current = fn;
}

export function refreshReleaseCheckIfShown(): void {
  void refresh.current?.();
}
