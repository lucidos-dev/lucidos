import { workspaceState } from '../workspaceState';
import { applyAllChanges as apiApplyAll, discardAllChanges as apiDiscardAll, isTransportError, type Change } from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';
import { applyAllBatch, applyAllInProgress, showConfirm, showToast } from '../store';
import { armStandingApply, disarmStandingApply, isPageHidden, reconcileChangesAfterTransportDrop, refreshChangesState } from './chat-changes';

export async function applyAllChanges(): Promise<void> {
  if (applyAllInProgress.value) return;
  applyAllInProgress.value = true;
  try {
    await apiApplyAll();
  } catch (e) {
    if (isTransportError(e)) {
      if (applyAllBatch.value) {
        void refreshChangesState();
        return;
      }
      if (await reconcileChangesAfterTransportDrop()) {
        if (!applyAllBatch.value && isPageHidden()) applyAllInProgress.value = false;
        return;
      }
    }
    applyAllInProgress.value = false;
    showToast(errorDetail(e) || 'Failed to apply changes', 'error');
  }
}

const DISCARD_ALL_CONFIRM =
  'Discard every change whose thread has finished? Threads still working keep theirs. This cannot be undone.';

export async function discardAllChanges(): Promise<void> {
  if (!(await showConfirm(DISCARD_ALL_CONFIRM, 'Discard', { variant: 'danger' }))) return;
  try {
    const result = await apiDiscardAll();
    if (result.failed > 0) {
      showToast(`${result.failed} change(s) failed to discard: ${result.errors.join('; ')}`, 'error');
    }
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to discard changes', 'error');
  }
}

const sectionArmRequest = workspaceState<Promise<unknown> | null>(() => null);

export async function armStandingApplies(pending: Change[]): Promise<void> {
  const request = Promise.all(
    pending.flatMap((c) => (c.thread_id ? [armStandingApply(c.thread_id, c.id)] : [])),
  );
  sectionArmRequest.current = request;
  try {
    await request;
  } finally {
    if (sectionArmRequest.current === request) sectionArmRequest.current = null;
  }
}

export async function disarmStandingApplies(threadIds: string[]): Promise<void> {
  await sectionArmRequest.current?.catch(() => undefined);
  await Promise.all(threadIds.map((id) => disarmStandingApply(id)));
}
