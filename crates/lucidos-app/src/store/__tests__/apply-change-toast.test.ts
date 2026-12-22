import { describe, it, expect, beforeEach, vi } from 'vitest';
import { toasts, applyingChangeIds, applyAllInProgress, applyAllBatch, applyAllCanceling, threadMap, changes } from '../store';
import { loadedOr } from '../types';
import type { Change } from '../../api/client';

vi.mock('../../api/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/client')>();
  return {
    ...actual,
    applyChange: vi.fn(),
    applyAllChanges: vi.fn(),
    cancelApplyAllChanges: vi.fn(),
    fetchChanges: vi.fn(),
  };
});

vi.mock('../actions/threads', () => ({
  focusThread: vi.fn(),
}));

import { applySingleChange, cancelApplyAllBatch } from '../actions/chat-changes';
import { applyAllChanges } from '../actions/changesViewBulkActions';
import {
  applyChange as apiApply,
  applyAllChanges as apiApplyAll,
  cancelApplyAllChanges as apiCancelApplyAll,
  fetchChanges as apiFetchChanges,
} from '../../api/client';

const mockedApply = vi.mocked(apiApply);
const mockedApplyAll = vi.mocked(apiApplyAll);
const mockedCancelApplyAll = vi.mocked(apiCancelApplyAll);
const mockedFetchChanges = vi.mocked(apiFetchChanges);

const emptyChangesState = {
  pending: [],
  applied: [],
  total_pending: 0,
  restart_required: false,
  restart_groups: [],
  client_update_available: false,
  has_more_applied: false,
  apply_all_in_progress: false,
};

beforeEach(() => {
  toasts.value = [];
  applyingChangeIds.value = new Set();
  applyAllInProgress.value = false;
  applyAllBatch.value = null;
  applyAllCanceling.value = false;
  threadMap.value = new Map();
  vi.clearAllMocks();
  mockedFetchChanges.mockResolvedValue(emptyChangesState);
});

describe('applySingleChange feedback', () => {
  it('does NOT show an HTTP-response toast on hardening — SSE handler covers it (but tracks applying)', async () => {
    mockedApply.mockResolvedValue({
      status: 'hardening',
      change_id: 'change-1',
      thread_id: 'thread-123',
      message: 'Hardening started',
      restart_required: false,
      commits_applied: 0,
      files_changed: 0,
      review_thread_id: 'thread-123',
    });

    await applySingleChange('change-1');

    expect(toasts.value.find(t => t.message.toLowerCase().includes('harden'))).toBeUndefined();

    expect(applyingChangeIds.value.has('change-1')).toBe(true);
  });

  it('does not show review toast on direct apply (status applied)', async () => {
    mockedApply.mockResolvedValue({
      status: 'applied',
      change_id: 'change-2',
      thread_id: 'thread-2',
      message: 'Change applied.',
      restart_required: false,
      commits_applied: 1,
      files_changed: 1,
      applied_commit: 'a'.repeat(40),
      previous_commit: 'b'.repeat(40),
    });

    await applySingleChange('change-2');

    const toast = toasts.value.find(t => t.message.toLowerCase().includes('review'));
    expect(toast).toBeFalsy();

    expect(applyingChangeIds.value.has('change-2')).toBe(false);
  });

  it.each(['applied', 'noop'] as const)('an %s reply drops the change from the pending list', async (status) => {
    changes.value = { status: 'loaded', data: [{ id: 'change-5' } as Change, { id: 'change-6' } as Change] };
    mockedApply.mockResolvedValue({
      status,
      change_id: 'change-5',
      thread_id: 'thread-5',
      message: 'Change applied.',
      restart_required: false,
      commits_applied: 0,
      files_changed: 0,
    });

    await applySingleChange('change-5');

    expect(loadedOr(changes.value, []).map((c) => c.id)).toEqual(['change-6']);
  });

  it('a queued reply keeps the change pending', async () => {
    changes.value = { status: 'loaded', data: [{ id: 'change-7' } as Change] };
    mockedApply.mockResolvedValue({
      status: 'queued',
      change_id: 'change-7',
      thread_id: 'thread-7',
      message: 'Queued.',
      restart_required: false,
      commits_applied: 0,
      files_changed: 0,
    });

    await applySingleChange('change-7');

    expect(loadedOr(changes.value, []).map((c) => c.id)).toEqual(['change-7']);
  });

  it('does NOT show an HTTP-response toast on conflict — SSE handler covers it', async () => {
    mockedApply.mockResolvedValue({
      status: 'conflict',
      change_id: 'change-4',
      thread_id: 'thread-456',
      message: 'Merge conflicts in 2 file(s)',
      restart_required: false,
      commits_applied: 0,
      files_changed: 2,
      conflict_thread_id: 'thread-456',
    });

    await applySingleChange('change-4');

    expect(toasts.value.find(t => t.message.toLowerCase().includes('merge conflict'))).toBeUndefined();
    expect(applyingChangeIds.value.has('change-4')).toBe(false);
  });

  it('shows error toast on failure', async () => {
    mockedApply.mockRejectedValue(new Error('Merge conflict'));

    await applySingleChange('change-3');

    const toast = toasts.value.find(t => t.type === 'error');
    expect(toast).toBeTruthy();
    expect(toast!.message).toContain('Merge conflict');
  });

  it('does not show bare "timeout" toast when client timeout fires', async () => {
    mockedApply.mockRejectedValue(new DOMException('timeout', 'TimeoutError'));

    await applySingleChange('change-timeout');

    const toast = toasts.value.find(t => t.type === 'error');
    expect(toast).toBeTruthy();
    expect(toast!.message).not.toBe('timeout');
    expect(toast!.message).toContain('timed out');
  });

  it('applyAllChanges sets in-progress optimistically on hardening (toast comes from SSE)', async () => {
    mockedApplyAll.mockResolvedValue({
      message: 'Started Apply All — hardening the first change.',
      status: 'hardening',
      batch_id: 'batch-1',
      review_thread_id: 'thread-h',
    });

    await applyAllChanges();

    expect(applyAllInProgress.value).toBe(true);
    expect(toasts.value.find(t => t.message.toLowerCase().includes('harden'))).toBeUndefined();
  });

  it('cancelApplyAllBatch marks the batch canceling and calls the cancel API', async () => {
    mockedCancelApplyAll.mockResolvedValue({ canceled_batches: 1, disarmed: 0 });

    await cancelApplyAllBatch();

    expect(mockedCancelApplyAll).toHaveBeenCalledOnce();
    expect(applyAllCanceling.value).toBe(true);
  });

  it('cancelApplyAllBatch surfaces an error toast when the cancel request fails', async () => {
    mockedCancelApplyAll.mockRejectedValue(new Error('No Apply All batch is running'));

    await cancelApplyAllBatch();

    expect(toasts.value.some((t) => t.type === 'error')).toBe(true);
    expect(applyAllCanceling.value).toBe(false);
  });

  it('applyAllChanges clears the in-progress flag when the request errors', async () => {
    mockedApplyAll.mockRejectedValue(new Error('No pending changes'));

    await applyAllChanges();

    expect(applyAllInProgress.value).toBe(false);
    expect(toasts.value.find(t => t.type === 'error')).toBeTruthy();
  });

  it('does NOT show an HTTP-response toast when the batch stops at a conflict — SSE handler covers it', async () => {
    threadMap.value = new Map([
      ['thread-X', { meta: { id: 'thread-X', title: 'Big refactor' } } as any],
    ]);
    mockedApplyAll.mockResolvedValue({
      message: 'Started Apply All — first change hit a conflict, recovery is running.',
      restart_required: false,
      conflict_thread_id: 'thread-X',
      applied: 0,
      failed: 0,
    });
    await applyAllChanges();
    expect(toasts.value.find(t => t.message.toLowerCase().includes('merge conflict'))).toBeUndefined();
    expect(applyAllInProgress.value).toBe(true);
  });

  it('applyAllChanges suppresses a transport drop ("Load failed") and reconciles from the server', async () => {
    mockedApplyAll.mockRejectedValue(new TypeError('Load failed'));
    mockedFetchChanges.mockResolvedValue({
      ...emptyChangesState,
      apply_all_in_progress: true,
    });

    await applyAllChanges();

    expect(toasts.value.filter(t => t.type === 'error')).toEqual([]);
    await vi.waitFor(() => expect(mockedFetchChanges).toHaveBeenCalled());
    await vi.waitFor(() => expect(applyAllInProgress.value).toBe(true));
  });

  it('applyAllChanges keeps applyAllInProgress true on transport drop when SSE already confirmed the batch', async () => {
    mockedApplyAll.mockImplementation(async () => {
      applyAllBatch.value = {
        changeIds: ['c-1', 'c-2'],
        resolvedChangeIds: [],
        applyingChangeIds: ['c-1'],
        resolvingChangeIds: [],
      };
      throw new TypeError('Load failed');
    });
    mockedFetchChanges.mockRejectedValue(new TypeError('Load failed'));

    await applyAllChanges();

    expect(toasts.value.filter(t => t.type === 'error')).toEqual([]);
    expect(applyAllInProgress.value).toBe(true);
  });

  it('applySingleChange suppresses a transport drop ("Load failed") and reconciles from the server', async () => {
    mockedApply.mockRejectedValue(new TypeError('Load failed'));

    await applySingleChange('change-bg');

    expect(toasts.value.filter(t => t.type === 'error')).toEqual([]);
    await vi.waitFor(() => expect(mockedFetchChanges).toHaveBeenCalled());
  });

  it('applySingleChange shows an error toast when the server is unreachable on a visible page', async () => {
    mockedApply.mockRejectedValue(new TypeError('Load failed'));
    mockedFetchChanges.mockRejectedValue(new TypeError('Load failed'));

    await applySingleChange('change-offline');

    expect(toasts.value.filter(t => t.type === 'error')).toHaveLength(1);
    expect(toasts.value[0].message).toContain('Load failed');
  });

  it('applyAllChanges shows an error toast and resets in-progress when the server is unreachable on a visible page', async () => {
    mockedApplyAll.mockRejectedValue(new TypeError('Load failed'));
    mockedFetchChanges.mockRejectedValue(new TypeError('Load failed'));

    await applyAllChanges();

    expect(applyAllInProgress.value).toBe(false);
    expect(toasts.value.filter(t => t.type === 'error')).toHaveLength(1);
    expect(toasts.value[0].message).toContain('Load failed');
  });

  it('applyAllChanges suppresses a transport drop while the page is hidden even if reconcile fails', async () => {
    const prev = Object.getOwnPropertyDescriptor(document, 'visibilityState');
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
    try {
      mockedApplyAll.mockRejectedValue(new TypeError('Load failed'));
      mockedFetchChanges.mockRejectedValue(new TypeError('Load failed'));

      await applyAllChanges();

      expect(applyAllInProgress.value).toBe(false);
      expect(toasts.value.filter(t => t.type === 'error')).toEqual([]);
    } finally {
      if (prev) Object.defineProperty(document, 'visibilityState', prev);
      else Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
    }
  });

  it('applySingleChange suppresses a transport drop while the page is hidden even if reconcile fails', async () => {
    const prev = Object.getOwnPropertyDescriptor(document, 'visibilityState');
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
    try {
      mockedApply.mockRejectedValue(new TypeError('Load failed'));
      mockedFetchChanges.mockRejectedValue(new TypeError('Load failed'));

      await applySingleChange('change-hidden');

      expect(toasts.value.filter(t => t.type === 'error')).toEqual([]);
    } finally {
      if (prev) Object.defineProperty(document, 'visibilityState', prev);
      else Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
    }
  });
});
