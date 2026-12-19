
import { computed, effect, signal, untracked } from '@preact/signals';
import { unreadCount } from '../store';
import { gapRefreshedVersion } from '../eventGap';
import { IS_PICKER, WORKSPACE_ID } from '../../utils/basePath';
import { isTauri } from '../../utils/platform';
import { setDockBadge } from '../../utils/tauri';
import { listRemoteWorkspaces, listWorkspaces, type WorkspaceStatus } from '../../api/client/control';
import { computeUnreadBadgeTotal } from '../../utils/notificationRows';
import { mergeRemoteListings, type RemoteGatewayView } from '../../utils/remoteWorkspaces';

export const BADGE_EVENTS_URL = '/~/api/v1/control/badge-events';

const badgeGapVersion = gapRefreshedVersion();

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

export const peerWorkspaces = signal<WorkspaceStatus[]>([]);

export const remotePeerWorkspaces = signal<RemoteGatewayView[]>([]);

let refreshSeq = 0;

let remoteRefreshSeq = 0;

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

export async function refreshOtherWorkspacesUnread(): Promise<void> {
  if (IS_PICKER || !badgesEveryWorkspace()) return;
  await Promise.all([refreshLocalPeers(), refreshRemotePeers()]);
}

async function refreshLocalPeers(): Promise<void> {
  const seq = ++refreshSeq;
  let rows: WorkspaceStatus[];
  try {
    rows = await listWorkspaces();
  } catch (e) {
    console.warn('[app-badge] cross-workspace unread refresh failed; keeping the last total', e);
    return;
  }
  if (seq !== refreshSeq) return;
  peerWorkspaces.value = rows;
  syncWorkspaceAppBadge();
}

async function refreshRemotePeers(): Promise<void> {
  const seq = ++remoteRefreshSeq;
  try {
    const listings = await listRemoteWorkspaces();
    if (seq !== remoteRefreshSeq) return;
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

  const es = typeof EventSource === 'function' ? new EventSource(BADGE_EVENTS_URL) : null;
  if (es) {
    es.onmessage = (event: MessageEvent) => {
      let frame: BadgeEventFrame;
      try {
        frame = JSON.parse(String(event.data)) as BadgeEventFrame;
      } catch {
        return;
      }
      switch (frame.type) {
        case 'StreamHello':
        case 'Lagged':
          void refreshOtherWorkspacesUnread();
          break;
        case 'LocalChanged':
          void refreshLocalPeers();
          break;
        case 'RemoteChanged':
          void refreshRemotePeers();
          break;
      }
    };
  } else {
    void refreshOtherWorkspacesUnread();
  }

  let initialGap = true;
  const stopGap = effect(() => {
    void badgeGapVersion.value;
    if (initialGap) {
      initialGap = false;
      return;
    }
    untracked(() => {
      void refreshOtherWorkspacesUnread();
    });
  });

  return () => {
    stopGap();
    es?.close();
  };
}
