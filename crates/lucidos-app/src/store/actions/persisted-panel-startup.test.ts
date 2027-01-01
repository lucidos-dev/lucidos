import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { App } from '../types';

const { listAppsApi, getAppApi, listArtifacts, takePendingNativeTaps, dispatchDeepLink, focusThread } = vi.hoisted(() => ({
  listAppsApi: vi.fn(),
  getAppApi: vi.fn(),
  listArtifacts: vi.fn(),
  takePendingNativeTaps: vi.fn(),
  dispatchDeepLink: vi.fn(),
  focusThread: vi.fn(),
}));

vi.mock('../../api/client', async (original) => ({
  ...(await original<typeof import('../../api/client')>()),
  listAppsApi,
  getAppApi,
  listArtifacts,
  getNotifications: vi.fn().mockResolvedValue({ notifications: [], has_more: false }),
  recordAppOpenedApi: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('../../utils/platform', async (original) => ({
  ...(await original<typeof import('../../utils/platform')>()),
  isTauri: () => true,
}));
vi.mock('../../utils/tauri', async (original) => ({
  ...(await original<typeof import('../../utils/tauri')>()),
  invoke: vi.fn().mockResolvedValue(undefined),
  listen: vi.fn().mockResolvedValue(() => {}),
  setTitlebarColor: vi.fn().mockResolvedValue(undefined),
  takePendingNativeTaps,
  windowReadyToShow: vi.fn(),
}));
vi.mock('./in-app-notification-toast', async (original) => ({
  ...(await original<typeof import('./in-app-notification-toast')>()),
  dispatchDeepLink,
}));
vi.mock('./threads', async (original) => ({
  ...(await original<typeof import('./threads')>()),
  focusThreadOrBootstrapResult: focusThread,
}));
vi.mock('../../utils/liveness', async (original) => ({
  ...(await original<typeof import('../../utils/liveness')>()),
  postClientLog: vi.fn(),
}));

const savedApp: App = { id: 'habit-tracker', name: 'Habit Tracker', description: '', reveal: 'on-load', kind: 'app', reusable: false };
const landingApp: App = { ...savedApp, id: 'demo-director', name: 'Demo Director' };
const savedPath = 'artifacts/report.md';
const thread = '80012b3a-b3cf-4a89-bd23-a35363db4177';
const notification = '5d8c4d96-8df1-4243-a43d-35449f689bda';
const notificationQuery = `?notification=${notification}`;
const threadQuery = `${notificationQuery}&tap=${encodeURIComponent(JSON.stringify({ kind: 'navigate', to: { target: 'thread', id: thread } }))}`;
const appQuery = `${notificationQuery}&tap=${encodeURIComponent(JSON.stringify({ kind: 'navigate', to: { target: 'app', id: landingApp.id } }))}`;

beforeAll(async () => {
  await import('./hash-deeplink-router');
  await import('./native-push');
}, 30_000);

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  localStorage.clear();
  listAppsApi.mockResolvedValue([savedApp, landingApp]);
  listArtifacts.mockResolvedValue({ artifacts: [savedPath] });
  focusThread.mockResolvedValue({ kind: 'focused' });
  getAppApi.mockResolvedValue({ ...savedApp, kind: 'widget' });
});
afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe.each([false, true])('cold-start panel routing (mobile: %s)', (mobile) => {
  it.each([
    ['thread notification', threadQuery],
    ['notification detail', notificationQuery],
    ['app notification', appQuery],
    ['thread hash', `#thread=${thread}`],
    ['notifications hash', '#notifications'],
    ['app hash', `#app=${landingApp.id}`],
  ])('never restores a stale panel en route to %s', async (_, link) => {
    vi.stubGlobal('location', new URL(`http://localhost/${link}`));
    const { panelOverlay, activeMenuItem } = await import('../store');
    const { viewportIsMobile } = await import('../../utils/viewport');
    const { setupHashDeeplinkRouting } = await import('./hash-deeplink-router');
    const { loadApps } = await import('./apps');
    const { loadArtifacts } = await import('./artifacts');
    const { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, writeWindowItem, readWindowItem } = await import('../../utils/windowStorage');
    viewportIsMobile.value = mobile;
    writeWindowItem(OPEN_APP_KEY, savedApp.id);
    writeWindowItem(OPEN_FILE_PREVIEW_KEY, savedPath);
    const seen: unknown[] = [];
    const stopWatching = panelOverlay.subscribe(overlay => { seen.push(overlay); });
    const stopRouting = setupHashDeeplinkRouting();
    try {
      await Promise.all([loadApps(), loadArtifacts()]);
      expect(seen).not.toContainEqual({ type: 'app-ui', app: savedApp });
      expect(seen).not.toContainEqual({ type: 'file-preview', path: savedPath });
      expect(getAppApi).not.toHaveBeenCalled();
      if (link.startsWith('#app=')) {
        expect(panelOverlay.value).toMatchObject({ type: 'app-ui', app: landingApp });
      } else {
        if (link !== appQuery) {
          expect(readWindowItem(OPEN_APP_KEY)).toBeNull();
          expect(readWindowItem(OPEN_FILE_PREVIEW_KEY)).toBeNull();
        }
        if (link === '#notifications') expect(activeMenuItem.value).toBe('notifications');
        else if (link.startsWith('#thread=')) expect(focusThread).toHaveBeenCalledWith(thread);
        else expect(dispatchDeepLink).toHaveBeenCalledWith(expect.objectContaining({ notification }), expect.any(String));
      }
    } finally {
      stopRouting();
      stopWatching();
    }
  });
});

it.each(['tap', 'empty app', 'empty preview'])('waits for the native startup drain: %s', async (boot) => {
  const { panelOverlay } = await import('../store');
  const { loadApps } = await import('./apps');
  const { loadArtifacts } = await import('./artifacts');
  const { setupNativePushTapRouting } = await import('./native-push');
  const { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, readWindowItem, writeWindowItem } = await import('../../utils/windowStorage');
  if (boot !== 'empty preview') writeWindowItem(OPEN_APP_KEY, savedApp.id);
  if (boot !== 'empty app') writeWindowItem(OPEN_FILE_PREVIEW_KEY, savedPath);
  let finishDrain!: (taps: Record<string, unknown>[]) => void;
  takePendingNativeTaps.mockReturnValueOnce(new Promise(resolve => { finishDrain = resolve; }));
  const routing = setupNativePushTapRouting();
  try {
    await Promise.all([loadApps(), loadArtifacts()]);
    expect(takePendingNativeTaps).toHaveBeenCalled();
    expect(panelOverlay.value).toBeNull();
    finishDrain(boot === 'tap' ? [{ notification_id: notification, tap: { kind: 'modal' } }] : []);
    if (boot === 'tap') {
      await vi.waitFor(() => expect(dispatchDeepLink).toHaveBeenCalledWith(expect.objectContaining({ notification })));
      expect(panelOverlay.value).toBeNull();
      expect(readWindowItem(OPEN_APP_KEY)).toBeNull();
      expect(readWindowItem(OPEN_FILE_PREVIEW_KEY)).toBeNull();
    } else {
      await vi.waitFor(() => expect(panelOverlay.value).toMatchObject(boot === 'empty app'
        ? { type: 'app-ui', app: savedApp }
        : { type: 'file-preview', path: savedPath }));
    }
  } finally {
    finishDrain([]);
    (await routing)();
  }
});

it.each(['existing overlay', 'pending notification'])('does not restore over an %s', async (occupied) => {
  const { panelOverlay, notificationDetailPending } = await import('../store');
  const { loadApps } = await import('./apps');
  const { loadArtifacts } = await import('./artifacts');
  const { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, writeWindowItem } = await import('../../utils/windowStorage');
  writeWindowItem(OPEN_APP_KEY, savedApp.id);
  writeWindowItem(OPEN_FILE_PREVIEW_KEY, savedPath);
  const overlay = occupied === 'existing overlay' ? { type: 'url-preview', url: 'https://example.org/' } as const : null;
  panelOverlay.value = overlay;
  if (!overlay) notificationDetailPending.value = notification;
  await Promise.all([loadApps(), loadArtifacts()]);
  expect(panelOverlay.value).toEqual(overlay);
  expect(getAppApi).not.toHaveBeenCalled();
});

it('does not apply a restored widget after a file preview opens during its lookup', async () => {
  const { panelOverlay } = await import('../store');
  const { loadApps } = await import('./apps');
  const { openFilePreview } = await import('./artifacts');
  const { OPEN_APP_KEY, writeWindowItem } = await import('../../utils/windowStorage');
  writeWindowItem(OPEN_APP_KEY, savedApp.id);
  listAppsApi.mockResolvedValueOnce([]);
  let finishLookup!: (app: App) => void;
  getAppApi.mockReturnValueOnce(new Promise(resolve => { finishLookup = resolve; }));
  await loadApps();
  expect(getAppApi).toHaveBeenCalledWith(savedApp.id);
  openFilePreview(savedPath);
  finishLookup({ ...savedApp, kind: 'widget' });
  await Promise.resolve();
  expect(panelOverlay.value).toEqual({ type: 'file-preview', path: savedPath });
});

describe('saved navigation history on cold start', () => {
  it('keeps #notifications when saved history has another tab', async () => {
    vi.stubGlobal('location', new URL('http://localhost/#notifications'));
    const { activeMenuItem } = await import('../store');
    const { NAV_KEY, canGoBack } = await import('./navigation');
    const { setupHashDeeplinkRouting } = await import('./hash-deeplink-router');
    const { writeWindowItem } = await import('../../utils/windowStorage');
    writeWindowItem(NAV_KEY, JSON.stringify({
      stack: [{ menuItem: 'settings', settingsSubview: 'main', overlay: null, wipPreviewThreadId: null }],
      cursor: 0,
    }));
    const stopRouting = setupHashDeeplinkRouting();
    try {
      void canGoBack.value;
      expect(activeMenuItem.value).toBe('notifications');
    } finally {
      stopRouting();
    }
  });

  it('does not restore a saved history overlay over a cold-start thread link', async () => {
    vi.stubGlobal('location', new URL(`http://localhost/#thread=${thread}`));
    const { panelOverlay } = await import('../store');
    const { NAV_KEY, canGoBack } = await import('./navigation');
    const { setupHashDeeplinkRouting } = await import('./hash-deeplink-router');
    const { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, readWindowItem, writeWindowItem } = await import('../../utils/windowStorage');
    writeWindowItem(OPEN_APP_KEY, savedApp.id);
    writeWindowItem(NAV_KEY, JSON.stringify({
      stack: [{ menuItem: 'apps', settingsSubview: 'main', overlay: { type: 'app-ui', app: savedApp }, wipPreviewThreadId: null }],
      cursor: 0,
    }));
    const stopRouting = setupHashDeeplinkRouting();
    try {
      void canGoBack.value;
      expect(panelOverlay.value).toBeNull();
      expect(readWindowItem(OPEN_APP_KEY)).toBeNull();
      expect(readWindowItem(OPEN_FILE_PREVIEW_KEY)).toBeNull();
    } finally {
      stopRouting();
    }
  });

  it.each(['tap', 'empty'])('gates saved history overlay on native startup drain: %s', async (boot) => {
    const { panelOverlay } = await import('../store');
    const { NAV_KEY, canGoBack } = await import('./navigation');
    const { setupNativePushTapRouting } = await import('./native-push');
    const { OPEN_APP_KEY, readWindowItem, writeWindowItem } = await import('../../utils/windowStorage');
    writeWindowItem(OPEN_APP_KEY, savedApp.id);
    writeWindowItem(NAV_KEY, JSON.stringify({
      stack: [{ menuItem: 'apps', settingsSubview: 'main', overlay: { type: 'app-ui', app: savedApp }, wipPreviewThreadId: null }],
      cursor: 0,
    }));
    let finishDrain!: (taps: Record<string, unknown>[]) => void;
    takePendingNativeTaps.mockReturnValueOnce(new Promise(resolve => { finishDrain = resolve; }));
    const routing = setupNativePushTapRouting();
    try {
      void canGoBack.value;
      expect(panelOverlay.value).toBeNull();
      finishDrain(boot === 'tap' ? [{ notification_id: notification, tap: { kind: 'modal' } }] : []);
      if (boot === 'tap') {
        await vi.waitFor(() => expect(dispatchDeepLink).toHaveBeenCalledWith(expect.objectContaining({ notification })));
        expect(panelOverlay.value).toBeNull();
        expect(readWindowItem(OPEN_APP_KEY)).toBeNull();
      } else {
        await vi.waitFor(() => expect(panelOverlay.value).toMatchObject({ type: 'app-ui', app: savedApp }));
      }
    } finally {
      finishDrain([]);
      (await routing)();
    }
  });
});
