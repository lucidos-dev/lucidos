// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { WORKSPACE_CLIENT_ENGINE_CAPABILITIES, WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION, WORKSPACE_CLIENT_VERSION } from '@lucidos/engine-constants';
import { clientSupportsEngine } from '../utils/workspaceClientContract';
import { checkWorkspace } from './workspaceCheck';

const contract = (min: number, max: number, capabilities = ['rows']) => ({ min, max, capabilities });
const GATEWAY = contract(5, 6);

describe('the versions a client and an engine share', () => {
  const clients = [
    ['older than the gateway', contract(3, 4)],
    ['equal to the gateway', GATEWAY],
    ['newer than the gateway', contract(7, 8)],
  ] as const;
  const engines = [
    ['older than the gateway', contract(3, 4)],
    ['equal to the gateway', GATEWAY],
    ['newer than the gateway', contract(7, 8)],
    ['wider than the gateway', contract(4, 7)],
  ] as const;
  const table = clients.flatMap(([client, ours]) => engines.map(([engine, theirs]) => (
    { client, ours, engine, theirs, fits: client === engine || engine === 'wider than the gateway' })));

  it.each(table)('client $client, engine $engine: $fits', ({ ours, theirs, fits }) => {
    expect(clientSupportsEngine(theirs, ours)).toBe(fits);
  });

  it('needs every capability the client requires', () => {
    expect(clientSupportsEngine(contract(5, 6, ['rows', 'more']), GATEWAY)).toBe(true);
    expect(clientSupportsEngine(contract(5, 6, []), GATEWAY)).toBe(false);
  });

  it.each([undefined, null, 'v5', {}, { min: 5, max: 6 }, { min: '5', max: 6, capabilities: [] }])(
    'refuses an engine that reports %j', (advertised) => { expect(clientSupportsEngine(advertised, GATEWAY)).toBe(false); });
});

const THIS_ENGINE = {
  min: WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION, max: WORKSPACE_CLIENT_VERSION,
  capabilities: [...WORKSPACE_CLIENT_ENGINE_CAPABILITIES],
};
const answer = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const SESSION = { paired: true, local: false, device_id: 'mine' };

describe('checking a workspace', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  function gateway(health: () => Response | Promise<Response>): string[] {
    const asked: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      asked.push(url);
      if (url.endsWith('/health')) return health();
      if (url.endsWith('/auth/session')) return answer(SESSION);
      if (url.endsWith('/devices/caller')) return answer({ device_id: 'cloud:mine' });
      throw new Error(`unexpected ${url}`);
    }));
    return asked;
  }
  const check = (route: string) => checkWorkspace(route, new AbortController().signal);

  it('opens a local workspace that fits in place, as the gateway device', async () => {
    const asked = gateway(() => answer({ workspace_client: THIS_ENGINE }));
    await expect(check('bravo')).resolves.toEqual({ kind: 'in-place', identity: { session: SESSION, caller: undefined } });
    expect(asked.sort()).toEqual(['/bravo/api/v1/health', '/~/api/v1/auth/session']);
  });

  it('reads the caller id of a paired workspace beside its health', async () => {
    gateway(() => answer({ workspace_client: THIS_ENGINE }));
    await expect(check('bravo@cloud')).resolves.toEqual({
      kind: 'in-place', identity: { session: SESSION, caller: { device_id: 'cloud:mine' } },
    });
  });

  it.each([
    ['older', { ...THIS_ENGINE, min: 0, max: WORKSPACE_CLIENT_MIN_SUPPORTED_VERSION - 1 }],
    ['newer', { ...THIS_ENGINE, min: WORKSPACE_CLIENT_VERSION + 1, max: WORKSPACE_CLIENT_VERSION + 2 }],
    ['silent', undefined],
  ])('opens a workspace on its own page when its engine is %s', async (_age, workspace_client) => {
    gateway(() => answer({ workspace_client }));
    await expect(check('bravo')).resolves.toEqual({ kind: 'own-page' });
  });

  const MISMATCH = { error: 'workspace_client_mismatch', incompatible: 'bravo@cloud', behind: 'remote-engine', ours: 5, theirs: '3-4' };

  it('takes the page the gateway names when it refuses this client', async () => {
    gateway(() => answer(MISMATCH, 426));
    await expect(check('bravo@cloud')).resolves.toMatchObject({
      kind: 'own-page', href: expect.stringContaining('/~/?pick&incompatible=bravo%40cloud'),
    });
  });

  it.each([
    ['a refusal for another route', () => answer({ ...MISMATCH, incompatible: 'delta@cloud' }, 426)],
    ['an error', () => answer({ error: 'stopped' }, 503)],
    ['a page that is not JSON', () => new Response('<html>')],
    ['no connection', () => Promise.reject(new TypeError('Failed to fetch'))],
  ])('calls %s not answering', async (_name, health) => {
    gateway(health);
    await expect(check('bravo@cloud')).resolves.toEqual({ kind: 'not-answering' });
  });
});
