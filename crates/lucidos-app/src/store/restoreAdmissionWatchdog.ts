import { runTimeout } from './workspaceRun';
import { workspaceState } from './workspaceState';
import { postClientLog } from '../utils/clientLog';
import { restoreAdmissionPhase } from '../utils/restoreAdmission';
import { DEVICE_DATABASE_STALL_MS } from './deviceDatabase';

export const RESTORE_ADMISSION_STALL_MS = 2 * DEVICE_DATABASE_STALL_MS;

const waitingSince = workspaceState<number | null>(() => null);
const stallPosted = workspaceState(() => false);
const timer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);

export function watchRestoreAdmission(restart: () => void): void {
  stopWatchingRestoreAdmission();
  waitingSince.current ??= Date.now();
  timer.current = runTimeout(() => {
    timer.current = null;
    const phase = restoreAdmissionPhase();
    if (phase === 'admitted') return;
    if (!stallPosted.current) {
      stallPosted.current = true;
      postClientLog('restore-admission', 'stalled', { phase, waited_ms: waitedMs() });
    }
    if (phase === 'awaiting-hello') restart();
  }, RESTORE_ADMISSION_STALL_MS);
}

export function stopWatchingRestoreAdmission(): void {
  if (timer.current) clearTimeout(timer.current);
  timer.current = null;
}

export function noteRestoreAdmitted(): void {
  stopWatchingRestoreAdmission();
  if (stallPosted.current) postClientLog('restore-admission', 'admitted_after_stall', { waited_ms: waitedMs() });
  waitingSince.current = null;
  stallPosted.current = false;
}

function waitedMs(): number {
  return waitingSince.current === null ? 0 : Date.now() - waitingSince.current;
}
