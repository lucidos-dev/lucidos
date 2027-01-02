import { workspaceSignal } from './workspaceState';

export const activeChangeApplyIds = workspaceSignal<ReadonlyMap<string, string | null>>(() => new Map());

export const singleApplyRequests = workspaceSignal<ReadonlySet<string>>(() => new Set());

export function markChangeApplyActive(changeId: string, threadId: string | null = null): void {
  const current = activeChangeApplyIds.value;
  if (current.has(changeId) && (threadId === null || current.get(changeId) === threadId)) return;
  const next = new Map(current);
  next.set(changeId, threadId ?? current.get(changeId) ?? null);
  activeChangeApplyIds.value = next;
}

export function clearChangeApplyActive(changeId: string): void {
  if (!activeChangeApplyIds.value.has(changeId)) return;
  const next = new Map(activeChangeApplyIds.value);
  next.delete(changeId);
  activeChangeApplyIds.value = next;
}

export function setServerApplyingChangeIds(
  ids: readonly string[] | undefined,
  pendingIds?: ReadonlySet<string>,
): void {
  const prev = activeChangeApplyIds.value;
  if (ids === undefined) {
    if (!pendingIds || prev.size === 0) return;
    const next = new Map<string, string | null>();
    for (const [id, threadId] of prev) {
      if (pendingIds.has(id)) next.set(id, threadId);
    }
    if (next.size === prev.size) return;
    activeChangeApplyIds.value = next;
    return;
  }
  const next = new Map<string, string | null>();
  for (const id of ids) next.set(id, prev.get(id) ?? null);
  if (next.size === prev.size && [...next.keys()].every((id) => prev.has(id))) return;
  activeChangeApplyIds.value = next;
}

export function markSingleApplyInFlight(changeId: string): void {
  if (singleApplyRequests.value.has(changeId)) return;
  singleApplyRequests.value = new Set([...singleApplyRequests.value, changeId]);
}

export function clearSingleApplyInFlight(changeId: string): void {
  if (!singleApplyRequests.value.has(changeId)) return;
  const next = new Set(singleApplyRequests.value);
  next.delete(changeId);
  singleApplyRequests.value = next;
}

export function _resetChangeApplyStateForTesting(): void {
  activeChangeApplyIds.value = new Map();
  singleApplyRequests.value = new Set();
}
