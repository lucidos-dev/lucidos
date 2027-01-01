import { describe, expect, it, vi } from 'vitest';
import upgrade from '../../public/remote-client-upgrade.js?raw';

function run(registrations: object[], entries: string[], {
  fail = false, concurrent = false, cookie = '', origin = 'https://gateway.example',
  path = '/~/', storage = new Map<string, string>() as Map<string, string> | null,
} = {}) {
  const deleted: string[] = [];
  const document = { cookie };
  const location = new URL(path, origin);
  function originStorage() {
    if (!storage) throw new Error('storage unavailable');
    return storage;
  }
  const localStorage = {
    getItem: (key: string) => originStorage().get(key) ?? null,
    setItem: (key: string, value: string) => originStorage().set(key, value),
    removeItem: (key: string) => originStorage().delete(key),
  };
  const window: { lucidosRemoteClientReady?: Promise<void>; lucidosRemoteClientMigrated?: boolean } = {};
  const cache = {
    match: async () => undefined,
    keys: async () => entries.map(url => ({ url })),
    delete: async (request: { url: string }) => { deleted.push(request.url); return !concurrent; },
  };
  let enumerations = 0;
  const getRegistrations = vi.fn(async () => concurrent && enumerations++ > 0 ? [] : registrations);
  const navigator = { serviceWorker: { getRegistrations } };
  const caches = { keys: vi.fn(async () => ['shared-cache']), open: async () => { if (fail) throw new Error('cache unavailable'); return cache; } };
  new Function('window', 'navigator', 'caches', 'document', 'location', 'localStorage', upgrade)(
    window, navigator, caches, document, location, localStorage,
  );
  return { ready: window.lucidosRemoteClientReady!, deleted, document, window, getRegistrations, cacheNames: caches.keys };
}

describe('trusted remote client upgrade', () => {
  it('resumes immediately using origin proof after losing the session cookie', async () => {
    const storage = new Map<string, string>();
    await run([], [], { storage }).ready;
    const r = run([], [], { storage });
    expect(r.window.lucidosRemoteClientMigrated).toBe(true);
    expect(r.document.cookie).toBe('lucidos-remote-client=1; Path=/; SameSite=Strict; Secure');
    await r.ready;
    expect(r.getRegistrations).not.toHaveBeenCalled();
    expect(r.cacheNames).not.toHaveBeenCalled();
  });

  it('does not trust a cookie sent to another port without proof on that origin', async () => {
    const first = run([], []);
    await first.ready;
    const r = run([], [], { origin: 'https://gateway.example:8443', cookie: first.document.cookie });
    expect(r.window.lucidosRemoteClientMigrated).not.toBe(true);
    await r.ready;
    expect(r.getRegistrations).toHaveBeenCalledOnce();
    expect(r.cacheNames).toHaveBeenCalledOnce();
  });

  it.each(['/~/?pick', '/~/remote-client?target=work%40peer'])('rescans on explicit entry %s', async path => {
    const storage = new Map<string, string>();
    await run([], [], { storage }).ready;
    const unregister = vi.fn(async () => true);
    const r = run([{ scope: 'https://gateway.example/work@peer/', unregister }], ['https://gateway.example/work@peer/'], {
      path, storage, cookie: 'lucidos-remote-client=1',
    });
    expect(r.window.lucidosRemoteClientMigrated).not.toBe(true);
    await r.ready;
    expect(unregister).toHaveBeenCalledOnce();
    expect(r.deleted).toEqual(['https://gateway.example/work@peer/']);
  });

  it('invalidates prior proof before rescanning and does not restore it after failure', async () => {
    const storage = new Map<string, string>();
    await run([], [], { storage }).ready;
    const r = run([], [], { path: '/~/?pick', storage, fail: true });
    expect(storage.size).toBe(0);
    await expect(r.ready).rejects.toThrow('cache unavailable');
    expect(storage.size).toBe(0);
    expect(r.document.cookie).toBe('');
  });

  it('scans when origin storage is inaccessible even with a cookie', async () => {
    const r = run([], [], { storage: null, cookie: 'lucidos-remote-client=1' });
    expect(r.window.lucidosRemoteClientMigrated).not.toBe(true);
    await r.ready;
    expect(r.getRegistrations).toHaveBeenCalledOnce();
    expect(r.cacheNames).toHaveBeenCalledOnce();
  });

  it('preserves only A-owned workers whose script and scope agree', async () => {
    const trusted = vi.fn();
    const foreign = vi.fn(async () => true);
    const r = run([
      {scope: 'https://gateway.example/work@peer/', active: {scriptURL: 'https://gateway.example/~/sw.js?workspace=work%40peer'}, unregister: trusted},
      {scope: 'https://gateway.example/other@peer/', active: {scriptURL: 'https://gateway.example/~/sw.js?workspace=work%40peer'}, unregister: foreign},
    ], []);
    await r.ready;
    expect(trusted).not.toHaveBeenCalled();
    expect(foreign).toHaveBeenCalledOnce();
  });
  it('accepts a registration and entry already removed by another trusted tab', async () => {
    const r = run([{ scope: 'https://gateway.example/work@peer/', unregister: async () => false }], ['https://gateway.example/work@peer/'], { concurrent: true });
    await r.ready;
    expect(r.document.cookie).toContain('lucidos-remote-client=1');
  });
  it('retires only remote registrations and remote entries in shared caches before marking ready', async () => {
    const remote = vi.fn(async () => true);
    const local = vi.fn();
    const r = run([
      { scope: 'https://gateway.example/work@peer/', unregister: remote },
      { scope: 'https://gateway.example/work/', unregister: local },
      { scope: 'https://gateway.example/~/', unregister: local },
    ], ['https://gateway.example/work@peer/', 'https://gateway.example/work@peer/assets/old.js', 'https://gateway.example/work/data/keep.png']);
    expect(r.document.cookie).toBe('');
    await r.ready;
    expect(remote).toHaveBeenCalledOnce();
    expect(local).not.toHaveBeenCalled();
    expect(r.deleted).toEqual(['https://gateway.example/work@peer/', 'https://gateway.example/work@peer/assets/old.js']);
    expect(r.document.cookie).toContain('lucidos-remote-client=1');
  });

  it('retires a remote workspace whose valid slug holds consecutive hyphens', async () => {
    const remote = vi.fn(async () => true);
    const r = run([{ scope: 'https://gateway.example/a--b@peer/', unregister: remote }], ['https://gateway.example/a--b@peer/assets/old.js']);
    await r.ready;
    expect(remote).toHaveBeenCalledOnce();
    expect(r.deleted).toEqual(['https://gateway.example/a--b@peer/assets/old.js']);
  });

  it('does not mark completion when retirement fails', async () => {
    const r = run([], [], { fail: true });
    await expect(r.ready).rejects.toThrow('cache unavailable');
    expect(r.document.cookie).toBe('');
    expect(r.window.lucidosRemoteClientMigrated).not.toBe(true);
  });

  it('does not mark completion while a remote registration remains', async () => {
    const r = run([{ scope: 'https://gateway.example/work@peer/', unregister: async () => false }], []);
    await expect(r.ready).rejects.toThrow('Could not retire');
    expect(r.document.cookie).toBe('');
  });
});
