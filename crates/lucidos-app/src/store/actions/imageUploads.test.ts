import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

(globalThis as any).URL.createObjectURL = () => 'blob:fake';
(globalThis as any).URL.revokeObjectURL = () => {};

vi.mock('./compose', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./compose')>();
  return {
    ...actual,
    awaitThreadStarted: vi.fn(async () => {}),
    isThreadStartPending: vi.fn(() => false),
  };
});

vi.mock('../../api/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/client')>();
  return { ...actual, uploadThreadBlob: vi.fn() };
});

import {
  UPLOAD_RETRY_DELAYS_MS,
  attachPendingUpload,
  cancelPendingUpload,
  recordStillNeeded,
  resumePendingUpload,
  retryPendingUpload,
  runPendingUpload,
  stateAfterFailure,
  _resetImageUploadRunsForTesting,
} from './imageUploads';
import { ApiError, uploadThreadBlob, type UploadObserver } from '../../api/client';
import {
  clearQueuedUploadSend,
  queueUploadSend,
  queuedUploadSends,
  settleQueuedUploadSends,
} from '../../components/chat/prompt-input-helpers';
import * as imageTranscode from '../../utils/imageTranscode';
import { awaitThreadStarted, isThreadStartPending, sendCompose, sendFollowup } from './compose';
import { retryUnsentMessage, showRestoredUnsentMessage, sendMessage } from './chat';
import { unsentMessages } from '../unsentMessages';
import { _resetUnsentMessageRecordsForTesting, liveUnsentMessageRecords } from '../unsentMessageRecords';
import {
  _recordServerComposeForTesting as noteServerDraft,
  _resetComposeSyncForTesting,
} from '../composeSync';
import {
  PENDING_UPLOAD_MAX_BYTES,
  createMemoryPendingUploadBackend,
  notePendingUploadsOwnedElsewhere,
  ownedPendingUploadRecords,
  persistPendingUpload,
  readPendingUploadStore,
  retainSendingImageHashes,
  _resetPendingUploadRecordsForTesting,
  type PendingUploadBackend,
} from '../pendingUploadRecords';
import {
  addPendingUpload,
  getPendingUpload,
  pendingUploads,
  uploadsGate,
  _resetPendingUploadsForTesting,
  type PendingUploadState,
} from '../pendingUploads';

const pendingUploadsMap = () => pendingUploads.value;
import { connectionStatus, threadMap, toasts } from '../store';
import { getDraft, patchDraft, _resetComposeDraftsForTesting } from '../composeDrafts';
import { noteImageLanded, _resetLandedImagesForTesting } from '../landedImages';
import { _resetSessionBlobUrlsForTesting, getAttachedImages, getSessionBlobUrlForHash } from '../../components/chat/pastedImages';
import { makeOptimisticThreadState, type ThreadState } from '../thread-events';

const THREAD = 't-1';
const transportDrop = () => new TypeError('Failed to fetch');
const refusal = (code: number, reason: string) => new ApiError(code, reason);

function addEntry(localId = 'u-1', contentHash?: string): void {
  addPendingUpload({
    localId,
    threadId: THREAD,
    previewUrl: `blob:${localId}`,
    mime: 'image/png',
    state: { kind: 'uploading', sentBytes: 0, totalBytes: 3 },
    file: new File([new Uint8Array([1, 2, 3])], 'a.png', { type: 'image/png' }),
    contentHash,
  });
}

const HASH_123 = '039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81';

function stateOf(localId = 'u-1'): PendingUploadState | undefined {
  return getPendingUpload(THREAD, localId)?.state;
}

function seedThread(): void {
  const thread: ThreadState = makeOptimisticThreadState({
    id: THREAD, title: '', channel: 'chat', initiator: 'user',
    eventsLoaded: true, state: 'composing', status: 'idle',
  });
  threadMap.value = new Map([[THREAD, thread]]);
}

describe('stateAfterFailure', () => {
  it('fails a refusal at once, and offers no retry for it', () => {
    expect(stateAfterFailure(refusal(415, 'That file is a PDF'), 1, true))
      .toEqual({ kind: 'failed', reason: 'That file is a PDF', retryable: false });
  });

  it('fails an engine error at once, but lets the user retry it', () => {
    expect(stateAfterFailure(refusal(500, 'disk full'), 1, true))
      .toEqual({ kind: 'failed', reason: 'disk full', retryable: true });
  });

  it('retries a transient failure within the budget', () => {
    expect(stateAfterFailure(transportDrop(), 1, true))
      .toEqual({ kind: 'retrying', attempt: 2, reason: 'Lucidos could not be reached' });
    const bootSplash = new ApiError(503, 'Lucidos is restarting', undefined, true);
    expect(stateAfterFailure(bootSplash, 2, true).kind).toBe('retrying');
  });

  it('fails, retryable, once the budget is spent', () => {
    expect(stateAfterFailure(transportDrop(), UPLOAD_RETRY_DELAYS_MS.length + 1, true))
      .toEqual({ kind: 'failed', reason: 'Lucidos could not be reached', retryable: true });
  });

  it('waits for the connection instead of spending the budget while offline', () => {
    expect(stateAfterFailure(transportDrop(), 1, false))
      .toEqual({ kind: 'offline', reason: 'Lucidos could not be reached' });
  });
});

describe('runPendingUpload', () => {
  const originalFetch = globalThis.fetch;
  beforeEach(() => {
    vi.useFakeTimers();
    globalThis.fetch = vi.fn(async () => new Response(null, { status: 204 })) as unknown as typeof fetch;
    connectionStatus.value = 'connected';
    seedThread();
    toasts.value = [];
    vi.mocked(uploadThreadBlob).mockReset();
    vi.mocked(awaitThreadStarted).mockReset().mockImplementation(async () => {});
    vi.mocked(isThreadStartPending).mockReset().mockReturnValue(false);
  });
  afterEach(() => {
    vi.useRealTimers();
    globalThis.fetch = originalFetch;
    _resetImageUploadRunsForTesting();
    _resetPendingUploadsForTesting();
    _resetComposeDraftsForTesting();
    _resetSessionBlobUrlsForTesting();
    threadMap.value = new Map();
    connectionStatus.value = 'disconnected';
  });

  it('walks uploading, finishing, then lands the hash in the draft', async () => {
    const seen: PendingUploadState[] = [];
    vi.mocked(uploadThreadBlob).mockImplementation(async (_t, _f, observer?: UploadObserver) => {
      observer?.onProgress?.({ sentBytes: 1, totalBytes: 3 });
      seen.push(stateOf()!);
      observer?.onBodySent?.();
      seen.push(stateOf()!);
      return { hash: 'h1', mime: 'image/png', byte_size: 3 };
    });
    addEntry();
    await runPendingUpload(THREAD, 'u-1');

    expect(seen).toEqual([
      { kind: 'uploading', sentBytes: 1, totalBytes: 3 },
      { kind: 'finishing' },
    ]);
    expect(stateOf()).toBeUndefined();
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });

  it('keeps an upload whose thread this page never saw live', () => {
    threadMap.value = new Map();
    addEntry();
    expect(getPendingUpload(THREAD, 'u-1')).toBeDefined();
  });

  it('shows the wait for the draft thread while its start is pending', async () => {
    vi.mocked(isThreadStartPending).mockReturnValue(true);
    let release!: () => void;
    vi.mocked(awaitThreadStarted).mockImplementation(() => new Promise<void>((r) => { release = r; }));
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    addEntry();
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    expect(stateOf()).toEqual({ kind: 'waiting-for-thread' });
    release();
    await run;
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });

  it('does not post the blob until the draft thread exists', async () => {
    vi.mocked(isThreadStartPending).mockReturnValue(true);
    let release!: () => void;
    vi.mocked(awaitThreadStarted).mockImplementation(() => new Promise<void>((r) => { release = r; }));
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    addEntry();
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    expect(uploadThreadBlob).not.toHaveBeenCalled();
    release();
    await run;
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
  });

  it('a second run of an upload already in flight starts no parallel request', async () => {
    let answer!: (v: { hash: string; mime: string; byte_size: number }) => void;
    vi.mocked(uploadThreadBlob).mockImplementation(() => new Promise((r) => { answer = r; }));
    addEntry();
    const first = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    const second = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
    answer({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    await Promise.all([first, second]);
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });

  it('landing keeps the preview URL alive for the session map', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    addEntry();
    await runPendingUpload(THREAD, 'u-1');
    expect(getSessionBlobUrlForHash('h1')).toBe('blob:u-1');
    expect(revoke).not.toHaveBeenCalledWith('blob:u-1');
    revoke.mockRestore();
  });

  it('retries transient failures on its own, then lands', async () => {
    vi.mocked(uploadThreadBlob)
      .mockRejectedValueOnce(transportDrop())
      .mockRejectedValueOnce(transportDrop())
      .mockResolvedValueOnce({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    addEntry();
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    expect(stateOf()).toEqual({ kind: 'retrying', attempt: 2, reason: 'Lucidos could not be reached' });
    await vi.runAllTimersAsync();
    await run;

    expect(uploadThreadBlob).toHaveBeenCalledTimes(3);
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect(toasts.value.filter((t) => t.type === 'error')).toEqual([]);
  });

  it('never stays in flight: a spent budget fails with Retry, and Retry lands it', async () => {
    vi.mocked(uploadThreadBlob).mockRejectedValue(transportDrop());
    addEntry();
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.runAllTimersAsync();
    await run;

    expect(uploadThreadBlob).toHaveBeenCalledTimes(UPLOAD_RETRY_DELAYS_MS.length + 1);
    expect(stateOf()).toEqual({ kind: 'failed', reason: 'Lucidos could not be reached', retryable: true });
    expect(toasts.value.some((t) => t.message.includes('Image upload failed'))).toBe(true);
    expect(getPendingUpload(THREAD, 'u-1')?.file).toBeTruthy();

    vi.mocked(uploadThreadBlob).mockReset().mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    await retryPendingUpload(THREAD, 'u-1');
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });

  it('fails a refusal at once, with no automatic retry', async () => {
    vi.mocked(uploadThreadBlob).mockRejectedValue(refusal(415, 'That file is a PDF'));
    addEntry();
    await runPendingUpload(THREAD, 'u-1');
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
    expect(stateOf()).toEqual({ kind: 'failed', reason: 'That file is a PDF', retryable: false });
    await retryPendingUpload(THREAD, 'u-1');
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
  });

  it('waits offline for the connection, and resumes on reconnect', async () => {
    connectionStatus.value = 'disconnected';
    vi.mocked(uploadThreadBlob).mockRejectedValueOnce(transportDrop());
    addEntry();
    await runPendingUpload(THREAD, 'u-1');
    expect(stateOf()).toEqual({ kind: 'offline', reason: 'Lucidos could not be reached' });
    await vi.runAllTimersAsync();
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);

    vi.mocked(uploadThreadBlob).mockResolvedValueOnce({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    connectionStatus.value = 'connected';
    await vi.runAllTimersAsync();
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });

  it('a cancel aborts the request and never attaches the image', async () => {
    let signal: AbortSignal | undefined;
    let answer!: (v: { hash: string; mime: string; byte_size: number }) => void;
    vi.mocked(uploadThreadBlob).mockImplementation((_t, _f, observer?: UploadObserver) => {
      signal = observer?.signal;
      return new Promise((r) => { answer = r; });
    });
    addEntry();
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);

    cancelPendingUpload(THREAD, 'u-1');
    expect(signal?.aborted).toBe(true);
    answer({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    await run;
    expect(getDraft(THREAD).image_hashes).toEqual([]);
    expect(stateOf()).toBeUndefined();
  });

  it('drops the chip quietly when its draft is gone', async () => {
    vi.mocked(uploadThreadBlob).mockImplementation(async () => {
      threadMap.value = new Map();
      throw refusal(404, 'thread not found');
    });
    addEntry();
    await runPendingUpload(THREAD, 'u-1');
    expect(stateOf()).toBeUndefined();
    expect(toasts.value.filter((t) => t.type === 'error')).toEqual([]);
  });
});

describe('landing on the ImageUploaded event', () => {
  const originalFetch = globalThis.fetch;

  function lostAnswer(): { answer: (hash: string) => void; signal: () => AbortSignal | undefined } {
    let answer!: (v: { hash: string; mime: string; byte_size: number }) => void;
    let signal: AbortSignal | undefined;
    vi.mocked(uploadThreadBlob).mockImplementation((_t, _f, observer?: UploadObserver) => {
      signal = observer?.signal;
      return new Promise((resolve, reject) => {
        answer = resolve;
        signal?.addEventListener('abort', () => reject(new DOMException('Upload cancelled', 'AbortError')));
      });
    });
    return { answer: (hash) => answer({ hash, mime: 'image/png', byte_size: 3 }), signal: () => signal };
  }

  beforeEach(() => {
    vi.useFakeTimers();
    globalThis.fetch = vi.fn(async () => new Response(null, { status: 204 })) as unknown as typeof fetch;
    connectionStatus.value = 'connected';
    seedThread();
    toasts.value = [];
    _resetPendingUploadRecordsForTesting();
    _resetUnsentMessageRecordsForTesting();
    unsentMessages.value = new Map();
    vi.mocked(uploadThreadBlob).mockReset();
    vi.mocked(awaitThreadStarted).mockReset().mockImplementation(async () => {});
    vi.mocked(isThreadStartPending).mockReset().mockReturnValue(false);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    _resetLandedImagesForTesting();
    globalThis.fetch = originalFetch;
    _resetImageUploadRunsForTesting();
    _resetPendingUploadsForTesting();
    _resetComposeDraftsForTesting();
    _resetSessionBlobUrlsForTesting();
    threadMap.value = new Map();
    connectionStatus.value = 'disconnected';
  });

  it('lands an upload whose answer never comes, and uploads nothing again', async () => {
    const upload = lostAnswer();
    addEntry('u-1', 'h1');
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);

    noteImageLanded(THREAD, 'h1');
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect(stateOf()).toBeUndefined();
    expect(upload.signal()?.aborted).toBe(true);

    await run;
    await vi.runAllTimersAsync();
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
    expect(toasts.value).toEqual([]);
  });

  it('a late answer after the event changes nothing', async () => {
    const upload = lostAnswer();
    addEntry('u-1', 'h1');
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    noteImageLanded(THREAD, 'h1');
    upload.answer('h1');
    await run;

    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect(toasts.value).toEqual([]);
  });

  it('the event after the answer changes nothing', async () => {
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    addEntry('u-1', 'h1');
    await runPendingUpload(THREAD, 'u-1');
    noteImageLanded(THREAD, 'h1');

    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect(toasts.value).toEqual([]);
  });

  it('lands nothing for another image, or for the same image on another draft', async () => {
    const upload = lostAnswer();
    addEntry('u-1', 'h1');
    void runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);

    noteImageLanded(THREAD, 'h2');
    noteImageLanded('t-other', 'h1');
    expect(stateOf()?.kind).toBe('uploading');
    expect(getDraft(THREAD).image_hashes).toEqual([]);
    expect(upload.signal()?.aborted).toBe(false);
  });

  it('a cancelled image is not brought back by its event', async () => {
    lostAnswer();
    addEntry('u-1', 'h1');
    const run = runPendingUpload(THREAD, 'u-1');
    await vi.advanceTimersByTimeAsync(0);
    cancelPendingUpload(THREAD, 'u-1');
    noteImageLanded(THREAD, 'h1');
    await run;

    expect(getDraft(THREAD).image_hashes).toEqual([]);
  });

  it('an attached image is named by the hash the engine will give it', async () => {
    lostAnswer();
    const bytes = new Uint8Array([1, 2, 3]).buffer;
    void attachPendingUpload({ threadId: THREAD, file: new File([bytes], 'a.png', { type: 'image/png' }), bytes });
    await vi.waitFor(() => expect(pendingUploadsMap().get(THREAD)?.[0]?.contentHash).toBe(HASH_123));

    noteImageLanded(THREAD, HASH_123);
    expect(getDraft(THREAD).image_hashes).toEqual([HASH_123]);
  });

  it('an event that beats the hash still lands the image once it is hashed', async () => {
    const upload = lostAnswer();
    noteImageLanded(THREAD, HASH_123);
    const bytes = new Uint8Array([1, 2, 3]).buffer;
    const run = attachPendingUpload({ threadId: THREAD, file: new File([bytes], 'a.png', { type: 'image/png' }), bytes });

    await vi.waitFor(() => expect(getDraft(THREAD).image_hashes).toEqual([HASH_123]));
    await run;
    expect(pendingUploadsMap().get(THREAD)).toBeUndefined();
    expect(upload.signal()?.aborted ?? true).toBe(true);
  });

  it('a resumed image lands on its event too', async () => {
    const upload = lostAnswer();
    const run = resumePendingUpload(THREAD, 'u-9', new File([new Uint8Array([1, 2, 3])], 'a.png', { type: 'image/png' }));
    await vi.waitFor(() => expect(upload.signal()).toBeDefined());

    noteImageLanded(THREAD, HASH_123);
    await run;
    expect(getDraft(THREAD).image_hashes).toEqual([HASH_123]);
    expect(uploadThreadBlob).toHaveBeenCalledTimes(1);
  });

  it('without Web Crypto an image carries no hash and still lands on its answer', async () => {
    const real = globalThis.crypto;
    vi.stubGlobal('crypto', { getRandomValues: real.getRandomValues.bind(real) });
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    const bytes = new Uint8Array([1, 2, 3]).buffer;
    await attachPendingUpload({ threadId: THREAD, file: new File([bytes], 'a.png', { type: 'image/png' }), bytes });

    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
  });
});

describe('recordStillNeeded', () => {
  const record = (landedHash?: string) => ({ localId: 'u-1', threadId: THREAD, size: 3, landedHash });

  it('keeps a record while its entry is pending', () => {
    expect(recordStillNeeded(record(), true, [], undefined)).toBe(true);
  });

  it('drops a record whose entry ended without landing', () => {
    expect(recordStillNeeded(record(), false, [], undefined)).toBe(false);
  });

  it('keeps attached bytes even after the engine holds the hash', () => {
    expect(recordStillNeeded(record('h1'), false, ['h1'], undefined)).toBe(true);
    expect(recordStillNeeded(record('h1'), false, ['h1'], [])).toBe(true);
    expect(recordStillNeeded(record('h1'), false, ['h1'], ['h1'])).toBe(true);
  });

  it('keeps bytes referenced by an unresolved send after the composer clears', () => {
    expect(recordStillNeeded(record('h1'), false, [], ['h1'])).toBe(true);
  });

  it('drops a landed record the local draft no longer holds', () => {
    expect(recordStillNeeded(record('h1'), false, [], undefined)).toBe(false);
  });
});

describe('pending upload records', () => {
  const originalFetch = globalThis.fetch;
  const pngBytes = () => new Uint8Array([1, 2, 3]).buffer;
  const attach = () => {
    const bytes = pngBytes();
    return attachPendingUpload({ threadId: THREAD, file: new File([bytes], 'a.png', { type: 'image/png' }), bytes });
  };
  const storedIds = async () => (await readPendingUploadStore()).uploads.map((r) => r.localId);
  const onlyEntryId = () => ownedPendingUploadRecords()[0]?.localId;
  const uploadStarted = () => vi.waitFor(() => expect(uploadThreadBlob).toHaveBeenCalled());

  function heldUpload(): { answer: (hash: string) => void; signal: () => AbortSignal | undefined } {
    let answer!: (v: { hash: string; mime: string; byte_size: number }) => void;
    let signal: AbortSignal | undefined;
    vi.mocked(uploadThreadBlob).mockImplementation((_t, _f, observer?: UploadObserver) => {
      signal = observer?.signal;
      return new Promise((r) => { answer = r; });
    });
    return { answer: (hash) => answer({ hash, mime: 'image/png', byte_size: 3 }), signal: () => signal };
  }

  beforeEach(() => {
    globalThis.fetch = vi.fn(async () => new Response(null, { status: 204 })) as unknown as typeof fetch;
    connectionStatus.value = 'connected';
    seedThread();
    toasts.value = [];
    _resetPendingUploadRecordsForTesting();
    noteServerDraft(THREAD, '', []);
    vi.mocked(uploadThreadBlob).mockReset();
    vi.mocked(awaitThreadStarted).mockReset().mockImplementation(async () => {});
    vi.mocked(isThreadStartPending).mockReset().mockReturnValue(false);
  });
  afterEach(() => {
    globalThis.fetch = originalFetch;
    _resetImageUploadRunsForTesting();
    _resetPendingUploadsForTesting();
    _resetComposeDraftsForTesting();
    _resetSessionBlobUrlsForTesting();
    threadMap.value = new Map();
    connectionStatus.value = 'disconnected';
  });

  it('keeps the bytes and metadata the moment an image is attached', async () => {
    heldUpload();
    void attach();
    const { uploads } = await readPendingUploadStore();
    expect(uploads).toHaveLength(1);
    expect(uploads[0]).toMatchObject({ threadId: THREAD, name: 'a.png', mime: 'image/png', size: 3 });
    expect(uploads[0].localId).toBe(getPendingUploadIds()[0]);
  });

  it('holds Send during preparation, persists source for reload, and hashes/uploads the replacement', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL')
      .mockReturnValueOnce('blob:original').mockReturnValueOnce('blob:prepared');
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    try {
      const upload = heldUpload();
      const rawBytes = new Uint8Array([0, 1]).buffer;
      const original = new File([rawBytes], 'photo.heic', { type: 'image/heic' });
      const file = new File([pngBytes()], 'photo.jpg', { type: 'image/jpeg' });
      let finish!: (image: { file: File; localPreviewUsable: boolean }) => void;
      const prepare = () => new Promise<{ file: File; localPreviewUsable: boolean }>((resolve) => { finish = resolve; });
      const run = attachPendingUpload({ threadId: THREAD, file: original, bytes: rawBytes, prepare });
      expect(uploadsGate(THREAD)).toBe('in-flight');
      expect((await readPendingUploadStore()).uploads[0]).toMatchObject({
        name: original.name, mime: original.type, bytes: rawBytes,
      });
      expect(uploadThreadBlob).not.toHaveBeenCalled();

      finish({ file, localPreviewUsable: true });
      await uploadStarted();
      expect(createUrl).toHaveBeenNthCalledWith(1, original);
      expect(createUrl).toHaveBeenNthCalledWith(2, file);
      expect(revoke).toHaveBeenCalledWith('blob:original');
      expect(uploadThreadBlob).toHaveBeenCalledWith(THREAD, file, expect.anything());
      expect((await readPendingUploadStore()).uploads).toHaveLength(1);
      expect((await readPendingUploadStore()).uploads[0]).toMatchObject({ name: file.name, mime: file.type, bytes: pngBytes() });
      await vi.waitFor(() => expect(getPendingUpload(THREAD, onlyEntryId())).toMatchObject({
        mime: file.type, previewUrl: 'blob:prepared', contentHash: HASH_123,
      }));
      upload.answer(HASH_123);
      await run;
      expect(uploadsGate(THREAD)).toBe('clear');
      expect(getAttachedImages(THREAD)).toEqual([{ hash: HASH_123, previewUrl: 'blob:prepared' }]);
    } finally {
      createUrl.mockRestore();
      revoke.mockRestore();
    }
  });

  it('cancels a queued Send when preparation fails instead of dispatching without the image', async () => {
    const rawBytes = new Uint8Array([60, 115, 118, 103]).buffer;
    const svg = new File([rawBytes], 'broken.svg', { type: 'image/svg+xml' });
    let fail!: (err: Error) => void;
    const prepare = () => new Promise<{ file: File; localPreviewUsable: boolean }>((_, reject) => { fail = reject; });
    const run = attachPendingUpload({ threadId: THREAD, file: svg, bytes: rawBytes, prepare });
    queueUploadSend(THREAD, { useCodingAgent: false, context: null });
    const dispatched = vi.fn();

    fail(new Error('the SVG could not be rendered'));
    await run;
    settleQueuedUploadSends(dispatched);

    expect(dispatched).not.toHaveBeenCalled();
    expect(queuedUploadSends.value.has(THREAD)).toBe(false);
    expect(uploadsGate(THREAD)).toBe('clear');
    expect(await storedIds()).toEqual([]);
    clearQueuedUploadSend(THREAD);
  });

  it('does not expose a raw SVG blob URL on the pending chip before rasterization', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:rasterized-png');
    try {
      const upload = heldUpload();
      const rawBytes = new Uint8Array([60, 115, 118, 103]).buffer;
      const svg = new File([rawBytes], 'icon.svg', { type: 'image/svg+xml' });
      const png = new File([pngBytes()], 'icon.png', { type: 'image/png' });
      let finish!: (image: { file: File; localPreviewUsable: boolean }) => void;
      const prepare = () => new Promise<{ file: File; localPreviewUsable: boolean }>((resolve) => { finish = resolve; });
      const run = attachPendingUpload({ threadId: THREAD, file: svg, bytes: rawBytes, prepare });

      expect(createUrl).not.toHaveBeenCalled();
      expect(getPendingUpload(THREAD, onlyEntryId())?.previewUrl).toBe('');

      finish({ file: png, localPreviewUsable: true });
      await uploadStarted();
      expect(createUrl).toHaveBeenCalledExactlyOnceWith(png);
      upload.answer(HASH_123);
      await run;
    } finally {
      createUrl.mockRestore();
    }
  });

  it('prepares a restored nonstandard image on resumePendingUpload before uploading', async () => {
    const png = new File([pngBytes()], 'icon.png', { type: 'image/png' });
    const spy = vi.spyOn(imageTranscode, 'prepareImageForUpload').mockResolvedValue({
      file: png,
      localPreviewUsable: true,
    });
    try {
      const upload = heldUpload();
      const svg = new File([new Uint8Array([60, 115, 118, 103])], 'icon.svg', { type: 'image/svg+xml' });
      const run = resumePendingUpload(THREAD, 'u-svg', svg);
      await uploadStarted();
      expect(spy).toHaveBeenCalledExactlyOnceWith(svg);
      expect(uploadThreadBlob).toHaveBeenCalledWith(THREAD, png, expect.anything());
      upload.answer(HASH_123);
      await run;
    } finally {
      spy.mockRestore();
    }
  });

  it('does not resurrect a cancelled upload when decode finishes', async () => {
    const bytes = pngBytes();
    const file = new File([bytes], 'photo.heic', { type: 'image/heic' });
    let finish!: (image: { file: File; localPreviewUsable: boolean }) => void;
    const prepare = () => new Promise<{ file: File; localPreviewUsable: boolean }>((resolve) => { finish = resolve; });
    const run = attachPendingUpload({ threadId: THREAD, file, bytes, prepare });
    cancelPendingUpload(THREAD, getPendingUploadIds()[0]);
    finish({ file: new File([bytes], 'photo.jpg', { type: 'image/jpeg' }), localPreviewUsable: true });
    await run;
    expect(uploadsGate(THREAD)).toBe('clear');
    expect(await storedIds()).toEqual([]);
    expect(uploadThreadBlob).not.toHaveBeenCalled();
  });

  it('the X deletes the record and aborts the request', async () => {
    const upload = heldUpload();
    void attach();
    await uploadStarted();
    const localId = onlyEntryId();
    cancelPendingUpload(THREAD, localId);
    expect(upload.signal()?.aborted).toBe(true);
    expect(await storedIds()).toEqual([]);
  });

  it('a landed image stays on the device while still attached', async () => {
    globalThis.fetch = vi.fn(() => new Promise<Response>(() => {})) as unknown as typeof fetch;
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    const localId = onlyEntryId();
    upload.answer('h1');
    await run;

    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect((await readPendingUploadStore()).uploads[0]).toMatchObject({ localId, landedHash: 'h1' });

    noteServerDraft(THREAD, '', ['h1']);
    expect(await storedIds()).toEqual([localId]);
  });

  it('a landed image the user removes from the draft is released', async () => {
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    upload.answer('h1');
    await run;
    patchDraft(THREAD, { image_hashes: [] });
    expect(await storedIds()).toEqual([]);
  });

  it('retains bytes across draft clearing and overlapping send leases, releasing only after settlement', async () => {
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    upload.answer('h1');
    await run;
    const releaseFirst = retainSendingImageHashes(['h1']);
    const releaseSecond = retainSendingImageHashes(['h1']);
    patchDraft(THREAD, { image_hashes: [] });
    expect(await storedIds()).toHaveLength(1);
    releaseFirst();
    releaseFirst();
    expect(await storedIds()).toHaveLength(1);
    releaseSecond();
    expect(await storedIds()).toEqual([]);
  });

  it('retains content-addressed bytes when refusal moves them into a different draft', async () => {
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    upload.answer('h1');
    await run;
    const release = retainSendingImageHashes(['h1']);
    patchDraft(THREAD, { image_hashes: [] });
    patchDraft('replacement-draft', { image_hashes: ['h1'] });
    release();
    expect(await storedIds()).toHaveLength(1);
    patchDraft('replacement-draft', { image_hashes: [] });
    expect(await storedIds()).toEqual([]);
  });

  it.each(['first-send', 'follow-up', 'retry'] as const)('retains landed bytes through an actual %s POST and refusal rollback', async (kind) => {
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    upload.answer('h1');
    await run;
    patchDraft(THREAD, { text: 'keep photo', mode: 'lucidos' });
    let answer!: (response: Response) => void;
    const posted = new Promise<Response>((resolve) => { answer = resolve; });
    globalThis.fetch = vi.fn(async (url) => String(url).includes('/chat') ? posted : new Response(null, { status: 204 })) as typeof fetch;
    let sending: Promise<unknown>;
    if (kind === 'retry') {
      showRestoredUnsentMessage({ eventId: 'retry-image', threadId: THREAD,
        body: { message: 'keep photo', mode: 'human', image_hashes: ['h1'], event_id: 'retry-image', thread_id: THREAD },
        phase: 'unsent', failedRetries: 0, ownerId: 'previous-page', sentAt: new Date().toISOString(), settlement: { kind: 'follow-up' } });
      patchDraft(THREAD, { text: '', image_hashes: [] });
      sending = retryUnsentMessage('retry-image');
    } else if (kind === 'first-send') sending = sendCompose(THREAD, { focus: false });
    else sending = sendFollowup(THREAD, 'keep photo', ['h1'], { focus: false });
    expect(await storedIds()).toHaveLength(1);
    answer(new Response(JSON.stringify({ error: 'refused' }), { status: 400, headers: { 'Content-Type': 'application/json' } }));
    await sending;
    expect(getDraft(THREAD).image_hashes).toContain('h1');
    expect(await storedIds()).toHaveLength(1);
  });

  it('owns the raw request before waiting for thread creation, even when persistence fails', async () => {
    _resetUnsentMessageRecordsForTesting(null);
    let started!: () => void;
    const waiting = new Promise<void>((resolve) => { started = resolve; });
    const sending = sendMessage('before thread start', ['h1'], { threadId: THREAD, focus: false, threadStarted: () => waiting });
    expect(liveUnsentMessageRecords()).toEqual([expect.objectContaining({
      body: expect.objectContaining({ message: 'before thread start', image_hashes: ['h1'] }), phase: 'sending',
    })]);
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify({ event_id: 'accepted' }), { status: 200 })) as typeof fetch;
    started();
    await sending;
    expect(liveUnsentMessageRecords()).toEqual([]);
  });

  it('keeps bytes after every answer is lost and through a retry until acceptance', async () => {
    const upload = heldUpload();
    const run = attach();
    await uploadStarted();
    upload.answer('h1');
    await run;
    vi.useFakeTimers();
    try {
      globalThis.fetch = vi.fn(async (url) => {
        if (String(url).includes('/chat')) throw transportDrop();
        return new Response(null, { status: 204 });
      }) as typeof fetch;
      const sending = sendFollowup(THREAD, 'lost reply', ['h1'], { focus: false });
      await vi.runAllTimersAsync();
      await sending;
      expect(await storedIds()).toHaveLength(1);
      const eventId = [...unsentMessages.value.keys()][0];
      expect(eventId).toBeDefined();
      let accept!: (response: Response) => void;
      const posted = new Promise<Response>((resolve) => { accept = resolve; });
      globalThis.fetch = vi.fn(async () => posted) as typeof fetch;
      const retry = retryUnsentMessage(eventId);
      expect(await storedIds()).toHaveLength(1);
      accept(new Response(JSON.stringify({ event_id: eventId }), { status: 200 }));
      await retry;
      expect(await storedIds()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a discarded draft cancels its uploads and deletes their records', async () => {
    const upload = heldUpload();
    void attach();
    await uploadStarted();
    const thread = threadMap.value.get(THREAD)!;
    threadMap.value = new Map([[THREAD, { ...thread, meta: { ...thread.meta, state: 'discarded' } }]]);
    expect(upload.signal()?.aborted).toBe(true);
    expect(getPendingUploadIds()).toEqual([]);
    expect(await storedIds()).toEqual([]);
  });

  it('a thread row that goes away takes its uploads with it', async () => {
    heldUpload();
    void attach();
    await uploadStarted();
    threadMap.value = new Map();
    expect(getPendingUploadIds()).toEqual([]);
    expect(await storedIds()).toEqual([]);
  });

  it('a failed upload keeps its record, so a reload can still retry it', async () => {
    vi.mocked(uploadThreadBlob).mockRejectedValue(refusal(415, 'That file is a PDF'));
    await attach();
    expect(await storedIds()).toHaveLength(1);
  });

  it('replaces the stored source in place after transcoding without deleting it first', async () => {
    const memory = createMemoryPendingUploadBackend();
    const deleteSpy = vi.spyOn(memory, 'deleteUpload');
    _resetPendingUploadRecordsForTesting(memory);
    const upload = heldUpload();
    const source = new File([new Uint8Array([1, 2, 3])], 'photo.avif', { type: 'image/avif' });
    const replacement = new File([new Uint8Array([4, 5, 6, 7])], 'photo.png', { type: 'image/png' });
    const run = attachPendingUpload({
      threadId: THREAD,
      file: source,
      bytes: new Uint8Array([1, 2, 3]).buffer,
      prepare: async () => ({ file: replacement, localPreviewUsable: true }),
    });
    await uploadStarted();
    expect(deleteSpy).not.toHaveBeenCalled();
    expect((await readPendingUploadStore()).uploads).toEqual([
      expect.objectContaining({ name: 'photo.png', mime: 'image/png', size: 4 }),
    ]);
    expect(await memory.listUploadHistory()).toEqual([
      expect.objectContaining({ name: 'photo.png', mime: 'image/png', size: 4 }),
    ]);
    upload.answer('h-transcoded');
    await run;
  });

  it('cleans up the pending entry and queued send when a restored file read rejects during preparation', async () => {
    queueUploadSend(THREAD, { useCodingAgent: false, context: null });
    const unreadable = new File([new Uint8Array([1, 2])], 'photo.heic', { type: 'image/heic' });
    vi.spyOn(unreadable, 'arrayBuffer').mockRejectedValue(new Error('storage evicted'));
    await resumePendingUpload(THREAD, 'restored-heic', unreadable);
    expect(getPendingUploadIds()).toEqual([]);
    expect(queuedUploadSends.value.has(THREAD)).toBe(false);
    expect(toasts.value.some((t) => t.type === 'error')).toBe(true);
  });

  it('releases an unreplaced original from storage quota once the server draft confirms the transcoded hash', async () => {
    try {
      notePendingUploadsOwnedElsewhere([{
        localId: 'other',
        threadId: 'other-thread',
        name: 'other.png',
        mime: 'image/png',
        bytes: new ArrayBuffer(0),
        size: PENDING_UPLOAD_MAX_BYTES - 10,
        createdAt: Date.now(),
        ownerId: 'other-tab',
      }]);
      const sourceBytes = new Uint8Array(6);
      const overCapReplacement = new File([new Uint8Array(11)], 'photo.png', { type: 'image/png' });
      const upload = heldUpload();
      const run = attachPendingUpload({
        threadId: THREAD,
        file: new File([sourceBytes], 'photo.avif', { type: 'image/avif' }),
        bytes: sourceBytes.buffer,
        prepare: async () => ({ file: overCapReplacement, localPreviewUsable: true }),
      });
      await uploadStarted();
      upload.answer('h-png');
      await run;

      expect((await readPendingUploadStore()).uploads).toEqual([
        expect.objectContaining({ name: 'photo.avif', transcodedLandedHash: 'h-png' }),
      ]);

      noteServerDraft(THREAD, '', ['h-png']);
      expect(await storedIds()).toEqual([]);
      expect(persistPendingUpload({
        localId: 'next-upload',
        threadId: THREAD,
        name: 'next.png',
        mime: 'image/png',
        bytes: new Uint8Array(6).buffer,
      })).toBe(true);
    } finally {
      _resetComposeSyncForTesting();
    }
  });

  it('a device that cannot store still uploads, and says so once', async () => {
    const failing: PendingUploadBackend = {
      ...createMemoryPendingUploadBackend(),
      putUpload: async () => { throw new DOMException('The quota has been exceeded.', 'QuotaExceededError'); },
    };
    _resetPendingUploadRecordsForTesting(failing);
    vi.mocked(uploadThreadBlob).mockResolvedValue({ hash: 'h1', mime: 'image/png', byte_size: 3 });
    await attach();
    await readPendingUploadStore();
    expect(getDraft(THREAD).image_hashes).toEqual(['h1']);
    expect(toasts.value.filter((t) => t.type === 'warning')).toHaveLength(1);
  });
});

function getPendingUploadIds(): string[] {
  return [...(pendingUploadsMap().get(THREAD) ?? [])].map((u) => u.localId);
}
