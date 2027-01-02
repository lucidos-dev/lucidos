import { workspaceState } from './workspaceState';
import { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, removeWindowItem } from '../utils/windowStorage';
import { notificationDetailPending, panelOverlay } from './store';

const startupDrain = workspaceState<Promise<void> | null>(() => null);
const suppressed = workspaceState(() => false);

export function clearPersistedPanels(): void {
  removeWindowItem(OPEN_APP_KEY);
  removeWindowItem(OPEN_FILE_PREVIEW_KEY);
}

export function suppressPersistedPanelRestore(destination: 'app' | 'other'): void {
  suppressed.current = true;
  if (destination === 'other') clearPersistedPanels();
}

export function waitToRestorePanelsUntil(drain: Promise<void>): void {
  startupDrain.current = drain;
  void drain.then(() => {
    if (startupDrain.current === drain) startupDrain.current = null;
  });
}

export function isPersistedPanelRestoreSuppressed(): boolean {
  return suppressed.current;
}

export function pendingPersistedPanelDrain(): Promise<void> | null {
  return startupDrain.current;
}

export function canRestorePersistedPanel(): boolean {
  return !suppressed.current && !panelOverlay.peek() && !notificationDetailPending.peek();
}

export function restorePersistedPanel(restore: () => void): void {
  const restoreIfUnoccupied = () => { if (canRestorePersistedPanel()) restore(); };
  if (startupDrain.current) void startupDrain.current.then(restoreIfUnoccupied);
  else restoreIfUnoccupied();
}
