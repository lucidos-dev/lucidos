import { describe, it, expect, beforeEach, vi } from 'vitest';

vi.hoisted(() => {
  const storage = new Map<string, string>();
  (globalThis as any).localStorage = {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => storage.set(k, v),
    removeItem: (k: string) => storage.delete(k),
    clear: () => storage.clear(),
    get length() { return storage.size; },
    key: (_i: number) => null,
  };
  if (typeof globalThis.document === 'undefined') (globalThis as any).document = {};
  if (!(globalThis.document as any).querySelector) (globalThis.document as any).querySelector = () => null;
  if (!(globalThis.document as any).querySelectorAll) (globalThis.document as any).querySelectorAll = () => [];
  if (!(globalThis.document as any).dispatchEvent) (globalThis.document as any).dispatchEvent = () => true;
  if (typeof globalThis.requestAnimationFrame === 'undefined') {
    (globalThis.requestAnimationFrame = (cb: any) => { cb(); return 0; });
  }
});

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  applyChange: vi.fn(),
  applyNow: vi.fn(),
  fetchChanges: vi.fn(),
}));

import { makeThreadState } from '../actions/threads-test-helpers';
import type { ThreadEvent, ThreadState } from '../thread-events';
import {
  EMPTY_LANDING_LANE,
  applyingChangeIds,
  applyingChangeThreadIds,
  applyNowRequests,
  applyPhases,
  busyChangeIds,
  changes,
  focusedThreadId,
  landingLane,
  threadMap,
} from '../store';
import { _resetChangeApplyStateForTesting } from '../changeApplyState';
import { flushThreadMap, handleThreadEvent } from '../actions/thread-sync';
import { applySingleChange, changesStateSlice } from '../actions/chat-changes';
import { endClaudeCodeAndApply } from '../actions/codingAgentChanges';
import { resolveChangeMenuActions } from '../actions/threadActions';
import { getWaitingState } from '../../components/chat/WaitingBanner';
import { applyChange, applyNow, fetchChanges, ApiError } from '../../api/client';
import type { Change } from '../../api/client/changes';

type Mock = ReturnType<typeof vi.fn>;

function deferred<T>(): { promise: Promise<T>; resolve: (v: T) => void } {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => { resolve = r; });
  return { promise, resolve };
}

function makeChange(id: string, threadId: string): Change {
  return {
    id,
    thread_id: threadId,
    thread_title: 'Fix main',
    description: 'Fix guard count',
    branch_name: 'lucidos-fix',
    repo_root: '/repo',
    files: ['scripts/lib/confinement_tests_test.sh'],
    file_count: 1,
    requires_restart: false,
    status: 'pending',
    hardened: true,
    apply_ready: true,
    created_at: '2026-01-01T00:00:00Z',
    resolved_at: null,
    commits: [],
  } as unknown as Change;
}

function seed(threadId = 't1', changeId = 'c1'): void {
  const map = new Map<string, ThreadState>();
  map.set(threadId, makeThreadState(threadId, {
    meta: {
      id: threadId,
      title: 'Fix main',
      channel: 'claude_code',
      saved: false,
      createdAt: '',
      updatedAt: '2026-01-01T00:00:01Z',
      status: 'idle',
      codingAgentChangeState: { kind: 'proposed', requires_restart: false },
      codingAgentIsExternalRepo: false,
      lastRevivedAt: '',
      messageCount: 1,
      section: 'inbox',
      activeChildrenCount: 0,
      summaryVersion: 3,
      applyInFlight: false,
    },
  }));
  threadMap.value = map;
  focusedThreadId.value = threadId;
  changes.value = { status: 'loaded', data: [makeChange(changeId, threadId)] };
}

function emitThreadEvent(threadId: string, seq: number, event: ThreadEvent): void {
  handleThreadEvent({
    thread_id: threadId,
    seq,
    created: '2026-01-01T00:00:02Z',
    event,
  });
  flushThreadMap();
}

beforeEach(() => {
  applyNowRequests.value = new Map();
  applyingChangeIds.value = new Set();
  applyPhases.value = new Map();
  _resetChangeApplyStateForTesting();
  landingLane.value = EMPTY_LANDING_LANE;
  seed();
  vi.resetAllMocks();
});

describe('Thread Apply button reflects in-flight single-change apply status', () => {
  it('shows applying from ChangeApplyRequested through ChangeQueued to ChangeApplyAnswered', async () => {
    expect(getWaitingState()?.type).toBe('actions');

    emitThreadEvent('t1', 10, {
      type: 'ChangeApplyRequested',
      change_id: 'c1',
      branch_name: 'lucidos-fix',
      repo_root: '/repo',
      attempt: 1,
    } as unknown as ThreadEvent);

    expect(getWaitingState()?.type).toBe('applying');
    expect(applyingChangeThreadIds.value.has('t1')).toBe(true);
    expect(busyChangeIds.value.has('c1')).toBe(true);
    expect(resolveChangeMenuActions('t1')).toEqual([]);

    await endClaudeCodeAndApply('t1');
    expect(applyNow).not.toHaveBeenCalled();

    emitThreadEvent('t1', 11, {
      type: 'ChangeQueued',
      change_id: 'c1',
      snapshot_sha: 'abc123',
    } as unknown as ThreadEvent);
    expect(getWaitingState()?.type).toBe('landing');

    emitThreadEvent('t1', 12, {
      type: 'ChangeApplyAnswered',
      change_id: 'c1',
      status: 'queued',
      request_sequence: 10,
    } as unknown as ThreadEvent);
    expect(getWaitingState()?.type).toBe('landing');
  });

  it('clears applying when ChangeApplyAnswered ends without queueing or hardening', () => {
    emitThreadEvent('t1', 10, {
      type: 'ChangeApplyRequested',
      change_id: 'c1',
      branch_name: 'lucidos-fix',
      repo_root: '/repo',
      attempt: 1,
    } as unknown as ThreadEvent);
    expect(getWaitingState()?.type).toBe('applying');

    emitThreadEvent('t1', 11, {
      type: 'ChangeApplyAnswered',
      change_id: 'c1',
      status: 'error',
      request_sequence: 10,
    } as unknown as ThreadEvent);
    expect(getWaitingState()?.type).toBe('actions');
    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
  });

  it('shows applying immediately while applySingleChange POST is in flight', async () => {
    const req = deferred<{ status: string; message: string }>();
    (applyChange as Mock).mockReturnValueOnce(req.promise);

    const pending = applySingleChange('c1');
    expect(getWaitingState()?.type).toBe('applying');
    expect(busyChangeIds.value.has('c1')).toBe(true);

    req.resolve({ status: 'applied', message: 'Applied' });
    await pending;
    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
  });

  it('rehydrates applying status on reload from GET /api/v1/changes applying_change_ids', () => {
    changesStateSlice.apply({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: ['c1'],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, undefined);

    expect(getWaitingState()?.type).toBe('applying');
    expect(applyingChangeThreadIds.value.has('t1')).toBe(true);
    expect(busyChangeIds.value.has('c1')).toBe(true);
  });

  it('reconciles from server when applyNow races into a 409 apply_in_progress', async () => {
    const msg = 'An apply is already in progress for this thread. It finishes on its own';
    (applyNow as Mock).mockRejectedValueOnce(
      new ApiError(409, msg, { error: msg, reason: 'apply_in_progress' }),
    );
    (fetchChanges as Mock).mockResolvedValueOnce({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: false,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: ['c1'],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    });

    await endClaudeCodeAndApply('t1');
    await vi.waitFor(() => {
      expect(getWaitingState()?.type).toBe('applying');
    });
  });

  it('prunes canceled Apply All members from applyingChangeIds on reconnect', () => {
    applyingChangeIds.value = new Set(['c1']);
    expect(getWaitingState()?.type).toBe('applying');

    changesStateSlice.apply({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: [],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, undefined);

    expect(applyingChangeIds.value.has('c1')).toBe(false);
    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
    expect(getWaitingState()?.type).toBe('actions');
  });

  it('prunes landed changes on reconnect against an older engine omitting applying_change_ids', () => {
    emitThreadEvent('t1', 10, {
      type: 'ChangeApplyRequested',
      change_id: 'c1',
      branch_name: 'lucidos-fix',
      repo_root: '/repo',
      attempt: 1,
    } as unknown as ThreadEvent);
    expect(applyingChangeThreadIds.value.has('t1')).toBe(true);

    changesStateSlice.apply({
      pending: [],
      applied: [],
      set_aside: [],
      total_pending: 0,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, undefined);

    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
  });

  it('does not let a stale changes read overwrite a newer ChangeApplyRequested or ChangeApplyAnswered', () => {
    const revBeforeRequest = changesStateSlice.begin();
    emitThreadEvent('t1', 10, {
      type: 'ChangeApplyRequested',
      change_id: 'c1',
      branch_name: 'lucidos-fix',
      repo_root: '/repo',
      attempt: 1,
    } as unknown as ThreadEvent);
    changesStateSlice.apply({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: [],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, revBeforeRequest);
    expect(applyingChangeThreadIds.value.has('t1')).toBe(true);

    const revBeforeAnswer = changesStateSlice.begin();
    emitThreadEvent('t1', 11, {
      type: 'ChangeApplyAnswered',
      change_id: 'c1',
      status: 'error',
      request_sequence: 10,
    } as unknown as ThreadEvent);
    changesStateSlice.apply({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: ['c1'],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, revBeforeAnswer);
    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
  });

  it('clears both applyPhases and applyingChangeIds when reconnect settles a stale conflict phase', () => {
    applyPhases.value = new Map([['t1', { phase: 'resolving-conflict', eventId: 'mcd-1', startedAt: null }]]);
    applyingChangeIds.value = new Set(['c1']);
    expect(getWaitingState()?.type).toBe('applying');

    changesStateSlice.apply({
      pending: [makeChange('c1', 't1')],
      applied: [],
      set_aside: [],
      total_pending: 1,
      restart_required: false,
      restart_groups: [],
      client_update_available: false,
      history_included: true,
      has_more_applied: false,
      apply_all_in_progress: false,
      apply_all_batch: null,
      applying_change_ids: [],
      landing_lane: EMPTY_LANDING_LANE,
      standing_apply_thread_ids: [],
    } as any, undefined);

    expect(applyPhases.value.has('t1')).toBe(false);
    expect(applyingChangeIds.value.has('c1')).toBe(false);
    expect(applyingChangeThreadIds.value.has('t1')).toBe(false);
    expect(getWaitingState()?.type).toBe('actions');
  });
});
