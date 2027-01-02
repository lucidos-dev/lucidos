import { untracked } from '@preact/signals';
import { pageState, workspaceEffect, workspaceSignal } from './workspaceState';
import { pushOverlay, removeOverlay } from './overlayStack';
import { drawerGrouping } from './store';

const OVERLAY_ID = 'thread-filter-panel';

const PANEL_OPEN_KEY = 'lucidos-thread-filter-panel-open';

export const threadFilterPanelOpen = workspaceSignal(() => localStorage.getItem(PANEL_OPEN_KEY) === 'true');

function setPanelOpen(open: boolean): void {
  threadFilterPanelOpen.value = open;
  if (open) localStorage.setItem(PANEL_OPEN_KEY, 'true');
  else localStorage.removeItem(PANEL_OPEN_KEY);
  syncEscapeRegistration();
}

const paneVisible = pageState(true);

export function setThreadFilterPaneVisible(visible: boolean): void {
  paneVisible.current = visible;
  syncEscapeRegistration();
}

function syncEscapeRegistration(): void {
  if (threadFilterPanelOpen.value && paneVisible.current) {
    pushOverlay({ id: OVERLAY_ID, dismiss: closeThreadFilterPanel, hasPanel: false });
  } else {
    removeOverlay(OVERLAY_ID);
  }
}

workspaceEffect(() => untracked(syncEscapeRegistration));

function canOpen(): boolean {
  return drawerGrouping.value === 'folders';
}

export function openThreadFilterPanel(): void {
  if (canOpen()) setPanelOpen(true);
}

export function closeThreadFilterPanel(): void {
  setPanelOpen(false);
}

export function toggleThreadFilterPanel(): void {
  setPanelOpen(!threadFilterPanelOpen.value && canOpen());
}
