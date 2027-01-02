import { onRunEnd, runInterval, whileRun } from '../workspaceRun';
import { workspaceState } from '../workspaceState';

import { API, mutatingFetch } from '../../api/client';
import { getDeviceId } from './devices';
import { isPageActive } from '../../utils/pageActive';
import { startNativeWindowActiveTracking } from '../../utils/nativeWindow';

const HEARTBEAT_INTERVAL_MS = 30_000;

const lastReported = workspaceState<boolean | null>(() => null);
const heartbeatTimer = workspaceState<ReturnType<typeof setInterval> | null>(() => null);
const cleanupFns = workspaceState<Array<() => void>>(() => []);

function postDevicePresence(visible: boolean): Promise<void> {
  return mutatingFetch(`${API}/device-presence`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      device_id: getDeviceId(),
      visible,
    }),
    keepalive: true,
  }).then(() => {}, (e) => {
    // BEST-EFFORT: telemetry carve-out (.claude/rules/frontend.md). The heartbeat
    // runs on a 30s interval without user intent.
    // Failure just means a redundant push
    // notification next time — engine treats absent presence as "not active".
    console.warn('[DevicePresence] Failed to post:', e);
  });
}

function syncDevicePresence(opts: { forceRefresh?: boolean } = {}): void {
  const visible = isPageActive();
  if (!opts.forceRefresh && lastReported.current === visible) return;
  void postDevicePresence(visible);
  lastReported.current = visible;
  if (visible) {
    startHeartbeat();
  } else {
    stopHeartbeat();
  }
}

function startHeartbeat(): void {
  if (heartbeatTimer.current !== null) return;
  heartbeatTimer.current = runInterval(() => {
    if (!isPageActive()) return;
    void postDevicePresence(true);
    lastReported.current = true;
  }, HEARTBEAT_INTERVAL_MS);
}

function stopHeartbeat(): void {
  if (heartbeatTimer.current !== null) {
    clearInterval(heartbeatTimer.current);
    heartbeatTimer.current = null;
  }
}

export function startDevicePresenceTracking(): () => void {
  stopDevicePresenceTracking();

  const onVisibilityChange = whileRun(() => syncDevicePresence({ forceRefresh: true }));
  const onFocusBlur = whileRun(() => syncDevicePresence());
  document.addEventListener('visibilitychange', onVisibilityChange);
  window.addEventListener('focus', onFocusBlur);
  window.addEventListener('blur', onFocusBlur);
  cleanupFns.current.push(() => document.removeEventListener('visibilitychange', onVisibilityChange));
  cleanupFns.current.push(() => window.removeEventListener('focus', onFocusBlur));
  cleanupFns.current.push(() => window.removeEventListener('blur', onFocusBlur));

  const onBeforeUnload = whileRun(() => {
    if (lastReported.current !== true) return;
    void postDevicePresence(false);
  });
  window.addEventListener('beforeunload', onBeforeUnload);
  cleanupFns.current.push(() => window.removeEventListener('beforeunload', onBeforeUnload));

  let nativeWindowCanceled = false;
  let stopNativeWindow: (() => void) | null = null;
  startNativeWindowActiveTracking(whileRun(() => syncDevicePresence()))
    .then((un) => {
      if (nativeWindowCanceled) un();
      else stopNativeWindow = un;
    })
    .catch(() => {
    });
  cleanupFns.current.push(() => {
    nativeWindowCanceled = true;
    stopNativeWindow?.();
  });

  cleanupFns.current.push(onRunEnd(stopDevicePresenceTracking));
  syncDevicePresence();

  return stopDevicePresenceTracking;
}

export function stopDevicePresenceTracking(): void {
  for (const fn of cleanupFns.current) fn();
  cleanupFns.current = [];
  stopHeartbeat();
  lastReported.current = null;
}
