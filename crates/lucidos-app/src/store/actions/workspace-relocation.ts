import { workspaceMap, workspaceSet } from '../workspaceState';
import { effect, untracked } from '@preact/signals';
import { retryWorkspaceRelocation, type WorkspaceStatus } from '../../api/client/control';
import { relocationCardMessage } from '../../utils/workspaceRelocation';
import { removeToast, showToast, toasts } from '../store';
import { peerWorkspaces } from './app-badge';

const KEY_PREFIX = 'workspace-relocation:';
const shownMessages = workspaceMap<string, string>();
const retrying = workspaceSet<string>();

function onScreen(key: string): boolean {
  return toasts.value.some((t) => t.key === key);
}

function showCard(w: WorkspaceStatus, message: string): void {
  const key = KEY_PREFIX + w.id;
  showToast(message, 'warning', {
    key,
    spinning: retrying.has(w.id),
    action: { label: 'Retry move', onClick: () => retryMove(w, message) },
  });
  if (onScreen(key)) shownMessages.set(key, message);
}

async function retryMove(w: WorkspaceStatus, message: string): Promise<void> {
  if (retrying.has(w.id)) return;
  retrying.add(w.id);
  showCard(w, message);
  try {
    await retryWorkspaceRelocation(w.id);
  } catch (e) {
    showToast(`Workspace "${w.name}" still could not move: ${e instanceof Error ? e.message : String(e)}`, 'error');
  } finally {
    retrying.delete(w.id);
    const key = KEY_PREFIX + w.id;
    if (onScreen(key)) showCard(w, shownMessages.get(key) ?? message);
  }
}

export function syncRelocationCards(rows: readonly WorkspaceStatus[]): void {
  const wanted = new Map<string, [WorkspaceStatus, string]>();
  for (const w of rows) {
    const message = relocationCardMessage(w);
    if (message) wanted.set(KEY_PREFIX + w.id, [w, message]);
  }
  for (const key of [...shownMessages.keys()]) {
    if (wanted.has(key)) continue;
    shownMessages.delete(key);
    removeToast(key);
  }
  for (const [key, [w, message]] of wanted) {
    const dismissed = shownMessages.get(key) === message && !onScreen(key);
    if (!dismissed) showCard(w, message);
  }
}

export function startRelocationCards(): () => void {
  return effect(() => {
    const rows = peerWorkspaces.value;
    untracked(() => syncRelocationCards(rows));
  });
}
