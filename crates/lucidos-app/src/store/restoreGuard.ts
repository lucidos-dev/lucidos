import { runTimeout } from './workspaceRun';
import { workspaceState } from './workspaceState';

import { effect } from '@preact/signals';
import {
  clearOwnWindowItem, readSeedItem, readWindowItem, removeAllWindowItems, removeWindowItem, windowId, writeWindowItem,
} from '../utils/windowStorage';

export const RESTORE_GUARD_KEY = 'lucidos-restore-guard';
export const RESTORE_GUARD_SURVIVAL_MS = 20_000;

export function restoredFocus(
  storedFocus: string | null,
  marker: string | null,
): { focus: string | null; withheld: string | null } {
  if (storedFocus !== null && marker === storedFocus) {
    return { focus: null, withheld: storedFocus };
  }
  return { focus: storedFocus, withheld: null };
}

export interface WithheldThread {
  threadId: string;
  armedBy: string;
}

const withheldThread = workspaceState<WithheldThread | null>(() => null);
const survivalTimer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);
const suspended = workspaceState(() => false);

function readMarker(): { threadId: string; armedBy: string } | null {
  const raw = readWindowItem(RESTORE_GUARD_KEY);
  if (raw === null) return null;
  const [threadId, armedBy = ''] = raw.split(' ');
  return { threadId, armedBy };
}

export function readGuardedFocus(focusKey: string): string | null {
  const marker = readMarker();
  const { focus, withheld } = restoredFocus(readWindowItem(focusKey), marker?.threadId ?? null);
  if (withheld !== null) {
    removeWindowItem(focusKey);
    const seed = readSeedItem(RESTORE_GUARD_KEY);
    const seedOwnedByUs = seed !== null && (
      seed.endsWith(` ${windowId()}`) || (!marker?.armedBy && seed === withheld)
    );
    if (seedOwnedByUs) removeWindowItem(RESTORE_GUARD_KEY);
    else clearOwnWindowItem(RESTORE_GUARD_KEY);
    withheldThread.current = { threadId: withheld, armedBy: marker?.armedBy ?? '' };
  }
  return focus;
}

export function takeWithheldThread(): WithheldThread | null {
  const withheld = withheldThread.current;
  withheldThread.current = null;
  return withheld;
}

export function armRestoreGuard(threadId: string | null): void {
  if (suspended.current || threadId === null || document.visibilityState === 'hidden') {
    disarmRestoreGuard();
    return;
  }
  cancelSurvival();
  writeWindowItem(RESTORE_GUARD_KEY, `${threadId} ${windowId()}`);
  survivalTimer.current = runTimeout(disarmRestoreGuard, RESTORE_GUARD_SURVIVAL_MS);
}

export function disarmRestoreGuard(): void {
  cancelSurvival();
  if (readSeedItem(RESTORE_GUARD_KEY)?.endsWith(` ${windowId()}`)) removeWindowItem(RESTORE_GUARD_KEY);
  else clearOwnWindowItem(RESTORE_GUARD_KEY);
}

export function disarmAllRestoreGuards(): void {
  cancelSurvival();
  removeAllWindowItems(RESTORE_GUARD_KEY);
}

function cancelSurvival(): void {
  if (survivalTimer.current !== null) clearTimeout(survivalTimer.current);
  survivalTimer.current = null;
}

export function installRestoreGuard(
  currentFocus: () => string | null,
  suspendedSignal?: { readonly value: boolean },
): () => void {
  const onVisibilityChange = () => {
    if (document.visibilityState === 'hidden') disarmRestoreGuard();
    else armRestoreGuard(currentFocus());
  };
  let wasSuspended = false;
  const stopSuspended = suspendedSignal
    ? effect(() => {
        const next = suspendedSignal.value;
        suspended.current = next;
        if (suspended.current) {
          disarmRestoreGuard();
        } else if (wasSuspended && document.visibilityState !== 'hidden') {
          armRestoreGuard(currentFocus());
        }
        wasSuspended = next;
      })
    : null;
  document.addEventListener('visibilitychange', onVisibilityChange);
  window.addEventListener('pagehide', disarmRestoreGuard);
  if (document.visibilityState !== 'hidden') armRestoreGuard(currentFocus());
  return () => {
    document.removeEventListener('visibilitychange', onVisibilityChange);
    window.removeEventListener('pagehide', disarmRestoreGuard);
    stopSuspended?.();
    suspended.current = false;
    cancelSurvival();
  };
}
