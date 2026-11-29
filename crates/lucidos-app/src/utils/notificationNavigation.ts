import { EVENT_RESOLVE_MAX_WAIT_MS } from '../components/chat/deepLinkBudget';
import { repaintLandedContent } from './pageResume';

let active: AbortController | undefined;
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
  active?.abort();
}

export function notificationNavigationPending(): boolean {
  return active !== undefined;
}

export async function trackNotificationNavigation(
  land: (signal: AbortSignal) => Promise<unknown> | void,
): Promise<void> {
  cancelNotificationNavigation();
  const controller = new AbortController();
  active = controller;
  const cover = document.createElement('div');
  cover.className = 'notification-navigation-cover';
  cover.setAttribute('data-notification-progress', '');
  const status = document.createElement('div');
  status.className = 'boot-splash-status boot-splash-status-shown notification-progress-status';
  status.setAttribute('role', 'status');
  status.textContent = 'Opening notification…';
  cover.append(status);
  document.body.append(cover);
  const unpin = pinCoverHeight(cover);

  const { signal } = controller;
  let frame = 0;
  signal.addEventListener('abort', () => {
    unpin();
    cover.remove();
  }, { once: true });
  let timedOut = false;
  const timeout = window.setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, NAVIGATION_LIMIT_MS);
  try {
    const canceled = new Promise<void>(resolve => signal.addEventListener('abort', () => resolve(), { once: true }));
    await Promise.race([land(signal), canceled]);
    clearTimeout(timeout);
    if (!signal.aborted) {
      repaintLandedContent();
      const painted = new Promise<void>(resolve => {
        frame = requestAnimationFrame(() => { frame = requestAnimationFrame(() => resolve()); });
      });
      await Promise.race([painted, canceled]);
    }
  } finally {
    clearTimeout(timeout);
    cancelAnimationFrame(frame);
    unpin();
    cover.remove();
    if (active === controller) active = undefined;
  }
  if (timedOut) throw new Error('The destination took too long to load.');
}
