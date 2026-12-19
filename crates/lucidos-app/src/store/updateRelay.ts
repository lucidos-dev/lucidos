import { updateRelay, releaseCheck, type RelayedUpdate } from './store';
import { isNewerVersion, isValidReleaseVersion } from '../utils/version';
import type { GatewayStatus, UpdateRelayRequest, UpdateRelayTicket } from '../api/client/control';
import type { AppUpdateProgress } from '../utils/tauri';

export const RELAY_GIVE_UP_MS = 15 * 60_000;
export const RELAY_MISSING_GRACE_MS = 90_000;

const STORAGE_KEY = 'lucidos.relayed-update';

export function relayClientReady(): boolean {
  const client = updateRelay.value?.client;
  return !!client && client.blocker === null;
}

export function relayAvailable(hasNewerRelease: boolean): boolean {
  const client = updateRelay.value?.client;
  if (!client || client.blocker !== null) return false;
  const latest = releaseCheck.value?.latest?.version;
  return latest ? isNewerVersion(latest, client.version) : hasNewerRelease;
}

export type RelayNews =
  | { kind: 'progress'; frame: AppUpdateProgress }
  | { kind: 'succeeded'; version: string }
  | { kind: 'ended'; frame: AppUpdateProgress }
  | { kind: 'did-not-run'; requestError?: string };

type RelaySettlement =
  | { kind: 'waiting'; marker: RelayedUpdate }
  | { kind: 'progress'; frame: AppUpdateProgress; marker: RelayedUpdate }
  | Exclude<RelayNews, { kind: 'progress' }>;

export function confirmRelayedUpdate(marker: RelayedUpdate, ticket: UpdateRelayTicket): RelayedUpdate {
  return {
    ...marker,
    id: ticket.id,
    version: ticket.version,
    missingSince: undefined,
    requestError: undefined,
  };
}

function matches(marker: RelayedUpdate, request: UpdateRelayRequest): boolean {
  if (marker.id !== null) return request.id === marker.id;
  if (request.client_request_id !== undefined) return request.client_request_id === marker.clientRequestId;
  return request.state !== 'ended' && request.id !== marker.previousRequestId;
}

export function settleRelay(
  marker: RelayedUpdate,
  status: GatewayStatus | null,
  now: number,
): RelaySettlement {
  const request = status?.update_relay?.request;
  const matched = request && matches(marker, request) ? request : null;
  let next = matched && marker.id === null ? confirmRelayedUpdate(marker, matched) : marker;
  const running = status?.release_check?.current_version;
  const target = next.version;
  if (running && target && isValidReleaseVersion(target)
    && isNewerVersion(running, next.fromVersion) && !isNewerVersion(target, running)) {
    return { kind: 'succeeded', version: running };
  }
  if (matched?.state === 'ended' && matched.progress) return { kind: 'ended', frame: matched.progress };
  if (request && !matched && next.id !== null) return { kind: 'did-not-run' };

  if (matched || !running) {
    if (next.missingSince !== undefined) next = { ...next, missingSince: undefined };
  } else if (next.missingSince === undefined) {
    next = { ...next, missingSince: now };
  }
  if (now - next.since >= RELAY_GIVE_UP_MS
    || (next.missingSince !== undefined && now - next.missingSince >= RELAY_MISSING_GRACE_MS)) {
    return next.id === null && next.requestError !== undefined
      ? { kind: 'did-not-run', requestError: next.requestError }
      : { kind: 'did-not-run' };
  }
  if (matched?.state === 'running' && matched.progress) {
    return { kind: 'progress', marker: next, frame: matched.progress };
  }
  return { kind: 'waiting', marker: next };
}

export function loadRelayedUpdate(): RelayedUpdate | null {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null');
    if (!parsed || typeof parsed !== 'object') return null;
    const marker = parsed as RelayedUpdate;
    if ((typeof marker.id === 'string' || marker.id === null)
      && (typeof marker.version === 'string' || marker.version === null)
      && typeof marker.fromVersion === 'string'
      && Number.isFinite(marker.since)
      && (marker.clientRequestId === undefined || typeof marker.clientRequestId === 'string')
      && (marker.previousRequestId == null || typeof marker.previousRequestId === 'string')
      && (marker.missingSince === undefined || Number.isFinite(marker.missingSince))
      && (marker.requestError === undefined || typeof marker.requestError === 'string')) {
      return marker;
    }
  } catch {
  }
  return null;
}

export function saveRelayedUpdate(marker: RelayedUpdate | null): void {
  try {
    if (marker) localStorage.setItem(STORAGE_KEY, JSON.stringify(marker));
    else localStorage.removeItem(STORAGE_KEY);
  } catch (e) {
    console.warn('[app-update] could not persist the relayed update', e);
  }
}
