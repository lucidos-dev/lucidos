
type Preloadable = {
  preload(): Promise<unknown>;
  prefetch?(): Promise<unknown>;
};

const waiting = new Set<Preloadable>();
let started = false;

function whenIdle(run: () => void): void {
  if (typeof requestIdleCallback === 'function') requestIdleCallback(run, { timeout: 2000 });
  else setTimeout(run, 0);
}

function warm(surface: Preloadable): void {
  void (surface.prefetch ? surface.prefetch() : surface.preload());
}

export function prefetchWhenIdle(surface: Preloadable): void {
  if (started) whenIdle(() => warm(surface));
  else waiting.add(surface);
}

export function startIdlePrefetch(): void {
  if (started) return;
  started = true;
  for (const surface of waiting) whenIdle(() => warm(surface));
  waiting.clear();
}
