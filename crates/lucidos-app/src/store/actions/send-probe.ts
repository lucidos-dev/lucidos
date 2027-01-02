import { runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { postClientLog } from '../../utils/clientLog';
import { eventFramesReceived, restartEventStream } from './event-stream';
import { refreshThreadEvents } from './thread-loading';

export const SEND_CONFIRM_MS = 4000;

const lastRestartAt = workspaceState(() => Number.NEGATIVE_INFINITY);

export function probeStreamAfterSend(threadId: string, confirmed: () => boolean): void {
  runTimeout(async () => {
    if (confirmed()) return;
    const framesBefore = eventFramesReceived();
    const refetched = await refreshThreadEvents(threadId);
    if (!refetched || !confirmed() || eventFramesReceived() !== framesBefore) return;
    if (Date.now() - lastRestartAt.current < SEND_CONFIRM_MS) return;
    lastRestartAt.current = Date.now();
    const transport = restartEventStream();
    if (transport) postClientLog('event-stream', 'missed-frame', { transport, waitedMs: SEND_CONFIRM_MS });
  }, SEND_CONFIRM_MS);
}
