import { signal, type ReadonlySignal } from '@preact/signals';
import { parseAppLandingHash } from '../store/actions/appHash';
import { THREAD_HASH_RE } from '../store/actions/threadHash';
import { recordPerfSample } from './perfQueue';

export type BootMilestone =
  | 'clientStarted'
  | 'deeplinkDispatched'
  | 'threadFetchDone'
  | 'targetRendered'
  | 'connected'
  | 'threadsLoaded'
  | 'splashLifted'
  | 'landed';

export const LANDING_GRACE_MS = 5_000;

const deepLinkLanded = signal(false);
export const bootDeepLinkLanded: ReadonlySignal<boolean> = deepLinkLanded;

const reached: Partial<Record<BootMilestone, number>> = {};
let bootNotificationId: string | null = null;
let bootNavigation: AbortSignal | 'superseded' | null = null;
let preloadHit: boolean | null = null;
let sent = false;
let graceTimer: ReturnType<typeof setTimeout> | undefined;

const DEEP_LINK_ONLY_MILESTONES = new Set<BootMilestone>([
  'deeplinkDispatched',
  'threadFetchDone',
  'targetRendered',
  'landed',
]);

function safePerfMark(name: string): void {
  try {
    performance.mark?.(name);
  } catch {
  }
}

export function noteBootPreloadHit(hit: boolean): void {
  if (sent || preloadHit !== null) return;
  preloadHit = hit;
}

function notificationFromUrl(search: string, hash: string): string | null {
  if (THREAD_HASH_RE.test(hash) || hash === '#notifications' || parseAppLandingHash(hash)) return null;
  const hashNotification = new URLSearchParams(hash.slice(1)).get('notification');
  return (hashNotification ?? new URLSearchParams(search).get('notification')) || null;
}

export function urlCarriesDeepLink(search: string, hash: string): boolean {
  return notificationFromUrl(search, hash) !== null;
}

export function hasPendingBootLanding(): boolean {
  return bootNotificationId !== null && !sent && !deepLinkLanded.peek();
}

export function bindBootNotificationNavigation(id: string | null | undefined, signal: AbortSignal): void {
  if (id === bootNotificationId && bootNavigation === null && hasPendingBootLanding()) bootNavigation = signal;
}

export function supersedeBootNotificationNavigation(): void {
  bootNavigation = 'superseded';
}

export function isBootNotificationNavigation(signal?: AbortSignal): signal is AbortSignal {
  return !!signal && signal === bootNavigation && !signal.aborted && hasPendingBootLanding();
}

export function markBootTargetPainted(isStillActive: () => boolean, signal?: AbortSignal): void {
  const eligible = () => !signal?.aborted && hasPendingBootLanding() && isStillActive();
  if (!eligible()) return;
  let frame: number;
  const cancel = () => cancelAnimationFrame(frame);
  const cleanup = () => signal?.removeEventListener('abort', cancel);
  signal?.addEventListener('abort', cancel, { once: true });
  frame = requestAnimationFrame(() => {
    if (!eligible()) {
      cleanup();
      return;
    }
    markBoot('targetRendered');
    frame = requestAnimationFrame(() => {
      cleanup();
      if (eligible()) markBoot('landed');
    });
  });
}

export function markBoot(milestone: BootMilestone): void {
  if (sent || reached[milestone] !== undefined) return;
  if (milestone === 'clientStarted') bootNotificationId = notificationFromUrl(location.search, location.hash);
  else if (reached.clientStarted === undefined) return;
  if (DEEP_LINK_ONLY_MILESTONES.has(milestone) && bootNotificationId === null) return;
  reached[milestone] = Math.round(performance.now());
  safePerfMark(`lucidos:boot:${milestone}`);
  if (milestone === 'splashLifted') graceTimer = setTimeout(send, LANDING_GRACE_MS);
  if (milestone === 'landed') deepLinkLanded.value = true;
  if (reached.splashLifted !== undefined && reached.landed !== undefined && reached.threadsLoaded !== undefined) {
    send();
  }
}

function send(): void {
  if (sent) return;
  sent = true;
  clearTimeout(graceTimer);
  const nav = performance.getEntriesByType?.('navigation')[0] as PerformanceNavigationTiming | undefined;
  const sample: Record<string, unknown> = {
    deepLink: bootNotificationId !== null,
    quiet: document.documentElement.hasAttribute('data-boot-splash-quiet'),
    documentMs: nav ? Math.round(nav.responseEnd) : null,
    domReadyMs: nav ? Math.round(nav.domContentLoadedEventEnd) : null,
  };
  if (preloadHit !== null) sample.preloadHit = preloadHit;
  for (const [milestone, ms] of Object.entries(reached)) sample[`${milestone}Ms`] = ms;
  recordPerfSample('boot', sample);
}

export function _resetBootTimingForTesting(): void {
  for (const key of Object.keys(reached)) delete reached[key as BootMilestone];
  bootNotificationId = null;
  bootNavigation = null;
  preloadHit = null;
  deepLinkLanded.value = false;
  sent = false;
  clearTimeout(graceTimer);
  graceTimer = undefined;
}
