// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ToastList } from '../Toast';
import { undoAction } from '../../../store/actions/archive-all';
import { unarchiveThreads } from '../../../api/threads';
import { engineVersionStatus, rebuildEngine, restartEngine, restartBuildWatch, trustAndBuild, type EngineVersionStatus } from '../../../api/client';
import { checkEngineVersion, resetEngineVersionToastForTest } from '../../../store/actions/engine-update';
import { confirmState, engineRestarting, preferences, settleConfirm, showToast, toasts } from '../../../store/store';
import { openBuildLog } from '../../../store/engineBuildLog';
import { clearInteractiveDeliveryError, showInteractiveDeliveryError } from '../../../store/interactiveDeliveryError';

vi.mock('../../../api/threads', () => ({ unarchiveThreads: vi.fn() }));
vi.mock('../../../api/client', () => ({
  engineVersionStatus: vi.fn(), trustAndBuild: vi.fn(), rebuildEngine: vi.fn(), restartEngine: vi.fn(), restartBuildWatch: vi.fn(),
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

const host = document.createElement('div');
const settle = (run: () => void) => act(async () => {
  run();
  await new Promise(resolve => setTimeout(resolve, 0));
});
const review = { commit: 'a'.repeat(40), total: 19, newest: ['Fix navigation'] };
const status = {
  build_id: 'running', disk_build_id: 'disk', update_available: false, packaged: false,
  build_state: 'idle', source_behind_head: false, shared_build_in_progress: false,
  build_failure: { kind: 'awaits-review', summary: 'Review required', repeatable: false, review },
} satisfies EngineVersionStatus;
const button = (label: string) => Array.from(host.querySelectorAll('button')).find(b => b.textContent === label || b.ariaLabel === label)!;
const refresh = async (value: EngineVersionStatus = status) => {
  vi.mocked(engineVersionStatus).mockResolvedValue(value);
  await act(checkEngineVersion);
};

beforeEach(() => {
  vi.resetAllMocks();
  resetEngineVersionToastForTest();
  preferences.value = { status: 'loaded', data: {} };
  toasts.value = [];
  act(() => render(<ToastList />, host));
});
afterEach(() => {
  render(null, host);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  engineRestarting.value = false;
});

it('keeps Switch in place on cancellation and starts only on confirmation', async () => {
  await refresh({ ...status, update_available: true, build_failure: undefined });
  const offer = button('Switch');
  act(() => offer.click());
  const dialog = confirmState.value;
  expect(dialog.visible).toBe(true);
  act(() => offer.click());
  expect(confirmState.value).toBe(dialog);
  await settle(() => settleConfirm(false));
  expect(button('Switch')).toBe(offer);
  expect(restartEngine).not.toHaveBeenCalled();
  act(() => offer.click());
  await settle(() => settleConfirm(true));
  expect(restartEngine).toHaveBeenCalledOnce();
  expect(button('Switch')).toBeUndefined();
});

it('restores the build-watch retry after rejection', async () => {
  const request = deferred<Awaited<ReturnType<typeof restartBuildWatch>>>();
  vi.mocked(restartBuildWatch).mockReturnValue(request.promise);
  const stopped: EngineVersionStatus = { ...status, build_failure: undefined, frontend_build_watch: {
    state: 'stopped', notice_id: 'stop', since_ms: 100, acknowledged: false, cause: 'exited',
  } };
  await refresh(stopped);
  act(() => button('Restart build-watch').click());
  await refresh(stopped);
  expect(button('Restart build-watch')).toBeUndefined();
  await settle(() => request.reject(new Error('Unavailable')));
  expect(button('Restart build-watch')).toBeDefined();
  expect(host.textContent?.match(/Unavailable/g)).toHaveLength(1);
});

it.each([undefined, 'timed'])('pauses Undo expiry and gives a failed retry a new window, key=%s', async key => {
  vi.useFakeTimers();
  const request = deferred<{ unarchived: string[] }>();
  vi.mocked(unarchiveThreads).mockReturnValue(request.promise);
  act(() => showToast('Archived', 'success', { key, action: undoAction(['thread']), autoDismissMs: 100 }));
  act(() => { vi.advanceTimersByTime(99); button('Undo').click(); });
  act(() => { vi.advanceTimersByTime(100); });
  expect(host.textContent).toContain('Restoring');
  await act(async () => { request.reject(new Error('Busy')); await vi.advanceTimersByTimeAsync(0); });
  expect(host.textContent?.match(/Busy/g)).toHaveLength(1);
  expect(button('Undo')).toBeDefined();
  act(() => { vi.advanceTimersByTime(100); });
  expect(button('Undo')).toBeUndefined();
});

it.each([true, false])('finishes Undo without restoring the offer, dismissed=%s', async dismissed => {
  const request = deferred<{ unarchived: string[] }>();
  vi.mocked(unarchiveThreads).mockReturnValue(request.promise);
  act(() => showToast('Archived', 'success', { action: undoAction(['thread']), autoDismissMs: 100 }));
  act(() => button('Undo').click());
  if (dismissed) act(() => button('Dismiss').click());
  await settle(() => request.resolve({ unarchived: ['thread'] }));
  expect(button('Undo')).toBeUndefined();
  expect(host.textContent).toContain('Restored');
});

it.each(['allow', 'deny', 'fallback'])('waits for Copy command permission and keeps the remedy: %s', async permission => {
  const request = deferred<void>();
  const writeText = vi.fn(() => request.promise);
  vi.stubGlobal('navigator', { clipboard: permission === 'fallback' ? undefined : { writeText } });
  await refresh({ ...status, build_failure: { kind: 'relaunch-needed', summary: 'Update', repeatable: false, remedy: 'run command' } });
  const copy = button('Copy command');
  act(() => copy.click());
  if (permission === 'fallback') {
    expect(host.textContent).toContain('copy it by hand');
  } else {
    copy.click();
    expect(writeText).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('Copying command…');
    await settle(() => permission === 'allow' ? request.resolve() : request.reject(new Error('Denied')));
    expect(host.textContent).toContain(permission === 'allow' ? 'Command copied' : 'Failed to copy');
  }
  expect(host.textContent).toContain('run command');
  expect(button('Copy command')).toBeDefined();
});

it('collapses immediately, ignores duplicate clicks and clears before refresh finishes', async () => {
  const request = deferred<void>();
  const read = deferred<EngineVersionStatus>();
  vi.mocked(trustAndBuild).mockReturnValue(request.promise);
  await refresh();
  const trust = button('Trust and build');
  act(() => { trust.click(); trust.click(); });
  expect(host.textContent).toContain('Requesting build for 19 commits…');
  expect(host.textContent).not.toContain('Fix navigation');
  act(() => button('Show build log').click());
  expect(openBuildLog.value).toBe('engine');
  expect(host.querySelector('[data-toast-urgency]')?.getAttribute('data-toast-urgency')).toBe('urgent');
  openBuildLog.value = null;
  expect(trustAndBuild).toHaveBeenCalledExactlyOnceWith(review.commit);
  await refresh();
  expect(button('Trust and build')).toBeUndefined();
  vi.mocked(engineVersionStatus).mockReturnValue(read.promise);
  await settle(() => request.resolve());
  expect(host.textContent).toBe('');
  await settle(() => read.resolve({ ...status, build_failure: undefined }));
});

it('keeps the newer Retry when two deliveries have the same error', async () => {
  const first = Symbol();
  const second = Symbol();
  const request = deferred<void>();
  const retry = vi.fn();
  act(() => showInteractiveDeliveryError('Busy', () => request.promise.then(() => clearInteractiveDeliveryError(first)), first));
  act(() => button('Retry').click());
  act(() => showInteractiveDeliveryError('Busy', retry, second));
  await settle(() => request.resolve());
  act(() => button('Retry').click());
  expect(retry).toHaveBeenCalledOnce();
  act(() => clearInteractiveDeliveryError(second));
});

it('does not let acceptance erase a newer review', async () => {
  const request = deferred<void>();
  vi.mocked(trustAndBuild).mockReturnValue(request.promise);
  await refresh();
  act(() => button('Trust and build').click());
  await refresh({ ...status, build_failure: { ...status.build_failure, review: { ...review, commit: 'b'.repeat(40), newest: ['New change'] } } });
  await settle(() => request.resolve());
  expect(host.textContent).toContain('New change');
});

it.each([true, false])('hides only the request when dismissed, accepted=%s', async accepted => {
  const request = deferred<void>();
  vi.mocked(trustAndBuild).mockReturnValue(request.promise);
  await refresh();
  act(() => button('Trust and build').click());
  act(() => button('Dismiss').click());
  await refresh();
  expect(host.textContent).toBe('');
  await settle(() => accepted ? request.resolve() : request.reject(new Error('Denied')));
  await refresh();
  expect(Boolean(button('Trust and build'))).toBe(accepted);
  if (!accepted) expect(host.textContent).toContain('Denied');
  await refresh({ ...status, build_failure: undefined });
});

it('keeps Retry build after one visible error', async () => {
  vi.mocked(rebuildEngine).mockRejectedValue(new Error('Busy'));
  await refresh({ ...status, build_failure: { summary: 'Compile error', repeatable: true } });
  await settle(() => button('Retry build').click());
  expect(button('Retry build')).toBeDefined();
  expect(host.textContent?.match(/Busy/g)).toHaveLength(1);
});

it('shares the lock between a card and its keyboard control', async () => {
  const request = deferred<void>();
  const run = vi.fn(() => request.promise);
  act(() => showToast('Open item', 'info', { action: { label: 'Open', onClick: run } }));
  act(() => { host.querySelector<HTMLElement>('.toast')!.click(); button('Open').click(); });
  expect(run).toHaveBeenCalledOnce();
  expect(host.querySelector('.mini-spinner')).not.toBeNull();
  await act(async () => request.resolve());
});
