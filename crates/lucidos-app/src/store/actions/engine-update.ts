import { runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { engineVersionStatusVersion } from '../engineVersionStatus';
import { openOriginSetup } from './credentials';
import { activeInlineForm, showToast, dismissToast, removeToast, toasts, engineVersionReady, engineVersionPending, engineBuildDeferred, engineUnbuiltHead, engineBuilding, engineBuildDetail, frontendRefreshDetail, enginePendingCommits, engineRestarting, NEW_VERSION_TOAST_KEY, BUILD_FAILED_TOAST_KEY, FRONTEND_UPDATE_DEFERRED_TOAST_KEY, FRONTEND_UPDATE_STRANDED_TOAST_KEY } from '../store';
import { preferencesSettled } from './preferences';
import { acknowledgeBuildWatchNotice, engineVersionStatus, rebuildEngine, restartBuildWatch, trustAndBuild } from '../../api/client';
import { beginSliceLoad, releaseSliceRead, settleSliceRead, sliceLoadStarts, type SliceOf } from '../bootstrapSliceLoads';
import type { BuildFailure, EngineVersionStatus, FrontendBuildWatch, PendingCommits, PendingReview } from '../../api/client';
import { confirmAndRestartEngine } from './chat-changes';
import { noteAnnouncedBuildFailure, noteAnnouncedEngineVersion, wasBuildFailureDismissed, wasEngineVersionDismissed } from '../../hooks/sw-update';
import { openBuildLog, engineBuildLogVersion } from '../engineBuildLog';
import type { ToastAction, ToastOutcome } from '../types';
import { errorDetail } from '../../utils/errorDetail';
import { copyToClipboard } from '../../utils/clipboard';
import { createFailureCounter } from '../../utils/failureCounter';

export function showEngineBuildLog(): void {
  openBuildLog.value = 'engine';
}

export function showBuildWatchLog(): void {
  openBuildLog.value = 'build-watch';
}

export async function triggerRebuild(mode: 'join' | 'restart' = 'restart'): Promise<ToastOutcome> {
  try {
    await rebuildEngine(mode);
    return 'accepted';
  } catch (e) {
    showToast(`Failed to start rebuild: ${errorDetail(e)}`, 'error');
    return 'failed';
  }
}

function setEngineBuilding(
  building: boolean,
  status?: EngineVersionStatus,
  commits: PendingCommits | null = null,
): void {
  engineBuilding.value = building;
  if (!building) {
    engineBuildDetail.value = null;
    return;
  }
  engineBuildDetail.value = {
    verifying: status?.build_state === 'verifying',
    elapsedMs: status?.build_elapsed_ms ?? null,
    anchoredAt: Date.now(),
    pendingCommits: commits,
    queuedBehind: status?.build_queued?.holders,
  };
}

function setFrontendRefresh(elapsedMs: number | undefined): void {
  frontendRefreshDetail.value = elapsedMs == null ? null : { elapsedMs, anchoredAt: Date.now() };
}

function groupedCommits(pending: EngineVersionStatus['pending_commits']): PendingCommits | null {
  return pending && Array.isArray(pending.groups) ? pending : null;
}

function setEngineVersionPending(pending: boolean): void {
  engineVersionPending.value = pending;
}

function versionToastIsOpen(): boolean {
  return toasts.value.some((t) => t.key === NEW_VERSION_TOAST_KEY);
}

type VersionAnnouncement = 'ready' | 'pending';

const later: ToastAction = {
  label: 'Later',
  onClick: () => { dismissToast(NEW_VERSION_TOAST_KEY); },
};
const joinBuild = () => triggerRebuild('join');

function renderVersionToast(shape: VersionAnnouncement): void {
  if (shape === 'ready') {
    showToast('New version available.', 'info', {
      key: NEW_VERSION_TOAST_KEY,
      secondaryAction: later,
      action: {
        label: 'Switch',
        pending: 'dialog',
        onClick: confirmAndRestartEngine,
      },
    });
    return;
  }
  const deferred = engineBuildDeferred.value;
  const noun = deferred?.coding_threads === 1 ? 'thread' : 'threads';
  showToast(deferred ? `New engine version waits for ${deferred.coding_threads} coding ${noun} to finish.` : 'New engine version pending.', 'info', {
    key: NEW_VERSION_TOAST_KEY,
    secondaryAction: later,
    action: {
      label: deferred ? 'Build now' : 'Build new version',
      pending: 'Requesting build…',
      onClick: joinBuild,
    },
  });
}

function buildFailureId(status: EngineVersionStatus): string {
  const failure = status.build_failure;
  return JSON.stringify([status.head_commit ?? null, failure?.kind ?? null, failure?.summary ?? null, failure?.review?.commit ?? null, failure?.review?.access?.address, failure?.review?.access?.finding]);
}

interface OwnerToast {
  title: string;
  lines: string[];
  action: ToastAction;
  secondaryAction?: ToastAction;
  tertiaryAction?: ToastAction;
}

const SHOW_BUILD_LOG: ToastAction = { label: 'Show build log', onClick: showEngineBuildLog, availableWhilePending: true };
const RETRY_BUILD: ToastAction = { label: 'Retry build', pending: 'Requesting build…', onClick: () => triggerRebuild() };

function copyCommand(command: string): ToastAction {
  return { label: 'Copy command', pending: 'Copying command…', onClick: () => copyToClipboard(command, 'Command copied') };
}

const commitInView = workspaceState<string | undefined>(() => undefined);

async function trustReviewed(commit: string): Promise<ToastOutcome> {
  if (commit !== commitInView.current) {
    showToast('main changed since your last look, so nothing was trusted. Open the build log to see what it holds.', 'error');
    return 'keep';
  }
  try {
    await trustAndBuild(commit);
    return 'accepted';
  } catch (e) {
    showToast(`Could not trust main: ${errorDetail(e)}`, 'error');
    return 'failed';
  } finally {
    void checkEngineVersion();
  }
}

function reviewToast({ commit, total, newest, access }: PendingReview, remedy?: string): OwnerToast {
  const secondaryAction = {
    ...SHOW_BUILD_LOG,
    onClick: () => { commitInView.current = commit; showEngineBuildLog(); },
  };
  const trust: ToastAction = {
    label: 'Trust and build',
    pending: total ? `Requesting build for ${total} ${total === 1 ? 'commit' : 'commits'}…` : 'Requesting build…',
    onClick: () => trustReviewed(commit),
  };
  if (total === 0) {
    return {
      title: 'main went back to an older commit',
      lines: remedy
        ? ['Only a relaunch builds an older version. If you want it, run this in a terminal on the computer that runs Lucidos.', remedy]
        : ['Lucidos cannot tell that you wanted this, so nothing was built.'],
      action: remedy ? copyCommand(remedy) : trust,
      secondaryAction,
    };
  }
  const one = total === 1;
  const more = total - newest.length;
  const commits = newest.length ? [...newest, ...(more > 0 ? [`and ${more} more`] : [])] : [commit];
  if (access) {
    const title = {
      missing: `Lucidos cannot sign in to ${access.host}`,
      refused: `${access.host} refused the saved token`,
      'no-repository': `The saved token cannot read this repository on ${access.host}`,
    }[access.finding];
    return {
      title,
      lines: [`Set up access so Lucidos can check ${total} new ${one ? 'commit' : 'commits'} on main before building:`, ...commits],
      tertiaryAction: secondaryAction,
      secondaryAction: trust,
      action: { label: 'Set up access', onClick: () => {
        openOriginSetup({ guide: access, total });
        removeToast(BUILD_FAILED_TOAST_KEY);
      } },
    };
  }
  return {
    title: `main has ${total} ${one ? 'commit' : 'commits'} to review before a build`,
    lines: [
      `Lucidos cannot tell that you approved ${one ? 'it' : 'them'}, so nothing was built:`,
      ...commits,
    ],
    action: trust,
    secondaryAction,
  };
}

function ownerToast(failure: BuildFailure): OwnerToast | null {
  const { kind, remedy, review } = failure;
  if (kind === 'relaunch-needed' && remedy) {
    return {
      title: 'Relaunch Lucidos to finish a security update',
      lines: ['Run this once in a terminal on the computer that runs Lucidos. New versions wait until then.', remedy],
      action: copyCommand(remedy),
    };
  }
  if (kind === 'awaits-review' && review) return reviewToast(review, remedy);
  if (kind === 'source-mismatch') {
    return {
      title: 'The source on disk does not match its commit',
      lines: ['Nothing was built, and the running version keeps working. A program may have changed the checkout’s git files.'],
      action: RETRY_BUILD,
      secondaryAction: SHOW_BUILD_LOG,
    };
  }
  return null;
}

function renderBuildFailedToast(status: EngineVersionStatus): void {
  const failureId = buildFailureId(status);
  noteAnnouncedBuildFailure(failureId);
  const form = activeInlineForm.peek();
  if (form?.type === 'credential' && form.origin && form.origin.guide.address === status.build_failure?.review?.access?.address) return;
  if (wasBuildFailureDismissed(failureId)) {
    removeToast(BUILD_FAILED_TOAST_KEY);
    return;
  }
  if (!toasts.value.some((t) => t.key === BUILD_FAILED_TOAST_KEY)) commitInView.current ??= status.build_failure?.review?.commit;
  const waiting = status.build_failure && ownerToast(status.build_failure);
  if (waiting) {
    const { lines, ...rest } = waiting;
    showToast(lines, 'error', { key: BUILD_FAILED_TOAST_KEY, revision: failureId, ...rest });
    return;
  }
  const cause = status.build_failure?.summary ?? 'the engine did not report why';
  showToast(`New engine version failed to build: ${cause}`, 'error', {
    key: BUILD_FAILED_TOAST_KEY,
    revision: failureId,
    secondaryAction: SHOW_BUILD_LOG,
    action: RETRY_BUILD,
  });
}

export const BUILD_WATCH_TOAST_KEY = 'engine-frontend-build-watch';

const RESTART_FAILURE_REASONS: Record<string, string> = {
  watcher_exited: 'the new watcher exited before its first build',
  held_outside: 'a process outside the build-watch record holds its lock',
  timed_out: 'no first build within 3 minutes',
  lock_still_held: 'the stuck watcher still holds its lock, so no fresh watcher could start',
};

function acknowledgeBuildWatch(noticeId: string): void {
  dismissToast(BUILD_WATCH_TOAST_KEY);
  acknowledgeBuildWatchNotice(noticeId).catch((e: unknown) => {
    showToast(`Could not dismiss the build-watch notice: ${errorDetail(e)}`, 'error');
  });
}

export async function requestBuildWatchRestart(): Promise<ToastOutcome> {
  try {
    const restart = await restartBuildWatch();
    renderBuildWatchToast({ state: 'restarting', ...restart });
    return 'accepted';
  } catch (e) {
    showToast(`Could not restart the build-watch: ${errorDetail(e)}`, 'error');
    return 'failed';
  }
}

function renderBuildWatchToast(buildWatch: FrontendBuildWatch | undefined): void {
  if (!buildWatch || ('acknowledged' in buildWatch && buildWatch.acknowledged)) {
    removeToast(BUILD_WATCH_TOAST_KEY);
    return;
  }
  const restart = { label: 'Restart build-watch', pending: 'Restarting the build-watch…', onClick: requestBuildWatchRestart };
  switch (buildWatch.state) {
    case 'stopped': {
      const ok = { label: 'OK', onClick: () => { acknowledgeBuildWatch(buildWatch.notice_id); } };
      showToast(`New frontend changes are not being published. Exit: ${buildWatch.cause ?? 'cause unknown'}.`, 'warning', {
        key: BUILD_WATCH_TOAST_KEY,
        revision: buildWatch.notice_id,
        title: 'Frontend build-watch stopped',
        dismissable: false,
        action: restart,
        secondaryAction: ok,
      });
      return;
    }
    case 'restarting':
      showToast('Restarting the build-watch…', 'info', {
        key: BUILD_WATCH_TOAST_KEY,
        spinning: true,
        dismissable: false,
      });
      return;
    case 'first_build_failed': {
      const ok = { label: 'OK', onClick: () => { acknowledgeBuildWatch(buildWatch.notice_id); } };
      showToast('The build-watch restarted, but its first build failed. Fix the error and save: it rebuilds on the next change.', 'error', {
        key: BUILD_WATCH_TOAST_KEY,
        dismissable: false,
        action: { label: 'Show log', onClick: showBuildWatchLog },
        secondaryAction: ok,
      });
      return;
    }
    case 'restart_failed': {
      const ok = { label: 'OK', onClick: () => { acknowledgeBuildWatch(buildWatch.notice_id); } };
      const reason = RESTART_FAILURE_REASONS[buildWatch.reason] ?? buildWatch.reason;
      showToast(`Could not restart the build-watch: ${reason}`, 'error', {
        key: BUILD_WATCH_TOAST_KEY,
        dismissable: false,
        revision: buildWatch.notice_id,
        action: { ...restart, label: 'Retry' },
        secondaryAction: ok,
      });
    }
  }
}

const lastAnnouncedId = workspaceState<string | undefined>(() => undefined);

const reopenedVersionId = workspaceState<string | undefined>(() => undefined);

export function resetEngineVersionToastForTest(): void {
  lastAnnouncedId.current = undefined;
  reopenedVersionId.current = undefined;
  commitInView.current = undefined;
}

export function openEngineVersionToast(): void {
  if (!engineVersionPending.value) return;
  reopenedVersionId.current = lastAnnouncedId.current;
  renderVersionToast('pending');
}

export async function checkEngineVersion(): Promise<void> {
  await readEngineVersion();
}

export function cancelEngineVersionReads(): void {
  ++versionReadGeneration.current;
}

const versionReadGeneration = workspaceState(() => 0);
const VERSION_READ_FAILED_TOAST_KEY = 'engine-version-read-failed';
const versionReadFailures = workspaceState(() => createFailureCounter(3, () => {
  showToast('Could not refresh engine version status. Retrying.', 'error', { key: VERSION_READ_FAILED_TOAST_KEY });
}));

function recordVersionReadSuccess(): void {
  versionReadFailures.current.recordSuccess();
  removeToast(VERSION_READ_FAILED_TOAST_KEY);
}

async function readEngineVersion(): Promise<void> {
  if (engineRestarting.value) return;
  if (!preferencesSettled.value) return;
  const start = beginSliceLoad(VERSION_SLICE);
  if (typeof start !== 'number') return start;
  return new Promise(firstAttemptDone => {
    void retryEngineVersionRead(start, versionReadGeneration.current, firstAttemptDone);
  });
}

const VERSION_SLICE = 'engine_version_status';

async function retryEngineVersionRead(start: number, generation: number, firstAttemptDone: () => void): Promise<void> {
  const superseded = () => generation !== versionReadGeneration.current
    || sliceLoadStarts(VERSION_SLICE) !== start || engineRestarting.value;
  let delay = 0;
  try {
    for (;;) {
      if (delay) {
        firstAttemptDone();
        await new Promise<void>(resolve => runTimeout(resolve, delay));
      }
      if (superseded()) break;
      let status: EngineVersionStatus;
      try {
        status = await engineVersionStatus();
      } catch (e) {
        if (superseded()) break;
        console.warn('[engine-update] version-status read failed', e);
        versionReadFailures.current.recordFailure();
        delay = delay ? Math.min(delay * 4, 30_000) : 250;
        continue;
      }
      if (superseded()) break;
      await settleSliceRead(VERSION_SLICE, start, narrowVersionSlice, undefined, { body: status });
      return;
    }
    releaseSliceRead(VERSION_SLICE, start, narrowVersionSlice, undefined);
  } finally {
    firstAttemptDone();
  }
}

export const engineVersionStatusSlice: SliceOf<'engine_version_status'> = {
  begin: () => {},
  apply: (status) => {
    if (engineRestarting.value || !preferencesSettled.value) return;
    recordVersionReadSuccess();
    applyEngineVersionStatus(status);
  },
  fail: (error) => {
    console.warn('[engine-update] version-status snapshot failed; retrying', error);
    void checkEngineVersion();
  },
};

const narrowVersionSlice: SliceOf<'engine_version_status'> = {
  ...engineVersionStatusSlice,
  fail: (error) => {
    console.error('[engine-update] applying the version status failed', error);
    showToast(`Could not show the engine version status: ${errorDetail(error)}`, 'error');
  },
};

function applyEngineVersionStatus(status: EngineVersionStatus): void {
  renderBuildWatchToast(status.packaged ? undefined : status.frontend_build_watch);
  const pendingCommits = groupedCommits(status.pending_commits);
  enginePendingCommits.value = pendingCommits;
  engineBuildDeferred.value = !status.packaged && status.build_deferred
    ? { ...status.build_deferred, anchoredAt: Date.now() } : null;
  engineUnbuiltHead.value = !status.packaged && status.source_behind_head && !status.update_available
    ? status.head_commit ?? null : null;
  if (status.packaged) {
    setEngineBuilding(false);
    setEngineVersionPending(false);
    setFrontendRefresh(undefined);
    return;
  }
  setFrontendRefresh(status.frontend_refresh_elapsed_ms);

  if (status.build_state === 'failed') {
    engineVersionReady.value = false;
    setEngineBuilding(false);
    setEngineVersionPending(false);
    renderBuildFailedToast(status);
    return;
  }
  if (status.build_failure) renderBuildFailedToast(status);
  else removeToast(BUILD_FAILED_TOAST_KEY);

  const sharedBuilding = status.shared_build_in_progress === true;

  const ready = status.update_available && status.build_state !== 'building' && status.build_state !== 'verifying';

  const pending =
    status.source_behind_head === true &&
    !status.update_available &&
    status.build_state !== 'building' && status.build_state !== 'verifying' &&
    !sharedBuilding;
  const announcedId = ready ? status.disk_build_id : pending ? status.head_commit : undefined;
  if (announcedId !== undefined) noteAnnouncedEngineVersion(announcedId);
  lastAnnouncedId.current = announcedId;
  const deferred = announcedId !== undefined && wasEngineVersionDismissed(announcedId);
  const reopened =
    announcedId !== undefined && reopenedVersionId.current === announcedId && versionToastIsOpen();

  const shape: VersionAnnouncement | null = ready ? 'ready' : pending ? 'pending' : null;
  if (shape !== null && (!deferred || reopened)) {
    renderVersionToast(shape);
  } else {
    removeToast(NEW_VERSION_TOAST_KEY);
  }
  engineVersionReady.value = ready;
  setEngineVersionPending(pending);
  setEngineBuilding(
    status.build_state === 'building' || status.build_state === 'verifying' ||
      (sharedBuilding &&
        status.source_behind_head === true &&
        !status.update_available &&
        status.build_state === 'idle'),
    status,
    pendingCommits,
  );
}

export function handleEngineBuildStateChanged(): void {
  engineBuildLogVersion.value++;
  void checkEngineVersion();
}

export function handleFrontendRefreshStateChanged(): void {
  void checkEngineVersion();
}

export function handleEngineVersionStatusChanged(): void {
  engineVersionStatusVersion.value++;
}

export const DEFERRED_HINT_STALE_AFTER_MS = 10_000;

export interface FrontendUpdateDeferredPayload {
  sent_at_ms: number;
}

export interface FrontendUpdateStrandedPayload {
  served_dir: string;
  served_in_worktree: boolean;
  build_error?: string;
  build_watch_stopped?: boolean;
  sent_at_ms: number;
}

export function handleFrontendUpdateDeferred(payload: FrontendUpdateDeferredPayload): void {
  if (Date.now() - payload.sent_at_ms > DEFERRED_HINT_STALE_AFTER_MS) {
    return;
  }
  showToast(
    "Frontend change applied. It'll take effect when you switch to the new version.",
    'info',
    { key: FRONTEND_UPDATE_DEFERRED_TOAST_KEY },
  );
}

export function strandedMessage(payload: FrontendUpdateStrandedPayload): string {
  if (payload.served_in_worktree) {
    return `Frontend change applied but it will not appear: the engine is serving a coding-agent worktree (${payload.served_dir}), which the build-watch never rebuilds. Relaunch the stack from the real checkout.`;
  }
  if (payload.build_watch_stopped) {
    return `Frontend change applied but nothing is rebuilding: the build-watch is not running, so ${payload.served_dir} will stay as it is. Relaunch the stack to restart it.`;
  }
  const failure = payload.build_error?.trim();
  if (failure) {
    return `Frontend change applied but the build is failing, so nothing new is being served: ${failure}`;
  }
  return `Frontend change applied but not served yet. ${payload.served_dir} hasn't rebuilt. It will appear on its own if the build lands; if it doesn't, check the build-watch.`;
}

export function handleFrontendUpdateStranded(payload: FrontendUpdateStrandedPayload): void {
  if (Date.now() - payload.sent_at_ms > DEFERRED_HINT_STALE_AFTER_MS) {
    return;
  }
  const message = strandedMessage(payload);
  showToast(message, 'warning', {
    key: FRONTEND_UPDATE_STRANDED_TOAST_KEY,
    dismissable: false,
    action: {
      label: 'OK',
      onClick: () => { dismissToast(FRONTEND_UPDATE_STRANDED_TOAST_KEY); },
    },
  });
}
