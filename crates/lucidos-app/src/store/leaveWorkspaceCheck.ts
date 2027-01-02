import { isOnCall } from '../voice/callState';
import { fileUploadIsRunning } from './actions/artifacts';
import { hasUnsavedDrafts, pushDraftsNow } from './actions/compose';
import { pendingUploads } from './pendingUploads';
import { confirmState, settleConfirm, showConfirm, visibleWorkspaceName } from './store';
import { liveUnsentMessageRecords } from './unsentMessageRecords';
import { hasUnsavedEdit } from './unsavedEdits';
import { voiceCall } from './voiceCall';
import { pageTimeout, pageWait } from './workspaceRun';

const SETTLE_LIMIT_MS = 2_000;
const SETTLE_STEP_MS = 50;

function textIsUnsaved(): boolean {
  return hasUnsavedDrafts() || liveUnsentMessageRecords().length > 0;
}

function uploadIsRunning(): boolean {
  return fileUploadIsRunning()
    || [...pendingUploads.peek().values()].flat().some((upload) => upload.state.kind !== 'failed');
}

export function leavingLosses(name: string): string[] {
  return [
    isOnCall(voiceCall.peek().phase) && `A call is running in ${name}. Leaving ends it.`,
    uploadIsRunning() && `An upload is running in ${name}. Leaving stops it.`,
    hasUnsavedEdit() && `You have unsaved changes in ${name}. Leaving drops them.`,
    textIsUnsaved() && `Your text in ${name} is not saved yet. Leave anyway?`,
  ].filter((loss): loss is string => loss !== false);
}

async function settleWrites(signal: AbortSignal): Promise<void> {
  pushDraftsNow();
  const deadline = performance.now() + SETTLE_LIMIT_MS;
  while ((textIsUnsaved() || uploadIsRunning()) && !signal.aborted && performance.now() < deadline) {
    await pageWait(new Promise<void>((resolve) => { pageTimeout(resolve, SETTLE_STEP_MS); }));
  }
}

export async function agreesToLeave(signal: AbortSignal): Promise<boolean> {
  await settleWrites(signal);
  if (signal.aborted) return false;
  const losses = leavingLosses(visibleWorkspaceName.peek());
  if (losses.length === 0) return true;
  const message = losses.join('\n\n');
  const closeQuestion = () => { if (confirmState.peek().message === message) settleConfirm(false); };
  signal.addEventListener('abort', closeQuestion, { once: true });
  try {
    const agreed = await showConfirm(message, 'Leave anyway', {
      title: 'Leave this workspace?',
      cancelLabel: 'Stay',
      variant: hasUnsavedEdit() || textIsUnsaved() ? 'danger' : 'default',
    });
    return agreed && !signal.aborted;
  } finally {
    signal.removeEventListener('abort', closeQuestion);
  }
}
