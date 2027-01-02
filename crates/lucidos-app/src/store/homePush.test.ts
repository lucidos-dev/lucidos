// @vitest-environment jsdom
import { afterAll, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import type { KnownDeviceIdentity } from './actions/devices';
import type { InteractiveRequest } from './interactiveDeliveryRecords';

vi.mock('./startup', () => ({ startClient: () => () => {} }));
vi.mock('../utils/devServerBundle', async (original) => ({
  ...await original<typeof import('../utils/devServerBundle')>(),
  isDevServerBundle: () => false,
}));

interface Sent { url: string; method: string; device: string | null; generation: string | null; body: Record<string, unknown> }

const KEYS: Record<string, string> = { alpha: btoa('key-of-alpha'), 'bravo@cloud': btoa('key-of-bravo') };
const IDENTITIES: Record<string, KnownDeviceIdentity> = {
  alpha: { session: { paired: true, local: true, device_id: 'page-device' } },
  'bravo@cloud': { session: { paired: true, local: true, device_id: 'page-device' }, caller: { device_id: 'cloud:page-device' } },
};

const sent: Sent[] = [];
const subscribedKeys: string[] = [];
const registered: string[] = [];
const unregister = vi.fn(async () => true);
const registration = {
  pushManager: {
    getSubscription: async () => null,
    subscribe: async ({ applicationServerKey }: { applicationServerKey: ArrayBuffer }) => {
      subscribedKeys.push(String.fromCharCode(...new Uint8Array(applicationServerKey)));
      return { toJSON: () => ({ endpoint: 'https://push.example/1', keys: { p256dh: 'p', auth: 'a' } }) };
    },
  },
  getNotifications: async () => [],
  unregister,
} as unknown as ServiceWorkerRegistration;

let entering: typeof import('./enterWorkspace');
let push: typeof import('./actions/push');
let delivery: typeof import('./actions/interactive-delivery');
let store: typeof import('./store');
let generations: typeof import('../utils/restoreSourceGeneration');

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));
const pushWrites = () => sent.filter(({ url, method }) => method !== 'GET' && /push|preferences/.test(url));

async function bind(route: string): Promise<void> {
  entering.leaveWorkspace();
  entering.bindWorkspace(route);
  generations.observeSourceGeneration(`generation of ${route}` as never);
  await entering.enterWorkspace(IDENTITIES[route]);
  await settle();
}

beforeAll(async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/alpha/">';
  Object.defineProperty(window, 'isSecureContext', { value: true, configurable: true });
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: {
      register: async (url: string) => { registered.push(url); return registration; },
      ready: Promise.resolve(registration),
      getRegistration: async () => registration,
    },
  });
  vi.stubGlobal('PushManager', class {});
  vi.stubGlobal('Notification', { permission: 'granted', requestPermission: async () => 'granted' });
  vi.stubGlobal('fetch', vi.fn(async (url: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    sent.push({
      url, method: init.method ?? 'GET',
      device: headers.get('x-lucidos-device-id'), generation: headers.get('x-lucidos-restore-generation'),
      body: typeof init.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {},
    });
    const route = url.split('/')[1];
    return new Response(JSON.stringify(url.endsWith('/push/vapid-key') ? { public_key: KEYS[route] } : { success: true, devices: [] }));
  }));
  [entering, push, delivery, store, generations] = [
    await import('./enterWorkspace'), await import('./actions/push'), await import('./actions/interactive-delivery'), await import('./store'),
    await import('../utils/restoreSourceGeneration'),
  ];
  await store.ensureAskDialogsReady();
}, 30_000);
afterAll(() => {
  vi.unstubAllGlobals();
  Reflect.deleteProperty(navigator, 'serviceWorker');
});

beforeEach(async () => {
  await bind('alpha');
  for (const list of [sent, subscribedKeys, registered]) list.length = 0;
});

const askToEnable = () => delivery.presentInteractiveRequest({ id: 'r', kind: 'push-enable', payload: {} } as unknown as InteractiveRequest);

it('leaves push alone while another workspace is bound, and refreshes once at home', async () => {
  await bind('bravo@cloud');
  sent.length = 0;
  await push.refreshPushSubscription(registration);
  await push.recoverServiceWorker();
  expect(askToEnable()).toBe(false);
  await push.setDevicePushEnabled('cloud:page-device', true);
  await settle();
  expect(store.confirmState.peek().visible).toBe(false);
  expect(pushWrites()).toEqual([]);
  expect(subscribedKeys).toEqual([]);
  expect(registered.every((url) => url.startsWith('/alpha/'))).toBe(true);

  sent.length = 0;
  await bind('alpha');
  expect(subscribedKeys).toEqual(['key-of-alpha']);
  expect(pushWrites()).toEqual([{
    url: '/alpha/api/v1/push/subscribe', method: 'POST', device: 'page-device', generation: 'generation of alpha',
    body: {
      endpoint: 'https://push.example/1', p256dh: 'p', auth: 'a', device_id: 'page-device',
      scope_url: new URL('/alpha/', window.location.origin).toString(),
    },
  }]);

  sent.length = 0;
  await bind('bravo@cloud');
  await bind('alpha');
  expect(pushWrites()).toEqual([]);
});

it('never continues a refresh that waits on the home engine when the page leaves', async () => {
  const answer = vi.mocked(fetch).getMockImplementation()!;
  let release!: () => void;
  vi.mocked(fetch).mockImplementationOnce(async (url, init) => {
    await new Promise<void>((resolve) => { release = resolve; });
    return answer(url, init);
  });
  void push.refreshPushSubscription(registration);
  await settle();
  await bind('bravo@cloud');
  release();
  await settle();
  expect(subscribedKeys).toEqual([]);
  expect(pushWrites()).toEqual([]);
});

it('offers the enable question at home', () => {
  expect(askToEnable()).toBe(true);
  store.settleConfirm(false);
});
