import { describe, it, expect, beforeEach, vi } from 'vitest';
import type { Change } from '../../api/client';
import type { ChangesState } from '../../api/client/changes';
import { beginSliceRead, settleSliceRead } from '../bootstrapSliceLoads';
import type { BootstrapSliceTable } from '../bootstrapRequester';
import type { BootstrapRead, BootstrapSnapshot } from '../../api/client/bootstrap';
import { setApplyPhase } from './applyProgress';
import { ApiError } from '../../api/client';
import {
  changes,
  appliedChanges,
  setAsideChanges,
  applyPhases,
  changesHasMore,
  activeMenuItem,
  lazyChanges,
  findChangeById,
  applyAllBatch,
  applyAllInProgress,
  standingApplyThreadIds,
  toasts,
  updateAvailable,
} from '../store';

const mockGetChangeById = vi.fn();
const mockApplyAll = vi.fn();
const mockApply = vi.fn();
const mockArm = vi.fn();
const mockDisarm = vi.fn();
const mockFetchChanges = vi.fn();

vi.mock(import('../../api/client'), async (importOriginal) => {
  const actual = await importOriginal();
  return {
    ...actual,
    getChangeById: (...args: Parameters<typeof actual.getChangeById>) => mockGetChangeById(...args),
    applyChange: (...args: Parameters<typeof actual.applyChange>) => mockApply(...args),
    applyAllChanges: (...args: Parameters<typeof actual.applyAllChanges>) => mockApplyAll(...args),
    armStandingApply: (...args: Parameters<typeof actual.armStandingApply>) => mockArm(...args),
    disarmStandingApply: (...args: Parameters<typeof actual.disarmStandingApply>) => mockDisarm(...args),
    fetchChanges: (...args: Parameters<typeof actual.fetchChanges>) => mockFetchChanges(...args),
  };
});

const {
  applySingleChange,
  ensureChangeLoaded,
  applyChangeSummarized,
  armStandingApply,
  disarmStandingApply,
  refreshChangesState,
  ensureChangesHistoryLoaded,
  changesStateSlice,
} = await import('./chat-changes');
const { applyAllChanges, armStandingApplies, disarmStandingApplies } = await import('./changesViewBulkActions');

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function makeChange(id: string, overrides: Partial<Change> = {}): Change {
  return {
    id,
    request_id: 'req-1',
    thread_id: null,
    thread_title: null,
    branch_name: 'claude-code/test',
    repo_root: '/tmp/repo',
    description: 'chore(compose): trim docstrings',
    file_count: 5,
    files: ['a.ts', 'b.ts', 'c.ts', 'd.ts', 'e.ts'],
    requires_restart: false,
    hardened: false,
    needs_hardening: true,
    apply_ready: false,
    status: 'applied',
    created_at: '2026-05-04T00:00:00Z',
    resolved_at: '2026-05-04T00:01:00Z',
    pre_merge_sha: null,
    post_merge_sha: null,
    commits: [],
    summary: null,
    incomplete: false,
    ...overrides,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  mockFetchChanges.mockReset();
  changes.value = { status: 'loaded', data: [] };
  appliedChanges.value = { status: 'loaded', data: [] };
  lazyChanges.value = new Map();
  applyAllInProgress.value = false;
  standingApplyThreadIds.value = new Set();
  toasts.value = [];
});

describe('the standing apply toggles on the press', () => {
  it('arms at once and keeps the flag once the engine agrees', async () => {
    const request = deferred<{ message: string }>();
    mockArm.mockReturnValue(request.promise);

    const arming = armStandingApply('t1', 'c1');
    expect(standingApplyThreadIds.value.has('t1')).toBe(true);

    request.resolve({ message: 'armed' });
    await arming;
    expect(standingApplyThreadIds.value.has('t1')).toBe(true);
  });

  it('takes the flag back when the arm fails, and says why', async () => {
    mockArm.mockRejectedValue(new ApiError(409, 'That change has already been applied or discarded'));

    await armStandingApply('t1', 'c1');

    expect(standingApplyThreadIds.value.has('t1')).toBe(false);
    expect(toasts.value).toHaveLength(1);
    expect(toasts.value[0].type).toBe('error');
  });

  it('disarms at once', async () => {
    standingApplyThreadIds.value = new Set(['t1']);
    const request = deferred<{ message: string }>();
    mockDisarm.mockReturnValue(request.promise);

    const disarming = disarmStandingApply('t1');
    expect(standingApplyThreadIds.value.has('t1')).toBe(false);

    request.resolve({ message: 'canceled' });
    await disarming;
    expect(standingApplyThreadIds.value.has('t1')).toBe(false);
  });
});

describe('a section of standing applies', () => {
  it('arms each listed change, bound to that change', async () => {
    mockArm.mockResolvedValue({ message: 'armed' });

    await armStandingApplies([
      makeChange('c1', { status: 'pending', thread_id: 't1' }),
      makeChange('c2', { status: 'pending', thread_id: 't2' }),
    ]);

    expect(mockArm.mock.calls).toEqual([['t1', 'c1'], ['t2', 'c2']]);
    expect(mockApplyAll).not.toHaveBeenCalled();
    expect([...standingApplyThreadIds.value].sort()).toEqual(['t1', 't2']);
  });

  it('disarms only the named threads', async () => {
    standingApplyThreadIds.value = new Set(['t1', 't2', 'elsewhere']);
    mockDisarm.mockResolvedValue({ message: 'canceled' });

    await disarmStandingApplies(['t1', 't2']);

    expect(mockDisarm.mock.calls).toEqual([['t1'], ['t2']]);
    expect([...standingApplyThreadIds.value]).toEqual(['elsewhere']);
  });

  it('holds a cancel pressed mid-arm until the arms have landed', async () => {
    const slow = deferred<{ message: string }>();
    mockArm.mockResolvedValueOnce({ message: 'armed' }).mockReturnValueOnce(slow.promise);
    mockDisarm.mockResolvedValue({ message: 'canceled' });

    const arming = armStandingApplies([
      makeChange('c1', { status: 'pending', thread_id: 't1' }),
      makeChange('c2', { status: 'pending', thread_id: 't2' }),
    ]);
    const canceling = disarmStandingApplies(['t1', 't2']);
    await Promise.resolve();
    expect(mockDisarm).not.toHaveBeenCalled();

    slow.resolve({ message: 'armed' });
    await Promise.all([arming, canceling]);
    expect(mockDisarm.mock.calls).toEqual([['t1'], ['t2']]);
    expect(standingApplyThreadIds.value.size).toBe(0);
  });
});

describe('disarmStandingApply', () => {
  it('reads a 404 as already disarmed: the flag clears and nothing toasts', async () => {
    standingApplyThreadIds.value = new Set(['t1', 't2']);
    mockDisarm.mockRejectedValue(new ApiError(404, 'No standing apply on that thread'));

    await disarmStandingApply('t1');

    expect([...standingApplyThreadIds.value]).toEqual(['t2']);
    expect(toasts.value).toEqual([]);
  });

  it('still reports any other failure, and keeps the flag', async () => {
    standingApplyThreadIds.value = new Set(['t1']);
    mockDisarm.mockRejectedValue(new ApiError(500, 'database is down'));

    await disarmStandingApply('t1');

    expect(standingApplyThreadIds.value.has('t1')).toBe(true);
    expect(toasts.value).toHaveLength(1);
    expect(toasts.value[0].type).toBe('error');
  });
});

describe('applyAllChanges', () => {
  it('drops a second press while the first is in flight', async () => {
    const request = deferred<{ batch_size: number }>();
    mockApplyAll.mockReturnValue(request.promise);

    const first = applyAllChanges();
    await applyAllChanges();
    request.reject(new ApiError(400, 'No pending changes'));
    await first;

    expect(mockApplyAll).toHaveBeenCalledTimes(1);
  });

  it('raises no toast when the batch is accepted', async () => {
    toasts.value = [];
    mockApplyAll.mockResolvedValueOnce({ batch_size: 2 });

    await applyAllChanges();

    expect(toasts.value).toHaveLength(0);
  });
});

describe('ensureChangeLoaded', () => {
  it('cache hit: skips fetch when change is already in appliedChanges', async () => {
    appliedChanges.value = { status: 'loaded', data: [makeChange('c-1')] };

    await ensureChangeLoaded('c-1');

    expect(mockGetChangeById).not.toHaveBeenCalled();
    expect(lazyChanges.value.has('c-1')).toBe(false);
  });

  it('cache hit: skips fetch when change is already in pending changes', async () => {
    changes.value = { status: 'loaded', data: [makeChange('c-1', { status: 'pending' })] };

    await ensureChangeLoaded('c-1');

    expect(mockGetChangeById).not.toHaveBeenCalled();
  });

  it('cache hit: skips fetch when change was already lazy-loaded', async () => {
    mockGetChangeById.mockResolvedValueOnce(makeChange('c-1'));
    await ensureChangeLoaded('c-1');
    expect(mockGetChangeById).toHaveBeenCalledTimes(1);

    await ensureChangeLoaded('c-1');
    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
  });

  it('cache miss: fetches once, populates lazyChanges so subsequent renders find desc + fileCount', async () => {
    const change = makeChange('acce637a', {
      description: 'chore(compose): trim docstrings',
      file_count: 5,
    });
    mockGetChangeById.mockResolvedValueOnce(change);

    await ensureChangeLoaded('acce637a');

    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
    expect(mockGetChangeById).toHaveBeenCalledWith('acce637a');
    const loadable = lazyChanges.value.get('acce637a');
    expect(loadable?.status).toBe('loaded');
    if (loadable?.status === 'loaded') {
      expect(loadable.data.description).toBe('chore(compose): trim docstrings');
      expect(loadable.data.file_count).toBe(5);
    }
  });

  it('dedup: two simultaneous lookups for the same id fire only one fetch', async () => {
    let resolveFetch!: (c: Change) => void;
    mockGetChangeById.mockImplementationOnce(
      () => new Promise<Change>(r => { resolveFetch = r; }),
    );

    const p1 = ensureChangeLoaded('c-1');
    const p2 = ensureChangeLoaded('c-1');

    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
    expect(lazyChanges.value.get('c-1')?.status).toBe('loading');

    resolveFetch(makeChange('c-1'));
    await Promise.all([p1, p2]);

    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
    expect(lazyChanges.value.get('c-1')?.status).toBe('loaded');
  });

  it('failed fetch: stores Loadable failed state so the body renders an error and does not refetch', async () => {
    mockGetChangeById.mockRejectedValueOnce(new Error('not found'));
    await ensureChangeLoaded('c-missing');
    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
    expect(lazyChanges.value.get('c-missing')?.status).toBe('failed');

    await ensureChangeLoaded('c-missing');
    expect(mockGetChangeById).toHaveBeenCalledTimes(1);
  });
});

describe('lean Changes snapshots', () => {
  const key = 'changes_state';
  const lean = {
    history_included: false, pending: [], total_pending: 0, applied: [],
    set_aside: [], has_more_applied: true, restart_required: false, restart_groups: [],
    client_update_available: false, apply_all_in_progress: false,
  } satisfies ChangesState & { history_included: boolean };
  function landLean() {
    settleSliceRead(key, beginSliceRead(key), changesStateSlice, undefined, { body: lean });
  }

  beforeEach(() => {
    appliedChanges.value = { status: 'not-loaded' };
    setAsideChanges.value = { status: 'not-loaded' };
    applyPhases.value = new Map();
    activeMenuItem.value = 'apps';
  });

  it('keeps history unloaded but records its existence on cold boot', async () => {
    landLean();
    await Promise.resolve();
    expect(appliedChanges.value.status).toBe('not-loaded');
    expect(setAsideChanges.value.status).toBe('not-loaded');
    expect(changesHasMore.value).toBe(true);
    expect(mockFetchChanges).not.toHaveBeenCalled();
  });

  it('retries failed history when Changes is reopened after a lean repair elsewhere', async () => {
    activeMenuItem.value = 'changes';
    mockFetchChanges.mockRejectedValue(new TypeError('Failed to fetch'));
    await refreshChangesState();
    expect(appliedChanges.value.status).toBe('failed');

    activeMenuItem.value = 'apps';
    landLean();
    await Promise.resolve();
    expect(mockFetchChanges).toHaveBeenCalledTimes(2);

    const applied = makeChange('back-online');
    mockFetchChanges.mockResolvedValueOnce({ ...lean, history_included: true, applied: [applied] });
    activeMenuItem.value = 'changes';
    ensureChangesHistoryLoaded();
    await vi.waitFor(() => expect(findChangeById(applied.id)?.status).toBe('applied'));
  });

  it('rechecks a requested change after a lean repair without fetching the history list', async () => {
    const applied = makeChange('offline-revert');
    mockGetChangeById.mockResolvedValueOnce(applied).mockResolvedValueOnce({ ...applied, status: 'reverted' });
    await ensureChangeLoaded(applied.id);
    expect(findChangeById(applied.id)?.status).toBe('applied');

    landLean();
    await vi.waitFor(() => expect(findChangeById(applied.id)?.status).toBe('reverted'));
    expect(mockFetchChanges).not.toHaveBeenCalled();
  });

  it('keeps change details visible during a repair read', async () => {
    const applied = makeChange('visible-during-repair');
    const repair = deferred<Change>();
    mockGetChangeById.mockResolvedValueOnce(applied).mockReturnValueOnce(repair.promise);
    await ensureChangeLoaded(applied.id);

    landLean();
    expect(findChangeById(applied.id)).toEqual(applied);
    repair.resolve({ ...applied, status: 'reverted' });
    await vi.waitFor(() => expect(findChangeById(applied.id)?.status).toBe('reverted'));
  });

  it('keeps cached change details after a failed repair and rechecks on the next repair', async () => {
    const applied = makeChange('failed-repair');
    mockGetChangeById.mockResolvedValueOnce(applied).mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce({ ...applied, status: 'reverted' });
    await ensureChangeLoaded(applied.id);

    landLean();
    await Promise.resolve();
    expect(findChangeById(applied.id)).toEqual(applied);
    landLean();
    await vi.waitFor(() => expect(findChangeById(applied.id)?.status).toBe('reverted'));
  });

  it('drops cached change details when repair confirms the change no longer exists', async () => {
    const applied = makeChange('deleted-during-gap');
    mockGetChangeById.mockResolvedValueOnce(applied).mockRejectedValueOnce(new ApiError(404, 'Change not found'));
    await ensureChangeLoaded(applied.id);
    expect(findChangeById(applied.id)).toEqual(applied);

    landLean();
    await vi.waitFor(() => expect(lazyChanges.value.get(applied.id)?.status).toBe('failed'));
    expect(findChangeById(applied.id)).toBeUndefined();
  });

  it('does not let an older change detail overwrite its repair read', async () => {
    const applied = makeChange('in-flight-revert');
    const stale = deferred<Change>();
    mockGetChangeById.mockReturnValueOnce(stale.promise).mockResolvedValueOnce({ ...applied, status: 'reverted' });
    const firstRead = ensureChangeLoaded(applied.id);
    landLean();
    await vi.waitFor(() => expect(findChangeById(applied.id)?.status).toBe('reverted'));

    stale.resolve(applied);
    await firstRead;
    expect(findChangeById(applied.id)?.status).toBe('reverted');
  });

  it('does not restore a batch that completed while history was in flight', async () => {
    const { handleGlobalEvent } = await import('./thread-sync');
    const stale = deferred<ChangesState>();
    const full = { ...lean, history_included: true };
    mockFetchChanges.mockReturnValueOnce(stale.promise).mockResolvedValueOnce(full);
    activeMenuItem.value = 'changes';
    landLean();
    await vi.waitFor(() => expect(mockFetchChanges).toHaveBeenCalledOnce());
    const firstRead = refreshChangesState();

    handleGlobalEvent('ApplyAllBatchCompleted', { applied: [], failed: [] });
    stale.resolve({ ...full, apply_all_in_progress: true, apply_all_batch: {
      change_ids: ['batch-change'], resolved_change_ids: [],
    } });
    await firstRead;
    expect(applyAllInProgress.value).toBe(false);
    expect(applyAllBatch.value).toBeNull();
    await vi.waitFor(() => expect(appliedChanges.value.status).toBe('loaded'));
    expect(mockFetchChanges).toHaveBeenCalledTimes(2);
  });

  it('refreshes open Changes on a 304 that replays a lean snapshot', async () => {
    const { createBootstrapRequester, sliceEntry } = await import('../bootstrapRequester');
    const changesOnlySnapshot = { changes_state: { data: lean } } satisfies Partial<BootstrapSnapshot>;
    const read = vi.fn<(etag: string | null) => Promise<BootstrapRead>>()
      .mockResolvedValueOnce({ kind: 'snapshot', etag: 'W/"lean"', snapshot: changesOnlySnapshot as unknown as BootstrapSnapshot })
      .mockResolvedValueOnce({ kind: 'not-modified' });
    const bootstrap = createBootstrapRequester({
      changes_state: sliceEntry(changesStateSlice, refreshChangesState),
    } as BootstrapSliceTable, read);
    await bootstrap.requestBootstrap();
    expect(mockFetchChanges).not.toHaveBeenCalled();

    const applied = makeChange('offline');
    mockFetchChanges.mockResolvedValueOnce({ ...lean, history_included: true, applied: [applied] });
    activeMenuItem.value = 'changes';
    await bootstrap.requestBootstrap();

    expect(read).toHaveBeenLastCalledWith('W/"lean"');
    await vi.waitFor(() => expect(appliedChanges.value).toEqual({ status: 'loaded', data: [applied] }));
    expect(mockFetchChanges).toHaveBeenCalledOnce();
  });

  it('repairs history after an older narrow read and reconciles an apply across repeated lean snapshots', async () => {
    const pending = makeChange('applied-offline', { thread_id: 'thread-1', thread_settling: true, status: 'pending' });
    const applied = { ...pending, status: 'applied', thread_settling: false } as const;
    const old = deferred<ChangesState>();
    const full = { ...lean, history_included: true, has_more_applied: false, applied: [applied] };
    mockFetchChanges.mockReturnValueOnce(old.promise).mockResolvedValueOnce(full);
    changes.value = { status: 'loaded', data: [pending] };
    setApplyPhase('thread-1', { phase: 'merging', eventId: null, startedAt: null });
    const olderRead = refreshChangesState();
    landLean();
    landLean();
    expect(applyPhases.value.has('thread-1')).toBe(true);
    old.resolve({ ...full, applied: [] });
    await olderRead;
    await vi.waitFor(() => expect(appliedChanges.value).toEqual({ status: 'loaded', data: [applied] }));
    expect(mockFetchChanges).toHaveBeenCalledTimes(2);
    expect(applyPhases.value.has('thread-1')).toBe(false);
    expect(toasts.value.some(toast => toast.type === 'success' && toast.message.includes('Applied'))).toBe(true);
  });
});

describe('refreshChangesState', () => {
  it('keeps the lists on screen and settles once the new state lands', async () => {
    const shown = makeChange('shown');
    changes.value = { status: 'loaded', data: [shown] };
    let land!: (state: unknown) => void;
    mockFetchChanges.mockReturnValueOnce(new Promise((res) => { land = res; }));

    let settled = false;
    const refresh = refreshChangesState().then(() => { settled = true; });
    await Promise.resolve();
    expect(changes.value).toEqual({ status: 'loaded', data: [shown] });
    expect(settled).toBe(false);

    const fresh = makeChange('fresh');
    land({ pending: [fresh], applied: [], has_more_applied: false });
    await refresh;
    expect(changes.value).toEqual({ status: 'loaded', data: [fresh] });
  });

  it('does not light the client update badge from an applied change', async () => {
    updateAvailable.value = false;
    mockFetchChanges.mockResolvedValueOnce({
      pending: [],
      applied: [makeChange('applied-frontend', { status: 'applied' })],
      has_more_applied: false,
    });

    await refreshChangesState();

    expect(updateAvailable.value).toBe(false);
  });
});

describe('a change summary reaches a lazily loaded row', () => {
  it('fills the summary of the commit list it describes', () => {
    lazyChanges.value = new Map([['c-1', { status: 'loaded', data: makeChange('c-1', { description: 'b\na' }) }]]);
    applyChangeSummarized('c-1', 'Adds a thing', 'b\na');
    const row = lazyChanges.value.get('c-1');
    expect(row?.status === 'loaded' && row.data.summary).toBe('Adds a thing');
  });

  it('drops a summary of an older commit list', () => {
    lazyChanges.value = new Map([['c-1', { status: 'loaded', data: makeChange('c-1', { description: 'c\nb\na' }) }]]);
    applyChangeSummarized('c-1', 'Stale', 'b\na');
    const row = lazyChanges.value.get('c-1');
    expect(row?.status === 'loaded' && row.data.summary).toBeNull();
  });
});


it('an applied change says the version waits instead of claiming it is building or ready', async () => {
  toasts.value = [];
  changes.value = { status: 'loaded', data: [makeChange('held', { status: 'pending' })] };
  mockApply.mockResolvedValue({ status: 'applied', version_build: 'deferred', deferred_coding_threads: 2 });
  await applySingleChange('held');
  expect(toasts.value[toasts.value.length - 1]?.message).toBe('Applied. New version waits for 2 coding threads.');
  expect(changes.value).toEqual({ status: 'loaded', data: [] });
});
