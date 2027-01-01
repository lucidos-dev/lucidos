import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api/threads', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../api/threads')>(),
  fetchArchivedCount: vi.fn(),
  fetchFilterFacets: vi.fn(),
  fetchThreads: vi.fn(),
}));
vi.mock('../../utils/liveness', () => ({ postClientLog: vi.fn() }));

import { fetchArchivedCount, fetchThreads, type ThreadSummary, type ThreadsResponse } from '../../api/threads';
import { loadAllThreads } from '../actions/thread-loading';
import { makeThreadAggregate } from '../actions/threads-test-helpers';
import { applyAggregateToMeta } from '../thread-events/thread-meta';
import { threadMap } from '../store';

const AT = '2026-05-17T00:00:00Z';
const EMPTY_LIST: ThreadsResponse = { saved: [], archive: [], active: [], active_threads: [], composing: [], family_threads: [] };

function asked(summaryVersion: number, generation: number): ThreadSummary {
  return {
    thread_id: 't-1', created_at: AT, title: 'Report', channel: 'chat', initiator: 'user', last_activity: AT,
    message_count: 1, has_response: true, section: 'archived', active_children_count: 0, total_children_count: 0,
    blocking_descendant_count: 0, attention_descendant_count: 0, archivable_sub_thread_count: 0,
    live_event_wait_count: 0, status: 'idle', summary_version: summaryVersion, coding_agent_change_state: { kind: 'none' },
    coding_agent_is_external_repo: false, last_revived_at: null, parent_thread_id: null, state: 'active',
    compose_text: '', compose_images: [], read_requested: true, read_request_generation: generation,
  };
}

async function listed(row: ThreadSummary): Promise<void> {
  vi.mocked(fetchThreads).mockResolvedValueOnce({ ...EMPTY_LIST, archive: [row] });
  await loadAllThreads({ skipFilterFacets: true });
}

const heldGeneration = () => threadMap.value.get('t-1')?.meta.readRequestGeneration;

describe('the read request generation', () => {
  beforeEach(() => {
    threadMap.value = new Map();
    vi.mocked(fetchArchivedCount).mockResolvedValue(0);
  });

  it('arrives with a new list row', async () => {
    await listed(asked(4, 1));
    expect(heldGeneration()).toBe(1);
  });

  it('follows a refreshed list row with no aggregate in between', async () => {
    await listed(asked(4, 1));
    await listed(asked(7, 2));
    expect(heldGeneration()).toBe(2);
  });

  it('follows an aggregate', async () => {
    await listed(asked(4, 1));
    const meta = threadMap.value.get('t-1')!.meta;
    applyAggregateToMeta(meta, makeThreadAggregate('t-1', { summaryVersion: 5, readRequested: true, readRequestGeneration: 3 }));
    expect(meta.readRequestGeneration).toBe(3);
  });
});
