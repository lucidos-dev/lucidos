
import { useSignal } from '@preact/signals';
import type { WorkspaceOpenings } from '../../hooks/useWorkspaceOpening';
import { peerWorkspaces, remotePeerWorkspaces } from '../../store/actions/app-badge';
import { switchMenuItem } from '../../store/actions/menu';
import { showToast, unreadCount, visibleWorkspaceName } from '../../store/store';
import { parseWorkspaceRoute, REMOTE_GATEWAY, WORKSPACE_ID } from '../../utils/basePath';
import { notifyRows, type NotifyRow, type NotifyRowsInput } from '../../utils/notificationRows';
export { notifyRows } from '../../utils/notificationRows';
export type { NotifyRow } from '../../utils/notificationRows';
import { errorDetail } from '../../utils/errorDetail';
import {
  alternateOpenMode,
  middleClickActivates,
  middleClickHandler,
  openModeForClick,
  openWorkspaceIn,
  type WorkspaceOpenMode,
} from '../../utils/workspaceWindow';
import { BellIcon } from '../shared/icons';
import { workspaceActionRow } from './WorkspaceActionRow';
import { OpeningLabel, workspaceClientMismatchDialog } from './WorkspaceSwitcher';
import { GlyphBadge } from '../shared/GlyphBadge';
import { countLabel } from './unreadCountLabel';
import { openRemoteInPlace } from '../../utils/remoteWorkspaceOpen';

const NOTIFY_ACTION_INDENT = 'brand-menu-ws-action-under-icon';

export interface NotificationsGroupProps extends NotifyRowsInput {
  onOpenOwn: () => void;
  onActivatePeer: (row: NotifyRow, e: MouseEvent) => void;
  contextId: string | null;
  onContext: (id: string | null) => void;
  onAlternate: (row: NotifyRow, mode: WorkspaceOpenMode) => void;
  openingRoute?: string;
  openingShown?: boolean;
}

function rowAlternate(row: NotifyRow, currentId: string | null): WorkspaceOpenMode | null {
  if (row.isSelf || row.id === null) return null;
  return alternateOpenMode(row.state, currentId, row.id);
}

function notifyRow(row: NotifyRow, props: NotificationsGroupProps) {
  const label = row.count === 1
    ? `1 unread notification in ${row.name}`
    : `${row.count} unread notifications in ${row.name}`;
  const opening = row.id === props.openingRoute;
  const activate = (e: MouseEvent) => {
    if (row.isSelf) props.onOpenOwn();
    else props.onActivatePeer(row, e);
  };
  const aux = !row.isSelf && middleClickActivates(row.state)
    ? { onAuxClick: middleClickHandler(activate) }
    : {};
  return (
    <button
      type="button"
      class="brand-menu-item brand-menu-notif-row"
      role="menuitem"
      aria-label={label}
      aria-busy={opening || undefined}
      aria-disabled={opening || undefined}
      onClick={activate}
      {...aux}
      onContextMenu={(e: MouseEvent) => { e.preventDefault(); props.onContext(row.id); }}
      key={`notif:${row.id ?? ''}`}
    >
      <BellIcon />
      <span class="brand-menu-ws-name">{row.name}</span>
      {opening && props.openingShown && <OpeningLabel />}
      <GlyphBadge class="brand-menu-ws-badge" aria-hidden="true">{countLabel(row.count)}</GlyphBadge>
    </button>
  );
}

export function notificationsMenuGroup(props: NotificationsGroupProps) {
  const rows = notifyRows(props);
  if (rows.length === 0) return null;
  return (
    <>
      <div class="brand-menu-notif-group" role="group" aria-label="Unread notifications">
        {rows.flatMap((row) => {
          const mode = rowAlternate(row, props.ownId);
          return [
            notifyRow(row, props),
            row.id !== null && workspaceActionRow({
              open: row.id === props.contextId,
              id: row.id,
              name: row.name,
              mode,
              indentClass: NOTIFY_ACTION_INDENT,
              onActivate: (m) => props.onAlternate(row, m),
            }),
          ];
        })}
      </div>
      <div class="brand-menu-separator" role="separator" />
    </>
  );
}

export function NotificationsMenuGroup({ onClose, opening }: { onClose: () => void; opening: WorkspaceOpenings }) {
  const contextId = useSignal<string | null>(null);

  async function openReadyRemote(route: string, report: (error: unknown) => void): Promise<void> {
    const attempt = opening.begin(route);
    if (!attempt) return;
    try {
      const mismatch = await openRemoteInPlace(route, attempt, 'notifications');
      if (attempt.signal.aborted) return;
      if (!mismatch) {
        attempt.releaseAfterNavigation();
        return;
      }
      if (!await workspaceClientMismatchDialog.preload()) {
        if (!attempt.signal.aborted) opening.clear();
        return;
      }
      if (attempt.signal.aborted) return;
      opening.clear();
      onClose();
      await workspaceClientMismatchDialog.get().showWorkspaceClientMismatch(mismatch).catch(report);
    } catch (e) {
      if (attempt.signal.aborted) return;
      opening.clear();
      report(e);
    }
  }

  const open = (row: NotifyRow, mode: WorkspaceOpenMode) => {
    const route = row.id;
    if (!route || opening.blocked()) return;
    contextId.value = null;
    const report = (e: unknown) => showToast(`Could not open ${row.name}: ${errorDetail(e)}`, 'error');
    if (mode === 'in-place' && row.state === 'healthy' && parseWorkspaceRoute(route)?.gateway) {
      void openReadyRemote(route, report);
      return;
    }
    onClose();
    void openWorkspaceIn(mode, route, 'notifications').catch(report);
  };

  return notificationsMenuGroup({
    peers: peerWorkspaces.value,
    remotePeers: remotePeerWorkspaces.value,
    ownUnread: unreadCount.value,
    ownId: WORKSPACE_ID,
    ownName: visibleWorkspaceName.value
      ? visibleWorkspaceName.value + (REMOTE_GATEWAY ? ` @${REMOTE_GATEWAY}` : '')
      : null,
    onOpenOwn: () => { onClose(); switchMenuItem('notifications'); },
    onActivatePeer: (row, e) => {
      const mode = openModeForClick(e);
      if (mode !== null) open(row, mode);
    },
    contextId: contextId.value,
    onContext: (id) => { contextId.value = id; },
    onAlternate: open,
    openingRoute: opening.state.value?.route,
    openingShown: opening.state.value?.shown,
  });
}
