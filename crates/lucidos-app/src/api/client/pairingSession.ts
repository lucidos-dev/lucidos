import { gatewayErrorReason } from './gatewayError';
import { withPreloadedPairingSession } from '../../utils/workspacePreload';
import { pageFetch } from '../../store/workspaceRun';

export const GATEWAY_AUTH = '/~/api/v1/auth';

export interface PairingSession {
  paired: boolean;
  device_id?: string;
  device_label?: string;
  local: boolean;
}

export function pairingSession(signal?: AbortSignal): Promise<PairingSession> {
  return withPreloadedPairingSession(async (fallbackSignal) => {
    fallbackSignal?.throwIfAborted();
    const init: RequestInit = fallbackSignal
      ? { credentials: 'same-origin', signal: fallbackSignal }
      : { credentials: 'same-origin' };
    const res = await pageFetch(`${GATEWAY_AUTH}/session`, init);
    if (!res.ok) throw new Error(await gatewayErrorReason(res));
    return res.json() as Promise<PairingSession>;
  }, { signal });
}
