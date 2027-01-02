import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DeviceDatabaseReleasedError } from './deviceDatabase';
import { emptyDeliveryJournal, type DeliveryJournal } from './interactiveDeliveryRecords';
import { PAGE_OWNER_LOCK_PREFIX, pageOwnerId } from './pageOwner';

const mocks = vi.hoisted(() => ({
  update: vi.fn<(change: (journal: DeliveryJournal) => void) => Promise<DeliveryJournal>>(),
  observeListeners: new Set<() => void>(),
  liveOwners: vi.fn<() => Promise<ReadonlySet<string> | null>>(),
  lockRequest: vi.fn<(name: string, options: LockOptions, cb: () => Promise<unknown> | unknown) => Promise<unknown>>(),
}));

vi.mock('./interactiveDeliveryRecords', async (actual) => ({
  ...(await actual<typeof import('./interactiveDeliveryRecords')>()),
  createInteractiveDeliveryBackend: () => ({ update: mocks.update }),
}));
vi.mock('./pageOwner', async (actual) => ({
  ...(await actual<typeof import('./pageOwner')>()),
  holdPageOwnerLock: vi.fn(),
  liveOwnerIds: () => mocks.liveOwners(),
}));
vi.mock('./windowPeers', () => ({
  assertNativeWindowShownReady: vi.fn(),
  currentWindowView: () => ({
    state: { id: 'window-1', focusedThreadId: 'thread-1', appId: null, authorizing: null, activeAt: 100 },
    previous: null,
    changedAt: 0,
  }),
  observeWindowState: (listener: () => void) => {
    mocks.observeListeners.add(listener);
    return () => { mocks.observeListeners.delete(listener); };
  },
  waitForNativeWindowShown: vi.fn(async () => {}),
}));
vi.mock('../utils/platform', () => ({ isTauri: () => false }));

import { createDeviceInteractiveDelivery, interactiveDeliveryName } from './interactiveDeliveryDevice';
import { WORKSPACE_ID } from '../utils/basePath';
import { endRun, runLock, startRun } from './workspaceRun';
import { browserLocks } from './test-browser-locks';

class FakeBroadcastChannel {
  onmessage: ((event: MessageEvent) => void) | null = null;
  postMessage = vi.fn();
  close = vi.fn();
}

let journal: DeliveryJournal;
let originalLocks: LockManager | undefined;
let originalIndexedDb: IDBFactory | undefined;
let originalBroadcastChannel: typeof BroadcastChannel | undefined;

beforeEach(() => {
  vi.clearAllMocks();
  mocks.observeListeners.clear();
  journal = emptyDeliveryJournal();
  mocks.liveOwners.mockResolvedValue(new Set([pageOwnerId]));
  mocks.update.mockImplementation(async (change) => {
    const next = structuredClone(journal);
    change(next);
    journal = next;
    return structuredClone(journal);
  });
  mocks.lockRequest.mockImplementation(async (_name, _opts, cb) => cb());

  originalLocks = navigator.locks;
  Object.defineProperty(navigator, 'locks', {
    configurable: true,
    value: { request: mocks.lockRequest },
  });
  originalIndexedDb = globalThis.indexedDB;
  Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: {} });
  originalBroadcastChannel = globalThis.BroadcastChannel;
  Object.defineProperty(globalThis, 'BroadcastChannel', { configurable: true, value: FakeBroadcastChannel });
});

afterEach(() => {
  Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
  Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: originalIndexedDb });
  Object.defineProperty(globalThis, 'BroadcastChannel', { configurable: true, value: originalBroadcastChannel });
  vi.restoreAllMocks();
});

it.each(['delivery', 'forms'] as const)('leaving releases the %s lock for a tab and the next run', async (kind) => {
  const locks = browserLocks();
  Object.defineProperty(navigator, 'locks', { configurable: true, value: locks.manager() });
  const name = interactiveDeliveryName(WORKSPACE_ID, 'test-device') + (kind === 'forms' ? ':form-sync' : '');
  let entered = false;
  const hold = () => { entered = true; return new Promise<never>(() => {}); };
  if (kind === 'delivery') mocks.update.mockImplementationOnce(hold);
  const recovered = vi.fn();
  const delivery = createDeviceInteractiveDelivery({
    deviceId: 'test-device', present: vi.fn(() => true), uncertain: vi.fn(), failed: vi.fn(), recovered,
  });
  const after = vi.fn();
  const waiting = kind === 'forms' ? delivery.synchronizeForms(hold) : delivery.publish();
  void waiting.then(after, after);
  await expect.poll(() => entered).toBe(true);
  const tab = locks.manager();
  expect(locks.names()).toContain(name);
  endRun();
  startRun();
  await expect(tab.request(name, {}, () => 'tab')).resolves.toBe('tab');
  await expect(runLock(name, {}, () => 'next run')).resolves.toBe('next run');
  expect(after).not.toHaveBeenCalled();
  expect(recovered).not.toHaveBeenCalled();
}, 1_000);

it('leaving cancels a queued interactive owner watch', async () => {
  const locks = browserLocks();
  const request = vi.fn(locks.manager().request);
  Object.defineProperty(navigator, 'locks', { configurable: true, value: { request } });
  const name = PAGE_OWNER_LOCK_PREFIX + 'other-owner';
  const tab = locks.manager();
  let release!: () => void;
  void tab.request(name, {}, () => new Promise<void>((resolve) => { release = resolve; }));
  journal.participants['other-owner'] = {
    ownerId: 'other-owner',
    state: { id: 'other-window', focusedThreadId: null, appId: null, authorizing: null, activeAt: 50 },
    previous: null, changedAt: 0, revision: 1,
  };
  mocks.liveOwners.mockResolvedValue(new Set([pageOwnerId, 'other-owner']));
  const delivery = createDeviceInteractiveDelivery({
    deviceId: 'test-device', present: vi.fn(() => true), uncertain: vi.fn(), failed: vi.fn(),
  });
  await delivery.publish();
  expect(request).toHaveBeenCalledWith(name, expect.anything(), expect.any(Function));
  const writes = mocks.update.mock.calls.length;
  endRun();
  startRun();
  release();
  await expect(tab.request(name, {}, () => 'tab')).resolves.toBe('tab');
  await expect(runLock(name, {}, () => 'next run')).resolves.toBe('next run');
  expect(mocks.update).toHaveBeenCalledTimes(writes);
}, 1_000);

describe('createDeviceInteractiveDelivery background error handling', () => {
  it('stays silent and recovers when a scroll-triggered publish hits an IndexedDB AbortError', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const failed = vi.fn();
    const delivery = createDeviceInteractiveDelivery({
      deviceId: 'test-device',
      present: vi.fn(() => true),
      uncertain: vi.fn(),
      failed,
    });
    try {
      mocks.update.mockRejectedValueOnce(new DOMException('The write was aborted', 'AbortError'));
      for (const listener of mocks.observeListeners) listener();

      await vi.waitFor(() => expect(mocks.update).toHaveBeenCalledTimes(2));
      expect(failed).not.toHaveBeenCalled();
      expect(warn).toHaveBeenCalled();
    } finally {
      await delivery.stop();
    }
  });

  it('stays silent when both background publish and its recovery abort transiently', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const failed = vi.fn();
    const delivery = createDeviceInteractiveDelivery({
      deviceId: 'test-device',
      present: vi.fn(() => true),
      uncertain: vi.fn(),
      failed,
    });
    try {
      mocks.update
        .mockRejectedValueOnce(new DOMException('The write was aborted', 'AbortError'))
        .mockRejectedValueOnce(new DOMException('The write was aborted', 'AbortError'));
      for (const listener of mocks.observeListeners) listener();

      await vi.waitFor(() => expect(mocks.update).toHaveBeenCalledTimes(2));
      expect(failed).not.toHaveBeenCalled();
    } finally {
      await delivery.stop();
    }
  });

  it('defers silently to pageshow when background publish hits DeviceDatabaseReleasedError', async () => {
    const failed = vi.fn();
    const delivery = createDeviceInteractiveDelivery({
      deviceId: 'test-device',
      present: vi.fn(() => true),
      uncertain: vi.fn(),
      failed,
    });
    try {
      mocks.update.mockRejectedValueOnce(new DeviceDatabaseReleasedError('lucidos-interactive-delivery'));
      for (const listener of mocks.observeListeners) listener();

      await vi.waitFor(() => expect(mocks.update).toHaveBeenCalledTimes(1));
      expect(failed).not.toHaveBeenCalled();

      window.dispatchEvent(new Event('pageshow'));
      await vi.waitFor(() => expect(mocks.update).toHaveBeenCalledTimes(2));
      expect(failed).not.toHaveBeenCalled();
    } finally {
      await delivery.stop();
    }
  });

  it('clears the watched entry and stays silent when a peer lock watch aborts', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const failed = vi.fn();
    journal.participants['peer-owner'] = {
      ownerId: 'peer-owner',
      state: { id: 'window-2', focusedThreadId: null, appId: null, authorizing: null, activeAt: 50 },
      previous: null,
      changedAt: 0,
      revision: 1,
    };
    mocks.liveOwners.mockResolvedValue(new Set([pageOwnerId, 'peer-owner']));
    let peerWatchCalls = 0;
    let rejectFirstWatch!: (err: unknown) => void;
    mocks.lockRequest.mockImplementation((name, _opts, cb) => {
      if (name === PAGE_OWNER_LOCK_PREFIX + 'peer-owner') {
        peerWatchCalls += 1;
        if (peerWatchCalls === 1) {
          return new Promise((_resolve, reject) => { rejectFirstWatch = reject; });
        }
        return new Promise(() => {});
      }
      return Promise.resolve(cb());
    });

    const delivery = createDeviceInteractiveDelivery({
      deviceId: 'test-device',
      present: vi.fn(() => true),
      uncertain: vi.fn(),
      failed,
    });
    try {
      await delivery.publish();
      expect(peerWatchCalls).toBe(1);

      rejectFirstWatch(new DOMException('Lock request aborted', 'AbortError'));
      await vi.waitFor(() => expect(peerWatchCalls).toBe(2));
      expect(failed).not.toHaveBeenCalled();
    } finally {
      await delivery.stop();
    }
  });

  it('still reports genuine storage errors and notifies recovered when a later publish succeeds', async () => {
    const failed = vi.fn();
    const recovered = vi.fn();
    const delivery = createDeviceInteractiveDelivery({
      deviceId: 'test-device',
      present: vi.fn(() => true),
      uncertain: vi.fn(),
      failed,
      recovered,
    });
    try {
      const quotaError = new DOMException('Quota exceeded', 'QuotaExceededError');
      mocks.update.mockRejectedValueOnce(quotaError);
      for (const listener of mocks.observeListeners) listener();

      await vi.waitFor(() => expect(failed).toHaveBeenCalledWith(quotaError));
      await delivery.publish();
      expect(recovered).toHaveBeenCalled();
    } finally {
      await delivery.stop();
    }
  });
});
