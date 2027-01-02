import { runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { memoryRebuildProgress, showToast } from '../store';

const FINAL_FRAME_CLEAR_MS = 2000;

const clearTimer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);

function cancelClear(): void {
  if (clearTimer.current !== null) clearTimeout(clearTimer.current);
  clearTimer.current = null;
}

export function beginMemoryRebuild(): () => void {
  cancelClear();
  const starting = { processed: 0, total: 0, percent: 0 };
  memoryRebuildProgress.value = starting;
  return () => {
    if (memoryRebuildProgress.value === starting) memoryRebuildProgress.value = null;
  };
}

export function handleMemoryRebuildProgress(data: Record<string, unknown>): void {
  const processed = (data.processed as number) ?? 0;
  const total = (data.total as number) ?? 0;
  const percent = (data.percent as number) ?? 0;
  cancelClear();
  memoryRebuildProgress.value = { processed, total, percent };
  if (processed >= total && total > 0) {
    clearTimer.current = runTimeout(() => { memoryRebuildProgress.value = null; }, FINAL_FRAME_CLEAR_MS);
  }
}

function itemsWere(count: number): string {
  return count === 1 ? '1 item was' : `${count} items were`;
}

export function handleMemoryRebuildEnded(data: Record<string, unknown>): void {
  cancelClear();
  memoryRebuildProgress.value = null;
  if (data.outcome === 'canceled') {
    showToast('Memory rebuild canceled');
    return;
  }
  if (data.outcome === 'failed') {
    showToast(`Memory rebuild failed. ${String(data.reason ?? '')}`.trim(), 'error');
    return;
  }
  const notStored = (data.not_stored as number) ?? 0;
  const partlyStored = (data.partly_stored as number) ?? 0;
  if (notStored === 0 && partlyStored === 0) {
    showToast('Memory rebuild finished', 'success');
    return;
  }
  const parts = ['Memory rebuild finished with gaps.'];
  if (notStored > 0) parts.push(`${itemsWere(notStored)} not stored: run Rebuild memory again.`);
  if (partlyStored > 0) {
    parts.push(`${itemsWere(partlyStored)} stored as raw text or only in part: run a Full rebuild to read them again.`);
  }
  showToast(parts.join(' '), 'warning');
}
