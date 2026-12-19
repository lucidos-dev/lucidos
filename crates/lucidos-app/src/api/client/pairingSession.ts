import { gatewayErrorReason } from './gatewayError';

export const GATEWAY_AUTH = '/~/api/v1/auth';

export interface PairingSession {
  paired: boolean;
  device_id?: string;
  device_label?: string;
  local: boolean;
}

export async function pairingSession(signal?: AbortSignal): Promise<PairingSession> {
  const init: RequestInit = signal
    ? { credentials: 'same-origin', signal }
    : { credentials: 'same-origin' };
  const res = await fetch(`${GATEWAY_AUTH}/session`, init);
  if (!res.ok) throw new Error(await gatewayErrorReason(res));
  return res.json() as Promise<PairingSession>;
}
