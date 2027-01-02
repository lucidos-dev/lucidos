import { inRun, onRunEnd, runTimeout, whileRun } from '../workspaceRun';
import { workspaceEffect, workspaceMap, workspaceState } from '../workspaceState';

import { batch } from '@preact/signals';

import {
  ApiError,
  isTransientFetchError,
  uploadErrorMessage,
  uploadThreadBlob,
} from '../../api/client';
import { addAttachedImageHash, rememberSessionBlobUrl } from '../../components/chat/pastedImages';
import { clearQueuedUploadSend } from '../../components/chat/prompt-input-helpers';
import { errorDetail } from '../../utils/errorDetail';
import {
  needsImageTranscode,
  prepareImageForUpload,
  SVG_MIME,
  type PreparedImage,
} from '../../utils/imageTranscode';
import { sha256Hex } from '../../utils/sha256Hex';
import { generateUuid } from '../../utils/uuid';
import { composeDrafts } from '../composeDrafts';
import { serverComposeOf, serverComposeVersion } from '../composeSync';
import { landedImages } from '../landedImages';
import {
  addPendingUpload,
  detachPendingUpload,
  getPendingUpload,
  hasPendingUpload,
  pendingUploads,
  removePendingUpload,
  replacePendingUploadFile,
  setPendingUploadContentHash,
  setPendingUploadState,
  type PendingUpload,
  type PendingUploadState,
} from '../pendingUploads';
import {
  forgetPendingUploadRecord,
  markPendingUploadLanded,
  ownedPendingUploadRecords,
  pendingUploadStorageVersion,
  persistPendingUpload,
  releaseStoredPendingUpload,
  replacePendingUpload,
  sendingImageHashes,
  type OwnedRecord,
} from '../pendingUploadRecords';
import { isConnected, showToast, threadMap } from '../store';
import type { ThreadState } from '../thread-events';
import { awaitThreadStarted, isThreadStartPending } from './compose';
import { unsentMessages } from '../unsentMessages';

export const UPLOAD_RETRY_DELAYS_MS: readonly number[] = [1_000, 3_000, 8_000];

export const DUPLICATE_IMAGE_TOAST = 'That image is already attached to this message.';

const UPLOAD_FAILED_TOAST_KEY = 'image-upload-failed';

const runs = workspaceMap<string, AbortController>();

export function beginPendingUpload(threadId: string, file: File): string {
  const localId = generateUuid();
  addPendingUpload(newPendingUpload(threadId, localId, file, false));
  return localId;
}

export function abortPendingUpload(threadId: string, localId: string): boolean {
  if (!hasPendingUpload(threadId, localId)) return false;
  batch(() => {
    clearQueuedUploadSend(threadId);
    removePendingUpload(threadId, localId);
  });
  return true;
}

export async function attachPendingUpload(args: {
  threadId: string;
  localId?: string;
  file: File;
  bytes: ArrayBuffer;
  prepare?: (file: File) => Promise<PreparedImage>;
}): Promise<void> {
  const { threadId, prepare } = args;
  let { file, bytes } = args;
  const localId = args.localId ?? generateUuid();
  if (args.localId) {
    if (!replacePendingUploadFile(threadId, localId, file, file.type !== SVG_MIME)) return;
  } else {
    addPendingUpload(newPendingUpload(threadId, localId, file, file.type !== SVG_MIME));
  }
  persistPendingUpload({ localId, threadId, name: file.name, mime: file.type, bytes });
  if (prepare) {
    const ready = await preparePendingUpload(threadId, localId, file, bytes, prepare);
    if (!ready) return;
    ({ file, bytes } = ready);
  }
  if (!hasPendingUpload(threadId, localId)) return;
  nameByContent(threadId, localId, Promise.resolve(bytes));
  return runPendingUpload(threadId, localId);
}

export async function resumePendingUpload(threadId: string, localId: string, file: File): Promise<void> {
  const needsPrepare = needsImageTranscode(file.type);
  addPendingUpload(newPendingUpload(threadId, localId, file, !needsPrepare));
  if (needsPrepare) {
    const ready = await preparePendingUpload(threadId, localId, file, undefined, prepareImageForUpload);
    if (!ready) return;
    nameByContent(threadId, localId, Promise.resolve(ready.bytes));
    return runPendingUpload(threadId, localId);
  }
  nameByContent(threadId, localId, inRun(file.arrayBuffer()));
  return runPendingUpload(threadId, localId);
}

async function preparePendingUpload(
  threadId: string,
  localId: string,
  file: File,
  bytes: ArrayBuffer | undefined,
  prepare: (file: File) => Promise<PreparedImage>,
): Promise<{ file: File; bytes: ArrayBuffer } | null> {
  try {
    const prepared = await inRun(prepare(file));
    if (!hasPendingUpload(threadId, localId)) return null;
    if (prepared.file !== file) {
      bytes = await inRun(prepared.file.arrayBuffer());
      file = prepared.file;
      if (!replacePendingUploadFile(threadId, localId, file, prepared.localPreviewUsable)) return null;
      replacePendingUpload({ localId, threadId, name: file.name, mime: file.type, bytes });
    } else {
      bytes ??= await inRun(file.arrayBuffer());
      if (!hasPendingUpload(threadId, localId)) return null;
      if (!prepared.localPreviewUsable && !replacePendingUploadFile(threadId, localId, file, false)) return null;
    }
    return { file, bytes };
  } catch (err) {
    if (!abortPendingUpload(threadId, localId)) return null;
    showToast(`Image upload failed: ${errorDetail(err)}`, 'error', { key: UPLOAD_FAILED_TOAST_KEY });
    return null;
  }
}

function nameByContent(threadId: string, localId: string, bytes: Promise<ArrayBuffer>): void {
  inRun(bytes.then(sha256Hex))
    .then((hash) => {
      if (hash) setPendingUploadContentHash(threadId, localId, hash);
    })
    .catch((err) => console.warn(`[uploads] could not hash a pending image: ${errorDetail(err)}`));
}

function newPendingUpload(threadId: string, localId: string, file: File, localPreviewUsable: boolean): PendingUpload {
  return {
    localId,
    threadId,
    previewUrl: localPreviewUsable ? URL.createObjectURL(file) : '',
    localPreviewUsable,
    mime: file.type,
    state: { kind: 'uploading', sentBytes: 0, totalBytes: file.size ?? 0 },
    file,
  };
}

function isRefusal(err: unknown): boolean {
  return err instanceof ApiError && err.httpCode >= 400 && err.httpCode < 500;
}

export function stateAfterFailure(
  err: unknown,
  failedAttempts: number,
  connected: boolean,
): PendingUploadState {
  const reason = uploadErrorMessage(err);
  if (!isTransientFetchError(err)) return { kind: 'failed', reason, retryable: !isRefusal(err) };
  if (!connected) return { kind: 'offline', reason };
  if (failedAttempts > UPLOAD_RETRY_DELAYS_MS.length) return { kind: 'failed', reason, retryable: true };
  return { kind: 'retrying', attempt: failedAttempts + 1, reason };
}

export async function runPendingUpload(threadId: string, localId: string): Promise<void> {
  if (runs.has(localId)) return;
  const controller = new AbortController();
  runs.set(localId, controller);
  const stop = onRunEnd(() => controller.abort());
  try {
    await attemptUntilSettled(threadId, localId, controller.signal);
  } finally {
    stop();
    if (runs.get(localId) === controller) runs.delete(localId);
  }
}

async function attemptUntilSettled(threadId: string, localId: string, signal: AbortSignal): Promise<void> {
  for (let failed = 0; ; ) {
    const entry = getPendingUpload(threadId, localId);
    if (!entry || signal.aborted) return;
    let hash: string;
    try {
      hash = await uploadOnce(entry, signal);
    } catch (err) {
      if (signal.aborted || !hasPendingUpload(threadId, localId)) return;
      if (draftIsGone(threadId)) {
        removePendingUpload(threadId, localId);
        return;
      }
      failed += 1;
      const next = stateAfterFailure(err, failed, isConnected.value);
      setPendingUploadState(threadId, localId, next);
      if (next.kind === 'failed') {
        showToast(`Image upload failed: ${next.reason}`, 'error', { key: UPLOAD_FAILED_TOAST_KEY });
        return;
      }
      if (next.kind === 'offline') return;
      await inRun(abortableDelay(UPLOAD_RETRY_DELAYS_MS[failed - 1], signal));
      continue;
    }
    if (signal.aborted || !hasPendingUpload(threadId, localId)) return;
    promote(entry, hash);
    return;
  }
}

async function uploadOnce(entry: PendingUpload, signal: AbortSignal): Promise<string> {
  const { threadId, localId, file } = entry;
  if (isThreadStartPending(threadId)) {
    setPendingUploadState(threadId, localId, { kind: 'waiting-for-thread' });
  }
  await inRun(awaitThreadStarted(threadId));
  signal.throwIfAborted();
  setPendingUploadState(threadId, localId, { kind: 'uploading', sentBytes: 0, totalBytes: file.size });
  const { hash } = await uploadThreadBlob(threadId, file, {
    signal,
    onProgress: whileRun((p) => setPendingUploadState(threadId, localId, { kind: 'uploading', ...p })),
    onBodySent: whileRun(() => setPendingUploadState(threadId, localId, { kind: 'finishing' })),
  });
  return hash;
}

function promote(entry: PendingUpload, hash: string): void {
  const { threadId, localId, previewUrl } = entry;
  let attached = true;
  batch(() => {
    if (entry.localPreviewUsable !== false && previewUrl) rememberSessionBlobUrl(hash, previewUrl);
    attached = addAttachedImageHash(threadId, hash);
    markPendingUploadLanded(localId, hash);
    detachPendingUpload(threadId, localId);
  });
  if (!attached) showToast(DUPLICATE_IMAGE_TOAST, 'info');
}

function draftIsGone(threadId: string): boolean {
  const thread = threadMap.peek().get(threadId);
  return !thread || thread.meta.state === 'discarded';
}

function abortableDelay(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const timer = runTimeout(done, ms);
    signal.addEventListener('abort', done, { once: true });
    function done() {
      clearTimeout(timer);
      signal.removeEventListener('abort', done);
      resolve();
    }
  });
}

export function cancelPendingUpload(threadId: string, localId: string): void {
  removePendingUpload(threadId, localId);
}

export function retryPendingUpload(threadId: string, localId: string): Promise<void> {
  const state = getPendingUpload(threadId, localId)?.state;
  if (!state || (state.kind !== 'failed' && state.kind !== 'offline')) return Promise.resolve();
  if (state.kind === 'failed' && !state.retryable) return Promise.resolve();
  return runPendingUpload(threadId, localId);
}

function resumeOfflineUploads(): void {
  for (const list of pendingUploads.peek().values()) {
    for (const entry of list) {
      if (entry.state.kind === 'offline') void runPendingUpload(entry.threadId, entry.localId);
    }
  }
}

workspaceEffect(() => () => {
  for (const uploads of pendingUploads.peek().values()) {
    for (const { previewUrl } of uploads) if (previewUrl) URL.revokeObjectURL(previewUrl);
  }
});

const wasConnected = workspaceState(() => isConnected.peek());
workspaceEffect(() => {
  const connected = isConnected.value;
  if (connected && !wasConnected.current) resumeOfflineUploads();
  wasConnected.current = connected;
});

workspaceEffect(() => {
  const landed = landedImages.value;
  for (const list of pendingUploads.value.values()) {
    for (const entry of list) {
      const hash = entry.contentHash;
      if (hash && landed.get(entry.threadId)?.has(hash)) promote(entry, hash);
    }
  }
});

export function recordStillNeeded(
  record: OwnedRecord,
  entryPending: boolean,
  localHashes: readonly string[],
  unresolvedHashes: readonly string[] = [],
): boolean {
  if (entryPending) return true;
  const hash = record.landedHash;
  if (hash === undefined) return false;
  return localHashes.includes(hash) || unresolvedHashes.includes(hash);
}

workspaceEffect(() => {
  const entries = pendingUploads.value;
  const attached = [...composeDrafts.value.values()].flatMap((draft) => draft.image_hashes);
  const unresolved = [...unsentMessages.value.values()];
  const sending = sendingImageHashes.value;
  void serverComposeVersion.value;
  void pendingUploadStorageVersion.value;
  const pending = new Set<string>();
  for (const list of entries.values()) for (const entry of list) pending.add(entry.localId);
  for (const [localId, controller] of runs) {
    if (!pending.has(localId)) {
      controller.abort();
      runs.delete(localId);
    }
  }
  for (const record of ownedPendingUploadRecords()) {
    const needed = recordStillNeeded(
      record,
      pending.has(record.localId),
      attached,
      [...sending, ...unresolved.flatMap((send) => send.body.image_hashes ?? [])],
    );
    if (!needed) {
      forgetPendingUploadRecord(record.localId);
    } else if (
      record.replacementUnstored &&
      !pending.has(record.localId) &&
      record.landedHash !== undefined &&
      serverComposeOf(record.threadId)?.imageHashes.includes(record.landedHash)
    ) {
      releaseStoredPendingUpload(record.localId);
    }
  }
});

const liveEntryThreads = workspaceState(() => new Set<string>());
workspaceEffect(() => {
  const threads = threadMap.value;
  const seenLive = liveEntryThreads.current;
  liveEntryThreads.current = new Set();
  for (const list of pendingUploads.value.values()) {
    for (const entry of list) {
      if (isLive(threads.get(entry.threadId))) liveEntryThreads.current.add(entry.threadId);
      else if (seenLive.has(entry.threadId)) cancelPendingUpload(entry.threadId, entry.localId);
    }
  }
});

function isLive(thread: ThreadState | undefined): boolean {
  return thread !== undefined && thread.meta.state !== 'discarded';
}

export function _resetImageUploadRunsForTesting(): void {
  for (const controller of runs.values()) controller.abort();
  runs.clear();
}
