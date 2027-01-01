import { describe, it, expect, beforeEach } from 'vitest';
import type { Change, LandingLane } from '../../api/client';
import { EMPTY_LANDING_LANE, threadMap } from '../store';
import { makeOptimisticThreadState } from '../thread-events';
import { landingLaneView, type LaneViewInput } from './landingLaneRow';

function change(id: string, threadId: string, overrides: Partial<Change> = {}): Change {
  return {
    id,
    request_id: 'req-1',
    thread_id: threadId,
    thread_title: null,
    branch_name: 'claude-code/test',
    repo_root: '/tmp/repo',
    description: 'feat: a change',
    file_count: 1,
    files: ['a.ts'],
    requires_restart: false,
    hardened: true,
    needs_hardening: false,
    apply_ready: true,
    status: 'pending',
    created_at: '2026-05-04T00:00:00Z',
    resolved_at: null,
    pre_merge_sha: null,
    post_merge_sha: null,
    commits: [],
    summary: null,
    incomplete: false,
    ...overrides,
  };
}

const thread = (id: string, title: string) =>
  [id, makeOptimisticThreadState({ id, title, channel: 'chat', initiator: 'user', eventsLoaded: true })] as const;

const LANE: LandingLane = {
  open_batch: { batch_id: 'b-1', lane_thread_id: 'lane-t', members: ['c-1', 'c-2'], step: 'resolving' },
  waiting: ['c-3'],
  gathering: false,
};
const PENDING = [change('c-1', 't-1'), change('c-2', 't-2'), change('c-3', 't-3', { thread_title: 'Fix the parser' })];
const IDLE: LaneViewInput = {
  lane: EMPTY_LANDING_LANE,
  laneCanceling: null,
  pending: PENDING,
};

beforeEach(() => {
  threadMap.value = new Map([thread('t-1', 'Card gate fix'), thread('t-2', 'Collapse Menu')]);
});

describe('landingLaneView', () => {
  it('names the open batch, its step on the lane thread, its members and what waits', () => {
    expect(landingLaneView({ ...IDLE, lane: LANE })).toEqual({
      batch: {
        batchId: 'b-1',
        step: 'resolving',
        laneThread: { threadId: 'lane-t', title: 'Lane thread' },
        members: [
          { changeId: 'c-1', threadId: 't-1', title: 'Card gate fix' },
          { changeId: 'c-2', threadId: 't-2', title: 'Collapse Menu' },
        ],
      },
      waiting: [{ changeId: 'c-3', threadId: 't-3', title: 'Fix the parser' }],
      gathering: false,
      canceling: false,
    });
  });

  it("carries the landing step and the lane thread's own title", () => {
    threadMap.value = new Map([...threadMap.value, thread('lane-t', 'Landing 2 changes')]);
    const lane: LandingLane = { ...LANE, open_batch: { ...LANE.open_batch!, step: 'landing' } };
    expect(landingLaneView({ ...IDLE, lane })).toMatchObject({
      batch: { step: 'landing', laneThread: { title: 'Landing 2 changes' } },
    });
  });

  it('has no batch with only waiting changes', () => {
    expect(landingLaneView({ ...IDLE, lane: { open_batch: null, waiting: ['c-3'], gathering: false } }))
      .toMatchObject({ batch: null, canceling: false });
  });

  it('carries that what waits, waits for an Apply All press', () => {
    const lane: LandingLane = { open_batch: null, waiting: ['c-3'], gathering: true };
    expect(landingLaneView({ ...IDLE, lane })).toMatchObject({ batch: null, gathering: true });
  });

  it('carries why origin holds the lane, and nothing while it does not', () => {
    const lane: LandingLane = { open_batch: null, waiting: ['c-3'], gathering: false, waiting_for_origin: 'could not push to origin: denied' };
    expect(landingLaneView({ ...IDLE, lane }).waitingForOrigin).toBe('could not push to origin: denied');
    expect(landingLaneView({ ...IDLE, lane: LANE })).not.toHaveProperty('waitingForOrigin');
  });

  it('carries why the open batch waits for the model, and nothing while it does not', () => {
    const lane: LandingLane = { ...LANE, waiting_for_model: 'API Error: Connection error.' };
    expect(landingLaneView({ ...IDLE, lane }).waitingForModel).toBe('API Error: Connection error.');
    expect(landingLaneView({ ...IDLE, lane: LANE })).not.toHaveProperty('waitingForModel');
  });

  it('carries a pressed Cancel for this batch only', () => {
    const canceling = (laneCanceling: string) => landingLaneView({ ...IDLE, lane: LANE, laneCanceling }).canceling;
    expect(canceling('b-1')).toBe(true);
    expect(canceling('b-other')).toBe(false);
  });
});
