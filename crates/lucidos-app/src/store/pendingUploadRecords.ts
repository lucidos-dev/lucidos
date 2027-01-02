
import { sourceGeneration, type RestoreSourceOrigin } from '../utils/restoreSourceGeneration';
import type { UploadSendIntent } from './uploadSendIntents';
import { pendingDeviceWrites, queueDeviceWrite } from './deviceWriteQueue';
import { inRun, whileRun } from './workspaceRun';
import { workspaceMap, workspaceSignal, workspaceState } from './workspaceState';
import { WORKSPACE_ID } from '../utils/basePath';
import { PENDING_UPLOADS_DATABASE, awaitQueuedWrites, deviceDatabaseName } from './deviceDatabase';
import { createIndexedDbBackend } from './pendingUploadBackend';
export { createMemoryPendingUploadBackend } from './pendingUploadBackend';
import { createMemoryPendingUploadBackend } from './pendingUploadBackend';
import type { StoredUploadSource } from './pendingUploadSource';
import { pageOwnerId } from './pageOwner';
import { showToast } from './store';

export interface PendingUploadRecord extends RestoreSourceOrigin {
  localId: string;
  threadId: string;
  name: string;
  mime: string;
  bytes: ArrayBuffer;
  migratedBytes?: true;
  size: number;
  createdAt: number;
  ownerId: string;
  landedHash?: string;
  transcodedLandedHash?: string;
}

export interface QueuedUploadSendRecord extends RestoreSourceOrigin {
  threadId: string;
  intent: UploadSendIntent;
  ownerId: string;
  localIds: string[];
  text: string;
}

export type QueuedUploadSendSnapshot = Pick<QueuedUploadSendRecord, 'localIds' | 'text'>;

type UploadPatch = Partial<Pick<PendingUploadRecord, 'landedHash' | 'transcodedLandedHash' | 'ownerId'>>;

export interface PendingUploadBackend {
  putUpload(record: PendingUploadRecord): Promise<void>;
  replaceUpload(record: PendingUploadRecord): Promise<void>;
  patchUpload(localId: string, patch: UploadPatch): Promise<void>;
  deleteUpload(localId: string): Promise<void>;
  listUploadHistory(): Promise<StoredUploadSource[]>;
  readUploadBytes(source: StoredUploadSource): Promise<ArrayBuffer | undefined>;
  listUploads(): Promise<PendingUploadRecord[]>;
  putQueuedUploadSend(record: QueuedUploadSendRecord): Promise<void>;
  deleteQueuedUploadSend(record: QueuedUploadSendRecord): Promise<void>;
  listQueuedUploadHistory(): Promise<QueuedUploadSendRecord[]>;
  listQueuedUploadSends(): Promise<QueuedUploadSendRecord[]>;
}

export const PENDING_UPLOAD_MAX_RECORDS = 20;
export const PENDING_UPLOAD_MAX_BYTES = 100 * 1024 * 1024;
export const PENDING_UPLOAD_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;

export function pendingUploadDbName(workspaceId: string | null): string {
  return deviceDatabaseName(PENDING_UPLOADS_DATABASE, workspaceId);
}

function createUnavailableBackend(): PendingUploadBackend {
  const fail = async (): Promise<never> => {
    throw new Error('this browser has no IndexedDB');
  };
  return {
    putUpload: fail, replaceUpload: fail, patchUpload: fail, deleteUpload: fail, listUploads: fail, listUploadHistory: fail, readUploadBytes: fail,
    putQueuedUploadSend: fail, deleteQueuedUploadSend: fail, listQueuedUploadSends: fail, listQueuedUploadHistory: fail,
  };
}

const backend = workspaceState<PendingUploadBackend | null>(() => null);

function store(): PendingUploadBackend {
  backend.current ??= typeof indexedDB === 'undefined' ? createUnavailableBackend() : createIndexedDbBackend(pendingUploadDbName(WORKSPACE_ID));
  return backend.current;
}

export interface OwnedRecord {
  localId: string;
  threadId: string;
  size: number;
  landedHash?: string;
  replacementUnstored?: boolean;
}

interface OwnedEntry extends OwnedRecord {
  writeToken?: symbol;
}

const ownedEntries = workspaceState(() => new Map<string, OwnedEntry>());
const live = workspaceMap<string, PendingUploadRecord>();

export const pendingUploadStorageVersion = workspaceSignal(() => 0);
export const sendingImageHashes = workspaceSignal<readonly string[]>(() => []);
const sending = workspaceMap<symbol, readonly string[]>();
export function retainSendingImageHashes(hashes: readonly string[] = []): () => void {
  const key = Symbol();
  sending.set(key, [...hashes]);
  sendingImageHashes.value = [...sending.values()].flat();
  return () => {
    if (!sending.delete(key)) return;
    sendingImageHashes.value = [...sending.values()].flat();
  };
}

export function livePendingUploadRecords(): PendingUploadRecord[] {
  return [...live.values()];
}
const ownedQueuedUploadSendsByThread = workspaceMap<string, QueuedUploadSendRecord>();
const othersUsage = workspaceState(() => ({ count: 0, bytes: 0 }));

const warned = workspaceState(() => false);

export const PENDING_UPLOAD_OVER_CAP_MESSAGE =
  'This image will not survive a page reload: too many images are waiting to upload. It is still uploading.';

export function pendingUploadStorageFailureMessage(err: unknown): string {
  const reason = err instanceof Error ? err.message : String(err);
  return `Images waiting to upload will not survive a page reload: this browser could not save them (${reason}).`;
}

function warnOnce(message: string): void {
  if (warned.current) return;
  warned.current = true;
  showToast(message, 'warning');
}

function enqueue(write: (target: PendingUploadBackend) => Promise<void>, onFailure?: () => void): void {
  const target = store();
  const warn = whileRun((err: unknown) => warnOnce(pendingUploadStorageFailureMessage(err)));
  queueDeviceWrite(pendingUploadDbName(WORKSPACE_ID), () => write(target), (err) => {
    onFailure?.();
    warn(err);
  });
}

export function persistPendingUpload(args: {
  localId: string;
  threadId: string;
  name: string;
  mime: string;
  bytes: ArrayBuffer;
}): boolean {
  const size = args.bytes.byteLength;
  const record: PendingUploadRecord = { ...args, size, createdAt: Date.now(), ownerId: pageOwnerId, sourceGeneration: sourceGeneration() };
  live.set(args.localId, record);
  const owned = ownedEntries.current;
  let count = othersUsage.current.count;
  let bytes = othersUsage.current.bytes;
  for (const r of owned.values()) {
    if (r.localId === args.localId) continue;
    count += 1;
    bytes += r.size;
  }
  if (count + 1 > PENDING_UPLOAD_MAX_RECORDS || bytes + size > PENDING_UPLOAD_MAX_BYTES) {
    warnOnce(PENDING_UPLOAD_OVER_CAP_MESSAGE);
    return false;
  }
  owned.set(args.localId, { localId: args.localId, threadId: args.threadId, size });
  enqueue((target) => target.putUpload(record));
  return true;
}

export function replacePendingUpload(args: {
  localId: string;
  threadId: string;
  name: string;
  mime: string;
  bytes: ArrayBuffer;
}): boolean {
  const size = args.bytes.byteLength;
  const record: PendingUploadRecord = { ...args, size, createdAt: Date.now(), ownerId: pageOwnerId, sourceGeneration: sourceGeneration() };
  live.set(args.localId, record);
  const owned = ownedEntries.current;
  let count = othersUsage.current.count;
  let bytes = othersUsage.current.bytes;
  for (const r of owned.values()) {
    if (r.localId === args.localId) continue;
    count += 1;
    bytes += r.size;
  }
  const previous = owned.get(args.localId);
  if (count + 1 > PENDING_UPLOAD_MAX_RECORDS || bytes + size > PENDING_UPLOAD_MAX_BYTES) {
    if (previous) owned.set(args.localId, { ...previous, replacementUnstored: true });
    warnOnce(PENDING_UPLOAD_OVER_CAP_MESSAGE);
    return false;
  }
  const writeToken = Symbol();
  owned.set(args.localId, { localId: args.localId, threadId: args.threadId, size, writeToken });
  const notify = whileRun(() => { pendingUploadStorageVersion.value = pendingUploadStorageVersion.peek() + 1; });
  enqueue((target) => target.replaceUpload(record), () => {
    const current = owned.get(args.localId);
    if (current?.writeToken !== writeToken) return;
    if (previous) {
      owned.set(args.localId, { ...previous, landedHash: current.landedHash, replacementUnstored: true, writeToken: undefined });
      notify();
    } else {
      owned.delete(args.localId);
    }
  });
  return true;
}

export function markPendingUploadLanded(localId: string, hash: string): void {
  const inMemory = live.get(localId);
  if (inMemory) live.set(localId, { ...inMemory, landedHash: hash });
  const owned = ownedEntries.current;
  const record = owned.get(localId);
  if (!record) return;
  owned.set(localId, { ...record, landedHash: hash });
  enqueue(async (target) => {
    const current = owned.get(localId);
    if (!current) return;
    const patch: UploadPatch = current.replacementUnstored
      ? { transcodedLandedHash: hash }
      : { landedHash: hash };
    await target.patchUpload(localId, patch);
  });
}

export function adoptPendingUploadRecord(record: PendingUploadRecord, retainLanded = false): void {
  const landedHash = retainLanded ? record.landedHash : undefined;
  const transcodedLandedHash = retainLanded ? record.transcodedLandedHash : undefined;
  const ownerId = pageOwnerId;
  live.set(record.localId, { ...record, ownerId, landedHash, transcodedLandedHash });
  ownedEntries.current.set(record.localId, { localId: record.localId, threadId: record.threadId, size: record.size, landedHash });
  enqueue((target) => target.patchUpload(record.localId, { ownerId, landedHash, transcodedLandedHash }));
}

export function releaseStoredPendingUpload(localId: string): void {
  if (!ownedEntries.current.delete(localId)) return;
  enqueue((target) => target.deleteUpload(localId));
}

export function forgetPendingUploadRecord(localId: string): void {
  live.delete(localId);
  ownedEntries.current.delete(localId);
  enqueue((target) => target.deleteUpload(localId));
}

export function ownedPendingUploadRecords(): OwnedRecord[] {
  const merged = new Map<string, OwnedRecord>(ownedEntries.current);
  for (const [id, entry] of live) {
    const stored = merged.get(id);
    merged.set(id, stored ? { ...entry, replacementUnstored: stored.replacementUnstored } : entry);
  }
  return [...merged.values()];
}

export function notePendingUploadsOwnedElsewhere(records: readonly PendingUploadRecord[]): void {
  othersUsage.current = {
    count: records.length,
    bytes: records.reduce((sum, r) => sum + r.size, 0),
  };
}

export function persistQueuedUploadSend(threadId: string, intent: UploadSendIntent, snapshot: QueuedUploadSendSnapshot): void {
  const record = { threadId, intent, ownerId: pageOwnerId, ...snapshot, sourceGeneration: sourceGeneration() };
  ownedQueuedUploadSendsByThread.set(threadId, record);
  enqueue((target) => target.putQueuedUploadSend(record));
}

export function adoptQueuedUploadSendRecord(record: QueuedUploadSendRecord): void {
  const adopted = { ...record, ownerId: pageOwnerId };
  ownedQueuedUploadSendsByThread.set(record.threadId, adopted);
  enqueue(async (target) => {
    await target.putQueuedUploadSend(adopted);
    if (record.ownerId !== adopted.ownerId) await target.deleteQueuedUploadSend(record);
  });
}

export function forgetQueuedUploadSend(threadId: string, source = ownedQueuedUploadSendsByThread.get(threadId)): void {
  if (!source) return;
  if (ownedQueuedUploadSendsByThread.get(threadId) === source) ownedQueuedUploadSendsByThread.delete(threadId);
  enqueue((target) => target.deleteQueuedUploadSend(source));
}

export function ownedQueuedUploadSends(): ReadonlyMap<string, QueuedUploadSendSnapshot> {
  return ownedQueuedUploadSendsByThread;
}

export async function readPendingUploadHistory(): Promise<{
  uploads: StoredUploadSource[];
  queuedUploadSendRecords: QueuedUploadSendRecord[];
}> {
  const database = pendingUploadDbName(WORKSPACE_ID);
  await awaitQueuedWrites(pendingDeviceWrites(database), database);
  const target = store();
  const [uploads, queuedUploadSendRecords] = await inRun(Promise.all([target.listUploadHistory(), target.listQueuedUploadHistory()]));
  return { uploads, queuedUploadSendRecords };
}

export function readArchivedUploadBytes(source: StoredUploadSource): Promise<ArrayBuffer | undefined> {
  return inRun(store().readUploadBytes(source));
}

export async function readPendingUploadStore(): Promise<{
  uploads: PendingUploadRecord[];
  queuedUploadSendRecords: QueuedUploadSendRecord[];
}> {
  const database = pendingUploadDbName(WORKSPACE_ID);
  await awaitQueuedWrites(pendingDeviceWrites(database), database);
  const target = store();
  const [uploads, queuedUploadSendRecords] = await inRun(Promise.all([target.listUploads(), target.listQueuedUploadSends()]));
  return { uploads, queuedUploadSendRecords };
}

export function _resetPendingUploadRecordsForTesting(
  next: PendingUploadBackend | null = createMemoryPendingUploadBackend(),
): void {
  backend.current = next;
  ownedEntries.current = new Map();
  live.clear();
  sending.clear();
  sendingImageHashes.value = [];
  ownedQueuedUploadSendsByThread.clear();
  othersUsage.current = { count: 0, bytes: 0 };
  warned.current = false;
}

export function _pendingUploadWritesSettledForTesting(): Promise<void> {
  return pendingDeviceWrites(pendingUploadDbName(WORKSPACE_ID));
}
