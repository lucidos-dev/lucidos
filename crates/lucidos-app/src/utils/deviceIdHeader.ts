
import { HEADER_DEVICE_ID } from '@lucidos/engine-constants';
import { DEVICE_ID_KEY } from './deviceIdKey';
import { workspaceState } from '../store/workspaceState';

export { DEVICE_ID_KEY };

const relayedDeviceId = workspaceState<string | null>(() => null);

export function setRelayedDeviceId(id: string | null): void {
  relayedDeviceId.current = id;
}

export function getRelayedDeviceId(): string | null {
  return relayedDeviceId.current;
}

export function readDeviceId(): string | null {
  if (relayedDeviceId.current) return relayedDeviceId.current;
  if (typeof localStorage === 'undefined') return null;
  return localStorage.getItem(DEVICE_ID_KEY);
}

export function deviceIdHeader(): Record<string, string> {
  const id = readDeviceId();
  return id ? { [HEADER_DEVICE_ID]: id } : {};
}
