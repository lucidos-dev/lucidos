import { describe, expect, it } from 'vitest';
import { makeThread } from './thread-flows-helpers';
import { listsInOngoing, threadAwaitsOwnerAnswer, threadInReview, threadIsBlocked } from '../store';
import { blockedThreads, categorizeThreads, holdRootCount, threadIsInFlight } from '../../components/drawer/family-graph';
import type { ThreadState } from '../thread-events';

function liveThread(status: ThreadState['meta']['status'] = 'idle'): ThreadState {
  const { map, id } = makeThread('held', status);
  const thread = map.get(id)!;
  thread.meta.section = 'inbox';
  return thread;
}

function hold(thread: ThreadState): void {
  thread.meta.hold = { reason: 'Waiting on the vendor', root_thread_id: thread.meta.id, placed_at: '2026-04-12T00:00:00Z' };
}

describe('a thread on hold and the Ongoing tiles', () => {
  it('lists a live thread until it is held', () => {
    const thread = liveThread();
    expect(listsInOngoing(thread)).toBe(true);
    hold(thread);
    expect(listsInOngoing(thread)).toBe(false);
  });

  it('keeps a saved thread off the tiles while it is held', () => {
    const thread = liveThread();
    thread.meta.saved = true;
    hold(thread);
    expect(listsInOngoing(thread)).toBe(false);
  });

  it('takes a failed thread out of Blocked', () => {
    const thread = liveThread('failed');
    expect(threadIsBlocked(thread)).toBe(true);
    hold(thread);
    expect(threadIsBlocked(thread)).toBe(false);
  });

  it('takes a thread parked on a question out of Blocked', () => {
    const thread = liveThread('waiting_for_user_answer');
    expect(threadAwaitsOwnerAnswer(thread)).toBe(true);
    expect(threadIsBlocked(thread)).toBe(true);
    hold(thread);
    expect(threadAwaitsOwnerAnswer(thread)).toBe(false);
    expect(threadIsBlocked(thread)).toBe(false);
  });

  it('takes a read request out of Review', () => {
    const thread = liveThread();
    thread.meta.readRequested = true;
    expect(threadInReview(thread)).toBe(true);
    hold(thread);
    expect(threadInReview(thread)).toBe(false);
  });

  it('takes a running thread out of In flight', () => {
    const thread = liveThread('running');
    expect(threadIsInFlight(thread)).toBe(true);
    hold(thread);
    expect(threadIsInFlight(thread)).toBe(false);
  });

  it('keeps an orphaned held thread with an open question in On hold only and counts it there, returning to Blocked on resume', () => {
    const thread = liveThread('waiting_for_user_answer');
    thread.meta.hold = {
      reason: 'Parent was held and archived',
      root_thread_id: 'archived-unheld-orchestrator',
      placed_at: '2026-04-12T00:00:00Z',
    };
    const byId = new Map([[thread.meta.id, thread]]);

    expect(blockedThreads(byId)).toEqual([]);
    const sections = categorizeThreads([thread]);
    expect(sections.onHold.map(t => t.meta.id)).toEqual([thread.meta.id]);
    expect(sections.current).toEqual([]);
    expect(holdRootCount(sections.onHold)).toBe(1);

    thread.meta.hold = null;
    expect(blockedThreads(byId).map(t => t.meta.id)).toEqual([thread.meta.id]);
    const resumedSections = categorizeThreads([thread]);
    expect(resumedSections.onHold).toEqual([]);
    expect(resumedSections.current.map(t => t.meta.id)).toEqual([thread.meta.id]);
  });

  it('counts a held family once even when its hold root is archived and unloaded or loaded unheld', () => {
    const { map: rootMap, id: rootId } = makeThread('root', 'idle');
    const root = rootMap.get(rootId)!;
    root.meta.section = 'archived';

    const { map: childMap, id: childId } = makeThread('child', 'waiting_for_user_answer');
    const child = childMap.get(childId)!;
    child.meta.section = 'inbox';
    child.meta.parentThreadId = rootId;
    child.meta.hold = { reason: 'Paused', root_thread_id: rootId, placed_at: '2026-04-12T00:00:00Z' };

    const { map: grandMap, id: grandId } = makeThread('grand', 'waiting_for_user_answer');
    const grand = grandMap.get(grandId)!;
    grand.meta.section = 'inbox';
    grand.meta.parentThreadId = childId;
    grand.meta.hold = { reason: 'Paused', root_thread_id: rootId, placed_at: '2026-04-12T00:00:00Z' };

    const unloadedRootSections = categorizeThreads([child, grand]);
    expect(holdRootCount(unloadedRootSections.onHold)).toBe(1);

    const loadedArchivedRootSections = categorizeThreads([root, child, grand]);
    expect(loadedArchivedRootSections.archive.map(t => t.meta.id)).toEqual([rootId]);
    expect(loadedArchivedRootSections.onHold.map(t => t.meta.id).sort()).toEqual([childId, grandId].sort());
    expect(holdRootCount(loadedArchivedRootSections.onHold)).toBe(1);

    root.meta.section = 'inbox';
    const loadedInboxRootSections = categorizeThreads([root, child, grand]);
    expect(loadedInboxRootSections.current.map(t => t.meta.id)).toEqual([rootId]);
    expect(loadedInboxRootSections.onHold.map(t => t.meta.id).sort()).toEqual([childId, grandId].sort());
    expect(holdRootCount(loadedInboxRootSections.onHold)).toBe(1);
  });
});
