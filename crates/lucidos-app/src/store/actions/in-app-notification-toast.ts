import { pageState, workspaceEffect, workspaceSet, workspaceState } from '../workspaceState';

import { confirmSnapshotRestore } from './restore-snapshot';
import { confirmConfigUndo } from './undo-config-change';
import { openWaitingJudgeGate } from './judge-gate';
import { untracked } from '@preact/signals';
import type { PresenceOutcome } from '@lucidos/event-stream';
import type { Loadable, Notification } from '../types';
import { markReadOptimistic, viewNotification } from './notifications';
import { switchMenuItem } from './menu';
import { handleNavigationRequest } from './navigation-dispatch';
import { exitAppFullscreen } from './apps';
import { focusNotificationThread } from './threads';
import {
  resolveDeepLink,
  type DeepLinkTarget,
} from './notification-deeplink';
import { currentNotificationToasts } from './preferences';
import { appFullscreenHost } from '../appFullscreenHost';
import {
  appPseudoFullscreen,
  dismissToast,
  focusedThreadId,
  removeToast,
  showToast,
  threadMap,
  threadsLoaded,
  toasts,
  unreadNotifications,
  workspaceUnavailable,
} from '../store';
import { isInViewport } from '../../utils/viewport';
import { isPageActive } from '../../utils/pageActive';
import { repaintLandedContent } from '../../utils/pageResume';
import { cancelNotificationNavigation, trackNotificationNavigation } from '../../utils/notificationNavigation';
import { errorDetail } from '../../utils/errorDetail';
import { postClientLog } from '../../utils/liveness';
import { bindBootNotificationNavigation, supersedeBootNotificationNavigation } from '../../utils/bootTiming';

const NOTIFICATION_TOAST_PREFIX = 'notification-';
const OVERFLOW_TOAST_KEY = 'notifications-overflow';
const MAX_INDIVIDUAL_TOASTS = 4;

export function notificationToastKey(id: string): string {
  return `${NOTIFICATION_TOAST_PREFIX}${id}`;
}

export function isShellActive(
  pageActive: boolean,
  nativeFullscreen: boolean,
  pseudoFullscreen: boolean,
): boolean {
  return pageActive && !nativeFullscreen && !pseudoFullscreen;
}

export function shellIsActive(): boolean {
  return isShellActive(
    isPageActive(),
    appFullscreenHost.value !== null,
    appPseudoFullscreen.value,
  );
}

export type InAppRow = 'row1_auto_read' | 'row2_or_3_toast_and_badge' | 'shell_not_active';

export function classifyInAppRow(target: DeepLinkTarget): InAppRow {
  if (!shellIsActive()) return 'shell_not_active';
  if (
    target.thread &&
    target.event &&
    focusedThreadId.value === target.thread &&
    isInViewport(target.event)
  ) {
    return 'row1_auto_read';
  }
  return 'row2_or_3_toast_and_badge';
}

export function dispatchDeepLink(target: DeepLinkTarget, source?: 'os-notification' | 'cold-start-notification'): boolean {
  const withCover = source !== undefined;
  const action = resolveDeepLink(target);
  const coldStart = source === 'cold-start-notification';
  if (!coldStart && action.type !== 'noop') supersedeBootNotificationNavigation();
  const openWithProgress = (land: (signal: AbortSignal) => Promise<unknown> | void) => {
    void trackNotificationNavigation(signal => {
      if (coldStart) bindBootNotificationNavigation(target.notification, signal);
      return land(signal);
    }).catch(error => {
      showToast(`Could not open notification: ${errorDetail(error)}`, 'error');
    });
  };
  postClientLog('deeplink', 'dispatch', {
    action: action.type,
    target: action.type === 'navigate' ? action.to.target : null,
    thread_in_map:
      action.type === 'navigate' && action.to.target === 'thread' && action.to.id
        ? threadMap.value.has(action.to.id)
        : null,
    threads_loaded: threadsLoaded.value,
  });
  switch (action.type) {
    case 'navigate':
      if (action.notification) markReadOptimistic(action.notification, target.restoreGeneration);
      if (withCover) {
        const { target: destination, id, event_id: eventId } = action.to;
        if (coldStart && destination === 'thread' && id) {
          openWithProgress(signal => {
            exitAppFullscreen();
            return focusNotificationThread(id, eventId, undefined, signal, { coldStart: true });
          });
        } else {
          openWithProgress(signal => handleNavigationRequest(action.to, { notificationSignal: signal }));
        }
        return true;
      }
      void handleNavigationRequest(action.to);
      return dispatched();
    case 'restore-snapshot':
      if (withCover) cancelNotificationNavigation();
      if (action.notification) markReadOptimistic(action.notification, target.restoreGeneration);
      void confirmSnapshotRestore(action.tap);
      return dispatched();
    case 'undo-config-change':
      if (withCover) cancelNotificationNavigation();
      if (action.notification) markReadOptimistic(action.notification, target.restoreGeneration);
      void confirmConfigUndo(action.tap);
      return dispatched();
    case 'judge-gate':
      if (action.notification) markReadOptimistic(action.notification, target.restoreGeneration);
      if (withCover) {
        openWithProgress(signal => openWaitingJudgeGate(signal));
        return true;
      }
      void openWaitingJudgeGate().catch(error => {
        showToast(`Could not open the waiting card: ${errorDetail(error)}`, 'error');
      });
      return dispatched();
    case 'view-notification':
      if (withCover) {
        openWithProgress(signal => viewNotification(action.id, target.restoreGeneration, signal));
        return true;
      }
      void viewNotification(action.id, target.restoreGeneration);
      return dispatched();
    case 'noop':
      return false;
  }
}

function dispatched(): boolean {
  repaintLandedContent();
  return true;
}

export interface InAppNotification {
  title: string;
  body: string;
  target: DeepLinkTarget;
}

export function presentInAppNotification({ title, body, target }: InAppNotification): PresenceOutcome {
  if (workspaceUnavailable()) return 'not_shown';
  const row = classifyInAppRow(target);

  if (row === 'shell_not_active') return 'not_shown';

  if (row === 'row1_auto_read') {
    if (target.notification) markReadOptimistic(target.notification);
    return 'auto_read';
  }

  if (!currentNotificationToasts()) return 'silenced';

  const resolved = resolveDeepLink(target);
  const notifId = target.notification ?? null;

  const individualCount = toasts.value
    .filter((t) => t.key?.startsWith(NOTIFICATION_TOAST_PREFIX)).length;

  if (overflowIsShowing() || individualCount >= MAX_INDIVIDUAL_TOASTS) {
    foldIntoOverflow(notifId);
    return 'shown';
  }

  const safeTitle = title.length > 0 ? title : 'Lucidos';
  const toastKey = notifId ? notificationToastKey(notifId) : undefined;

  let onClick: (() => void) | undefined;
  if (resolved.type !== 'noop') {
    let acted = false;
    onClick = () => {
      if (acted) return;
      acted = true;
      if (toastKey) dismissToast(toastKey);
      if (resolved.type === 'view-notification') {
        const id = resolved.id;
        const ensureRead = () => markReadOptimistic(id);
        void viewNotification(id).then(ensureRead, ensureRead);
      } else {
        dispatchDeepLink(target);
      }
    };
  }

  const [toastTitle, message] = body ? [safeTitle, body] : [undefined, safeTitle];
  showToast(message, 'info', { title: toastTitle, key: toastKey, onClick });
  return 'shown';
}

const foldedNotifications = workspaceSet<string>();
const anonymousFolds = workspaceState(() => 0);

function overflowIsShowing(): boolean {
  return toasts.value.some((t) => t.key === OVERFLOW_TOAST_KEY);
}

function foldIntoOverflow(notifId: string | null): void {
  if (!overflowIsShowing()) foldedNotifications.clear();
  foldedNotifications.add(notifId ?? `anonymous-${++anonymousFolds.current}`);
  showOverflowToast();
}

function unfoldFromOverflow(id: string): void {
  if (!overflowIsShowing()) {
    foldedNotifications.clear();
    return;
  }
  if (!foldedNotifications.delete(id)) return;
  if (foldedNotifications.size === 0) removeToast(OVERFLOW_TOAST_KEY);
  else showOverflowToast();
}

function showOverflowToast(): void {
  const count = foldedNotifications.size;
  const noun = count === 1 ? 'notification' : 'notifications';
  let opened = false;
  showToast(`+${count} more ${noun}`, 'info', {
    key: OVERFLOW_TOAST_KEY,
    onClick: () => {
      if (opened) return;
      opened = true;
      dismissToast(OVERFLOW_TOAST_KEY);
      switchMenuItem('notifications');
    },
  });
}


export function toastsToDrop(
  previous: readonly string[],
  current: readonly string[],
): string[] {
  const live = new Set(current);
  return previous.filter((id) => !live.has(id));
}

export function dropNotificationToast(id: string): void {
  removeToast(notificationToastKey(id));
  unfoldFromOverflow(id);
}

export function dropAllNotificationToasts(): void {
  for (const t of toasts.value) {
    if (t.key?.startsWith(NOTIFICATION_TOAST_PREFIX)) removeToast(t.key);
  }
  foldedNotifications.clear();
  removeToast(OVERFLOW_TOAST_KEY);
}

const lastUnreadIds = workspaceState<string[] | null>(() => null);

function reconcileToastsWithUnread(set: Loadable<Notification[]>): void {
  if (set.status !== 'loaded') return;
  const current = set.data.map((n) => n.id);
  const previous = lastUnreadIds.current;
  lastUnreadIds.current = current;
  if (previous === null) return;
  for (const id of toastsToDrop(previous, current)) dropNotificationToast(id);
}

const lifetimeInstalled = pageState(false);

export function installNotificationToastLifetime(): void {
  if (lifetimeInstalled.current) return;
  lifetimeInstalled.current = true;
  workspaceEffect(() => {
    const set = unreadNotifications.value;
    untracked(() => reconcileToastsWithUnread(set));
  });
}

export function _resetToastLifetimeForTesting(): void {
  lastUnreadIds.current = null;
  foldedNotifications.clear();
}
