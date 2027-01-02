import { inRun, runLock } from '../workspaceRun';

import { json, API } from '../../api/client/_core';
import type { Tap } from '@lucidos/sdk';
import { isTauri } from '../../utils/platform';
import { HOME_WORKSPACE_ID, WORKSPACE_ID } from '../../utils/basePath';
import {
  showNativeNotification,
  dismissNativeNotification,
  takePendingNativeTaps,
  listen,
} from '../../utils/tauri';
import { dispatchDeepLink, presentInAppNotification } from './in-app-notification-toast';
import { isAppDeepLink, parseDeepLinkFromSwMessage, type DeepLinkTarget } from './notification-deeplink';
import type { HomeLanding } from '../openInWorkspace';
import { suppressPersistedPanelRestore, waitToRestorePanelsUntil } from '../persistedPanelRestore';
import { postClientLog } from '../../utils/liveness';
import { sourceGeneration } from '../../utils/restoreSourceGeneration';
import { homeStorageKey } from '../../utils/workspaceStorage';
import { isInAudience } from './push-audience';

export const NATIVE_PUSH_STALE_AFTER_MS = 5000;
export const NATIVE_PUSH_CLAIM_TTL_MS = 10_000;
const NATIVE_PUSH_CLAIMS_KEY = 'lucidos-native-push-claims';
const KEPT_TAPS_KEY = 'lucidos-kept-native-taps';

function readNativePushClaims(now: number): Record<string, number> {
  try {
    const raw = localStorage.getItem(NATIVE_PUSH_CLAIMS_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const fresh: Record<string, number> = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof value === 'number' && now - value < NATIVE_PUSH_CLAIM_TTL_MS) {
        fresh[key] = value;
      }
    }
    return fresh;
  } catch {
    return {};
  }
}

function writeNativePushClaims(claims: Record<string, number>): void {
  try {
    if (Object.keys(claims).length === 0) {
      localStorage.removeItem(NATIVE_PUSH_CLAIMS_KEY);
    } else {
      localStorage.setItem(NATIVE_PUSH_CLAIMS_KEY, JSON.stringify(claims));
    }
  } catch {
  }
}

function tryClaimInStorage(claimKey: string): boolean {
  const now = Date.now();
  const claims = readNativePushClaims(now);
  if (claimKey in claims) return false;
  claims[claimKey] = now;
  writeNativePushClaims(claims);
  return true;
}

function releaseClaimInStorage(claimKey: string): void {
  const claims = readNativePushClaims(Date.now());
  if (!(claimKey in claims)) return;
  delete claims[claimKey];
  writeNativePushClaims(claims);
}

async function claimAndShowNativeBanner(payload: NativePushRequestedPayload): Promise<void> {
  if (!payload.notification_id) {
    const accepted = await showNativeBanner(payload);
    if (accepted) void acknowledgeNativePush(payload.notification_id);
    return;
  }

  const claimKey = `${WORKSPACE_ID ?? ''}|${payload.notification_id}`;
  const run = async (): Promise<void> => {
    if (!tryClaimInStorage(claimKey)) return;
    const accepted = await showNativeBanner(payload);
    if (accepted) {
      void acknowledgeNativePush(payload.notification_id);
    } else {
      releaseClaimInStorage(claimKey);
    }
  };

  const locks = typeof navigator !== 'undefined' ? navigator.locks : undefined;
  if (locks && typeof locks.request === 'function') {
    try {
      await runLock(
        `lucidos-native-push:${claimKey}`,
        { ifAvailable: true },
        async (lock) => {
          if (!lock) return;
          await run();
        },
      );
      return;
    } catch {
    }
  }
  await run();
}

export interface NativePushRequestedPayload {
  notification_id: string;
  title: string;
  body: string;
  thread_id?: string | null;
  event_id?: string | null;
  app_id?: string | null;
  tap?: Tap | null;
  sent_at_ms: number;
  audience?: string[] | null;
}

export function handleNativePushRequested(payload: NativePushRequestedPayload): void {
  if (!isTauri()) return;
  if (Date.now() - payload.sent_at_ms > NATIVE_PUSH_STALE_AFTER_MS) return;
  if (!isInAudience(payload.audience)) return;
  const outcome = presentInAppNotification({
    title: payload.title,
    body: payload.body,
    target: {
      notification: payload.notification_id,
      thread: payload.thread_id ?? null,
      event: payload.event_id ?? null,
      tap: payload.tap ?? null,
    },
  });
  if (outcome === 'not_shown') {
    void claimAndShowNativeBanner(payload);
  } else {
    void acknowledgeNativePush(payload.notification_id);
  }
}

async function acknowledgeNativePush(notificationId: string): Promise<void> {
  try {
    await json(`${API}/notification/native-receipt`, {
      method: 'POST', body: JSON.stringify({ notification_id: notificationId }),
      headers: { 'Content-Type': 'application/json' },
    });
  } catch (error) {
    console.warn('[NativePush] Receipt failed:', error);
  }
}

export interface NativePushDismissRequestedPayload {
  notification_id: string | null;
  sent_at_ms: number;
  audience?: string[] | null;
}

export function handleNativePushDismiss(payload: NativePushDismissRequestedPayload): void {
  if (!isTauri()) return;
  if (Date.now() - payload.sent_at_ms > NATIVE_PUSH_STALE_AFTER_MS) return;
  if (!isInAudience(payload.audience)) return;
  void dismissNativeBanner(payload);
}

async function dismissNativeBanner(payload: NativePushDismissRequestedPayload): Promise<void> {
  try {
    await inRun(dismissNativeNotification({
      workspace: WORKSPACE_ID,
      notificationId: payload.notification_id,
    }));
  } catch (err) {
    // BEST-EFFORT: telemetry carve-out (.claude/rules/frontend.md). It runs on a
    // background SSE frame without user intent. A failed dismiss is non-fatal — the stale OS
    // banner just persists until the user swipes it (the pre-dismiss behaviour),
    // and the bell badge (NotificationRead SSE) already reflects the read state.
    // A toast would be wrong: the user isn't looking at the app. The durable
    // record is not this warn — `invoke` reports IPC failures to the engine log
    // itself (utils/ipcHealth → `[Client/ipc]`), which is what makes a dead
    // bridge visible on a packaged build that has no console.
    console.warn('[NativePush] Failed to dismiss native notification:', err);
  }
}

async function showNativeBanner(payload: NativePushRequestedPayload): Promise<boolean> {
  try {
    const title = payload.title.length > 0 ? payload.title : 'Lucidos';
    const accepted = await inRun(showNativeNotification({
      title,
      body: payload.body,
      deepLink: {
        notification_id: payload.notification_id,
        thread_id: payload.thread_id ?? null,
        event_id: payload.event_id ?? null,
        tap: payload.tap ?? null,
        workspace: WORKSPACE_ID,
        restore_generation: sourceGeneration(),
      },
    }));
    return accepted === true || accepted === null;
  } catch (err) {
    // BEST-EFFORT: telemetry carve-out (.claude/rules/frontend.md). It runs on a
    // background SSE frame without user intent. A failed native banner is non-fatal — the bell
    // badge (NotificationCreated) is the durable signal and the next
    // delivery worker retries. A toast here would be wrong: the user isn't
    // looking at the app (that's exactly why we chose the OS surface). The
    // failure is still recorded durably: `invoke` reports it to the engine log
    // (utils/ipcHealth → `[Client/ipc]`). Silence here is precisely how the
    // tauri 2.11 ACL regression hid — every banner was rejected for a month and
    // the only trace was a console warning nobody could see.
    console.warn('[NativePush] Failed to show native notification:', err);
    return false;
  }
}

function keptTaps(): Record<string, unknown>[] {
  const saved = sessionStorage.getItem(homeStorageKey(KEPT_TAPS_KEY)) ?? '[]';
  try {
    return JSON.parse(saved) as Record<string, unknown>[];
  } catch (err) {
    console.warn('[NativePush] Dropped saved taps that could not be read:', err);
    return [];
  }
}

function takeKeptTaps(): Record<string, unknown>[] {
  const taps = keptTaps();
  sessionStorage.removeItem(homeStorageKey(KEPT_TAPS_KEY));
  return taps;
}

function keepTapsForFreshPage(taps: Record<string, unknown>[]): void {
  sessionStorage.setItem(homeStorageKey(KEPT_TAPS_KEY), JSON.stringify([...keptTaps(), ...taps]));
}

export async function setupNativePushTapRouting(inHome: (landing: HomeLanding) => void = ({ act }) => act()): Promise<() => void> {
  if (!isTauri()) return () => {};
  const drainAndDispatch = async (
    source: 'signal' | 'startup' | 'focus' | 'visibility',
  ): Promise<void> => {
    try {
      const pending = await takePendingNativeTaps(HOME_WORKSPACE_ID);
      const taps = source === 'startup' ? [...takeKeptTaps(), ...pending] : pending;
      if (taps.length === 0) return;
      const targets = taps
        .map((raw) => parseDeepLinkFromSwMessage(raw))
        .filter((target): target is DeepLinkTarget => target !== null);
      postClientLog('native-tap', 'drain', {
        source,
        count: taps.length,
        dispatched: targets.length,
      });
      if (targets.length === 0) return;
      inHome({
        hash: '',
        keepForFreshPage: () => keepTapsForFreshPage(taps),
        act: () => {
          for (const target of targets) {
            if (source === 'startup') suppressPersistedPanelRestore(isAppDeepLink(target) ? 'app' : 'other');
            dispatchDeepLink(target);
          }
        },
      });
    } catch (err) {
      console.warn('[NativePush] Failed to drain pending taps:', err);
    }
  };

  let stopped = false;
  async function registerListener(): Promise<() => void> {
    try {
      return await listen('native-notification-tapped', () => { resumeDrain('signal'); });
    } catch (err) {
      console.warn('[NativePush] Failed to register native tap listener:', err);
      return () => {};
    }
  }

  const listener = Promise.resolve().then(registerListener);
  const startupDrain = listener.then(() => drainAndDispatch('startup'));
  waitToRestorePanelsUntil(startupDrain);

  function resumeDrain(source: 'signal' | 'focus' | 'visibility'): void {
    void startupDrain.then(() => { if (!stopped) return drainAndDispatch(source); });
  }
  const onFocus = () => resumeDrain('focus');
  const onVisibility = () => {
    if (document.visibilityState === 'visible') resumeDrain('visibility');
  };
  window.addEventListener('focus', onFocus);
  document.addEventListener('visibilitychange', onVisibility);

  const unlisten = await listener;
  return () => {
    stopped = true;
    unlisten();
    window.removeEventListener('focus', onFocus);
    document.removeEventListener('visibilitychange', onVisibility);
  };
}
