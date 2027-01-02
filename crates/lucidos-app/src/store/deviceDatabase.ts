
import { peerClient, peerScopedKey } from '../../../../packages/lucidos-sdk/src/_peerScope';
import { postClientLog } from '../utils/clientLog';
import { inRun, onRunEnd, pageTimeout, runSignal, runTimeout, whileRun } from './workspaceRun';
import { pageOwned, pageSetup } from './workspaceState';

export const DEVICE_DATABASE_STALL_MS = 5_000;

export const DEVICE_DATABASE_MAX_STALL_MS = 80_000;

export const BOUNDED = { bounded: true } as const;

export class DeviceDatabaseStalledError extends Error {
  constructor(readonly database: string, readonly step: 'open' | 'transaction') {
    super(`The device database "${database}" did not answer its ${step} in time`);
    this.name = 'DeviceDatabaseStalledError';
  }
}

export class DeviceDatabaseReleasedError extends Error {
  constructor(readonly database: string) {
    super(`The device database "${database}" was released when the page hid`);
    this.name = 'DeviceDatabaseReleasedError';
  }
}

export function rerunWhenPageShows(error: unknown, run: () => void): boolean {
  if (!(error instanceof DeviceDatabaseReleasedError)) return false;
  window.addEventListener('pageshow', whileRun(run), { once: true });
  return true;
}

interface OpenTransaction {
  database: string;
  mode: IDBTransactionMode;
  bounded: boolean;
  startedAt: number;
  release(): void;
}

const openTransactions = pageOwned(new Set<OpenTransaction>());
const openConnections = pageOwned(new Map<Promise<IDBDatabase>, () => void>());

export function releaseDeviceConnections(): void {
  for (const release of [...openConnections.values()]) release();
}

/** Called on `pagehide`. iOS can freeze or replace the page right after, and
 *  a transaction it left open blocks the next page's transactions on the same
 *  store. Unbounded writes hold user work, so they finish rather than abort.
 *  The log names what was open, to confirm that holder on a real device
 *  (docs/temporary-measures.md § Device storage release log). */
export function releaseDeviceDatabases(): void {
  if (openTransactions.size > 0) {
    const now = Date.now();
    postClientLog('device-database', 'released_on_hide', { transactions: [...openTransactions].map((t) => ({
      database: t.database, mode: t.mode, bounded: t.bounded, age_ms: now - t.startedAt,
    })) });
  }
  for (const transaction of [...openTransactions]) transaction.release();
  releaseDeviceConnections();
}

pageSetup(() => {
  if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return;
  window.addEventListener('pagehide', releaseDeviceDatabases);
});

export function awaitQueuedWrites(writes: Promise<void>, database: string): Promise<void> {
  return inRun(new Promise((resolve, reject) => {
    const stall = runTimeout(() => reject(new DeviceDatabaseStalledError(database, 'transaction')), DEVICE_DATABASE_STALL_MS);
    void writes.then(resolve, reject).finally(() => clearTimeout(stall));
  }));
}

export const UNSENT_MESSAGES_DATABASE = 'lucidos-unsent-messages';
export const PENDING_UPLOADS_DATABASE = 'lucidos-pending-uploads';

export function deviceDatabaseName(
  base: string,
  workspaceId: string | null,
  peer: string | null = peerClient(),
): string {
  return peerScopedKey(workspaceId === null ? base : `${base}:${workspaceId}`, peer);
}

export interface DeviceDatabase {
  transact<T>(
    storeName: string | string[],
    mode: IDBTransactionMode,
    body: (store: IDBObjectStore) => IDBRequest<T> | void,
    options?: { bounded?: boolean },
  ): Promise<T | undefined>;
}

export function openDeviceDatabase(name: string, createStores: (db: IDBDatabase, transaction: IDBTransaction) => void, version = 1): DeviceDatabase {
  let opening: Promise<IDBDatabase> | null = null;
  let stallMs = DEVICE_DATABASE_STALL_MS;
  const retired = new WeakSet<IDBDatabase>();

  function forget(attempt: Promise<IDBDatabase>): void {
    if (opening === attempt) opening = null;
    openConnections.delete(attempt);
  }

  function retire(attempt: Promise<IDBDatabase>, db: IDBDatabase): void {
    forget(attempt);
    retired.add(db);
    db.close();
  }

  function onStall(fire: () => boolean): ReturnType<typeof setTimeout> {
    return pageTimeout(() => {
      if (fire()) stallMs = Math.min(stallMs * 2, DEVICE_DATABASE_MAX_STALL_MS);
    }, stallMs);
  }

  function open(): Promise<IDBDatabase> {
    if (opening) return opening;
    let stalled = false;
    const attempt = new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open(name, version);
      const stall = onStall(() => {
        stalled = true;
        reject(new DeviceDatabaseStalledError(name, 'open'));
        return true;
      });
      req.onupgradeneeded = () => createStores(req.result, req.transaction!);
      req.onblocked = () => postClientLog('device-database', 'open_blocked', { name });
      req.onsuccess = () => {
        clearTimeout(stall);
        const db = req.result;
        if (stalled) {
          db.close();
          return;
        }
        db.onversionchange = () => retire(attempt, db);
        db.onclose = () => retire(attempt, db);
        resolve(db);
      };
      req.onerror = () => {
        clearTimeout(stall);
        reject(req.error);
      };
    });
    opening = attempt;
    openConnections.set(attempt, () => {
      forget(attempt);
      attempt.then((db) => retire(attempt, db), () => {});
    });
    attempt.catch(() => forget(attempt));
    return attempt;
  }

  const transact: DeviceDatabase['transact'] = async (storeName, mode, body, options) => {
    const signal = options?.bounded ? runSignal() : null;
    signal?.throwIfAborted();
    let attempt: Promise<IDBDatabase>;
    let db: IDBDatabase;
    do {
      attempt = open();
      db = await attempt;
      signal?.throwIfAborted();
    } while (retired.has(db));
    return new Promise((resolve, reject) => {
      const tx = db.transaction(storeName, mode);
      const req = body(tx.objectStore(typeof storeName === 'string' ? storeName : storeName[0]));
      const stalledError = new DeviceDatabaseStalledError(name, 'transaction');
      let stalled = false;
      let released = false;
      let unregisterEnd = () => {};
      const cleanup = () => {
        unregisterEnd();
        clearTimeout(stall);
        openTransactions.delete(entry);
      };
      const entry: OpenTransaction = { database: name, mode, bounded: signal !== null, startedAt: Date.now(), release: () => {
        if (!entry.bounded) return;
        cleanup();
        released = true;
        try {
          tx.abort();
        } catch {
        }
        retire(attempt, db);
        reject(new DeviceDatabaseReleasedError(name));
      } };
      openTransactions.add(entry);
      const giveUp = () => {
        cleanup();
        retire(attempt, db);
        reject(stalledError);
        return true;
      };
      let stall = options?.bounded
        ? onStall(() => {
          stalled = true;
          try {
            tx.abort();
          } catch {
            stalled = false;
            stall = onStall(giveUp);
            return false;
          }
          return giveUp();
        })
        : undefined;
      tx.oncomplete = () => {
        cleanup();
        resolve(req ? req.result : undefined);
      };
      tx.onerror = () => {
        cleanup();
        reject(tx.error);
      };
      tx.onabort = () => {
        cleanup();
        reject(released ? new DeviceDatabaseReleasedError(name)
          : stalled ? stalledError : tx.error ?? new DOMException('The write was aborted', 'AbortError'));
      };
      if (signal) unregisterEnd = onRunEnd(entry.release);
    });
  };

  return {
    // INVARIANT: An unbounded write answers after its run too, or the queue that holds user work would stop there.
    transact: (storeName, mode, body, options) => {
      const answer = transact(storeName, mode, body, options);
      return options?.bounded ? inRun(answer) : answer;
    },
  };
}
