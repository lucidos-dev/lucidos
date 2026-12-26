import { batch } from '@preact/signals';
import { fetchThreadById, type ThreadSummary } from '../api/threads';
import { runWithConcurrency } from '../utils/concurrentPool';
import { upsertThread } from './actions/thread-loading';
import { dropDeletedThreads } from './actions/threads-drop';
import { applyDraftBatch, type ComposeDraft } from './composeDrafts';
import { engineRestarting, showToast, threadMap, THREAD_EVENTS_FETCH_CONCURRENCY } from './store';
import { toFailed, type Loadable } from './types';

async function readThread(id: string): Promise<Loadable<ThreadSummary | null>> {
  try {
    return { status: 'loaded', data: await fetchThreadById(id) };
  } catch (err) {
    return toFailed(err);
  }
}

export async function refreshMissingUnarchivedThreads(rows: ReadonlyMap<string, number>): Promise<void> {
  const refreshed: ThreadSummary[] = [];
  const missing: string[] = [];
  let failure: string | undefined;
  await runWithConcurrency([...rows.keys()], THREAD_EVENTS_FETCH_CONCURRENCY, async id => {
    const result = await readThread(id);
    if (result.status === 'failed') failure ??= result.error;
    if (result.status === 'loaded') {
      if (result.data) refreshed.push(result.data);
      else missing.push(id);
    }
  });
  if (engineRestarting.peek()) return;
  const map = threadMap.peek();
  const gone = missing.filter(id => map.get(id)?.meta.summaryVersion === rows.get(id));
  const drafts = new Map<string, ComposeDraft | null>();
  batch(() => {
    for (const info of refreshed) if (map.has(info.thread_id)) upsertThread(map, info, info.saved === true, drafts);
    applyDraftBatch(drafts);
    if (gone.length) dropDeletedThreads(gone);
    else if (refreshed.length) threadMap.value = new Map(map);
  });
  if (failure) showToast(`Could not refresh threads missing from the list: ${failure}`, 'error');
}
