// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { MAX_PAGES_PER_FILL, ThreadDrawer, setSectionCollapsed } from '../ThreadDrawer';
import { loadOlderThreads } from '../../../store/actions/thread-loading';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import { ALL_CHANNELS, setDrawerGrouping, setThreadChannelFilter, threadHasMore, threadMap, threadsLoaded } from '../../../store/store';

vi.mock('../../../store/actions/thread-loading', () => ({
  loadThreadEvents: vi.fn(),
  loadOlderThreads: vi.fn(),
  reloadAfterFilterChange: vi.fn(),
  filterChangedSinceLoad: () => false,
  ensureThreadInMap: vi.fn(),
}));

let host: HTMLElement;
const loadOlder = vi.mocked(loadOlderThreads);
const sentinel = () => host.querySelector('.thread-drawer-load-more');
let notifyIntersection: () => void;

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('IntersectionObserver', class {
    constructor(callback: IntersectionObserverCallback) {
      notifyIntersection = () => callback([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
    }
    observe() {}
    disconnect() {}
  });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    if (this.classList.contains('thread-drawer-list')) return new DOMRect(0, 0, 100, 200);
    if (this.classList.contains('thread-drawer-load-more')) return new DOMRect(0, 20, 1, 1);
    return new DOMRect();
  });
  host = document.createElement('div');
  document.body.append(host);
  setDrawerGrouping('folders');
  setThreadChannelFilter(new Set(ALL_CHANNELS));
  setSectionCollapsed('archive', false);
  threadsLoaded.value = true;
  threadHasMore.value = true;
  threadMap.value = new Map([['old', makeThreadState('old', { meta: { section: 'archived' } })]]);
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  loadOlder.mockReset();
  setThreadChannelFilter(new Set(ALL_CHANNELS));
  setSectionCollapsed('archive', false);
  localStorage.clear();
});

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

it('keeps filling with no further observer notification or new rows, up to the first failed page', async () => {
  loadOlder.mockResolvedValueOnce(true).mockResolvedValueOnce(true).mockResolvedValue(false);
  act(() => render(<ThreadDrawer forceVisible />, host));
  expect(loadOlder).toHaveBeenCalledOnce();
  notifyIntersection();
  expect(loadOlder).toHaveBeenCalledOnce();
  await advance(200);
  expect(sentinel()).not.toBeNull();
  expect(loadOlder).toHaveBeenCalledTimes(3);
  expect(threadMap.value.size).toBe(1);
});

it('caps an underfilled viewport even when every page lands', async () => {
  loadOlder.mockResolvedValue(true);
  act(() => render(<ThreadDrawer forceVisible />, host));
  await advance((MAX_PAGES_PER_FILL + 10) * 32);
  expect(loadOlder).toHaveBeenCalledTimes(MAX_PAGES_PER_FILL);
});

it('does not fill a collapsed Archive with an active filter, then kicks on expand', async () => {
  setThreadChannelFilter(new Set(['chat']));
  setSectionCollapsed('archive', true);
  loadOlder.mockResolvedValue(false);
  act(() => render(<ThreadDrawer forceVisible />, host));
  await advance(200);
  expect(sentinel()).toBeNull();
  expect(loadOlder).not.toHaveBeenCalled();
  act(() => setSectionCollapsed('archive', false));
  await advance(200);
  expect(sentinel()).not.toBeNull();
  expect(loadOlder).toHaveBeenCalledOnce();
});
