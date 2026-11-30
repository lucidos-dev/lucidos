// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../hooks/useDelayedLoading';

const replaceDocument = vi.hoisted(() => vi.fn());
vi.mock('./documentNavigation', async (original) => ({
  ...await original<typeof import('./documentNavigation')>(),
  replaceDocument,
}));

const { openRemoteInPlace } = await import('./remoteWorkspaceOpen');

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('openRemoteInPlace timing', () => {
  it('navigates immediately without revealing when preflight finishes before the delay', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = openRemoteInPlace('dev@cloud', () => true, onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS - 50);
    expect(onReveal).not.toHaveBeenCalled();

    finish(new Response('ok'));
    await pending;

    expect(onReveal).not.toHaveBeenCalled();
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');

    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).not.toHaveBeenCalled();
  });

  it('holds navigation for the remainder of the minimum visible floor once revealed', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = openRemoteInPlace('dev@cloud', () => true, onReveal);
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

    const pending = openRemoteInPlace('dev@cloud', () => true, onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS + LOADER_MIN_VISIBLE_MS + 100);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('ok'));
    await pending;
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
  });

  it('skips navigation if the attempt is cancelled during the minimum visible floor', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    let live = true;
    const active = vi.fn(() => live);
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = openRemoteInPlace('dev@cloud', active, onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('ok'));
    await vi.advanceTimersByTimeAsync(100);
    expect(active).toHaveBeenCalledTimes(2);
    expect(replaceDocument).not.toHaveBeenCalled();

    live = false;
    await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS);
    await pending;
    expect(active).toHaveBeenCalledTimes(3);
    expect(replaceDocument).not.toHaveBeenCalled();
  });

  it('surfaces errors immediately without waiting for the minimum visible floor', async () => {
    vi.useFakeTimers();
    let finish!: (res: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; })));
    const onReveal = vi.fn();

    const pending = openRemoteInPlace('dev@cloud', () => true, onReveal);
    await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS);
    expect(onReveal).toHaveBeenCalledOnce();

    finish(new Response('unavailable', { status: 503 }));
    await expect(pending).rejects.toThrow();
    expect(replaceDocument).not.toHaveBeenCalled();
  });
});
