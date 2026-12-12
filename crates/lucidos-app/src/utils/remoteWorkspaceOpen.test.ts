// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../hooks/useDelayedLoading';
import { createWorkspaceOpening, type WorkspaceOpening } from '../hooks/useWorkspaceOpening';

const replaceDocument = vi.hoisted(() => vi.fn());
vi.mock('./documentNavigation', async (original) => ({
  ...await original<typeof import('./documentNavigation')>(),
  replaceDocument,
}));

const { openRemoteInPlace } = await import('./remoteWorkspaceOpen');

let attempt: WorkspaceOpening;

function open(onReveal: () => void) {
  attempt = createWorkspaceOpening(onReveal);
  return openRemoteInPlace('dev@cloud', attempt);
}

afterEach(() => {
  attempt?.cancel();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('openRemoteInPlace timing', () => {
  it('reveals after a quick preflight when the source document remains visible', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = open(onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS - 50);
    expect(onReveal).not.toHaveBeenCalled();

    finish(new Response('ok'));
    await pending;

    expect(onReveal).not.toHaveBeenCalled();
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');

    await vi.advanceTimersByTimeAsync(50);
    expect(onReveal).toHaveBeenCalledOnce();
  });

  it('holds navigation for the remainder of the minimum visible floor once revealed', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = open(onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).toHaveBeenCalledOnce();

    await vi.advanceTimersByTimeAsync(100);
    finish(new Response('ok'));
    await Promise.resolve();
    expect(replaceDocument).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS - 101);
    expect(replaceDocument).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1);
    await pending;
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
  });

  it('does not add extra wait when preflight already lasted past delay plus floor', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = open(onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS + LOADER_MIN_VISIBLE_MS + 100);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('ok'));
    await pending;
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
  });

  it('skips navigation if the attempt is cancelled during the minimum visible floor', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = open(onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('ok'));
    await vi.advanceTimersByTimeAsync(100);
    expect(replaceDocument).not.toHaveBeenCalled();

    attempt.cancel();
    await pending;
    expect(replaceDocument).not.toHaveBeenCalled();
  });

  it('surfaces errors immediately without waiting for the minimum visible floor', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = open(onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('unavailable', { status: 503 }));
    await expect(pending).rejects.toThrow();
    expect(replaceDocument).not.toHaveBeenCalled();
  });

  it('completes and aborts preflights when AbortSignal.any is unavailable', async () => {
    const originalAny = Object.getOwnPropertyDescriptor(AbortSignal, 'any');
    Object.defineProperty(AbortSignal, 'any', { value: undefined, configurable: true, writable: true });
    try {
      const signals: AbortSignal[] = [];
      let finishFirst!: (res: Response) => void;
      vi.stubGlobal('fetch', vi.fn((_url, init?: RequestInit) => new Promise<Response>((resolve, reject) => {
        const signal = init!.signal!;
        signals.push(signal);
        if (signals.length === 1) finishFirst = resolve;
        signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
      })));

      const first = open(vi.fn());
      expect(signals).toHaveLength(1);
      expect(signals[0].aborted).toBe(false);
      finishFirst(new Response('ok'));
      await first;
      expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');

      const second = open(vi.fn());
      expect(signals).toHaveLength(2);
      attempt.cancel();
      expect(signals[1].aborted).toBe(true);
      await second;
    } finally {
      if (originalAny) Object.defineProperty(AbortSignal, 'any', originalAny);
    }
  });
});
