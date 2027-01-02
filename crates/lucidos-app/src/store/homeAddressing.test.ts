// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import type { DeepLinkTarget } from './actions/notification-deeplink';

const THREAD = '11111111-1111-4111-8111-111111111111';

const opened = vi.hoisted((): { in: string | null; what: unknown }[] => []);
const nativeTaps = vi.hoisted((): Record<string, unknown>[] => []);
const switches = vi.hoisted((): string[] => []);
const worker = vi.hoisted(() => Object.assign(new EventTarget(), { controller: null }));

const home = vi.hoisted(() => ({ fits: true }));
const replaced = vi.hoisted((): string[] => []);

vi.mock('./workspaceCheck', () => ({
  checkWorkspace: async () => home.fits ? { kind: 'in-place', identity: {} } : { kind: 'own-page' },
}));
vi.mock('../utils/documentNavigation', async (original) => ({
  ...await original<typeof import('../utils/documentNavigation')>(),
  loadFreshDocument: (href: string) => { replaced.push(href); },
}));
vi.mock('./leaveWorkspaceCheck', () => ({ agreesToLeave: async () => true }));
vi.mock('./enterWorkspace', async () => {
  const { bindBasePath } = await import('../utils/basePath');
  return {
    startWorkspace: (land?: () => void) => { land?.(); return () => {}; },
    leaveWorkspace: () => {},
    bindWorkspace: (route: string) => { switches.push(route); bindBasePath(route); },
    enterWorkspace: async (_identity: unknown, land: () => void) => { land(); },
  };
});
vi.mock('./actions/threads', async (original) => ({
  ...await original<typeof import('./actions/threads')>(),
  focusThreadOrBootstrapResult: async (id: string) => {
    const { WORKSPACE_ID } = await import('../utils/basePath');
    opened.push({ in: WORKSPACE_ID, what: id });
    return { kind: 'focused' };
  },
}));
vi.mock('./actions/in-app-notification-toast', async (original) => {
  const [actual, bound] = await Promise.all([
    original<typeof import('./actions/in-app-notification-toast')>(), import('../utils/basePath'),
  ]);
  return {
    ...actual,
    dispatchDeepLink: (target: DeepLinkTarget) => { opened.push({ in: bound.WORKSPACE_ID, what: target.thread }); },
  };
});
vi.mock('./actions/push', () => ({
  recoverServiceWorker: async () => {}, refreshPushSubscription: async () => {}, unregisterServiceWorker: async () => {},
}));
vi.mock('./actions/client-update', async (original) => ({
  ...await original<typeof import('./actions/client-update')>(),
  syncClientUpdateFromBuild: async () => false,
}));
vi.mock('../utils/platform', async (original) => ({
  ...await original<typeof import('../utils/platform')>(),
  isTauri: () => true,
}));
vi.mock('../utils/tauri', async (original) => ({
  ...await original<typeof import('../utils/tauri')>(),
  takePendingNativeTaps: async () => nativeTaps.splice(0),
  listen: async () => () => {},
  invoke: async () => null,
  setTitlebarColor: async () => {},
  windowReadyToShow: async () => {},
}));
vi.mock('../utils/devServerBundle', async (original) => ({
  ...await original<typeof import('../utils/devServerBundle')>(),
  isDevServerBundle: () => false,
}));

let paths: typeof import('../utils/basePath');
let store: typeof import('./store');
let stop: () => void;

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

beforeAll(async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/alpha/">';
  history.replaceState({}, '', '/alpha/');
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}')));
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: Object.assign(worker, {
      register: async () => ({}), ready: Promise.resolve(new EventTarget()), getRegistration: async () => undefined,
    }),
  });
  store = await import('./store');
  paths = await import('../utils/basePath');
  const { startPage } = await import('./pageStartup');
  await import('./actions/thread-sync');
  store.threadsLoaded.value = true;
  stop = startPage();
  await settle();
  return () => {
    stop();
    vi.unstubAllGlobals();
    Reflect.deleteProperty(navigator, 'serviceWorker');
  };
}, 30_000);

beforeEach(() => {
  paths.bindBasePath('bravo');
  switches.length = 0;
  opened.length = 0;
  replaced.length = 0;
  home.fits = true;
});
afterEach(() => { history.replaceState({}, '', '/alpha/'); });

const fromWorker = (data: unknown) => { worker.dispatchEvent(new MessageEvent('message', { data })); };
const resume = () => {
  for (const event of ['focus', 'pageshow']) window.dispatchEvent(new Event(event));
  document.dispatchEvent(new Event('visibilitychange'));
};

const NATIVE_TAP = 'a tap waiting in the desktop app';

const WAYS_IN: Record<string, () => void> = {
  'a changed hash': () => {
    history.replaceState({}, '', `/alpha/#thread=${THREAD}`);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  },
  'a resume with a hash': () => {
    history.replaceState({}, '', `/alpha/#thread=${THREAD}`);
    resume();
  },
  "a service worker's deep link": () => {
    fromWorker({ type: 'lucidos:deep-link', target: { notification_id: 'n-1', thread_id: THREAD } });
  },
  [NATIVE_TAP]: () => {
    nativeTaps.push({ notification_id: 'n-1', thread_id: THREAD });
    window.dispatchEvent(new Event('focus'));
  },
};

it.each(Object.entries(WAYS_IN))('%s goes home first, then opens the thread there', async (_name, arrive) => {
  arrive();
  await vi.waitFor(() => { expect(opened.length).toBeGreaterThan(0); });
  await settle();
  expect(opened).toEqual([{ in: 'alpha', what: THREAD }]);
  expect(switches).toEqual(['alpha']);
});

it.each(Object.entries(WAYS_IN).filter(([name]) => name !== NATIVE_TAP))('%s opens the thread on a fresh home page when this one no longer fits', async (_name, arrive) => {
  home.fits = false;
  arrive();
  await vi.waitFor(() => { expect(replaced).toHaveLength(1); });
  expect(opened).toEqual([]);
  const { hash, pathname } = new URL(replaced[0], location.origin);
  expect(pathname).toBe('/alpha/');
  expect(new URLSearchParams(hash.slice(1)).get('thread')).toBe(THREAD);
});

it('keeps every tap waiting in the desktop app for the fresh home page, which opens each once', async () => {
  const { setupNativePushTapRouting } = await import('./actions/native-push');
  home.fits = false;
  nativeTaps.push({ notification_id: 'n-1', thread_id: 't-1' }, { notification_id: 'n-2', thread_id: 't-2' });
  window.dispatchEvent(new Event('focus'));
  await vi.waitFor(() => { expect(replaced).toEqual(['/alpha/']); });
  nativeTaps.push({ notification_id: 'n-3', thread_id: 't-3' });
  window.dispatchEvent(new Event('focus'));
  await vi.waitFor(() => { expect(replaced).toHaveLength(2); });
  expect(opened).toEqual([]);

  paths.bindBasePath('alpha');
  nativeTaps.push({ notification_id: 'n-4', thread_id: 't-4' });
  (await setupNativePushTapRouting())();
  await settle();
  const all = ['t-1', 't-2', 't-3', 't-4'].map((what) => ({ in: 'alpha', what }));
  expect(opened).toEqual(all);
  (await setupNativePushTapRouting())();
  await settle();
  expect(opened).toEqual(all);
});

it('opens a waiting tap when the saved list cannot be read', async () => {
  const { setupNativePushTapRouting } = await import('./actions/native-push');
  home.fits = false;
  nativeTaps.push({ notification_id: 'n-1', thread_id: 't-1' });
  window.dispatchEvent(new Event('focus'));
  await vi.waitFor(() => { expect(replaced).toHaveLength(1); });
  const keys = Array.from({ length: sessionStorage.length }, (_, index) => sessionStorage.key(index)!);
  const savedKey = keys.find((key) => sessionStorage.getItem(key)?.includes('t-1'))!;
  expect(savedKey).toBeDefined();
  sessionStorage.setItem(savedKey, '[{');

  paths.bindBasePath('alpha');
  nativeTaps.push({ notification_id: 'n-2', thread_id: 't-2' });
  (await setupNativePushTapRouting())();
  await settle();
  expect(opened).toEqual([{ in: 'alpha', what: 't-2' }]);
  expect(sessionStorage.getItem(savedKey)).toBeNull();
});

it('keeps the taps it already saved when the next ones do not fit', async () => {
  const { setupNativePushTapRouting } = await import('./actions/native-push');
  home.fits = false;
  nativeTaps.push({ notification_id: 'n-1', thread_id: 't-1' });
  window.dispatchEvent(new Event('focus'));
  await vi.waitFor(() => { expect(replaced).toHaveLength(1); });
  const full = vi.spyOn(sessionStorage, 'setItem').mockImplementation(() => { throw new Error('quota'); });
  nativeTaps.push({ notification_id: 'n-2', thread_id: 't-2' });
  window.dispatchEvent(new Event('focus'));
  await vi.waitFor(() => { expect(full).toHaveBeenCalled(); });
  await settle();
  full.mockRestore();
  expect(replaced).toHaveLength(1);

  paths.bindBasePath('alpha');
  (await setupNativePushTapRouting())();
  await settle();
  expect(opened).toEqual([{ in: 'alpha', what: 't-1' }]);
});

it.each([
  ['a resume with no hash', resume],
  ["a worker's health answer", () => fromWorker({ type: 'lucidos:pong', instance: 'one' })],
  ["a worker's build answer", () => fromWorker({ type: 'lucidos:build-id', buildId: 'build-2' })],
  ['a deep link that names nothing', () => fromWorker({ type: 'lucidos:deep-link', target: {} })],
])('%s switches nothing', async (_name, arrive) => {
  arrive();
  await settle();
  expect(opened).toEqual([]);
  expect(switches).toEqual([]);
  expect(paths.WORKSPACE_ID).toBe('bravo');
});
