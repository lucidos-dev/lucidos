import { workspaceState } from '../workspaceState';
import { ApiError, createBackup, getLastSuccessfulBackup } from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';
import { backupProgress, lastSuccessfulBackup, showToast } from '../store';
import { setLoadingIfFresh, failedIfFresh } from '../types';
import { loadSlice, type SliceOf } from '../bootstrapSliceLoads';

export async function startBackup(provider: string): Promise<void> {
  backupProgress.value = { phase: 'starting', progress: 0, total: 0 };
  try {
    await createBackup(provider);
  } catch (err) {
    backupProgress.value = null;
    if (err instanceof ApiError && err.httpCode === 409) {
      showToast(err.reason, 'warning');
    } else {
      showToast(`Backup failed: ${errorDetail(err)}`, 'error');
    }
  }
}

const lastSuccessfulReadSeq = workspaceState(() => 0);

export const lastSuccessfulBackupSlice: SliceOf<'last_successful_backup', number> = {
  begin: () => {
    const seq = ++lastSuccessfulReadSeq.current;
    setLoadingIfFresh(lastSuccessfulBackup);
    return seq;
  },
  apply: (data, seq) => {
    if (seq === lastSuccessfulReadSeq.current) lastSuccessfulBackup.value = { status: 'loaded', data };
  },
  fail: (err, seq) => {
    if (seq === lastSuccessfulReadSeq.current) lastSuccessfulBackup.value = failedIfFresh(lastSuccessfulBackup.value, err);
  },
};

export function loadLastSuccessfulBackup(): Promise<void> {
  return loadSlice('last_successful_backup', lastSuccessfulBackupSlice, () => getLastSuccessfulBackup());
}

export function clearOverdueBackupVerdict(): void {
  const current = lastSuccessfulBackup?.value;
  if (!current || current.status !== 'loaded') return;
  if (!current.data.overdue && current.data.overdue_at === null) return;
  lastSuccessfulBackup.value = {
    status: 'loaded',
    data: { ...current.data, overdue: false, overdue_at: null },
  };
}
