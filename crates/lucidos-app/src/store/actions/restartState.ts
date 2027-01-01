import { dismissToast, restartRequired, restartGroups, engineRestarting, engineRestartNewVersion, engineStartedAt, type RestartGroup } from '../store';

export const RESTART_FAILURE_TOAST_KEY = 'restart-required';
export const RESTART_LS_KEY = 'lucidos-restart-required';

export const RESTART_GROUPS_LS_KEY = 'lucidos-restart-groups';
const LEGACY_RESTART_REASONS_LS_KEY = 'lucidos-restart-reasons';

export const RESTART_IN_FLIGHT_LS_KEY = 'lucidos-restart-in-flight';

interface RestartInFlight {
  startedAt: string | null;
  newVersion: boolean;
}

export function markRestartInFlight(newVersion: boolean): void {
  const payload: RestartInFlight = {
    startedAt: engineStartedAt.value,
    newVersion,
  };
  localStorage.setItem(RESTART_IN_FLIGHT_LS_KEY, JSON.stringify(payload));
}

export function clearRestartInFlight(): void {
  localStorage.removeItem(RESTART_IN_FLIGHT_LS_KEY);
}

function readRestartInFlight(): RestartInFlight | null {
  const raw = localStorage.getItem(RESTART_IN_FLIGHT_LS_KEY);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<RestartInFlight>;
    return {
      startedAt: typeof parsed.startedAt === 'string' ? parsed.startedAt : null,
      newVersion: parsed.newVersion === true,
    };
  } catch {
    localStorage.removeItem(RESTART_IN_FLIGHT_LS_KEY);
    return null;
  }
}

export function addRestartGroup(group: RestartGroup): void {
  const existing = restartGroups.value;
  const idx = existing.findIndex(g => g.threadId === group.threadId);
  if (idx === -1) {
    restartGroups.value = [...existing, group];
  } else {
    const merged: RestartGroup = {
      threadId: group.threadId,
      threadTitle: group.threadTitle,
      commits: dedupePreservingOrder([...existing[idx].commits, ...group.commits]),
    };
    const next = existing.slice();
    next[idx] = merged;
    restartGroups.value = next;
  }
  persistRestartGroups();
  restartRequired.value = true;
  syncRestartState();
}

function dedupePreservingOrder(items: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of items) {
    if (!seen.has(item)) {
      seen.add(item);
      out.push(item);
    }
  }
  return out;
}

function persistRestartGroups(): void {
  const groups = restartGroups.value;
  if (groups.length > 0) {
    localStorage.setItem(RESTART_GROUPS_LS_KEY, JSON.stringify(groups));
    localStorage.removeItem(LEGACY_RESTART_REASONS_LS_KEY);
  } else {
    localStorage.removeItem(RESTART_GROUPS_LS_KEY);
  }
}

export function syncRestartState(): void {
  if (engineRestarting.value) {
    if (restartRequired.value) localStorage.setItem(RESTART_LS_KEY, 'true');
    return;
  }
  if (restartRequired.value) {
    localStorage.setItem(RESTART_LS_KEY, 'true');
  } else {
    localStorage.removeItem(RESTART_LS_KEY);
    restartGroups.value = [];
    persistRestartGroups();
    dismissToast(RESTART_FAILURE_TOAST_KEY);
  }
}

function restoreRestartGroupsFromStorage(): void {
  try {
    const saved = localStorage.getItem(RESTART_GROUPS_LS_KEY);
    if (saved) restartGroups.value = JSON.parse(saved) as RestartGroup[];
  } catch {
    localStorage.removeItem(RESTART_GROUPS_LS_KEY);
  }
}

export function restoreRestartState(): void {
  localStorage.removeItem(LEGACY_RESTART_REASONS_LS_KEY);

  const inFlight = readRestartInFlight();
  if (inFlight) {
    restoreRestartGroupsFromStorage();
    restartRequired.value = true;
    engineRestartNewVersion.value = inFlight.newVersion;
    engineRestarting.value = true;
    engineStartedAt.value = inFlight.startedAt;
    return;
  }

  if (localStorage.getItem(RESTART_LS_KEY) === 'true') {
    restoreRestartGroupsFromStorage();
    restartRequired.value = true;
    syncRestartState();
  }
}
