import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

describe('a chunk that fails as the page leaves', () => {
  const originalLocation = (globalThis as { location?: unknown }).location;
  let reload: ReturnType<typeof vi.fn>;
  let NAVIGATION_CANCEL_WINDOW_MS: number;
  let reloadForStaleChunk: () => boolean;
  beforeEach(async () => {
    vi.resetModules();
    vi.useFakeTimers();
    reload = vi.fn();
    Object.defineProperty(globalThis, 'location', { value: { reload }, configurable: true });
    ({ NAVIGATION_CANCEL_WINDOW_MS, reloadForStaleChunk } = await import('./sw-update'));
    sessionStorage.clear();
  });
  afterEach(() => {
    vi.useRealTimers();
    Object.defineProperty(globalThis, 'location', { value: originalLocation, configurable: true });
  });

  it('does not reload, and leaves the loop guard for a real stale chunk', () => {
    window.dispatchEvent(new Event('beforeunload'));

    expect(reloadForStaleChunk()).toBe(true);
    expect(reload).not.toHaveBeenCalled();
    expect(sessionStorage.length).toBe(0);
  });

  it('reloads for a stale chunk once the page has stayed past the window', () => {
    window.dispatchEvent(new Event('beforeunload'));
    vi.advanceTimersByTime(NAVIGATION_CANCEL_WINDOW_MS);

    expect(reloadForStaleChunk()).toBe(true);
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it('does not reload or consume the loop guard when iOS fires pagehide instead of beforeunload', () => {
    window.dispatchEvent(new Event('pagehide'));

    expect(reloadForStaleChunk()).toBe(true);
    expect(reload).not.toHaveBeenCalled();
    expect(sessionStorage.length).toBe(0);
  });

  it('re-enables stale-chunk reload as soon as pageshow restores the page', () => {
    window.dispatchEvent(new Event('pagehide'));
    window.dispatchEvent(new Event('pageshow'));

    expect(reloadForStaleChunk()).toBe(true);
    expect(reload).toHaveBeenCalledTimes(1);
  });
});
