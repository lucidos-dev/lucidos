import { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, removeWindowItem } from '../utils/windowStorage';
import { notificationDetailPending, panelOverlay } from './store';

let startupDrain: Promise<void> | null = null;
let suppressed = false;

export function clearPersistedPanels(): void {
  removeWindowItem(OPEN_APP_KEY);
  removeWindowItem(OPEN_FILE_PREVIEW_KEY);
}

export function suppressPersistedPanelRestore(destination: 'app' | 'other'): void {
  suppressed = true;
  if (destination === 'other') clearPersistedPanels();
}

export function waitToRestorePanelsUntil(drain: Promise<void>): void {
  startupDrain = drain;
  void drain.then(() => {
    if (startupDrain === drain) startupDrain = null;
  });
}

export function isPersistedPanelRestoreSuppressed(): boolean {
  return suppressed;
}

export function pendingPersistedPanelDrain(): Promise<void> | null {
  return startupDrain;
}

export function canRestorePersistedPanel(): boolean {
  return !suppressed && !panelOverlay.peek() && !notificationDetailPending.peek();
}

export function restorePersistedPanel(restore: () => void): void {
  const restoreIfUnoccupied = () => { if (canRestorePersistedPanel()) restore(); };
  if (startupDrain) void startupDrain.then(restoreIfUnoccupied);
  else restoreIfUnoccupied();
}
