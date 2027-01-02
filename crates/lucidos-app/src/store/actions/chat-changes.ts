import { whileRun } from '../workspaceRun';
import { workspaceMap, workspaceOwned, workspaceState } from '../workspaceState';
import { activeMenuItem, applyPhases, focusedThreadId, threadMap, showToast, showConfirm, removeToast, changes, appliedChanges, setAsideChanges, lazyChanges, findChangeById, changesHasMore, restartRequired, restartGroups, applyingChangeIds, applyAllInProgress, applyAllBatch, applyAllCanceling, applyEstimates, standingApplyThreadIds, armingStandingApplyThreadIds, engineRestarting, engineRestartNewVersion, engineVersion, latestEngineVersion, engineNewVersionReady, enginePendingCommits, NEW_VERSION_TOAST_KEY, FRONTEND_UPDATE_DEFERRED_TOAST_KEY } from '../store';
import { changeToastMessage } from './changeToast';
import { engineVersionStatusVersion } from '../engineVersionStatus';
import { restartConfirmCopy } from '../restartConfirmCopy';
import { failedIfFresh, loadedOr, toFailed } from '../types';
import { loadSlice, sharedSliceLoader, sliceStreamRevision, type SliceOf } from '../bootstrapSliceLoads';
import type { Loadable } from '../types';
import { clearRestartInFlight, markRestartInFlight, RESTART_FAILURE_TOAST_KEY, syncRestartState } from './restartState';
export { addRestartGroup, clearRestartInFlight, RESTART_FAILURE_TOAST_KEY, RESTART_GROUPS_LS_KEY, RESTART_IN_FLIGHT_LS_KEY, RESTART_LS_KEY, restoreRestartState, syncRestartState } from './restartState';
import { applyChange as apiApply, discardChange as apiDiscard, setAsideChange as apiSetAside, bringBackChange as apiBringBack, cancelApplyAllChanges as apiCancelApplyAll, revertChange as apiRevert, fetchChanges as apiFetchChanges, getChangeById as apiGetChangeById, armStandingApply as apiArmStandingApply, disarmStandingApply as apiDisarmStandingApply, restartEngine, ApiError, isTransportError } from '../../api/client';
import { isTauri } from '../../utils/platform';
import { restartRestartsGateway } from '../enginePackaging';
import { disarmAllRestoreGuards } from '../restoreGuard';
import { invoke } from '../../utils/tauri';
import { isNewerBuildId } from '../../utils/version';
import { errorDetail, isAbortError } from '../../utils/errorDetail';
import { reconcileApplyProgress, settledApplyPhases } from './applyProgress';
import { setLandingLaneFromServer } from './landingLane';
import {
  clearSingleApplyInFlight,
  markSingleApplyInFlight,
  setServerApplyingChangeIds,
} from '../changeApplyState';
import type { Change } from '../../api/client';

export const APPLY_NEW_VERSION_TOOLTIP =
  'Applies now (non-disruptive). A new engine version builds in the background; you’ll be prompted to switch to it when ready.';

export async function initiateEngineRestart(): Promise<void> {
  removeToast(NEW_VERSION_TOAST_KEY);
  removeToast(FRONTEND_UPDATE_DEFERRED_TOAST_KEY);
  const newVersion = engineNewVersionReady();
  engineRestartNewVersion.value = newVersion;
  engineRestarting.value = true;
  markRestartInFlight(newVersion);
  try {
    if (restartRestartsGateway()) {
      await invoke('restart_service');
      return;
    }
    await restartEngine();
  } catch (e) {
    if (e instanceof ApiError) {
      if (e.bootSplash || e.restartTransient) return;
      engineRestarting.value = false;
      clearRestartInFlight();
      showToast(`Restart failed: ${e.reason}`, 'error', { key: RESTART_FAILURE_TOAST_KEY });
      engineVersionStatusVersion.value++;
      return;
    }
    if (typeof e === 'string') {
      engineRestarting.value = false;
      clearRestartInFlight();
      showToast(`Restart failed: ${e}`, 'error', { key: RESTART_FAILURE_TOAST_KEY });
      engineVersionStatusVersion.value++;
      return;
    }
  }
}

export async function confirmAndRestartEngine(): Promise<void> {
  const extraAction = isTauri()
    ? {
        label: 'Restart App',
        onClick: () => {
          disarmAllRestoreGuards();
          invoke('restart_app').catch((e: unknown) => {
            showToast(`Failed to restart app: ${e}`, 'error');
          });
        },
      }
    : undefined;
  const copy = restartConfirmCopy(
    engineNewVersionReady(),
    enginePendingCommits.value,
    restartGroups.value,
  );
  const confirmed = await showConfirm(copy.message, copy.okLabel, {
    title: copy.title,
    cancelLabel: copy.cancelLabel,
    extraAction,
    variant: 'default',
    details: copy.details,
  });
  if (confirmed) {
    await initiateEngineRestart();
  }
}

function isEngineOutdated(): boolean {
  const ev = engineVersion.value;
  const lev = latestEngineVersion.value;
  return !!(ev && lev && isNewerBuildId(lev, ev));
}

export function isPageHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

function fetchChangesWithRetry(): ReturnType<typeof apiFetchChanges> {
  return apiFetchChanges({ limit: 15 }).catch((e) => {
    if ((e instanceof DOMException && e.name === 'TimeoutError') || isTransportError(e)) {
      return apiFetchChanges({ limit: 15 });
    }
    throw e;
  });
}

export function refreshChangesState(): Promise<void> {
  return historyLoader.load();
}

export function ensureChangesHistoryLoaded(): void {
  const status = appliedChanges.peek().status;
  if (status === 'not-loaded' || status === 'failed') void refreshChangesState();
}

function focusedThreadIsHeld(): boolean {
  const focused = focusedThreadId.peek();
  return !!(focused && threadMap.peek().get(focused)?.meta.hold);
}

const historyRefreshNeeded = workspaceState(() => false);
const historyRefreshQueued = workspaceState(() => false);
const pendingBeforeLean = workspaceMap<string, Change>();

function queueChangesHistoryRefresh(): void {
  historyRefreshNeeded.current = true;
  if (historyRefreshQueued.current) return;
  historyRefreshQueued.current = true;
  const refresh = () => {
    const olderRead = historyRefreshNeeded.current ? historyLoader.inFlight() : null;
    if (olderRead) {
      void olderRead.then(refresh, refresh);
      return;
    }
    historyRefreshQueued.current = false;
    if (!historyRefreshNeeded.current) return;
    historyRefreshNeeded.current = false;
    void refreshChangesState();
  };
  queueMicrotask(whileRun(refresh));
}

export async function reconcileChangesAfterTransportDrop(): Promise<boolean> {
  if (isPageHidden()) {
    void refreshChangesState();
    return true;
  }
  let reachedServer = false;
  await loadSlice('changes_state', narrowChangesStateSlice, async () => {
    const state = await fetchChangesWithRetry();
    reachedServer = true;
    return state;
  });
  return reachedServer || isPageHidden();
}

function reconcileApplyingChangeIds(
  pending: readonly Change[],
  batch: { change_ids: readonly string[]; resolved_change_ids: readonly string[] } | null | undefined,
  serverApplying: readonly string[] | undefined,
): void {
  const current = applyingChangeIds.peek();
  if (current.size === 0) return;
  const pendingById = new Map(pending.map((c) => [c.id, c]));
  const batchMembers = new Set<string>();
  if (batch) {
    const resolved = new Set(batch.resolved_change_ids);
    for (const id of batch.change_ids) {
      if (!resolved.has(id)) batchMembers.add(id);
    }
  }
  const serverSet = serverApplying ? new Set(serverApplying) : null;
  const phases = applyPhases.peek();
  const next = new Set<string>();
  for (const id of current) {
    const change = pendingById.get(id);
    if (!change) continue;
    const inPhase = !!change.thread_id && phases.has(change.thread_id);
    if (batchMembers.has(id) || serverSet?.has(id) || change.resolving_conflict || inPhase) {
      next.add(id);
    }
  }
  if (next.size !== current.size) applyingChangeIds.value = next;
}

export const changesStateSlice: SliceOf<'changes_state', number | undefined> = {
  begin: () => sliceStreamRevision('changes_state'),
  apply:
    (state, started) => {
      const applied = state.applied || [];
      const previousPending = loadedOr(changes.value, []);
      changes.value = { status: 'loaded', data: state.pending };
      const historyIncluded = state.history_included !== false;
      if (historyIncluded) {
        appliedChanges.value = { status: 'loaded', data: applied };
        setAsideChanges.value = { status: 'loaded', data: state.set_aside ?? [] };
      }
      if (historyIncluded || appliedChanges.peek().status !== 'loaded') {
        changesHasMore.value = state.has_more_applied;
      }
      restartRequired.value = state.restart_required || isEngineOutdated();
      restartGroups.value = (state.restart_groups ?? []).map(g => ({
        threadId: g.thread_id ?? '',
        threadTitle: g.thread_title ?? 'unknown',
        commits: g.commits,
      }));
      const batch = state.apply_all_batch;
      applyAllBatch.value = batch
        ? {
          changeIds: batch.change_ids,
          resolvedChangeIds: batch.resolved_change_ids,
          applyingChangeIds: batch.applying_change_ids ?? [],
          resolvingChangeIds: batch.resolving_change_ids ?? [],
        }
        : null;
      if (!state.apply_all_in_progress) applyAllCanceling.value = false;
      applyAllInProgress.value = state.apply_all_in_progress ?? false;
      const freshForStream = started === undefined || started === sliceStreamRevision('changes_state');
      if (freshForStream) {
        const pendingIds = new Set(state.pending.map((c) => c.id));
        setServerApplyingChangeIds(state.applying_change_ids, pendingIds);
      }
      setLandingLaneFromServer(state.landing_lane);
      standingApplyThreadIds.value = new Set(state.standing_apply_thread_ids ?? []);
      if (state.apply_estimates) applyEstimates.value = state.apply_estimates;
      if (historyIncluded) {
        historyRefreshNeeded.current = false;
        reconcileApplyProgress([...previousPending, ...pendingBeforeLean.values()], state.pending, applied);
        pendingBeforeLean.clear();
      } else {
        const phases = applyPhases.peek();
        for (const threadId of pendingBeforeLean.keys()) {
          if (!phases.has(threadId)) pendingBeforeLean.delete(threadId);
        }
        for (const change of previousPending) {
          if (change.thread_id && phases.has(change.thread_id)) pendingBeforeLean.set(change.thread_id, change);
        }
        if (appliedChanges.peek().status === 'loaded' || activeMenuItem.peek() === 'changes'
            || focusedThreadIsHeld() || settledApplyPhases(state.pending).length > 0) {
          queueChangesHistoryRefresh();
        }
        revalidateLazyChanges();
      }
      if (freshForStream) {
        reconcileApplyingChangeIds(state.pending, batch, state.applying_change_ids);
      }
      syncRestartState();
    },
  fail:
    (e) => {
      if (isAbortError(e)) return;
      if (isTransportError(e)) {
        if (activeMenuItem.peek() === 'changes' || focusedThreadIsHeld()) {
          appliedChanges.value = failedIfFresh(appliedChanges.value, e);
          setAsideChanges.value = failedIfFresh(setAsideChanges.value, e);
        }
        return;
      }
      changes.value = failedIfFresh(changes.value, e);
      appliedChanges.value = failedIfFresh(appliedChanges.value, e);
      setAsideChanges.value = failedIfFresh(setAsideChanges.value, e);
      showToast(`Failed to fetch changes: ${errorDetail(e)}`, 'error');
    },
};

const narrowChangesStateSlice: SliceOf<'changes_state', number> = {
  begin: () => sliceStreamRevision('changes_state'),
  apply: (state, revision) => {
    if (revision !== sliceStreamRevision('changes_state')) queueChangesHistoryRefresh();
    else changesStateSlice.apply(state, undefined);
  },
  fail: (error) => changesStateSlice.fail(error, undefined),
};

const historyLoader = workspaceOwned(sharedSliceLoader('changes_state', narrowChangesStateSlice, fetchChangesWithRetry));

export async function applySingleChange(id: string): Promise<void> {
  markSingleApplyInFlight(id);
  try {
    const result = await apiApply(id);
    if (result.status === 'applied' && result.version_build === 'deferred') {
      const count = result.deferred_coding_threads;
      showToast(count == null ? result.message : `Applied. New version waits for ${count} coding ${count === 1 ? 'thread' : 'threads'}.`, 'info');
    }
    if (result.status === 'applied' || result.status === 'noop') {
      const pending = changes.value;
      if (pending.status === 'loaded') {
        changes.value = { status: 'loaded', data: pending.data.filter((c) => c.id !== id) };
      }
    } else if (result.status === 'hardening') {
      applyingChangeIds.value = new Set([...applyingChangeIds.value, id]);
    }
  } catch (e) {
    if (isTransportError(e) && await reconcileChangesAfterTransportDrop()) {
      return;
    }
    showToast(errorDetail(e) || 'Failed to apply change', 'error');
  } finally {
    clearSingleApplyInFlight(id);
  }
}

const DISCARD_ONE_CONFIRM = 'Discard this change? This cannot be undone.';

export async function discardSingleChange(id: string): Promise<void> {
  if (!(await showConfirm(DISCARD_ONE_CONFIRM, 'Discard', { variant: 'danger' }))) return;
  try {
    await apiDiscard(id);
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to discard change', 'error');
  }
}

export async function setAsideSingleChange(id: string): Promise<void> {
  try {
    await apiSetAside(id);
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to set the change aside', 'error');
  }
}

export async function bringBackSingleChange(id: string): Promise<void> {
  try {
    await apiBringBack(id);
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to bring the change back', 'error');
  }
}

export async function cancelApplyAllBatch(): Promise<void> {
  applyAllCanceling.value = true;
  try {
    await apiCancelApplyAll();
  } catch (e) {
    applyAllCanceling.value = false;
    showToast(errorDetail(e) || 'Failed to cancel apply', 'error');
  }
}

export const STANDING_APPLY_CANCELED = 'Canceled.';

export function standingApplyTooltip(armed: boolean): string {
  return armed
    ? 'Armed. This waits through pauses and applies once the change is ready. Click to cancel.'
    : 'Apply automatically once the thread settles with a ready change.';
}

function setStandingApplyArmed(threadId: string, armed: boolean): void {
  if (standingApplyThreadIds.value.has(threadId) === armed) return;
  const next = new Set(standingApplyThreadIds.value);
  if (armed) next.add(threadId);
  else next.delete(threadId);
  standingApplyThreadIds.value = next;
}

export async function armStandingApply(threadId: string, changeId?: string): Promise<void> {
  if (armingStandingApplyThreadIds.value.has(threadId)) return;
  armingStandingApplyThreadIds.value = new Set([...armingStandingApplyThreadIds.value, threadId]);
  const wasArmed = standingApplyThreadIds.value.has(threadId);
  setStandingApplyArmed(threadId, true);
  try {
    await apiArmStandingApply(threadId, changeId);
  } catch (e) {
    setStandingApplyArmed(threadId, wasArmed);
    showToast(
      changeToastMessage('Failed to arm the standing apply', threadId, errorDetail(e)),
      'error',
    );
  } finally {
    const next = new Set(armingStandingApplyThreadIds.value);
    next.delete(threadId);
    armingStandingApplyThreadIds.value = next;
  }
}

export async function disarmStandingApply(threadId: string): Promise<void> {
  if (armingStandingApplyThreadIds.value.has(threadId)) return;
  armingStandingApplyThreadIds.value = new Set([...armingStandingApplyThreadIds.value, threadId]);
  const wasArmed = standingApplyThreadIds.value.has(threadId);
  setStandingApplyArmed(threadId, false);
  try {
    await apiDisarmStandingApply(threadId);
  } catch (e) {
    if (e instanceof ApiError && e.httpCode === 404) return;
    setStandingApplyArmed(threadId, wasArmed);
    showToast(
      changeToastMessage('Failed to cancel the standing apply', threadId, errorDetail(e)),
      'error',
    );
  } finally {
    const next = new Set(armingStandingApplyThreadIds.value);
    next.delete(threadId);
    armingStandingApplyThreadIds.value = next;
  }
}

export async function revertChange(id: string): Promise<void> {
  try {
    await apiRevert(id);
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to revert change', 'error');
  }
}

export function applyChangeSummarized(id: string, summary: string, description: string): void {
  const cached = lazyChanges.value.get(id);
  if (cached?.status !== 'loaded' || cached.data.description !== description) return;
  setLazyChange(id, { status: 'loaded', data: { ...cached.data, summary } });
}

function setLazyChange(id: string, value: Loadable<Change>): void {
  const next = new Map(lazyChanges.value);
  next.set(id, value);
  lazyChanges.value = next;
}

export async function ensureChangeLoaded(id: string): Promise<void> {
  if (findChangeById(id) || lazyChanges.peek().has(id)) return;
  await loadLazyChange(id);
}

async function loadLazyChange(id: string): Promise<void> {
  const cached = lazyChanges.peek().get(id);
  const request: Loadable<Change> = cached?.status === 'loaded' ? { ...cached } : { status: 'loading' };
  setLazyChange(id, request);
  let result: Loadable<Change>;
  try {
    result = { status: 'loaded', data: await apiGetChangeById(id) };
  } catch (e) {
    if (request.status === 'loaded' && !(e instanceof ApiError && e.httpCode === 404)) return;
    result = toFailed<Change>(e);
  }
  if (lazyChanges.peek().get(id) === request) setLazyChange(id, result);
}

function revalidateLazyChanges(): void {
  for (const [id, cached] of lazyChanges.peek()) {
    if (cached.status === 'loading' || (cached.status === 'loaded'
      && (cached.data.status === 'applied' || cached.data.status === 'pending' || cached.data.status === 'set_aside'))) {
      void loadLazyChange(id);
    }
  }
}
