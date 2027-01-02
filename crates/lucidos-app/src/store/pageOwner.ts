
import { WORKSPACE_ID } from '../utils/basePath';
import { generateUuid } from '../utils/uuid';
import { PENDING_UPLOADS_DATABASE, deviceDatabaseName } from './deviceDatabase';
import { inRun, runLock } from './workspaceRun';
import { workspaceReset, workspaceState } from './workspaceState';

const ownerLockPrefix = () => `${deviceDatabaseName(PENDING_UPLOADS_DATABASE, WORKSPACE_ID)}:owner:`;

// INVARIANT: Each run owns its work under a new id, so a later run recovers it like work from a closed page.
export let pageOwnerId = generateUuid();
export let PAGE_OWNER_LOCK_PREFIX = ownerLockPrefix();
workspaceReset(() => {
  pageOwnerId = generateUuid();
  PAGE_OWNER_LOCK_PREFIX = ownerLockPrefix();
});

const lockState = workspaceState<'unrequested' | 'requested' | 'held' | 'unavailable'>(() => 'unrequested');

export function holdPageOwnerLock(): void {
  if (lockState.current !== 'unrequested' || typeof navigator === 'undefined' || !navigator.locks) return;
  lockState.current = 'requested';
  const unavailable = (err: unknown) => {
    lockState.current = 'unavailable';
    console.warn('page owner: could not hold the owner lock', err);
  };
  try {
    void runLock(PAGE_OWNER_LOCK_PREFIX + pageOwnerId, {}, () => {
      lockState.current = 'held';
      return new Promise<never>(() => {});
    }).then(() => unavailable(new Error('owner lock released')), unavailable);
  } catch (err) { unavailable(err); }
}

export async function liveOwnerIds(): Promise<ReadonlySet<string> | null> {
  if (typeof navigator === 'undefined' || !navigator.locks) return null;
  holdPageOwnerLock();
  let snapshot: LockManagerSnapshot;
  try { snapshot = await inRun(navigator.locks.query()); }
  catch { return null; }
  if (lockState.current !== 'held') return null;
  const locks = [...(snapshot.held ?? []), ...(snapshot.pending ?? [])];
  const owners = new Set<string>();
  for (const lock of locks) {
    if (lock.name?.startsWith(PAGE_OWNER_LOCK_PREFIX)) owners.add(lock.name.slice(PAGE_OWNER_LOCK_PREFIX.length));
  }
  return owners;
}

export function ownedByAnotherLiveTab(ownerId: string, liveOwners: ReadonlySet<string> | null): boolean {
  return ownerId !== pageOwnerId && liveOwners?.has(ownerId) === true;
}
