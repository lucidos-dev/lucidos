import { threadQueue, showToast, showConfirm } from '../store';
import { failedIfFresh, setLoadingIfFresh } from '../types';
import { loadSlice, type SliceOf } from '../bootstrapSliceLoads';
import type { CapacityPolicy } from '../types';
import {
  getThreadQueue,
  runThreadQueueEntryNow,
  dropThreadQueueEntry,
  putCapacityPolicy,
} from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';

export const threadQueueSlice: SliceOf<'thread_queue'> = {
  begin: () => setLoadingIfFresh(threadQueue),
  apply: (data) => { threadQueue.value = { status: 'loaded', data }; },
  fail: (error) => { threadQueue.value = failedIfFresh(threadQueue.value, error); },
};

export function loadThreadQueue(): Promise<void> {
  return loadSlice('thread_queue', threadQueueSlice, () => getThreadQueue());
}

export async function threadQueueHolds(threadId: string): Promise<boolean> {
  const data = await getThreadQueue();
  threadQueue.value = { status: 'loaded', data };
  return data.entries.some(entry => entry.thread_id === threadId);
}

export async function runQueueEntryNow(entryId: string): Promise<void> {
  try {
    await runThreadQueueEntryNow(entryId);
    await loadThreadQueue();
  } catch (error) {
    showToast('Failed to run queue entry: ' + errorDetail(error), 'error');
  }
}

export async function dropQueueEntry(entryId: string, summary: string): Promise<void> {
  if (!(await showConfirm(`Drop queued spawn "${summary}"? It will not run.`, 'Drop', { variant: 'danger' }))) return;
  try {
    await dropThreadQueueEntry(entryId);
    await loadThreadQueue();
  } catch (error) {
    showToast('Failed to drop queue entry: ' + errorDetail(error), 'error');
  }
}

export async function saveCapacityPolicy(policy: CapacityPolicy): Promise<void> {
  try {
    await putCapacityPolicy(policy);
    await loadThreadQueue();
    showToast('Capacity policy saved', 'info');
  } catch (error) {
    showToast('Failed to save capacity policy: ' + errorDetail(error), 'error');
  }
}
