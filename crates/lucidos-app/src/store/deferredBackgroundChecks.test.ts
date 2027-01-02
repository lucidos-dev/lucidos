import { beforeEach, expect, it, vi } from 'vitest';
const m = vi.hoisted(() => ({ idle: undefined as undefined | { preload(): Promise<unknown> }, prefetch: vi.fn(), preload: vi.fn(), start: vi.fn(), toast: vi.fn() }));
vi.mock('../utils/idlePrefetch', () => ({ prefetchWhenIdle: (surface: { preload(): Promise<unknown> }) => { m.idle = surface; } }));
vi.mock('../utils/lazyComponent', () => ({ lazyModule: () => ({ prefetch: m.prefetch, preload: m.preload, get: () => ({ startBackgroundChecks: m.start }) }) }));
vi.mock('./store', () => ({ showToast: m.toast, removeToast: vi.fn() }));
import { startDeferredBackgroundChecks } from './deferredBackgroundChecks';
import { joinSliceLoadsDuring } from './bootstrapSliceLoads';

const checks = { refreshEngine: vi.fn(), refreshRelease: vi.fn(), refreshSlowness: vi.fn(), stop: vi.fn() };
beforeEach(() => {
  vi.clearAllMocks();
  m.prefetch.mockReset().mockResolvedValue(true);
  m.preload.mockReset().mockResolvedValue(true);
  m.start.mockReturnValue(checks);
});

it('waits for idle, flushes early version events once, and then forwards wake reads', async () => {
  const background = startDeferredBackgroundChecks();
  background.refreshEngine();
  background.refreshEngine();
  background.refreshRelease();
  expect(m.prefetch).not.toHaveBeenCalled();
  expect(m.start).not.toHaveBeenCalled();
  await Promise.all([m.idle!.preload(), m.idle!.preload()]);
  expect(m.prefetch).toHaveBeenCalledOnce();
  expect(m.preload).not.toHaveBeenCalled();
  expect(m.start).toHaveBeenCalledOnce();
  expect(checks.refreshEngine).toHaveBeenCalledOnce();
  background.refreshEngine();
  background.refreshRelease();
  background.refreshSlowness();
  expect(checks.refreshEngine).toHaveBeenCalledTimes(2);
  expect(checks.refreshRelease).toHaveBeenCalledOnce();
  expect(checks.refreshSlowness).toHaveBeenCalledOnce();
  background.stop();
  expect(checks.stop).toHaveBeenCalledOnce();
});

it('does not queue or forward a version read already covered by gap repair', async () => {
  const background = startDeferredBackgroundChecks();
  const snapshot = Promise.resolve();
  joinSliceLoadsDuring(snapshot, background.refreshEngine);
  await m.idle!.preload();
  joinSliceLoadsDuring(snapshot, background.refreshEngine);
  expect(checks.refreshEngine).not.toHaveBeenCalled();
  background.stop();
});

it('offers Retry after a failed chunk and then starts the checks', async () => {
  m.prefetch.mockResolvedValueOnce(false);
  const background = startDeferredBackgroundChecks();
  await m.idle!.preload();
  expect(m.start).not.toHaveBeenCalled();
  expect(m.preload).not.toHaveBeenCalled();
  m.toast.mock.calls[0][2].action.onClick();
  await vi.waitFor(() => expect(m.start).toHaveBeenCalledOnce());
  expect(m.preload).toHaveBeenCalledOnce();
  background.stop();
});

it('prevents late installation when stopped during the fetch', async () => {
  let complete!: (loaded: boolean) => void;
  m.prefetch.mockImplementationOnce(() => new Promise<boolean>((resolve) => { complete = resolve; }));
  const background = startDeferredBackgroundChecks();
  const loading = m.idle!.preload();
  background.stop();
  complete(true);
  await loading;
  expect(m.start).not.toHaveBeenCalled();
  expect(m.toast).not.toHaveBeenCalled();
});
