// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { browserLocks } from './test-browser-locks';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('counts a page waiting for its lifetime lock as live', async () => {
  vi.resetModules();
  const { liveOwnerIds, PAGE_OWNER_LOCK_PREFIX } = await import('./pageOwner');
  vi.stubGlobal('navigator', { locks: { request: (_name: string, _options: LockOptions, callback: () => void) => {
    callback();
    return new Promise(() => {});
  }, query: async () => ({
    held: [{ name: `${PAGE_OWNER_LOCK_PREFIX}held` }],
    pending: [{ name: `${PAGE_OWNER_LOCK_PREFIX}starting` }, { name: 'unrelated-lock' }],
  }) } });
  expect(await liveOwnerIds()).toEqual(new Set(['held', 'starting']));
});

it('keeps unavailable or refused lock inspection unknown', async () => {
  vi.resetModules();
  const { liveOwnerIds } = await import('./pageOwner');
  vi.stubGlobal('navigator', {});
  expect(await liveOwnerIds()).toBeNull();
  vi.stubGlobal('navigator', { locks: { query: async () => { throw new Error('unavailable'); } } });
  expect(await liveOwnerIds()).toBeNull();
});

it('keeps owners unknown when requesting a lifetime lock fails but inspection succeeds', async () => {
  vi.resetModules();
  const { liveOwnerIds, holdPageOwnerLock } = await import('./pageOwner');
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  vi.stubGlobal('navigator', { locks: {
    request: () => Promise.reject(new Error('refused')),
    query: async () => ({ held: [], pending: [] }),
  } });
  holdPageOwnerLock();
  await Promise.resolve();
  expect(await liveOwnerIds()).toBeNull();
});

it('keeps synchronous lock request failures unknown without aborting startup', async () => {
  vi.resetModules();
  const { liveOwnerIds, holdPageOwnerLock } = await import('./pageOwner');
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  const request = vi.fn(() => { throw new Error('denied'); });
  vi.stubGlobal('navigator', { locks: { request, query: async () => ({ held: [], pending: [] }) } });
  expect(holdPageOwnerLock).not.toThrow();
  expect(await liveOwnerIds()).toBeNull();
  expect(request).toHaveBeenCalledOnce();
});

it('keeps owners unknown if the lifetime lock unexpectedly releases', async () => {
  vi.resetModules();
  const { liveOwnerIds } = await import('./pageOwner');
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  vi.stubGlobal('navigator', { locks: {
    request: (_name: string, _options: LockOptions, callback: () => void) => { callback(); return Promise.resolve(); },
    query: async () => ({ held: [], pending: [] }),
  } });
  expect(await liveOwnerIds()).toBeNull();
});

it('keeps owners unknown until this page actually acquires its lifetime lock', async () => {
  vi.resetModules();
  const { liveOwnerIds, holdPageOwnerLock } = await import('./pageOwner');
  let acquire: (() => void) | undefined;
  const request = vi.fn((_name: string, _options: LockOptions, callback: () => void) => {
    acquire = callback;
    return new Promise(() => {});
  });
  vi.stubGlobal('navigator', { locks: { request, query: async () => ({ held: [], pending: [] }) } });
  holdPageOwnerLock();
  expect(await liveOwnerIds()).toBeNull();
  holdPageOwnerLock();
  expect(request).toHaveBeenCalledOnce();
  acquire!();
  expect(await liveOwnerIds()).toEqual(new Set());
});

it('owns the work of each run under a new id and lock, and frees the old one', async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/one/">';
  const [owner, run, state, paths] = [
    await import('./pageOwner'), await import('./workspaceRun'), await import('./workspaceState'), await import('../utils/basePath'),
  ];
  const locks = browserLocks();
  vi.stubGlobal('navigator', { locks: locks.manager() });
  const bind = async (workspace: string) => {
    run.endRun();
    paths.bindBasePath(workspace);
    state.createWorkspaceState();
    run.startRun();
    await new Promise((resolve) => setTimeout(resolve, 0));
  };
  const first = owner.pageOwnerId;
  const name = owner.PAGE_OWNER_LOCK_PREFIX + first;
  expect(await owner.liveOwnerIds()).toEqual(new Set([first]));

  await bind('two');
  expect(locks.names()).toHaveLength(0);
  await expect(locks.manager().request(name, {}, () => 'tab')).resolves.toBe('tab');
  await expect(run.runLock(name, {}, () => 'next run')).resolves.toBe('next run');
  const second = owner.pageOwnerId;
  expect(await owner.liveOwnerIds()).toEqual(new Set([second]));

  await bind('one');
  const live = await owner.liveOwnerIds();
  expect(live).toEqual(new Set([owner.pageOwnerId]));
  expect(new Set([first, second, owner.pageOwnerId]).size).toBe(3);
  expect(owner.ownedByAnotherLiveTab(first, live)).toBe(false);
  document.head.innerHTML = '';
});
