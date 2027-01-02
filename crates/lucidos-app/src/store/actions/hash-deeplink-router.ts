import { inRun, runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { focusThreadOrBootstrapResult } from './threads';
import { switchMenuItem } from './menu';
import { THREAD_HASH_RE } from './threadHash';
import { parseAppLandingHash, type AppLanding } from './appHash';
import { verifyAppPreviewApi } from '../../api/client';
import { openAppById } from './apps';
import {
  deepLinkHash,
  parseDeepLinkFromUrl,
  hasDeepLinkParams,
  isAppDeepLink,
  stripDeepLinkFromUrl,
} from './notification-deeplink';
import { dispatchDeepLink } from './in-app-notification-toast';
import { postClientLog } from '../../utils/liveness';
import { markBoot } from '../../utils/bootTiming';
import { preloadThreadIdForTap } from '../../utils/deepLinkPreload';
import { appPseudoFullscreen, showToast } from '../store';
import { errorDetail } from '../../utils/errorDetail';
import { suppressPersistedPanelRestore } from '../persistedPanelRestore';

const THREAD_HASH_RETRY_DELAYS_MS = [250, 500, 1000, 2000, 3000, 5000];

const sleep = (ms: number) => new Promise<void>(resolve => { runTimeout(resolve, ms); });

const landingThreadId = workspaceState<string | null>(() => null);
const landingToken = workspaceState(() => 0);

function stripConsumedHash(): void {
  window.history.replaceState({}, '', window.location.pathname + window.location.search);
}

export async function landOnThread(threadId: string): Promise<void> {
  const token = ++landingToken.current;
  landingThreadId.current = threadId;
  try {
    for (let attempt = 0; ; attempt++) {
      const outcome = await inRun(focusThreadOrBootstrapResult(threadId));
      if (token !== landingToken.current) return;
      if (outcome.kind === 'focused' || outcome.kind === 'awaiting' || outcome.kind === 'superseded') {
        postClientLog('deeplink', 'route_thread_hash_landed', {
          thread: threadId,
          attempts: attempt + 1,
        });
        stripConsumedHash();
        return;
      }
      if (outcome.kind === 'not-found') {
        postClientLog('deeplink', 'route_thread_hash_not_found', { thread: threadId });
        stripConsumedHash();
        showToast(`Thread ${threadId} is not in this workspace`, 'error');
        return;
      }
      if (attempt >= THREAD_HASH_RETRY_DELAYS_MS.length) {
        postClientLog('deeplink', 'route_thread_hash_failed', {
          thread: threadId,
          attempts: attempt + 1,
        });
        stripConsumedHash();
        showToast(`Failed to open thread ${threadId}: ${errorDetail(outcome.error)}`, 'error');
        return;
      }
      await sleep(THREAD_HASH_RETRY_DELAYS_MS[attempt]);
      if (token !== landingToken.current) return;
    }
  } finally {
    if (token === landingToken.current) landingThreadId.current = null;
  }
}

const NOTIFICATIONS_HASH_RE = /^#notifications$/;

async function landApp({ appId, fragment, previewThreadId, params }: AppLanding): Promise<void> {
  if (previewThreadId) {
    await verifyAppPreviewApi(appId, previewThreadId);
    const focus = await focusThreadOrBootstrapResult(previewThreadId, { revealPane: false });
    if (focus.kind === 'failed') throw focus.error;
    if (focus.kind === 'superseded') return;
    if (focus.kind !== 'focused') throw new Error('The app preview thread is no longer available');
  }
  const opened = await openAppById(appId, 'a popout link', fragment, undefined, {
    params,
    previewThreadId: previewThreadId ?? null,
  });
  if (opened) appPseudoFullscreen.value = true;
}

export function handleHashLocation(): void {
  routeHashLocation(false);
}

function routeHashLocation(coldStart: boolean): void {
  const appLanding = parseAppLandingHash(window.location.hash);
  if (appLanding) {
    if (coldStart) suppressPersistedPanelRestore('app');
    postClientLog('deeplink', 'route_app_hash', { app: appLanding.appId });
    stripConsumedHash();
    void landApp(appLanding).catch(err => {
      showToast(`Failed to open app "${appLanding.appId}": ${errorDetail(err)}`, 'error');
    });
    return;
  }
  if (NOTIFICATIONS_HASH_RE.test(window.location.hash)) {
    if (coldStart) suppressPersistedPanelRestore('other');
    postClientLog('deeplink', 'route_notifications_hash', {});
    switchMenuItem('notifications');
    stripConsumedHash();
    return;
  }
  const hashMatch = THREAD_HASH_RE.exec(window.location.hash);
  if (hashMatch) {
    if (coldStart) suppressPersistedPanelRestore('other');
    if (landingThreadId.current === hashMatch[1]) return;
    postClientLog('deeplink', 'route_thread_hash', { thread: hashMatch[1] });
    void landOnThread(hashMatch[1]).catch(err => {
      showToast(`Failed to open thread: ${errorDetail(err)}`, 'error');
    });
    return;
  }
  const target = parseDeepLinkFromUrl(window.location);
  postClientLog('deeplink', 'handle_hash_location', {
    found: hasDeepLinkParams(target),
    has_notification: !!target.notification,
    has_thread: !!target.thread,
    tap_kind: target.tap?.kind ?? null,
    search: (() => { try { return window.location.search.slice(0, 200); } catch { return ''; } })(),
  });
  if (!hasDeepLinkParams(target)) return;
  if (coldStart) suppressPersistedPanelRestore(isAppDeepLink(target) ? 'app' : 'other');
  const threadId = preloadThreadIdForTap(target.tap);
  if (threadId && target.tap?.kind === 'navigate' && target.tap.to.target === 'thread') {
    target.tap = { ...target.tap, to: { ...target.tap.to, id: threadId } };
  }
  const cleaned = stripDeepLinkFromUrl(new URL(window.location.href));
  window.history.replaceState({}, '', cleaned.toString());
  markBoot('deeplinkDispatched');
  dispatchDeepLink(target, coldStart ? 'cold-start-notification' : 'os-notification');
}

export function addressOpensSomething(): boolean {
  const { hash } = window.location;
  return THREAD_HASH_RE.test(hash)
    || NOTIFICATIONS_HASH_RE.test(hash)
    || parseAppLandingHash(hash) !== null
    || hasDeepLinkParams(parseDeepLinkFromUrl(window.location));
}

export function addressHash(): string {
  const target = parseDeepLinkFromUrl(window.location);
  return hasDeepLinkParams(target) ? deepLinkHash(target) : window.location.hash;
}

export function addressIsLanding(): boolean {
  return landingThreadId.current !== null && THREAD_HASH_RE.exec(window.location.hash)?.[1] === landingThreadId.current;
}

export function takeAddress(): () => void {
  const { href } = window.location;
  const without = stripDeepLinkFromUrl(new URL(href));
  without.hash = '';
  window.history.replaceState({}, '', without.toString());
  return () => window.history.replaceState({}, '', href);
}

export function setupHashDeeplinkRouting(route: () => void = handleHashLocation): () => void {
  function onResume() {
    if (document.visibilityState === 'visible') route();
  }

  let coldStartTimer: ReturnType<typeof setTimeout> | null = null;
  if (addressOpensSomething()) {
    try {
      routeHashLocation(true);
    } catch (error) {
      postClientLog('deeplink', 'cold_start_dispatch_failed', { error: errorDetail(error) });
    }
  } else {
    coldStartTimer = runTimeout(route, 0);
  }
  window.addEventListener('hashchange', route);
  document.addEventListener('visibilitychange', onResume);
  window.addEventListener('focus', onResume);
  window.addEventListener('pageshow', onResume);

  return () => {
    if (coldStartTimer !== null) clearTimeout(coldStartTimer);
    window.removeEventListener('hashchange', route);
    document.removeEventListener('visibilitychange', onResume);
    window.removeEventListener('focus', onResume);
    window.removeEventListener('pageshow', onResume);
  };
}

export function _resetThreadHashLandingForTesting(): void {
  landingThreadId.current = null;
  landingToken.current++;
}
