import { EVENT_RESOLVE_MAX_WAIT_MS } from '../components/chat/deepLinkBudget';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from './loadingTiming';
import { repaintLandedContent } from './pageResume';
import { pageState } from '../store/workspaceState';
import { pageTimeout } from '../store/workspaceRun';

const active = pageState<AbortController | undefined>(undefined);
const DESTINATION_LOOKUP_BUDGET_MS = 10_000;
const NAVIGATION_LIMIT_MS = EVENT_RESOLVE_MAX_WAIT_MS + DESTINATION_LOOKUP_BUDGET_MS;
export const HEIGHT_PIN_VAR = '--boot-splash-height';
export const ROTATION_SETTLE_MS = 500;

function pinCoverHeight(cover: HTMLElement): () => void {
  const bootSplash = document.querySelector<HTMLElement>('.boot-splash');
  let pinnedWidth = window.innerWidth;
  let settlesAt = 0;

  const measureOwn = () => {
    cover.style.removeProperty(HEIGHT_PIN_VAR);
    const height = cover.getBoundingClientRect().height;
    if (height > 0) cover.style.setProperty(HEIGHT_PIN_VAR, `${height}px`);
  };

  const syncFromBootSplash = (): boolean => {
    if (!bootSplash?.isConnected) return false;
    const pinned = bootSplash.style.getPropertyValue(HEIGHT_PIN_VAR).trim();
    if (!pinned) return false;
    cover.style.setProperty(HEIGHT_PIN_VAR, pinned);
    return true;
  };

  if (!syncFromBootSplash()) measureOwn();

  const onResize = () => {
    if (!cover.isConnected) {
      window.removeEventListener('resize', onResize);
      return;
    }
    if (syncFromBootSplash()) {
      pinnedWidth = window.innerWidth;
      return;
    }
    if (window.innerWidth !== pinnedWidth) {
      settlesAt = Date.now() + ROTATION_SETTLE_MS;
      pinnedWidth = window.innerWidth;
    } else if (Date.now() > settlesAt) {
      return;
    }
    measureOwn();
  };

  window.addEventListener('resize', onResize);
  return () => window.removeEventListener('resize', onResize);
}

export function cancelNotificationNavigation(): void {
  active.current?.abort();
}

export function notificationNavigationPending(): boolean {
  return active.current !== undefined;
}

export async function trackNotificationNavigation(
  land: (signal: AbortSignal) => Promise<unknown> | void,
): Promise<void> {
  cancelNotificationNavigation();
  const controller = new AbortController();
  active.current = controller;
  const { signal } = controller;

  let cover: HTMLDivElement | undefined;
  let unpin: (() => void) | undefined;
  let shownAt: number | null = null;
  let frame = 0;
  let floorTimer: ReturnType<typeof setTimeout> | undefined;

  const teardownCover = () => {
    unpin?.();
    unpin = undefined;
    cover?.remove();
    cover = undefined;
  };

  const revealTimer = pageTimeout(() => {
    if (signal.aborted) return;
    const el = document.createElement('div');
    el.className = 'notification-navigation-cover';
    el.setAttribute('data-notification-progress', '');
    const chip = document.createElement('div');
    chip.className = 'notification-progress-chip';
    const status = document.createElement('span');
    status.className = 'notification-progress-status';
    status.setAttribute('role', 'status');
    status.textContent = 'Opening notification';
    chip.append(status);
    el.append(chip);
    document.body.append(el);
    cover = el;
    unpin = pinCoverHeight(el);
    shownAt = Date.now();
  }, SPINNER_DELAY_MS);

  signal.addEventListener('abort', () => {
    clearTimeout(revealTimer);
    clearTimeout(floorTimer);
    teardownCover();
  }, { once: true });

  let timedOut = false;
  const timeout = pageTimeout(() => {
    timedOut = true;
    controller.abort();
  }, NAVIGATION_LIMIT_MS);
  try {
    const canceled = new Promise<void>(resolve => signal.addEventListener('abort', () => resolve(), { once: true }));
    await Promise.race([land(signal), canceled]);
    clearTimeout(timeout);
    clearTimeout(revealTimer);
    if (!signal.aborted) {
      repaintLandedContent();
      const painted = new Promise<void>(resolve => {
        frame = requestAnimationFrame(() => { frame = requestAnimationFrame(() => resolve()); });
      });
      await Promise.race([painted, canceled]);
      if (shownAt !== null && !signal.aborted) {
        const remaining = LOADER_MIN_VISIBLE_MS - Math.max(0, Date.now() - shownAt);
        if (remaining > 0) {
          const floor = new Promise<void>(resolve => {
            floorTimer = pageTimeout(resolve, remaining);
          });
          await Promise.race([floor, canceled]);
        }
      }
    }
  } finally {
    clearTimeout(revealTimer);
    clearTimeout(floorTimer);
    clearTimeout(timeout);
    cancelAnimationFrame(frame);
    teardownCover();
    if (active.current === controller) active.current = undefined;
  }
  if (timedOut) throw new Error('The destination took too long to load.');
}
