// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import type { KnownDeviceIdentity } from './actions/devices';

vi.mock('./startup', () => ({ startClient: () => () => {} }));

interface Write { url: string; device: string | null; generation: string | null }

let entering: typeof import('./enterWorkspace');
let generations: typeof import('../utils/restoreSourceGeneration');
let client: typeof import('../api/client');
let devices: typeof import('./actions/devices');

beforeAll(async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/alpha/">';
  [entering, generations, client, devices] = [
    await import('./enterWorkspace'), await import('../utils/restoreSourceGeneration'), await import('../api/client'), await import('./actions/devices'),
  ];
}, 30_000);
afterEach(() => { vi.unstubAllGlobals(); });

const PAGE: KnownDeviceIdentity = { session: { paired: true, local: true, device_id: 'page-device' } };
const ROUTES = {
  alpha: { identity: PAGE, device: 'page-device', generation: 'generation-alpha' },
  charlie: { identity: PAGE, device: 'page-device', generation: 'generation-charlie' },
  'bravo@cloud': {
    identity: { ...PAGE, caller: { device_id: 'cloud:page-device' } }, device: 'cloud:page-device', generation: 'generation-cloud',
  },
  'bravo@office': {
    identity: { ...PAGE, caller: { device_id: 'office:page-device' } }, device: 'office:page-device', generation: 'generation-office',
  },
};

it('puts the device id and restore generation of its own route on every write', async () => {
  const writes: Write[] = [];
  vi.stubGlobal('fetch', vi.fn(async (url: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    if ((init.method ?? 'GET') !== 'GET') {
      writes.push({ url, device: headers.get('x-lucidos-device-id'), generation: headers.get('x-lucidos-restore-generation') });
    }
    return new Response(JSON.stringify({ success: true, outcome: 'handed-over' }));
  }));

  for (const route of ['alpha', 'bravo@cloud', 'charlie', 'bravo@office', 'alpha', 'bravo@cloud'] as const) {
    const { identity, device, generation } = ROUTES[route];
    entering.leaveWorkspace();
    entering.bindWorkspace(route);
    await entering.enterWorkspace(identity);
    generations.observeSourceGeneration(generation as never);
    writes.length = 0;
    await client.setPreference('theme', 'dark');
    await client.renameDevice('device', 'Test phone');
    await client.mutatingFetch(`${client.API}/threads/x/stop`, { method: 'POST' });
    await client.mutatingFetchIdempotent(`${client.API}/chat`, { method: 'POST', body: '{}' });
    expect(writes).toHaveLength(4);
    for (const write of writes) {
      expect(write).toEqual({ url: expect.stringMatching(new RegExp(`^/${route}/api/v1/`)), device, generation });
    }
    expect(devices.getDeviceId()).toBe(device);
  }
});
