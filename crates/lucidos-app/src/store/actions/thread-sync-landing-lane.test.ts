import { describe, it, expect, beforeEach, vi } from 'vitest';

const showToast = vi.fn();

vi.mock('../store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../store')>()),
  showToast,
}));
vi.mock('../../api/client', () => ({ API_BASE: '', API: '/api/v1', postMcpConsent: vi.fn() }));
vi.mock('./notifications', () => ({ handleNotificationSSE: vi.fn() }));
vi.mock('./chat-changes', () => ({ addRestartGroup: vi.fn() }));
vi.mock('./preferences', () => ({ loadPreferences: vi.fn() }));
vi.mock('./threads', () => ({ focusThread: vi.fn() }));
vi.mock('./repositories', () => ({ refreshRepoView: vi.fn(), openEncodedRepoFilePreview: vi.fn(() => false) }));
vi.mock('./entityReferences', () => ({
  processSSEForReferences: vi.fn(),
  refreshLlmConfigured: vi.fn(),
  PROVIDER_PREFERENCE_KEYS: new Set(),
}));
vi.mock('./thread-loading', () => ({
  loadAllThreads: vi.fn(async () => {}),
  refreshThreadEvents: vi.fn(async () => {}),
}));

const { handleGlobalEvent } = await import('./thread-sync');
const { EMPTY_LANDING_LANE, landingLane, landingLaneCanceling } = await import('../store');

const STARTED = {
  batch_id: 'b-1',
  members: [{ change_id: 'c-1', snapshot_sha: 's1' }, { change_id: 'c-2', snapshot_sha: 's2' }],
  base_sha: 'base',
  lane_thread_id: 'lane-t',
};

describe('handleGlobalEvent: landing lane frames', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    landingLane.value = EMPTY_LANDING_LANE;
    landingLaneCanceling.value = null;
  });

  it('LaneBatchStarted opens the batch, resolving, and takes its members off the waiting list', () => {
    landingLane.value = { open_batch: null, waiting: ['c-1', 'c-3'], gathering: false };
    handleGlobalEvent('LaneBatchStarted', STARTED);
    expect(landingLane.value).toEqual({
      open_batch: { batch_id: 'b-1', lane_thread_id: 'lane-t', members: ['c-1', 'c-2'], step: 'resolving' },
      waiting: ['c-3'],
      gathering: false,
    });
  });

  it('LaneBatchLanded closes that batch and keeps what waits', () => {
    handleGlobalEvent('LaneBatchStarted', STARTED);
    landingLane.value = { ...landingLane.value, waiting: ['c-3'] };
    handleGlobalEvent('LaneBatchLanded', { batch_id: 'b-1', pre_sha: 'a', post_sha: 'b' });
    expect(landingLane.value).toEqual({ open_batch: null, waiting: ['c-3'], gathering: false });
    expect(showToast).not.toHaveBeenCalled();
  });

  it('a frame for another batch changes nothing', () => {
    handleGlobalEvent('LaneBatchStarted', STARTED);
    const before = landingLane.value;
    handleGlobalEvent('LaneBatchFailed', { batch_id: 'b-other', reason: 'x' });
    expect(landingLane.value).toBe(before);
  });

  it('a failure nobody asked for says why, and a Cancel says nothing', () => {
    handleGlobalEvent('LaneBatchStarted', STARTED);
    handleGlobalEvent('LaneBatchFailed', { batch_id: 'b-1', reason: 'The lane could not create its worktree.' });
    expect(landingLane.value.open_batch).toBeNull();
    expect(showToast).toHaveBeenCalledWith(
      'The lane could not create its worktree. Its changes are pending again where they were applied.',
      'error',
      expect.objectContaining({ title: 'Lane batch failed' }),
    );

    showToast.mockClear();
    handleGlobalEvent('LaneBatchStarted', STARTED);
    landingLaneCanceling.value = 'b-1';
    handleGlobalEvent('LaneBatchFailed', {
      batch_id: 'b-1',
      reason: 'Canceled from the landing lane.',
      actor: { kind: 'device', device_id: 'd-1' },
    });
    expect(showToast).not.toHaveBeenCalled();
    expect(landingLaneCanceling.value).toBeNull();
  });

  it('ChangesUpdated replaces the lane whole', () => {
    const lane = {
      open_batch: { batch_id: 'b-2', lane_thread_id: 'lane-2', members: ['c-4'], step: 'landing' as const },
      waiting: ['c-5'],
    };
    handleGlobalEvent('ChangesUpdated', { pending: [], applied: [], set_aside: [], landing_lane: lane });
    expect(landingLane.value).toEqual(lane);
    handleGlobalEvent('ChangesUpdated', { pending: [], applied: [], set_aside: [] });
    expect(landingLane.value).toEqual(EMPTY_LANDING_LANE);
  });
});

describe('a failed push of main', () => {
  beforeEach(() => showToast.mockClear());

  it('raises an error toast that names the reason', () => {
    handleGlobalEvent('MainPushFailed', { repo: '/home/user/src/lucidos', reason: 'origin/main has moved' });
    expect(showToast).toHaveBeenCalledWith(
      'Could not push main to origin: origin/main has moved',
      'error',
      expect.objectContaining({ key: 'main-push-failed' }),
    );
  });

  it('raises an error toast when main could not follow origin', () => {
    handleGlobalEvent('MainFollowRefused', { repo: '/home/user/src/lucidos', reason: 'main and origin/main have diverged' });
    expect(showToast).toHaveBeenCalledWith(
      'Could not follow main from origin: main and origin/main have diverged',
      'error',
      expect.objectContaining({ key: 'main-follow-refused' }),
    );
  });

  it('carries the lane snapshot\'s origin wait into the signal', () => {
    handleGlobalEvent('ChangesUpdated', {
      pending: [],
      applied: [],
      set_aside: [],
      landing_lane: { open_batch: null, waiting: ['c-1'], gathering: false, waiting_for_origin: 'could not fetch' },
    });
    expect(landingLane.value.waiting_for_origin).toBe('could not fetch');
  });

  it('carries the lane snapshot\'s model wait into the signal, and drops it once the wait ends', () => {
    const update = (lane: object) => handleGlobalEvent('ChangesUpdated', {
      pending: [],
      applied: [],
      set_aside: [],
      landing_lane: { open_batch: null, waiting: [], gathering: false, ...lane },
    });
    update({ waiting_for_model: 'API Error: Connection error.' });
    expect(landingLane.value.waiting_for_model).toBe('API Error: Connection error.');
    update({});
    expect(landingLane.value.waiting_for_model).toBeUndefined();
  });
});
