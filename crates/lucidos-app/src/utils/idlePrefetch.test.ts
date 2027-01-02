import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

describe('idle prefetch', () => {
  beforeEach(() => {
    vi.resetModules();
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  const lazy = () => ({ preload: vi.fn(() => Promise.resolve()) });

  it('waits for the splash to lift before loading anything', async () => {
    const { prefetchWhenIdle, startIdlePrefetch } = await import('./idlePrefetch');
    const a = lazy();
    prefetchWhenIdle(a);
    vi.runAllTimers();
    expect(a.preload).not.toHaveBeenCalled();
    startIdlePrefetch();
    vi.runAllTimers();
    expect(a.preload).toHaveBeenCalledTimes(1);
  });

  it('still prefetches on a later task when the browser has no idle callback', async () => {
    vi.stubGlobal('requestIdleCallback', undefined);
    const { prefetchWhenIdle, startIdlePrefetch } = await import('./idlePrefetch');
    const surface = lazy();
    prefetchWhenIdle(surface);
    startIdlePrefetch();
    expect(surface.preload).not.toHaveBeenCalled();
    vi.runAllTimers();
    expect(surface.preload).toHaveBeenCalledTimes(1);
  });

  it('loads a surface registered after the splash lifted, without a second start', async () => {
    const { prefetchWhenIdle, startIdlePrefetch } = await import('./idlePrefetch');
    startIdlePrefetch();
    const late = lazy();
    prefetchWhenIdle(late);
    vi.runAllTimers();
    expect(late.preload).toHaveBeenCalledTimes(1);
  });

  it('starts once, however often the splash is dismissed', async () => {
    const { prefetchWhenIdle, startIdlePrefetch } = await import('./idlePrefetch');
    const a = lazy();
    prefetchWhenIdle(a);
    startIdlePrefetch();
    startIdlePrefetch();
    vi.runAllTimers();
    expect(a.preload).toHaveBeenCalledTimes(1);
  });

  it('prefers silent prefetch over on-demand preload when a surface offers both', async () => {
    const { prefetchWhenIdle, startIdlePrefetch } = await import('./idlePrefetch');
    const surface = {
      preload: vi.fn(() => Promise.resolve()),
      prefetch: vi.fn(() => Promise.resolve()),
    };
    prefetchWhenIdle(surface);
    startIdlePrefetch();
    vi.runAllTimers();
    expect(surface.prefetch).toHaveBeenCalledTimes(1);
    expect(surface.preload).not.toHaveBeenCalled();
  });

  it('is started by the splash dismissal itself, on every path that lifts it', async () => {
    // @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
    const { readFileSync } = await import('node:fs');
    const src: string = readFileSync(new URL('./bootSplash.ts', import.meta.url), 'utf8');
    const body = src.slice(src.indexOf('export function dismissBootSplash'));
    expect(body.slice(0, body.indexOf('\n}\n'))).toContain('startIdlePrefetch()');
  });
});
