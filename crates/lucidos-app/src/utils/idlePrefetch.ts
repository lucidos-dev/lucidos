import { pageOwned, pageState } from '../store/workspaceState';
import { pageTimeout } from '../store/workspaceRun';

type Preloadable = {
  preload(): Promise<unknown>;
  prefetch?(): Promise<unknown>;
};

const waiting = pageOwned(new Set<Preloadable>());
const started = pageState(false);

function whenIdle(run: () => void): void {
  if (typeof requestIdleCallback === 'function') requestIdleCallback(run, { timeout: 2000 });
  else pageTimeout(run, 0);
}

function warm(surface: Preloadable): void {
  void (surface.prefetch ? surface.prefetch() : surface.preload());
}

export function prefetchWhenIdle(surface: Preloadable): void {
  if (started.current) whenIdle(() => warm(surface));
  else waiting.add(surface);
}

export function startIdlePrefetch(): void {
  if (started.current) return;
  started.current = true;
  for (const surface of waiting) whenIdle(() => warm(surface));
  waiting.clear();
}
