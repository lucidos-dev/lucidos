import { runSignal, whileRun } from '../workspaceRun';
import { workspaceState } from '../workspaceState';

import {
  showToast,
  dismissToast,
  toasts,
  engineBuilding,
  engineBuildDetail,
  frontendRefreshDetail,
  embeddingModelStatus,
  tailscaleServeRun,
} from '../store';
import {
  embeddingModelOutcome,
  tailscaleServeActivity,
  tailscaleServeOutcome,
  type ActivityAction,
} from '../backgroundActivity';
import { getEmbeddingModelStatus } from '../../api/client';
import { loadSlice, type SliceOf } from '../bootstrapSliceLoads';
import type { EmbeddingModelStatus } from '../../api/types';
import { isTauri } from '../../utils/platform';
import { openExternalUrl } from '../../utils/openExternalUrl';
import {
  listen,
  openExternal,
  cancelTailscaleServe,
  TAILSCALE_SERVE_PROGRESS_EVENT,
  type TailscaleServeProgress,
} from '../../utils/tauri';

export const SERVE_RUN_TOAST_KEY = 'tailscale-serve';

export const SERVE_OUTCOME_TOAST_KEY = 'tailscale-serve-outcome';

export const EMBEDDING_OUTCOME_TOAST_KEY = 'embedding-model-outcome';

const SETTLED_DISMISS_MS = 8000;

const downloadSeen = workspaceState(() => false);

const announcedOutcome = workspaceState<EmbeddingModelStatus['load_state']['kind'] | null>(() => null);

const liveVersion = workspaceState(() => 0);

const unlistenServe = workspaceState<(() => void) | null>(() => null);
const subscribingServe = workspaceState(() => false);

export function resetBackgroundActivityForTest(): void {
  downloadSeen.current = false;
  announcedOutcome.current = null;
  liveVersion.current = 0;
}

export function applyEmbeddingModelStatus(status: EmbeddingModelStatus): void {
  liveVersion.current += 1;
  embeddingModelStatus.value = status;
  syncEmbeddingModelOutcome();
}

export function syncEmbeddingModelOutcome(): void {
  const state = embeddingModelStatus.value?.load_state;
  if (state?.kind === 'downloading') {
    downloadSeen.current = true;
    announcedOutcome.current = null;
    return;
  }
  if (!downloadSeen.current || !state || state.kind === announcedOutcome.current) return;
  const outcome = embeddingModelOutcome(state);
  if (!outcome) return;
  showToast(outcome.message, outcome.tone, {
    title: outcome.title,
    key: EMBEDDING_OUTCOME_TOAST_KEY,
    autoDismissMs: outcome.tone === 'error' ? undefined : SETTLED_DISMISS_MS,
  });
  if (toasts.value.some((t) => t.key === EMBEDDING_OUTCOME_TOAST_KEY)) announcedOutcome.current = state.kind;
}

export function activityAction(action: ActivityAction | undefined) {
  if (!action) return undefined;
  switch (action.kind) {
    case 'open-url': {
      const { url } = action;
      return {
        label: action.label,
        onClick: () => {
          if (!isTauri()) {
            openExternalUrl(url);
            return;
          }
          return openExternal(url).catch((e) => {
            showToast(`Couldn't open ${url}: ${String(e)}`, 'error');
          });
        },
      };
    }
    case 'cancel-tailscale-serve':
      return {
        label: action.label,
        onClick: () => {
          return cancelTailscaleServe().catch((e) => {
            showToast(`Couldn't cancel: ${String(e)}`, 'error');
          });
        },
      };
  }
}

export const embeddingModelStatusSlice: SliceOf<'embedding_model_status', number> = {
  begin: () => liveVersion.current,
  apply: (status, readAt) => {
    if (readAt !== liveVersion.current) return;
    embeddingModelStatus.value = status;
    syncEmbeddingModelOutcome();
  },
  fail: (e) => {
    console.warn('[background-activity] embedding-model status read failed', e);
  },
};

export function loadEmbeddingModelStatus(): Promise<void> {
  return loadSlice('embedding_model_status', embeddingModelStatusSlice, () => getEmbeddingModelStatus());
}

export function buildTimerIsLive(): boolean {
  const engineTicks = engineBuilding.value && engineBuildDetail.value?.elapsedMs != null;
  return engineTicks || frontendRefreshDetail.value?.elapsedMs != null;
}


function serveToastIsOpen(): boolean {
  return toasts.value.some((t) => t.key === SERVE_RUN_TOAST_KEY);
}

function renderServeRun(): void {
  const activity = tailscaleServeActivity(tailscaleServeRun.value);
  if (!activity) {
    dismissToast(SERVE_RUN_TOAST_KEY);
    return;
  }
  const [title, message] = activity.note ? [activity.label, activity.note] : [undefined, activity.label];
  showToast(message, 'info', {
    title,
    key: SERVE_RUN_TOAST_KEY,
    spinning: true,
    action: activityAction(activity.action),
    secondaryAction: activityAction(activity.secondaryAction),
  });
}

export function beginTailscaleServeRun(): void {
  tailscaleServeRun.value = { phase: 'starting' };
  renderServeRun();
}

export function clearTailscaleServeRun(): void {
  tailscaleServeRun.value = null;
  dismissToast(SERVE_RUN_TOAST_KEY);
}

export function applyTailscaleServeProgress(frame: TailscaleServeProgress): void {
  if (frame.phase === 'done' || frame.phase === 'failed' || frame.phase === 'cancelled') {
    clearTailscaleServeRun();
    const outcome = tailscaleServeOutcome(frame);
    if (outcome) {
      showToast(outcome.message, outcome.tone, {
        key: SERVE_OUTCOME_TOAST_KEY,
        autoDismissMs: outcome.tone === 'error' ? undefined : SETTLED_DISMISS_MS,
      });
    }
    return;
  }
  tailscaleServeRun.value = frame;
  if (serveToastIsOpen()) renderServeRun();
}

export async function subscribeToTailscaleServeProgress(): Promise<void> {
  if (!isTauri() || unlistenServe.current || subscribingServe.current) return;
  const run = runSignal();
  subscribingServe.current = true;
  try {
    const stop = await listen<TailscaleServeProgress>(
      TAILSCALE_SERVE_PROGRESS_EVENT,
      whileRun((e) => { applyTailscaleServeProgress(e.payload); }),
    );
    if (run.aborted) stop();
    else unlistenServe.current = stop;
  } catch (e) {
    if (!run.aborted) console.warn('[background-activity] tailscale serve progress subscription failed', e);
  } finally {
    if (!run.aborted) subscribingServe.current = false;
  }
}

export function unsubscribeFromTailscaleServeProgress(): void {
  if (unlistenServe.current) {
    unlistenServe.current();
    unlistenServe.current = null;
  }
}
