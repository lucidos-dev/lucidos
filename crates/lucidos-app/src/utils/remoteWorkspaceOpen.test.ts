// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../hooks/useDelayedLoading';
import { createWorkspaceOpening, type WorkspaceOpening } from '../hooks/useWorkspaceOpening';

const replaceDocument = vi.hoisted(() => vi.fn());
vi.mock('./documentNavigation', async (original) => ({
  ...await original<typeof import('./documentNavigation')>(),
  replaceDocument,
}));

const { abortWarmRemoteWorkspaces, openRemoteInPlace, warmRemoteWorkspaces } = await import('./remoteWorkspaceOpen');
const quietKey = 'ws:dev@cloud:lucidos-splash-quiet';

function warm() {
  warmRemoteWorkspaces([{ gateway: 'cloud', unreachable: null, workspaces: [{
    id: 'dev', name: 'Dev', health: 'healthy',
  }] }]);
}

let attempt: WorkspaceOpening;

function open(onReveal: () => void) {
  attempt = createWorkspaceOpening(onReveal);
  return openRemoteInPlace('dev@cloud', attempt);
}

afterEach(() => {
  attempt?.cancel();
  abortWarmRemoteWorkspaces();
  sessionStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('completed background preflights', () => {
  it.each([14_999, 15_000])('opens at %dms without waiting, re-probing only after expiry', async (age) => {
    vi.useFakeTimers();
    const fetchHealth = vi.fn(async () => new Response('ok'));
    vi.stubGlobal('fetch', fetchHealth);
    warm();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(age);
    expect(fetchHealth).toHaveBeenCalledTimes(1);
    expect(sessionStorage.getItem(quietKey)).toBeNull();

    const onReveal = vi.fn();
    replaceDocument.mockImplementationOnce(() => {
      expect(sessionStorage.getItem(quietKey)).toBe('1');
      expect(sessionStorage.getItem(`${quietKey}-at`)).toBe(String(Date.now()));
    });
    const openedAt = Date.now();
    await open(onReveal);
    expect(Date.now()).toBe(openedAt);
    expect(fetchHealth).toHaveBeenCalledTimes(age < 15_000 ? 1 : 2);
    expect(onReveal).not.toHaveBeenCalled();
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
  });

  it.each([503, 426])('does not retain a failed warm result (%d)', async (status) => {
    vi.useFakeTimers();
    const mismatch = JSON.stringify({
      error: 'workspace_client_mismatch', incompatible: 'dev@cloud', behind: 'remote-gateway', ours: 2,
    });
    const fetchHealth = vi.fn(async () => new Response('ok'))
      .mockImplementationOnce(async () => new Response(mismatch, { status }));
    vi.stubGlobal('fetch', fetchHealth);
    warm();
    await vi.advanceTimersByTimeAsync(0);
    expect(sessionStorage.getItem(quietKey)).toBeNull();

    await open(vi.fn());
    expect(fetchHealth).toHaveBeenCalledTimes(2);
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
  });

  it('fetches again on a retry after a warmed navigation is refused', async () => {
    vi.useFakeTimers();
    const mismatch = {
      error: 'workspace_client_mismatch', incompatible: 'dev@cloud', behind: 'remote-gateway', ours: 2,
    };
    const fetchHealth = vi.fn<typeof fetch>()
      .mockImplementationOnce(async () => new Response('ok'))
      .mockImplementationOnce(async () => new Response(JSON.stringify(mismatch), { status: 426 }));
    vi.stubGlobal('fetch', fetchHealth);
    warm();
    await vi.advanceTimersByTimeAsync(0);
    await open(vi.fn());
    expect(fetchHealth).toHaveBeenCalledTimes(1);

    attempt.cancel();
    sessionStorage.clear();
    await expect(open(vi.fn())).resolves.toMatchObject({ route: { slug: 'dev', gateway: 'cloud' } });
    expect(fetchHealth).toHaveBeenCalledTimes(2);
    expect(replaceDocument).toHaveBeenCalledTimes(1);
    expect(sessionStorage.getItem(quietKey)).toBeNull();
  });
});

it('preserves the notifications landing after a successful workspace preflight', async () => {
  const fetchHealth = vi.fn(async () => new Response('ok'));
  vi.stubGlobal('fetch', fetchHealth);
  attempt = createWorkspaceOpening(vi.fn());

  await openRemoteInPlace('dev@cloud', attempt, 'notifications');

  expect(fetchHealth).toHaveBeenCalledExactlyOnceWith('/dev@cloud/api/v1/health', expect.anything());
  expect(sessionStorage.getItem(quietKey)).toBe('1');
  expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1#notifications');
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
    expect(sessionStorage.getItem(quietKey)).toBeNull();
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
    expect(sessionStorage.getItem(quietKey)).toBeNull();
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

      sessionStorage.clear();
      const second = open(vi.fn());
      expect(signals).toHaveLength(2);
      attempt.cancel();
      expect(signals[1].aborted).toBe(true);
      await second;
      expect(sessionStorage.getItem(quietKey)).toBeNull();
    } finally {
      if (originalAny) Object.defineProperty(AbortSignal, 'any', originalAny);
    }
  });
});
