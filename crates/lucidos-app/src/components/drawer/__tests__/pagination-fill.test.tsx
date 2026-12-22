// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ThreadDrawer, setSectionCollapsed } from '../ThreadDrawer';
import { _resetArchivePagingForTest, archiveGeneration, filterChangedSinceLoad, loadOlderThreads, recordArchivePage, reloadAfterFilterChange } from '../../../store/archivePaging';
import { appliedThreadFilter } from '../../../store/appliedThreadFilter';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import { ALL_CHANNELS, archiveThreadCount, preferences, setDrawerGrouping, setThreadChannelFilter, threadMap, threadsLoaded } from '../../../store/store';

vi.mock('../../../store/actions/thread-loading', () => ({
  loadThreadEvents: vi.fn(),
  ensureThreadInMap: vi.fn(),
}));
vi.mock('../../../store/archivePaging', async (original) => ({
  ...await original<typeof import('../../../store/archivePaging')>(),
  loadOlderThreads: vi.fn(),
  reloadAfterFilterChange: vi.fn(),
  filterChangedSinceLoad: vi.fn(),
}));

let host: HTMLElement;
const loadOlder = vi.mocked(loadOlderThreads);
const sentinel = () => host.querySelector('.thread-drawer-load-more');
let notifyIntersection: () => void;
let sentinelTop: number;

beforeEach(() => {
  _resetArchivePagingForTest();
  vi.mocked(filterChangedSinceLoad).mockReturnValue(false);
  sentinelTop = 20;
  archiveThreadCount.value = 0;
  preferences.value = { status: 'not-loaded' };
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
    if (this.classList.contains('thread-drawer-load-more')) return new DOMRect(0, sentinelTop, 1, 1);
    return new DOMRect();
  });
  host = document.createElement('div');
  document.body.append(host);
  setDrawerGrouping('folders');
  setThreadChannelFilter(new Set(ALL_CHANNELS));
  setSectionCollapsed('archive', false);
  threadsLoaded.value = true;
  threadMap.value = new Map([['old', makeThreadState('old', { meta: { section: 'archived' } })]]);
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.resetAllMocks();
  setThreadChannelFilter(new Set(ALL_CHANNELS));
  setSectionCollapsed('archive', false);
  localStorage.clear();
});

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

it('fills deep coverage one frame at a time without more intersections or new rows', async () => {
  const depth = 42;
  let page = 0;
  loadOlder.mockImplementation(async () => {
    page++;
    if (page > depth) return false;
    const boundary = { id: String(page), createdAt: new Date(Date.UTC(2026, 0, -page)).toISOString() };
    recordArchivePage(appliedThreadFilter.peek(), { top: boundary, floor: boundary }, false);
    return true;
  });
  act(() => render(<ThreadDrawer forceVisible />, host));
  notifyIntersection();
  expect(loadOlder).toHaveBeenCalledOnce();
  await advance((depth + 10) * 32);
  expect(loadOlder).toHaveBeenCalledTimes(depth + 1);
  expect(threadMap.value.size).toBe(1);
});

it('stops filling an underfilled viewport if the cursor does not move', async () => {
  loadOlder.mockResolvedValue(true);
  act(() => render(<ThreadDrawer forceVisible />, host));
  await advance(200);
  expect(loadOlder).toHaveBeenCalledOnce();
});

it('reruns the filter load on resync without changing the applied selection', async () => {
  sentinelTop = 400;
  vi.mocked(reloadAfterFilterChange).mockResolvedValue();
  act(() => render(<ThreadDrawer forceVisible />, host));
  expect(reloadAfterFilterChange).not.toHaveBeenCalled();
  vi.mocked(filterChangedSinceLoad).mockReturnValue(true);
  act(() => { archiveGeneration.value++; });
  expect(reloadAfterFilterChange).toHaveBeenCalledOnce();
});

it('keeps filling when a resync discards the in-flight page without another intersection', async () => {
  let land!: (value: boolean) => void;
  loadOlder.mockReturnValueOnce(new Promise(resolve => { land = resolve; })).mockResolvedValue(false);
  act(() => render(<ThreadDrawer forceVisible />, host));
  expect(loadOlder).toHaveBeenCalledOnce();
  act(() => { archiveGeneration.value++; });
  land(false);
  await advance(200);
  expect(loadOlder).toHaveBeenCalledTimes(2);
});

it('pages in the saved offset on unpause while the drawer stays mounted', async () => {
  sentinelTop = 400;
  preferences.value = { status: 'loaded', data: {} };
  act(() => render(<ThreadDrawer forceVisible />, host));
  await advance(100);
  const list = host.querySelector<HTMLElement>('.thread-drawer-list')!;
  const rows = list.querySelector('.thread-drawer-rows');
  act(() => { preferences.value = { status: 'loading' }; });
  localStorage.setItem('lucidos-scroll-thread-drawer', '800');
  let height = 250;
  Object.defineProperties(list, {
    clientHeight: { get: () => 200 },
    scrollHeight: { get: () => height },
  });
  loadOlder.mockImplementationOnce(async () => {
    height = 1200;
    recordArchivePage(appliedThreadFilter.peek(), { top: null, floor: null }, true);
    return true;
  });
  act(() => { preferences.value = { status: 'loaded', data: {} }; });
  await advance(3100);
  expect(list.querySelector('.thread-drawer-rows')).toBe(rows);
  expect(loadOlder).toHaveBeenCalledOnce();
  expect(list.scrollTop).toBe(800);
});

it('lets the reader expand a collapsed Archive before matching rows reach the drawer', async () => {
  setThreadChannelFilter(new Set(['chat']));
  setSectionCollapsed('archive', true);
  archiveThreadCount.value = 2;
  loadOlder.mockResolvedValue(false);
  act(() => render(<ThreadDrawer forceVisible />, host));
  await advance(200);
  expect(sentinel()).toBeNull();
  expect(loadOlder).not.toHaveBeenCalled();
  const archive = [...host.querySelectorAll<HTMLElement>('[aria-expanded="false"]')]
    .find(element => element.textContent?.includes('Archive'));
  expect(archive).toBeDefined();
  act(() => archive!.click());
  await advance(200);
  expect(sentinel()).not.toBeNull();
  expect(loadOlder).toHaveBeenCalledOnce();
});
