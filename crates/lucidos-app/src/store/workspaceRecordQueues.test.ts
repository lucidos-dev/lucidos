import { expect, it, vi } from 'vitest';
import { endRun, startRun } from './workspaceRun';
import { createWorkspaceState } from './workspaceState';
import { showToast } from './store';
import { pendingDecisions, unsentPicks } from './pendingDecisions';
import {
  _resetPendingUploadRecordsForTesting, createMemoryPendingUploadBackend, persistPendingUpload,
  livePendingUploadRecords, _pendingUploadWritesSettledForTesting,
} from './pendingUploadRecords';
import {
  _resetUnsentMessageRecordsForTesting, createMemoryUnsentMessageBackend, persistSendingMessage,
  markUnsentMessageRecordUnsent, liveUnsentMessageRecords, readUnsentMessageStore,
} from './unsentMessageRecords';

vi.mock('./store', () => ({ showToast: vi.fn() }));

it('finishes queued writes against their original databases without showing late warnings', async () => {
  const aUploads = createMemoryPendingUploadBackend();
  const bUploads = createMemoryPendingUploadBackend();
  const aMessages = createMemoryUnsentMessageBackend();
  const bMessages = createMemoryUnsentMessageBackend();
  let rejectFirstWrite!: (error: Error) => void;
  const firstWrite = new Promise<void>((_, reject) => { rejectFirstWrite = reject; });
  _resetPendingUploadRecordsForTesting({
    ...aUploads,
    async putUpload(record) {
      if (record.localId === 'late-failure') return firstWrite;
      await aUploads.putUpload(record);
    },
  });
  _resetUnsentMessageRecordsForTesting({
    ...aMessages,
    async put(record) {
      await firstWrite.catch(() => {});
      await aMessages.put(record);
    },
  });
  const upload = { threadId: 't', name: 'image.png', mime: 'image/png', bytes: new ArrayBuffer(1) };
  persistPendingUpload({ ...upload, localId: 'late-failure' });
  persistPendingUpload({ ...upload, localId: 'kept' });
  persistSendingMessage({
    eventId: 'e', threadId: 't', sentAt: '2027-01-01T00:00:00Z', settlement: { kind: 'follow-up' },
    body: { message: 'Hello', mode: 'human', event_id: 'e', thread_id: 't' },
  });
  markUnsentMessageRecordUnsent('e', 1);
  const pendingWrites = _pendingUploadWritesSettledForTesting();
  await Promise.resolve();
  endRun();
  createWorkspaceState();
  startRun();
  expect(livePendingUploadRecords()).toEqual([]);
  expect(liveUnsentMessageRecords()).toEqual([]);
  _resetPendingUploadRecordsForTesting(bUploads);
  _resetUnsentMessageRecordsForTesting(bMessages);
  rejectFirstWrite(new Error('Storage unavailable'));
  await pendingWrites;
  await expect.poll(() => aMessages.list()).toMatchObject([{ eventId: 'e', phase: 'unsent' }]);
  expect(await aUploads.listUploads()).toMatchObject([{ localId: 'kept' }]);
  expect(await bUploads.listUploads()).toEqual([]);
  expect(await readUnsentMessageStore()).toEqual([]);
  expect(showToast).not.toHaveBeenCalled();
});

it('resets decisions in place without deleting an unsent answer from device storage', async () => {
  const backend = createMemoryUnsentMessageBackend();
  _resetUnsentMessageRecordsForTesting(backend);
  const other = pendingDecisions<string>();
  const signal = other.map;
  other.set('card', 'answer');
  const placement = { event_id: 'answer-event', input_chain: 'chain', input_seq: 1 };
  unsentPicks.set('card', { threadId: 't', placement, answer: { kind: 'Selected', option_id: 'yes' } });
  persistSendingMessage({
    eventId: placement.event_id, threadId: 't', sentAt: '2027-01-01T00:00:00Z', settlement: { kind: 'follow-up' },
    body: { message: 'Yes', mode: 'human', event_id: placement.event_id, thread_id: 't' },
  });
  await readUnsentMessageStore();

  endRun();
  createWorkspaceState();
  startRun();

  expect(other.map).toBe(signal);
  expect(signal.value.size).toBe(0);
  expect(unsentPicks.map.value.size).toBe(0);
  expect(await backend.list()).toMatchObject([{ eventId: placement.event_id }]);
});
