import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const setDevicePush = vi.fn();
const setPreference = vi.fn();
const listDevices = vi.fn();
const showToast = vi.fn();

vi.mock('../../api/client', () => ({
  registerDevice: vi.fn(),
  listDevices: (...args: unknown[]) => listDevices(...args),
  renameDevice: vi.fn(),
  setDevicePush: (...args: unknown[]) => setDevicePush(...args),
  deleteDevice: vi.fn(),
  handOverDevice: (...args: unknown[]) => handOverDeviceMock(...args),
  getCallerDevice: (...args: unknown[]) => getCallerDeviceMock(...args),
  setPreference: (...args: unknown[]) => setPreference(...args),
}));

const pairingSession = vi.fn();
const handOverDeviceMock = vi.fn();
const getCallerDeviceMock = vi.fn();
vi.mock('../../api/client/pairingSession', () => ({
  pairingSession: (...args: unknown[]) => pairingSession(...args),
}));

vi.mock('../store', () => ({
  showToast: (...args: unknown[]) => showToast(...args),
  showConfirm: vi.fn(),
}));

const postClientLog = vi.fn();
vi.mock('../../utils/clientLog', () => ({
  postClientLog: (...args: unknown[]) => postClientLog(...args),
}));

function makeDevice(id: string, push_enabled: boolean) {
  return {
    id,
    name: null,
    pairing_label: null,
    user_agent: null,
    push_enabled,
    last_seen_at: '2026-06-26T00:00:00Z',
    created_at: '2026-06-26T00:00:00Z',
  };
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

describe('optimistic device push settings', () => {
  beforeEach(() => {
    setDevicePush.mockReset();
    setPreference.mockReset();
    listDevices.mockReset();
    showToast.mockReset();
    listDevices.mockResolvedValue({ devices: [] });
    vi.resetModules();
  });
  afterEach(() => {
    vi.resetModules();
  });

  it('reconciles a partly failed disable batch only after the remaining writes finish', async () => {
    const { devices, disablePushForDevices } = await import('./devices');
    const enabled = [makeDevice('dev-a', true), makeDevice('dev-b', true)];
    devices.value = { status: 'loaded', data: enabled };
    const secondWrite = deferred<void>();
    setDevicePush.mockRejectedValueOnce(new Error('device unavailable')).mockReturnValueOnce(secondWrite.promise);
    setPreference.mockResolvedValue(undefined);
    listDevices.mockImplementation(async () => ({ devices: enabled }));

    const pending = disablePushForDevices(['dev-a', 'dev-b']);
    const result = pending.catch((error: unknown) => error);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    const readsBeforeLastWrite = listDevices.mock.calls.length;
    listDevices.mockResolvedValue({ devices: [enabled[0], makeDevice('dev-b', false)] });
    secondWrite.resolve();

    expect(await result).toBeUndefined();
    expect(readsBeforeLastWrite).toBe(0);
    expect(listDevices).toHaveBeenCalledTimes(1);
    expect(devices.value).toEqual({ status: 'loaded', data: [enabled[0], makeDevice('dev-b', false)] });
  });

  it('flips the signal before the network call resolves', async () => {
    const { devices, toggleDevicePush } = await import('./devices');
    devices.value = { status: 'loaded', data: [makeDevice('dev-a', false)] };

    const gate = deferred<void>();
    setDevicePush.mockReturnValue(gate.promise);
    setPreference.mockResolvedValue(undefined);

    const pending = toggleDevicePush('dev-a', true);

    expect(devices.value.status).toBe('loaded');
    expect(devices.value.status === 'loaded' && devices.value.data[0].push_enabled).toBe(true);

    gate.resolve();
    await pending;
    expect(setDevicePush).toHaveBeenCalledWith('dev-a', true);
    expect(setPreference).toHaveBeenCalledWith('push_notifications', 'enabled', 'dev-a');
  });

  it('reverts the signal and toasts when the network call fails', async () => {
    const { devices, toggleDevicePush } = await import('./devices');
    devices.value = { status: 'loaded', data: [makeDevice('dev-a', true)] };

    setDevicePush.mockRejectedValue(new Error('boom'));
    setPreference.mockResolvedValue(undefined);

    await toggleDevicePush('dev-a', false);

    expect(devices.value.status === 'loaded' && devices.value.data[0].push_enabled).toBe(true);
    expect(showToast).toHaveBeenCalledWith(
      expect.stringContaining('Failed to update push setting'),
      'error',
    );
  });

  it('leaves the toggle in its new state and reconciles on success', async () => {
    const { devices, toggleDevicePush } = await import('./devices');
    devices.value = { status: 'loaded', data: [makeDevice('dev-a', false)] };
    listDevices.mockResolvedValue({ devices: [makeDevice('dev-a', true)] });

    setDevicePush.mockResolvedValue(undefined);
    setPreference.mockResolvedValue(undefined);

    await toggleDevicePush('dev-a', true);

    expect(listDevices).toHaveBeenCalled();
    expect(devices.value.status === 'loaded' && devices.value.data[0].push_enabled).toBe(true);
    expect(showToast).not.toHaveBeenCalled();
  });
});

describe('reconcileDeviceIdWithNativeStore', () => {
  const KEY = 'lucidos-device-id';

  function makeStorage(init: Record<string, string> = {}) {
    const m = new Map(Object.entries(init));
    return {
      getItem: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
      setItem: vi.fn((k: string, v: string) => {
        m.set(k, v);
      }),
      read: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
    };
  }

  it('seeds localStorage from the native store after a reinstall (THE fix)', async () => {
    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const storage = makeStorage();
    const randomUUID = vi.fn(() => 'fresh-uuid');
    const getOrCreate = vi.fn(async () => 'old-durable-id');

    await reconcileDeviceIdWithNativeStore({ workspace: 'alpha', getOrCreate, storage, randomUUID });

    expect(getOrCreate).toHaveBeenCalledWith('alpha', 'fresh-uuid');
    expect(storage.setItem).toHaveBeenCalledWith(KEY, 'old-durable-id');
    expect(storage.read(KEY)).toBe('old-durable-id');
  });

  it('does not churn an existing install (existing id is adopted as the candidate)', async () => {
    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'existing-id' });
    const randomUUID = vi.fn(() => 'fresh-uuid');
    const getOrCreate = vi.fn(async (_ws: string, candidate: string) => candidate);

    await reconcileDeviceIdWithNativeStore({ workspace: 'alpha', getOrCreate, storage, randomUUID });

    expect(getOrCreate).toHaveBeenCalledWith('alpha', 'existing-id');
    expect(randomUUID).not.toHaveBeenCalled();
    expect(storage.setItem).not.toHaveBeenCalled();
  });

  it('persists a freshly minted id on a true first run (empty native store)', async () => {
    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const storage = makeStorage();
    const randomUUID = vi.fn(() => 'fresh-uuid');
    const getOrCreate = vi.fn(async (_ws: string, candidate: string) => candidate);

    await reconcileDeviceIdWithNativeStore({ workspace: 'alpha', getOrCreate, storage, randomUUID });

    expect(getOrCreate).toHaveBeenCalledWith('alpha', 'fresh-uuid');
    expect(storage.setItem).toHaveBeenCalledWith(KEY, 'fresh-uuid');
  });

  it('is best-effort: a failing native store never throws and never rewrites', async () => {
    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'existing-id' });
    const randomUUID = vi.fn(() => 'fresh-uuid');
    const getOrCreate = vi.fn(async () => {
      throw new Error('IPC down');
    });

    await expect(
      reconcileDeviceIdWithNativeStore({ workspace: 'alpha', getOrCreate, storage, randomUUID }),
    ).resolves.toBeUndefined();
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(storage.read(KEY)).toBe('existing-id');
  });

  it('seeds the candidate before the await so a concurrent getDeviceId stays consistent', async () => {
    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const storage = makeStorage();
    const randomUUID = vi.fn(() => 'fresh-uuid');
    let resolveIpc!: (v: string) => void;
    const getOrCreate = vi.fn(() => new Promise<string>((res) => { resolveIpc = res; }));

    const pending = reconcileDeviceIdWithNativeStore({
      workspace: 'alpha',
      getOrCreate,
      storage,
      randomUUID,
    });

    expect(storage.read(KEY)).toBe('fresh-uuid');

    resolveIpc('fresh-uuid');
    await pending;
    expect(storage.read(KEY)).toBe('fresh-uuid');
    expect(storage.setItem).toHaveBeenCalledTimes(1);
  });
});

describe('adoptGatewayDeviceIdentity', () => {
  const KEY = 'lucidos-device-id';

  function makeStorage(init: Record<string, string> = {}) {
    const m = new Map(Object.entries(init));
    return {
      getItem: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
      setItem: vi.fn((k: string, v: string) => {
        m.set(k, v);
      }),
      read: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
    };
  }

  it('adopts the gateway id and hands the old row over to it', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'minted-locally' });
    const handOver = vi.fn().mockResolvedValue(undefined);

    const named = await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'paired-device' }),
      storage,
      handOver,
    });

    expect(named).toBe(true);
    expect(storage.read(KEY)).toBe('paired-device');
    expect(handOver).toHaveBeenCalledWith('minted-locally', 'paired-device');
  });

  it('leaves the localStorage id alone when no gateway answers', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'minted-locally' });
    const handOver = vi.fn();

    const named = await adoptGatewayDeviceIdentity({
      session: async () => ({}),
      storage,
      handOver,
    });

    expect(named).toBe(false);
    expect(storage.read(KEY)).toBe('minted-locally');
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(handOver).not.toHaveBeenCalled();
  });

  it('hands nothing over on a first run, having no old row to move', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage();
    const handOver = vi.fn();

    await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'paired-device' }),
      storage,
      handOver,
    });

    expect(storage.read(KEY)).toBe('paired-device');
    expect(handOver).not.toHaveBeenCalled();
  });

  it('is a no-op on every load after the first', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'paired-device' });
    const handOver = vi.fn();
    const previousId = vi.fn();

    await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'paired-device' }),
      storage,
      handOver,
      previousId,
    });

    expect(handOver).not.toHaveBeenCalled();
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(previousId).not.toHaveBeenCalled();
  });

  it('recovers the id from the native store after a desktop reinstall', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage();
    const handOver = vi.fn().mockResolvedValue(undefined);
    const remember = vi.fn().mockResolvedValue(undefined);

    await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'paired-again' }),
      storage,
      handOver,
      previousId: async () => 'before-reinstall',
      remember,
    });

    expect(handOver).toHaveBeenCalledWith('before-reinstall', 'paired-again');
    expect(storage.read(KEY)).toBe('paired-again');
    expect(remember).toHaveBeenCalledWith('paired-again');
  });

  it("prefers this webview's own last id over the native store's", async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'minted-locally' });
    const handOver = vi.fn().mockResolvedValue(undefined);
    const previousId = vi.fn().mockResolvedValue('stale-native');

    await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'paired-device' }),
      storage,
      handOver,
      previousId,
      remember: vi.fn().mockResolvedValue(undefined),
    });

    expect(handOver).toHaveBeenCalledWith('minted-locally', 'paired-device');
    expect(previousId).not.toHaveBeenCalled();
  });

  it('forgets nothing when the hand-over fails, so the next load retries', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'minted-locally' });
    const remember = vi.fn().mockResolvedValue(undefined);

    await expect(
      adoptGatewayDeviceIdentity({
        session: async () => ({ device_id: 'paired-device' }),
        storage,
        handOver: vi.fn().mockRejectedValue(new Error('engine said 500')),
        previousId: async () => null,
        remember,
      }),
    ).rejects.toThrow('engine said 500');

    expect(storage.read(KEY)).toBe('minted-locally');
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(remember).not.toHaveBeenCalled();
  });

  it('keeps the native memory too when the hand-over fails after a reinstall', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage();
    const remember = vi.fn().mockResolvedValue(undefined);

    await expect(
      adoptGatewayDeviceIdentity({
        session: async () => ({ device_id: 'paired-again' }),
        storage,
        handOver: vi.fn().mockRejectedValue(new Error('engine said 500')),
        previousId: async () => 'before-reinstall',
        remember,
      }),
    ).rejects.toThrow('engine said 500');

    expect(storage.read(KEY)).toBe(null);
    expect(remember).not.toHaveBeenCalled();
  });

  it('stores and remembers the id but hands nothing over on a relayed route', async () => {
    const { adoptGatewayDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [KEY]: 'old-bare' });
    const previousId = vi.fn();
    const remember = vi.fn().mockResolvedValue(undefined);

    const named = await adoptGatewayDeviceIdentity({
      session: async () => ({ device_id: 'new-bare' }),
      storage,
      previousId,
      remember,
    });

    expect(named).toBe(true);
    expect(storage.read(KEY)).toBe('new-bare');
    expect(remember).toHaveBeenCalledWith('new-bare');
    expect(previousId).not.toHaveBeenCalled();
  });

  it('swallows the failure at the production entry, and adopts nothing', async () => {
    const { adoptGatewayDeviceId } = await import('./devices');
    pairingSession.mockResolvedValue({ paired: true, device_id: 'paired-device', local: false });
    handOverDeviceMock.mockRejectedValue(new Error('engine said 500'));
    localStorage.setItem(KEY, 'minted-locally');

    await expect(adoptGatewayDeviceId(null)).resolves.toBe(false);
    expect(localStorage.getItem(KEY)).toBe('minted-locally');
  });

  it('leaves a breadcrumb naming both ids when the hand-over is refused', async () => {
    const { adoptGatewayDeviceId } = await import('./devices');
    postClientLog.mockClear();
    pairingSession.mockResolvedValue({ paired: true, device_id: 'paired-device', local: false });
    handOverDeviceMock.mockRejectedValue(new Error('400 cannot hand a row over to'));
    localStorage.setItem(KEY, 'minted-locally');

    await expect(adoptGatewayDeviceId(null)).resolves.toBe(false);

    expect(postClientLog).toHaveBeenCalledWith(
      'devices',
      'hand_over_failed',
      expect.objectContaining({
        old_device_id: 'minted-locally',
        device_id: 'paired-device',
        reason: expect.stringContaining('cannot hand a row over to'),
      }),
    );
  });

  it('leaves no breadcrumb when the hand-over lands', async () => {
    const { adoptGatewayDeviceId } = await import('./devices');
    postClientLog.mockClear();
    pairingSession.mockResolvedValue({ paired: true, device_id: 'paired-device', local: false });
    handOverDeviceMock.mockResolvedValue({ success: true, outcome: 'moved' });
    localStorage.setItem(KEY, 'minted-locally');

    await expect(adoptGatewayDeviceId(null)).resolves.toBe(true);
    expect(postClientLog).not.toHaveBeenCalled();
  });
});

describe('adoptRelayedDeviceIdentity', () => {
  const PLAIN_KEY = 'lucidos-device-id';
  const RELAYED_KEY = 'lucidos-relayed-device-id';

  function makeStorage(init: Record<string, string> = {}) {
    const m = new Map(Object.entries(init));
    return {
      getItem: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
      setItem: vi.fn((k: string, v: string) => {
        m.set(k, v);
      }),
      read: (k: string) => (m.has(k) ? (m.get(k) as string) : null),
    };
  }

  afterEach(async () => {
    const { setRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    setRelayedDeviceId(null);
  });

  it('holds the caller id for the page, hands the plain row over, and leaves the plain slot alone', async () => {
    const { adoptRelayedDeviceIdentity, getDeviceId } = await import('./devices');
    const { readDeviceId, deviceIdHeader } = await import('../../utils/deviceIdHeader');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id' });
    const handOver = vi.fn().mockResolvedValue(undefined);

    const named = await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'gw:plain-id' }),
      storage,
      handOver,
    });

    expect(named).toBe(true);
    expect(handOver).toHaveBeenCalledTimes(1);
    expect(handOver).toHaveBeenCalledWith('plain-id', 'gw:plain-id');
    expect(storage.read(PLAIN_KEY)).toBe('plain-id');
    expect(storage.read(RELAYED_KEY)).toBe('gw:plain-id');
    expect(getDeviceId()).toBe('gw:plain-id');
    expect(readDeviceId()).toBe('gw:plain-id');
    expect(Object.values(deviceIdHeader())).toEqual(['gw:plain-id']);
  });

  it('skips the hand-over in the steady state but still names the page', async () => {
    const { adoptRelayedDeviceIdentity, getDeviceId } = await import('./devices');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id', [RELAYED_KEY]: 'gw:plain-id' });
    const handOver = vi.fn();

    const named = await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'gw:plain-id' }),
      storage,
      handOver,
    });

    expect(named).toBe(true);
    expect(handOver).not.toHaveBeenCalled();
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(getDeviceId()).toBe('gw:plain-id');
  });

  it('hands nothing over when the plain slot is empty', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const storage = makeStorage();
    const handOver = vi.fn();

    await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'gw:plain-id' }),
      storage,
      handOver,
    });

    expect(handOver).not.toHaveBeenCalled();
    expect(storage.read(RELAYED_KEY)).toBe('gw:plain-id');
  });

  it('does nothing when no gateway names a caller', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const { getRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id' });
    const handOver = vi.fn();

    for (const device_id of [null, '  ']) {
      const named = await adoptRelayedDeviceIdentity({ caller: async () => ({ device_id }), storage, handOver });
      expect(named).toBe(false);
    }

    expect(handOver).not.toHaveBeenCalled();
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(getRelayedDeviceId()).toBeNull();
  });

  it('writes no key when the lookup rejects, so the next load retries', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id' });

    await expect(
      adoptRelayedDeviceIdentity({
        caller: async () => {
          throw new Error('down');
        },
        storage,
        handOver: vi.fn(),
      }),
    ).rejects.toThrow('down');
    expect(storage.setItem).not.toHaveBeenCalled();
  });

  it('keeps the old id and writes no key when the hand-over rejects, so the next load retries', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const { getRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id' });

    await expect(
      adoptRelayedDeviceIdentity({
        caller: async () => ({ device_id: 'gw:plain-id' }),
        storage,
        handOver: vi.fn().mockRejectedValue(new Error('refused')),
      }),
    ).rejects.toThrow('refused');
    expect(storage.setItem).not.toHaveBeenCalled();
    expect(getRelayedDeviceId()).toBeNull();
  });

  it('names the page only once the hand-over resolves', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const { getRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id' });
    let finish = () => {};
    const handOver = vi.fn(() => new Promise<undefined>((resolve) => (finish = () => resolve(undefined))));

    const adopting = adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'gw:plain-id' }),
      storage,
      handOver,
    });
    await vi.waitFor(() => expect(handOver).toHaveBeenCalled());
    expect(getRelayedDeviceId()).toBeNull();

    finish();
    await adopting;
    expect(getRelayedDeviceId()).toBe('gw:plain-id');
  });

  it('hands over from the last adopted id when the caller id changes', async () => {
    const { adoptRelayedDeviceIdentity, getDeviceId } = await import('./devices');
    const storage = makeStorage({ [PLAIN_KEY]: 'plain-id', [RELAYED_KEY]: 'gw1:plain-id' });
    const handOver = vi.fn().mockResolvedValue(undefined);

    await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'gw2:plain-id' }),
      storage,
      handOver,
    });

    expect(handOver).toHaveBeenCalledTimes(1);
    expect(handOver).toHaveBeenCalledWith('gw1:plain-id', 'gw2:plain-id');
    expect(storage.read(RELAYED_KEY)).toBe('gw2:plain-id');
    expect(getDeviceId()).toBe('gw2:plain-id');
  });

  it('hands over from the relayed form of the bare previous id after an update emptied storage', async () => {
    const { adoptRelayedDeviceIdentity, getDeviceId } = await import('./devices');
    const storage = makeStorage();
    const handOver = vi.fn().mockResolvedValue('moved');

    await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'pairing:new-bare' }),
      storage,
      handOver,
      barePrevious: 'old-bare',
    });

    expect(handOver).toHaveBeenCalledTimes(1);
    expect(handOver).toHaveBeenCalledWith('pairing:old-bare', 'pairing:new-bare');
    expect(storage.read(RELAYED_KEY)).toBe('pairing:new-bare');
    expect(getDeviceId()).toBe('pairing:new-bare');
  });

  it('falls back to the bare previous id when its relayed form has no row', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const storage = makeStorage();
    const handOver = vi.fn().mockResolvedValueOnce('no-such-device').mockResolvedValueOnce('moved');

    await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'pairing:new-bare' }),
      storage,
      handOver,
      barePrevious: 'old-bare',
    });

    expect(handOver.mock.calls).toEqual([
      ['pairing:old-bare', 'pairing:new-bare'],
      ['old-bare', 'pairing:new-bare'],
    ]);
  });

  it('prefers the last adopted id over any guess from the bare previous id', async () => {
    const { adoptRelayedDeviceIdentity } = await import('./devices');
    const storage = makeStorage({ [RELAYED_KEY]: 'pairing:old-bare' });
    const handOver = vi.fn().mockResolvedValue('no-such-device');

    await adoptRelayedDeviceIdentity({
      caller: async () => ({ device_id: 'pairing:new-bare' }),
      storage,
      handOver,
      barePrevious: 'unrelated',
    });

    expect(handOver.mock.calls).toEqual([['pairing:old-bare', 'pairing:new-bare']]);
  });
});

describe('adoptRoutedDeviceId', () => {
  beforeEach(() => {
    handOverDeviceMock.mockReset();
    localStorage.clear();
  });

  afterEach(async () => {
    const { setRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    setRelayedDeviceId(null);
    localStorage.clear();
    handOverDeviceMock.mockReset();
  });

  it('never hands bare ids over on a relayed route, and moves the relayed row', async () => {
    const { adoptRoutedDeviceId } = await import('./devices');
    localStorage.setItem('lucidos-device-id', 'old-bare');
    pairingSession.mockResolvedValue({ paired: true, device_id: 'new-bare', local: false });
    getCallerDeviceMock.mockResolvedValue({ device_id: 'pairing:new-bare' });
    handOverDeviceMock.mockResolvedValue({ success: true, outcome: 'moved' });

    await expect(adoptRoutedDeviceId({ workspace: null, relayed: true })).resolves.toBe(true);

    expect(handOverDeviceMock.mock.calls).toEqual([['pairing:old-bare', 'pairing:new-bare']]);
    expect(localStorage.getItem('lucidos-device-id')).toBe('new-bare');
  });

  it('keeps the old bare id when the relayed hand-over fails, so the next load retries it', async () => {
    const { adoptRoutedDeviceId } = await import('./devices');
    localStorage.setItem('lucidos-device-id', 'old-bare');
    pairingSession.mockResolvedValue({ paired: true, device_id: 'new-bare', local: false });
    getCallerDeviceMock.mockResolvedValue({ device_id: 'pairing:new-bare' });
    handOverDeviceMock.mockRejectedValue(new Error('500'));

    await expect(adoptRoutedDeviceId({ workspace: null, relayed: true })).resolves.toBe(false);

    expect(localStorage.getItem('lucidos-device-id')).toBe('old-bare');
    expect(localStorage.getItem('lucidos-relayed-device-id')).toBeNull();
  });

  it('hands bare ids over on a direct route', async () => {
    const { adoptRoutedDeviceId } = await import('./devices');
    localStorage.setItem('lucidos-device-id', 'old-bare');
    pairingSession.mockResolvedValue({ paired: true, device_id: 'new-bare', local: false });
    handOverDeviceMock.mockResolvedValue({ success: true, outcome: 'moved' });

    await adoptRoutedDeviceId({ workspace: null, relayed: false });

    expect(handOverDeviceMock.mock.calls).toEqual([['old-bare', 'new-bare']]);
  });
});

describe('boot order', () => {
  it('awaits the gateway adoption in main.tsx, and registers nowhere near it', async () => {
    // @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node
    const { readFileSync } = await import('node:fs');
    const main = readFileSync(
      new URL('../../main.tsx', import.meta.url),
      'utf8',
    );
    expect(main).toContain('await adoptWorkspaceDeviceId(');
    const enter = readFileSync(new URL('../enterWorkspace.ts', import.meta.url), 'utf8');
    expect(enter).toContain('await adoptRoutedDeviceId(');
    expect(main).not.toContain('registerCurrentDevice');
    const devices = readFileSync(new URL('./devices.ts', import.meta.url), 'utf8');
    const step = devices.slice(devices.indexOf('export async function adoptRoutedDeviceId'));
    expect(step.indexOf('await adoptGatewayDeviceId(')).toBeGreaterThan(-1);
    expect(step.indexOf('await adoptGatewayDeviceId(')).toBeLessThan(step.indexOf('\n}'));
  });
});

describe('registerCurrentDevice', () => {
  it('resolves even when the register call fails, so every mutation awaiting it proceeds', async () => {
    const { registerCurrentDevice } = await import('./devices');
    const { registerDevice } = await import('../../api/client');
    const warning = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      vi.mocked(registerDevice).mockRejectedValueOnce(new Error('engine down'));
      await expect(registerCurrentDevice()).resolves.toBeUndefined();
      expect(warning).toHaveBeenCalled();
    } finally { warning.mockRestore(); }
  });
});

describe('turnDeviceName', () => {
  beforeEach(() => vi.resetModules());

  async function load() {
    const mod = await import('./devices');
    const paired = await import('./pairedDevices');
    paired.pairedDevices.value = { status: 'loaded', data: [] };
    return { mod, paired };
  }

  it('names the device the way its Devices row does, and marks the reader', async () => {
    const { mod } = await load();
    const me = mod.getDeviceId();
    mod.devices.value = {
      status: 'loaded',
      data: [{ ...makeDevice(me, true), pairing_label: 'Safari on iPhone' }],
    };
    expect(mod.turnDeviceName(me)).toBe('Safari on iPhone (this device)');
  });

  it("uses the gateway's pairing label when the engine has no copy yet", async () => {
    const { mod, paired } = await load();
    mod.devices.value = { status: 'loaded', data: [makeDevice('phone-1', true)] };
    paired.pairedDevices.value = {
      status: 'loaded',
      data: [{ id: 'phone-1', label: 'Safari on iPhone', paired_at: '2026-08-01T00:00:00Z' }],
    };
    expect(mod.turnDeviceName('phone-1')).toBe('Safari on iPhone');
  });

  it('shows a rename on every turn, since no turn stores the name', async () => {
    const { mod } = await load();
    mod.devices.value = {
      status: 'loaded',
      data: [{ ...makeDevice('laptop-1', false), name: 'Work laptop', pairing_label: 'Chrome on Mac' }],
    };
    expect(mod.turnDeviceName('laptop-1')).toBe('Work laptop');
  });

  it('names a turn recorded under a replaced id by the device it became', async () => {
    const { mod } = await load();
    mod.devices.value = {
      status: 'loaded',
      data: [{ ...makeDevice('laptop-2', false), name: 'Work laptop', replaced_ids: ['laptop-1'] }],
    };
    expect(mod.turnDeviceName('laptop-1')).toBe('Work laptop');
    expect(mod.turnDeviceName('laptop-1', { knownOnly: true })).toBe('Work laptop');
  });

  it('stays empty while either list loads, rather than flashing a lesser name', async () => {
    const { mod, paired } = await load();
    mod.devices.value = { status: 'loading' };
    expect(mod.turnDeviceName('phone-1')).toBe('');
    mod.devices.value = { status: 'loaded', data: [] };
    paired.pairedDevices.value = { status: 'loading' };
    expect(mod.turnDeviceName('phone-1')).toBe('');
  });

  it('keeps an unknown claimed device unnamed while resolving known claims', async () => {
    const { mod } = await load();
    mod.devices.value = { status: 'loaded', data: [] };
    expect(mod.turnDeviceName('typed-id', { knownOnly: true })).toBe('');
    mod.devices.value = {
      status: 'loaded', data: [{ ...makeDevice('phone-1', true), name: 'My phone' }],
    };
    expect(mod.turnDeviceName('phone-1', { knownOnly: true })).toBe('My phone');
  });

  it('gives a device neither list holds its short-id name', async () => {
    const { mod } = await load();
    mod.devices.value = { status: 'loaded', data: [] };
    expect(mod.turnDeviceName('0a1b2c3d-gone')).toBe('device-0a1b2c3d');
  });
});

describe('device identity adoption deadlines and late-reply guards', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    pairingSession.mockReset();
    getCallerDeviceMock.mockReset();
    handOverDeviceMock.mockReset();
    vi.resetModules();
  });

  afterEach(() => {
    vi.useRealTimers();
    localStorage.clear();
    vi.resetModules();
  });

  it('aborts adoptGatewayDeviceId at its 4s deadline and refuses late storage commits', async () => {
    const late = deferred<{ device_id?: string }>();
    let observedSignal: AbortSignal | undefined;
    pairingSession.mockImplementation((signal?: AbortSignal) => {
      observedSignal = signal;
      return late.promise;
    });

    const { adoptGatewayDeviceId } = await import('./devices');
    const pending = adoptGatewayDeviceId('dev');
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(observedSignal?.aborted).toBe(true);

    late.resolve({ device_id: 'late-gateway-id' });
    await Promise.resolve();
    await Promise.resolve();
    expect(localStorage.getItem('lucidos-device-id')).toBeNull();
  });

  it('aborts adoptRelayedDeviceId at its 4s deadline and refuses late relayed commits', async () => {
    const late = deferred<{ device_id: string | null }>();
    let observedSignal: AbortSignal | undefined;
    getCallerDeviceMock.mockImplementation((signal?: AbortSignal) => {
      observedSignal = signal;
      return late.promise;
    });

    const { adoptRelayedDeviceId } = await import('./devices');
    const { getRelayedDeviceId, setRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    setRelayedDeviceId(null);

    const pending = adoptRelayedDeviceId(null);
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(observedSignal?.aborted).toBe(true);

    late.resolve({ device_id: 'peer:late-relayed-id' });
    await Promise.resolve();
    await Promise.resolve();
    expect(localStorage.getItem('lucidos-relayed-device-id')).toBeNull();
    expect(getRelayedDeviceId()).toBeNull();
  });

  it('guards reconcileDeviceIdWithNativeStore against writing after its abort signal fires', async () => {
    const lateNative = deferred<string>();
    const controller = new AbortController();
    const store = new Map<string, string>();
    const storage = {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: vi.fn((k: string, v: string) => { store.set(k, v); }),
    };

    const { reconcileDeviceIdWithNativeStore } = await import('./devices');
    const run = reconcileDeviceIdWithNativeStore({
      workspace: 'dev',
      getOrCreate: () => lateNative.promise,
      storage,
      randomUUID: () => 'candidate-uuid',
      signal: controller.signal,
    });

    expect(store.get('lucidos-device-id')).toBe('candidate-uuid');
    controller.abort();
    lateNative.resolve('durable-late-uuid');
    await run;

    expect(store.get('lucidos-device-id')).toBe('candidate-uuid');
  });

  it('reconciles localStorage when an already-issued gateway hand-over finishes after the 4s deadline', async () => {
    localStorage.setItem('lucidos-device-id', 'old-device-id');
    pairingSession.mockResolvedValue({ device_id: 'new-gateway-id' });
    const handOverGate = deferred<{ outcome: string }>();
    handOverDeviceMock.mockReturnValue(handOverGate.promise);

    const { adoptGatewayDeviceId } = await import('./devices');
    const pending = adoptGatewayDeviceId('dev');
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(handOverDeviceMock).toHaveBeenCalledWith('old-device-id', 'new-gateway-id');

    handOverGate.resolve({ outcome: 'moved' });
    await Promise.resolve();
    await Promise.resolve();
    expect(localStorage.getItem('lucidos-device-id')).toBe('new-gateway-id');
  });

  it('does not commit gateway identity after deadline when an in-flight hand-over reports no-such-device', async () => {
    localStorage.setItem('lucidos-device-id', 'old-device-id');
    pairingSession.mockResolvedValue({ device_id: 'new-gateway-id' });
    const handOverGate = deferred<{ outcome: string }>();
    handOverDeviceMock.mockReturnValue(handOverGate.promise);

    const { adoptGatewayDeviceId } = await import('./devices');
    const pending = adoptGatewayDeviceId('dev');
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(handOverDeviceMock).toHaveBeenCalledWith('old-device-id', 'new-gateway-id');

    handOverGate.resolve({ outcome: 'no-such-device' });
    await Promise.resolve();
    await Promise.resolve();
    expect(localStorage.getItem('lucidos-device-id')).toBe('old-device-id');
  });

  it('reconciles relayed identity when an already-issued hand-over moves the row after the 4s deadline', async () => {
    localStorage.setItem('lucidos-relayed-device-id', 'peer:old-id');
    getCallerDeviceMock.mockResolvedValue({ device_id: 'peer:new-id' });
    const handOverGate = deferred<{ outcome: string }>();
    handOverDeviceMock.mockReturnValue(handOverGate.promise);

    const { adoptRelayedDeviceId } = await import('./devices');
    const { getRelayedDeviceId, setRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    setRelayedDeviceId(null);

    const pending = adoptRelayedDeviceId(null);
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(handOverDeviceMock).toHaveBeenCalledWith('peer:old-id', 'peer:new-id');

    handOverGate.resolve({ outcome: 'moved' });
    await Promise.resolve();
    await Promise.resolve();
    expect(localStorage.getItem('lucidos-relayed-device-id')).toBe('peer:new-id');
    expect(getRelayedDeviceId()).toBe('peer:new-id');
  });

  it('does not commit relayed identity after deadline when an in-flight hand-over reports no-such-device', async () => {
    localStorage.setItem('lucidos-device-id', 'bare-id');
    getCallerDeviceMock.mockResolvedValue({ device_id: 'peer:new-id' });
    const handOverGate = deferred<{ outcome: string }>();
    handOverDeviceMock.mockReturnValue(handOverGate.promise);

    const { adoptRelayedDeviceId } = await import('./devices');
    const { getRelayedDeviceId, setRelayedDeviceId } = await import('../../utils/deviceIdHeader');
    setRelayedDeviceId(null);

    const pending = adoptRelayedDeviceId('bare-id');
    await vi.advanceTimersByTimeAsync(4000);
    expect(await pending).toBe(false);
    expect(handOverDeviceMock).toHaveBeenCalledTimes(1);

    handOverGate.resolve({ outcome: 'no-such-device' });
    await Promise.resolve();
    await Promise.resolve();
    expect(handOverDeviceMock).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem('lucidos-relayed-device-id')).toBeNull();
    expect(getRelayedDeviceId()).toBeNull();
  });
});
