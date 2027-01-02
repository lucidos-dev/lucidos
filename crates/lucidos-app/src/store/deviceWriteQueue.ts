import { pageOwned } from './workspaceState';

const pending = pageOwned(new Map<string, Promise<void>>());

export function pendingDeviceWrites(database: string): Promise<void> {
  return pending.get(database) ?? Promise.resolve();
}

export function queueDeviceWrite(
  database: string,
  write: () => Promise<void>,
  onFailure: (error: unknown) => void,
): void {
  const next = pendingDeviceWrites(database).then(write).catch(onFailure);
  pending.set(database, next);
  const release = () => { if (pending.get(database) === next) pending.delete(database); };
  void next.then(release, release);
}
