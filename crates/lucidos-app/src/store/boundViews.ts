import { flushSync } from 'preact/compat';
import { pageSignal } from './workspaceState';

type BoundViewsPhase = 'gone' | 'entering' | 'shown';

export const boundViews = pageSignal<{ generation: number; phase: BoundViewsPhase }>({ generation: 0, phase: 'shown' });

// INVARIANT: The old views unmount while their own workspace is still bound, so their cleanup writes reach its storage.
export function unmountBoundViews(): void {
  flushSync(() => { boundViews.value = { ...boundViews.peek(), phase: 'gone' }; });
}

export function mountBoundViews(): void {
  flushSync(() => { boundViews.value = { generation: boundViews.peek().generation + 1, phase: 'entering' }; });
}

export function showBoundViews(): void {
  const { generation, phase } = boundViews.peek();
  if (phase !== 'shown') boundViews.value = { generation, phase: 'shown' };
}
