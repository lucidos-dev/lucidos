import { connectionStatus, engineRestarting, showToast } from '../../store/store';
import { isTransientFetchError } from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';
import type { ConnectionStatus } from '../../store/types';

export const CODING_AGENT_COMMANDS_TOAST_KEY = 'coding-agent-commands-load-failed';
export const CODING_AGENT_MODEL_LIST_TOAST_KEY = 'coding-agent-model-list-load-failed';

export function isOfflineStatus(status: ConnectionStatus): boolean {
  return status === 'disconnected' || status === 'stopped' || status === 'starting';
}

export function shouldDeferCommandsLoad(): boolean {
  return engineRestarting.value || isOfflineStatus(connectionStatus.value);
}

export function reportCommandsLoadFailure(
  toastKey: string,
  messagePrefix: string,
  logTag: string,
  err: unknown,
): void {
  if (isTransientFetchError(err)) {
    console.warn(`[${logTag}] failed transiently; the next sync point re-syncs`, err);
    return;
  }
  if (connectionStatus.value !== 'connected') return;
  showToast(`${messagePrefix}: ${errorDetail(err)}`, 'error', { key: toastKey });
}
