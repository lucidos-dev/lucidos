// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  getNotifications: () => new Promise(() => {}),
}));

import { NotificationsView } from '../NotificationsView';
import { notificationsFilter, notificationsHasMore, notificationsLoadingMore, servedNotifications } from '../../../store/store';
import { SPINNER_DELAY_MS } from '../../../hooks/useDelayedLoading';

let host: HTMLDivElement;
const observe = vi.fn<(target: Element, root: IntersectionObserverInit['root']) => void>();

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  observe.mockClear();
  vi.stubGlobal('IntersectionObserver', class {
    constructor(_callback: IntersectionObserverCallback, private options?: IntersectionObserverInit) {}
    observe(target: Element) { observe(target, this.options?.root); }
    disconnect() {}
    unobserve() {}
  });
  notificationsFilter.value = 'all';
  servedNotifications.value = {
    status: 'loaded',
    data: [{ id: 'n1', title: 'Build finished', message: 'All green', read: true, created_at: new Date().toISOString() }],
  };
  notificationsHasMore.value = true;
  notificationsLoadingMore.value = true;
  host = document.createElement('div');
  host.className = 'content-pane-body';
  document.body.appendChild(host);
  act(() => { render(<NotificationsView />, host); });
});

afterEach(() => {
  render(null, host);
  host.remove();
  servedNotifications.value = { status: 'not-loaded' };
  notificationsHasMore.value = false;
  notificationsLoadingMore.value = false;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('observes the pagination sentinel in the scrolling pane, not in panel-content', () => {
  const sentinel = host.querySelector('.dropdown-panel-loading-more');
  expect(sentinel).not.toBeNull();
  expect(observe).toHaveBeenCalledWith(sentinel, host);
});

it('draws the list skeleton while the initial notification list is not loaded', () => {
  act(() => {
    notificationsLoadingMore.value = false;
    servedNotifications.value = { status: 'not-loaded' };
  });
  act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
  expect(host.querySelector('.loading-fade-skeleton .notification-row')).not.toBeNull();
  expect(host.querySelector('.empty-state')).toBeNull();
});

it('appends no placeholder before the gate opens', () => {
  expect(host.querySelector('.sk-bar')).toBeNull();
  expect(host.textContent).not.toContain('Loading');
});

it('appends two notification rows once the gate opens', () => {
  act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
  const appended = [...host.querySelectorAll('.loading-fade-skeleton')].filter((s) => s.querySelector('.sk-bar'));
  expect(appended).toHaveLength(1);
  expect(appended[0]!.children[0]!.children).toHaveLength(2);
});
