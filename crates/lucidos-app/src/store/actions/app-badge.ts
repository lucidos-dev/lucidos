import { closeWithRun, inRun, whileRun } from '../workspaceRun';
import { workspaceOwned, workspaceSignal, workspaceState } from '../workspaceState';

import { computed, effect, untracked } from '@preact/signals';
import { unreadCount } from '../store';
import { gapRefreshedVersion } from '../eventGap';
import { IS_PICKER, WORKSPACE_ID } from '../../utils/basePath';
import { isTauri } from '../../utils/platform';
import { setDockBadge } from '../../utils/tauri';
import { listRemoteWorkspaces, listWorkspaces, type WorkspaceReadOptions, type WorkspaceStatus } from '../../api/client/control';
import { computeUnreadBadgeTotal } from '../../utils/notificationRows';
import { mergeRemoteListings, type RemoteGatewayView } from '../../utils/remoteWorkspaces';

export const BADGE_EVENTS_URL = '/~/api/v1/control/badge-events';

const badgeGapVersion = workspaceOwned(gapRefreshedVersion());

type BadgingNavigator = Navigator & {
  setAppBadge?: (count?: number) => Promise<void>;
  clearAppBadge?: () => Promise<void>;
};

export function applyAppBadge(count: number): void {
  const nav = navigator as BadgingNavigator;
  if (typeof nav.setAppBadge !== 'function') return;
  if (count > 0) {
    nav.setAppBadge(count).catch(() => {});
  } else {
    nav.clearAppBadge?.().catch(() => {});
  }
}

export const peerWorkspaces = workspaceSignal<WorkspaceStatus[]>(() => []);

export const remotePeerWorkspaces = workspaceSignal<RemoteGatewayView[]>(() => []);

const refreshSeq = workspaceState(() => 0);

const remoteRefreshSeq = workspaceState(() => 0);

function badgesEveryWorkspace(): boolean {
  return WORKSPACE_ID !== null;
}

export const unreadBadgeTotal = computed(() =>
  computeUnreadBadgeTotal({
    peers: peerWorkspaces.value,
    remotePeers: remotePeerWorkspaces.value,
    ownUnread: unreadCount.value,
    ownId: WORKSPACE_ID,
    ownName: null,
  }),
);

export const crossWorkspaceUnreadTotal = unreadBadgeTotal;

export const notificationsMenuUnreadTotal = unreadBadgeTotal;

export async function refreshOtherWorkspacesUnread(options?: WorkspaceReadOptions): Promise<void> {
  if (IS_PICKER || !badgesEveryWorkspace()) return;
  await Promise.all([refreshLocalPeers(options), refreshRemotePeers(options)]);
}

async function refreshLocalPeers(options?: WorkspaceReadOptions): Promise<void> {
  const seq = ++refreshSeq.current;
  let rows: WorkspaceStatus[];
  try {
    rows = await inRun(listWorkspaces(options));
  } catch (e) {
    console.warn('[app-badge] cross-workspace unread refresh failed; keeping the last total', e);
    return;
  }
  if (seq !== refreshSeq.current) return;
  peerWorkspaces.value = rows;
  syncWorkspaceAppBadge();
}

async function refreshRemotePeers(options?: WorkspaceReadOptions): Promise<void> {
  const seq = ++remoteRefreshSeq.current;
  try {
    const listings = await inRun(listRemoteWorkspaces(options));
    if (seq !== remoteRefreshSeq.current) return;
    remotePeerWorkspaces.value = mergeRemoteListings(remotePeerWorkspaces.value, listings);
    syncWorkspaceAppBadge();
  } catch (e) {
    console.warn('[app-badge] remote workspace unread refresh failed; keeping the last rows', e);
  }
}

export function syncWorkspaceAppBadge(): void {
  if (IS_PICKER) return;
  const total = unreadBadgeTotal.value;
  if (isTauri()) {
    setDockBadge(total);
    return;
  }
  applyAppBadge(total);
}

interface BadgeEventFrame {
  type?: string;
}

export function startCrossWorkspaceBadgeEvents(): () => void {
  if (IS_PICKER || !badgesEveryWorkspace()) return () => {};

  const fresh = { fresh: true };
  const es = typeof EventSource === 'function' ? closeWithRun(new EventSource(BADGE_EVENTS_URL)) : null;
  if (es) {
    es.onmessage = whileRun((event: MessageEvent) => {
      let frame: BadgeEventFrame;
      try {
        frame = JSON.parse(String(event.data)) as BadgeEventFrame;
      } catch {
        return;
      }
      switch (frame.type) {
        case 'StreamHello':
        case 'Lagged':
          void refreshOtherWorkspacesUnread(fresh);
          break;
        case 'LocalChanged':
          void refreshLocalPeers(fresh);
          break;
        case 'RemoteChanged':
          void refreshRemotePeers(fresh);
          break;
      }
    });
  } else {
    void refreshOtherWorkspacesUnread({ fresh: false });
  }

  let initialGap = true;
  const stopGap = effect(() => {
    void badgeGapVersion.value;
    if (initialGap) {
      initialGap = false;
      return;
    }
    untracked(() => {
      void refreshOtherWorkspacesUnread(fresh);
    });
  });

  return () => {
    stopGap();
    es?.close();
  };
}
