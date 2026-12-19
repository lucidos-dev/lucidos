import { effect, untracked } from '@preact/signals';
import { dismissToast, focusedThreadId, setFocusedThread, showToast, threadsLoaded } from '../store';
import type { WithheldThread } from '../restoreGuard';
import { whenWindowSeen } from '../windowPeers';
import { windowId } from '../../utils/windowStorage';
import { formatThreadLabel } from './thread-label';
import { homeThreadId } from './homeThread';
import { focusThread, focusThreadOrBootstrap } from './threads';

export function windowHadStoredFocus(opts: {
  savedThreadId: string | null;
  hasOwnFocusSlot: boolean;
  withheld: boolean;
}): boolean {
  if (opts.savedThreadId !== null) return true;
  return !opts.withheld && opts.hasOwnFocusSlot;
}

export function coldStartFocus(opts: {
  storedFocus: boolean;
  focusedNow: string | null;
  homeId: string | null;
}): string | null {
  if (opts.storedFocus || opts.focusedNow) return null;
  return opts.homeId;
}

export function openHomeOnColdStart(storedFocus: boolean): () => void {
  let decided = false;
  const focusAtStart = focusedThreadId.peek();
  const stop = effect(() => {
    const focused = focusedThreadId.value;
    if (decided) return;
    if (focused !== focusAtStart) {
      decided = true;
      return;
    }
    if (!threadsLoaded.value) return;
    decided = true;
    const target = coldStartFocus({
      storedFocus,
      focusedNow: focused,
      homeId: homeThreadId.peek(),
    });
    if (target) focusThread(target, { revealPane: false });
  });
  return stop;
}

export function releaseWithheldToLiveWindow(withheld: WithheldThread | null): () => void {
  if (withheld === null || withheld.armedBy === windowId()) return () => {};
  return whenWindowSeen(withheld.armedBy, () => {
    if (focusedThreadId.peek() === null) setFocusedThread(withheld.threadId);
  });
}

export const RESTORE_OFFER_TOAST_KEY = 'restore-guard-offer';

function landedAwayFromHome(focused: string | null, withheldId: string, homeId: string | null): boolean {
  return focused === withheldId || (focused !== null && focused !== homeId);
}

export function offerWithheldThread(threadId: string | null): () => void {
  if (threadId === null) return () => {};
  let offered = false;
  let dismissed = false;
  let lastFocused: string | null = null;
  const stop = effect(() => {
    if (dismissed) return;
    if (!offered) {
      if (!threadsLoaded.value) return;
      offered = true;
      lastFocused = focusedThreadId.value;
      if (landedAwayFromHome(lastFocused, threadId, homeThreadId.peek())) {
        dismissed = true;
        return;
      }
      untracked(() => showToast(
        `Lucidos closed while ${formatThreadLabel(threadId)} was open, so it started on Home.`,
        'info',
        {
          key: RESTORE_OFFER_TOAST_KEY,
          title: 'Started on Home',
          action: {
            label: 'Open thread',
            onClick: () => {
              dismissed = true;
              dismissToast(RESTORE_OFFER_TOAST_KEY);
              focusThreadOrBootstrap(threadId);
            },
            deliberate: true,
          },
        },
      ));
      return;
    }
    const focused = focusedThreadId.value;
    if (focused === lastFocused) return;
    lastFocused = focused;
    if (focused === threadId || focused !== homeThreadId.peek()) {
      dismissed = true;
      untracked(() => dismissToast(RESTORE_OFFER_TOAST_KEY));
    }
  });
  return () => {
    stop();
    if (offered && !dismissed) {
      dismissed = true;
      dismissToast(RESTORE_OFFER_TOAST_KEY);
    }
  };
}
