import { runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { updateRelay, relayedUpdate, releaseCheck, type RelayedUpdate } from '../store';
import {
  loadRelayedUpdate,
  saveRelayedUpdate,
  settleRelay,
  type RelayNews,
} from '../updateRelay';
import { getGatewayStatus, type GatewayStatus } from '../../api/client/control';

const RELAY_POLL_MS = 2_000;

const timer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);
const listener = workspaceState<((news: RelayNews) => void) | null>(() => null);

function setMarker(marker: RelayedUpdate | null): void {
  relayedUpdate.value = marker;
  saveRelayedUpdate(marker);
}

export function watchRelayedUpdate(marker: RelayedUpdate, onNews: (news: RelayNews) => void): void {
  setMarker(marker);
  listener.current = onNews;
  schedule();
}

export function resumeRelayedUpdate(onNews: (news: RelayNews) => void): RelayedUpdate | null {
  if (relayedUpdate.value) return null;
  const marker = loadRelayedUpdate();
  if (!marker) return null;
  relayedUpdate.value = marker;
  listener.current = onNews;
  void lookOnce();
  return marker;
}

export async function refreshUpdateRelay(): Promise<void> {
  try {
    updateRelay.value = (await getGatewayStatus()).update_relay ?? null;
  } catch (e) {
    console.warn('[app-update] update relay status unavailable; retried on next resume', e);
  }
}

function schedule(): void {
  if (timer.current) return;
  timer.current = runTimeout(() => {
    timer.current = null;
    void lookOnce();
  }, RELAY_POLL_MS);
}

async function lookOnce(): Promise<void> {
  const marker = relayedUpdate.value;
  if (!marker) return;
  let status: GatewayStatus | null = null;
  try {
    status = await getGatewayStatus();
  } catch {
  }
  if (status?.release_check) releaseCheck.value = status.release_check;
  if (status) updateRelay.value = status.update_relay ?? null;
  const settled = settleRelay(marker, status, Date.now());
  if (settled.kind === 'waiting' || settled.kind === 'progress') {
    if (settled.marker !== marker) setMarker(settled.marker);
    schedule();
    if (settled.kind === 'progress') listener.current?.({ kind: 'progress', frame: settled.frame });
    return;
  }
  const onNews = listener.current;
  listener.current = null;
  setMarker(null);
  onNews?.(settled);
}
