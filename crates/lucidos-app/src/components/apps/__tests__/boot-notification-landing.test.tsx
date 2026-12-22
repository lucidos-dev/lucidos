// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { AppUiInline } from '../AppUiInline';
import { READY_MAX_MS } from '../appFrameReveal';
import { APP_FRAME_READY_EVENT } from '../../../store/actions/app-ready-bridge';
import { dispatchDeepLink } from '../../../store/actions/in-app-notification-toast';
import { openApp } from '../../../store/actions/apps';
import { appsList, panelOverlay, threadMap, threadsLoaded } from '../../../store/store';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import type { App, Notification } from '../../../store/types';
import { _resetBootTimingForTesting, bootDeepLinkLanded, markBoot } from '../../../utils/bootTiming';
import { viewportIsMobile } from '../../../utils/viewport';
import { cancelNotificationNavigation } from '../../../utils/notificationNavigation';

vi.mock('../../../api/client', async (original) => ({
  ...(await original<typeof import('../../../api/client')>()),
  getAppApi: vi.fn().mockRejectedValue(new Error('App not found')),
  listAppsApi: vi.fn().mockResolvedValue([]),
  recordAppOpenedApi: vi.fn().mockResolvedValue(undefined),
  getNotification: vi.fn(),
  getNotifications: vi.fn(),
}));
vi.mock('../../../api/threads', async (original) => ({
  ...(await original<typeof import('../../../api/threads')>()),
  fetchThreadEvents: vi.fn(),
}));
vi.mock('../../../store/actions/notifications', async (original) => ({
  ...(await original<typeof import('../../../store/actions/notifications')>()),
  markReadOptimistic: vi.fn(),
}));
vi.mock('../../../utils/liveness', async (original) => ({
  ...(await original<typeof import('../../../utils/liveness')>()),
  postClientLog: vi.fn(),
}));

const app: App = { id: 'habit-tracker', name: 'Habit Tracker', description: '', reveal: 'on-ready', kind: 'app', reusable: false };
let host: HTMLDivElement;
let frames: Map<number, FrameRequestCallback>;

function paint() {
  const batch = [...frames.values()];
  frames.clear();
  act(() => { for (const callback of batch) callback(performance.now()); });
}

beforeEach(() => {
  vi.useFakeTimers();
  const url = new URL('/?notification=boot', window.location.href);
  window.history.replaceState({}, '', url);
  _resetBootTimingForTesting();
  markBoot('clientStarted');
  frames = new Map();
  let id = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { frames.set(++id, callback); return id; });
  vi.stubGlobal('cancelAnimationFrame', (frame: number) => { frames.delete(frame); });
  panelOverlay.value = null;
  threadMap.value = new Map();
  appsList.value = { status: 'loaded', data: [app] };
  threadsLoaded.value = false;
  viewportIsMobile.value = false;
  host = document.body.appendChild(document.createElement('div'));
});

afterEach(async () => {
  cancelNotificationNavigation();
  act(() => { render(null, host); });
  host.remove();
  await Promise.resolve();
  _resetBootTimingForTesting();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function tap(id: string, appId: string, source: 'cold-start-notification' | 'os-notification') {
  dispatchDeepLink({ notification: id, tap: { kind: 'navigate', to: { target: 'app', app_id: appId } } }, source);
}

async function mountApp(): Promise<HTMLIFrameElement> {
  await act(async () => { render(<AppUiInline layout="desktop" />, host); });
  const frame = host.querySelector('iframe');
  expect(frame).not.toBeNull();
  return frame!;
}

function fire(frame: HTMLIFrameElement, event: string) {
  act(() => { frame.dispatchEvent(new Event(event)); });
}

it('waits for actual readiness on a deferred app, even after its fuse reveals it', async () => {
  tap('boot', app.id, 'cold-start-notification');
  await vi.waitFor(() => expect(panelOverlay.value).toMatchObject({ type: 'app-ui', app }));
  const frame = await mountApp();
  fire(frame, 'load');
  paint();
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
  act(() => { vi.advanceTimersByTime(READY_MAX_MS); });
  expect(host.querySelector('.app-ui-cover:not(.is-clearing)')).toBeNull();
  paint();
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
  fire(frame, APP_FRAME_READY_EVENT);
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
  paint();
  expect(bootDeepLinkLanded.value).toBe(true);
  expect(threadsLoaded.value).toBe(false);
});

it('lands an on-load app after the real load paints', async () => {
  appsList.value = { status: 'loaded', data: [{ ...app, reveal: 'on-load' }] };
  tap('boot', app.id, 'cold-start-notification');
  await vi.waitFor(() => expect(panelOverlay.value?.type).toBe('app-ui'));
  fire(await mountApp(), 'load');
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
  paint();
  expect(bootDeepLinkLanded.value).toBe(true);
});

it('does not let a second OS tap claim the failed boot notification landing', async () => {
  const { getAppApi } = await import('../../../api/client');
  tap('boot', 'missing-app', 'cold-start-notification');
  await vi.waitFor(() => expect(getAppApi).toHaveBeenCalledWith('missing-app'));
  appsList.value = { status: 'loaded', data: [app] };
  tap('later', app.id, 'os-notification');
  await vi.waitFor(() => expect(panelOverlay.value).toMatchObject({ type: 'app-ui', app }));
  fire(await mountApp(), APP_FRAME_READY_EVENT);
  paint();
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
});

it('does not land on a paint from an app that the user has replaced', async () => {
  tap('boot', app.id, 'cold-start-notification');
  await vi.waitFor(() => expect(panelOverlay.value?.type).toBe('app-ui'));
  fire(await mountApp(), APP_FRAME_READY_EVENT);
  paint();
  act(() => openApp({ ...app, id: 'demo-director' }));
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
});

it.each(['paints', 'superseded', 'not found'])('handles a boot notification detail that %s', async (result) => {
  const { getNotification, getNotifications } = await import('../../../api/client');
  const detail: Notification = { id: 'boot', title: 'Report', message: 'Ready', read: true, created_at: '2026-01-01T00:00:00Z' };
  vi.mocked(getNotification).mockResolvedValueOnce(result === 'not found' ? null : detail);
  let finishBrowse!: (page: Awaited<ReturnType<typeof getNotifications>>) => void;
  vi.mocked(getNotifications).mockReturnValueOnce(new Promise(resolve => { finishBrowse = resolve; }));
  try {
    dispatchDeepLink({ notification: 'boot', tap: { kind: 'modal' } }, 'cold-start-notification');
    if (result === 'not found') await vi.waitFor(() => expect(getNotification).toHaveBeenCalledWith('boot'));
    else await vi.waitFor(() => expect(panelOverlay.value).toMatchObject({ type: 'notification-detail', notification: detail }));
    paint();
    expect(bootDeepLinkLanded.value).toBe(false);
    if (result === 'superseded') cancelNotificationNavigation();
    paint();
    expect(bootDeepLinkLanded.value).toBe(result === 'paints');
  } finally {
    finishBrowse({ notifications: [], unread_count: 0, has_more: false });
  }
});

it.each(['live edge', 'failed events', 'event anchor'])('handles a boot thread opening at the %s', async (target) => {
  const { fetchThreadEvents } = await import('../../../api/threads');
  const id = `thread-${target.replace(/ /g, '-')}`;
  threadMap.value = new Map([[id, makeThreadState(id)]]);
  if (target === 'failed events') vi.mocked(fetchThreadEvents).mockRejectedValue(new Error('Events unavailable'));
  else vi.mocked(fetchThreadEvents).mockResolvedValueOnce({ events: [], currentAggregate: null });
  dispatchDeepLink({ notification: 'boot', tap: { kind: 'navigate', to: {
    target: 'thread', id, event_id: target === 'event anchor' ? 'offscreen-event' : undefined,
  } } }, 'cold-start-notification');
  if (target === 'failed events') await vi.advanceTimersByTimeAsync(7000);
  await vi.waitFor(() => expect(threadMap.value.get(id)?.[target === 'failed events' ? 'eventsLoadFailed' : 'eventsLoaded']).toBe(true));
  paint();
  expect(bootDeepLinkLanded.value).toBe(false);
  paint();
  expect(bootDeepLinkLanded.value).toBe(target === 'live edge');
});
