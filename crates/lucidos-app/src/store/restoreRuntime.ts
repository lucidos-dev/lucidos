import { inRun } from './workspaceRun';
import { workspaceState } from './workspaceState';
import { installDirectRequestAdmission } from '@lucidos/restore-generation';
import { bindSourceGeneration, observeSourceGeneration, sourceGeneration } from '../utils/restoreSourceGeneration';
import { WORKSPACE_ID } from '../utils/basePath';
import { generateUuid } from '../utils/uuid';
import { installRestoreAdmission, preserveRestoreSources, queuedRestoreSourceId, restoreAdmissionChanged, waitForRestoreAdmission,
  type RestoreAdmissionPhase } from '../utils/restoreAdmission';
import { createRecoveredDraft } from '../api/client/threads';
import { queuedUploadSends } from './uploadSendIntents';
import { pendingUploads } from './pendingUploads';
import { unsentMessages } from './unsentMessages';
import { composeDrafts } from './composeDrafts';
import { composeSelections, pendingComposeSelection } from './composeSelections';
import { pageOwnerId, holdPageOwnerLock, liveOwnerIds } from './pageOwner';
import { livePendingUploadRecords, readArchivedUploadBytes, readPendingUploadHistory, readPendingUploadStore } from './pendingUploadRecords';
import { liveUnsentMessageRecords, readUnsentMessageStore } from './unsentMessageRecords';
import { RestoreGenerationBarrier, type RestoreGeneration } from './restoreGeneration';
import { createRestoreGenerationStore } from './restoreGenerationRecords';
import { captureHistoricalSources } from './restoreHistoricalSources';
import { captureRestoreIntent } from './restoreIntentCapture';
import { recoverRestoreDrafts } from './restoreDraftRecovery';
import type { RestoreSourceReference } from './restoreSourceActions';
import { lazyModule } from '../utils/lazyComponent';

const runtime = workspaceState<ReturnType<typeof createRuntime> | undefined>(() => undefined);

const sourceActions = lazyModule(() => import('./restoreSourceActions'));

async function loadSourceActions() {
  if (!await sourceActions.preload()) throw new Error('Restore review could not load');
  return sourceActions.get();
}

function createRuntime() {
  installDirectRequestAdmission(() => {
    const generation = bindSourceGeneration();
    return {
      get header() { return generation() ?? 'none'; },
      wait: waitForRestoreAdmission,
      assertCurrent() {
        if (sourceGeneration() !== generation()) throw new Error('Workspace restored; review intent before submitting again.');
      },
    };
  });
  holdPageOwnerLock();
  const store = createRestoreGenerationStore(WORKSPACE_ID, pageOwnerId);
  let ready = false;
  let admissionEpoch = 0;
  let epoch = 0;
  let phase: RestoreAdmissionPhase = 'awaiting-hello';
  let waiters: Array<() => void> = [];
  const barrier = new RestoreGenerationBarrier(store, {
    capture: async () => {
      document.body.inert = true;
      return captureRestoreIntent({ ownerId: pageOwnerId, readUploads: readPendingUploadStore, readUnsent: readUnsentMessageStore,
        readComposers: async () => {
          const origin = sourceGeneration();
          const drafts = structuredClone(composeDrafts.peek());
          const selections = structuredClone(composeSelections.peek());
          const pendingSelection = structuredClone(pendingComposeSelection.peek());
          const unsent = structuredClone([...new Map([...liveUnsentMessageRecords(),
            ...[...unsentMessages.peek()].map(([eventId, message]) => ({ ...message,
              eventId, ownerId: pageOwnerId, sourceGeneration: origin, sentAt: new Date().toISOString(), phase: 'unsent' as const })),
          ].map((r) => [r.eventId, r])).values()]);
          const entries = [...pendingUploads.peek().values()].flat();
          const queued = structuredClone([...queuedUploadSends.peek()].map(([threadId, intent]) => ({ threadId, intent,
            ownerId: pageOwnerId, sourceGeneration: origin, localIds: entries.filter((u) => u.threadId === threadId).map((u) => u.localId),
            text: drafts.get(threadId)?.text ?? '' })));
          const retainedUploads = structuredClone(livePendingUploadRecords());
          const retainedIds = new Set(retainedUploads.map((r) => r.localId));
          const pendingFiles = await Promise.all(entries.filter((entry) => !retainedIds.has(entry.localId)).map(async (entry) => ({
            localId: entry.localId, threadId: entry.threadId, name: entry.file.name, mime: entry.mime,
            landedHash: entry.contentHash,
            bytes: await inRun(entry.file.arrayBuffer()), size: entry.file.size, createdAt: Date.now(), ownerId: pageOwnerId, sourceGeneration: origin,
          })));
          const uploads = [...retainedUploads, ...pendingFiles];
          return { drafts, selections, pendingSelection, uploads, unsent, queued };
        } });
    },
    reload: () => window.location.reload(),
  });
  installRestoreAdmission({ ready: () => ready, phase: () => phase, provisional: () => admissionEpoch === 0,
    epoch: () => admissionEpoch, wait: async () => {
    while (!ready) await new Promise<void>((resolve) => { waiters.push(resolve); });
  } });
  return {
    async reviewSources() {
      const connection = epoch;
      const { readRestoreSourceReview } = await loadSourceActions();
      return readRestoreSourceReview(store, {
        isCurrent: () => ready && epoch === connection && barrier.isReady(connection),
        readLiveOwners: liveOwnerIds,
      });
    },
    async copySource(reference: RestoreSourceReference) {
      const connection = epoch;
      const generation = sourceGeneration();
      if (!ready || generation === null) throw new Error('Restore review is not ready');
      const { copyRestoreSourceForReview } = await loadSourceActions();
      return copyRestoreSourceForReview(store, generation, reference, {
        allocateId: generateUuid,
        isCurrent: () => ready && epoch === connection && barrier.isReady(connection),
        createDraftIfAbsent: (id, source) => createRecoveredDraft(id, generation, source),
      });
    },
    begin() {
      ready = false;
      epoch = barrier.beginConnection();
      phase = 'awaiting-hello';
      restoreAdmissionChanged();
      return epoch;
    },
    async hello(connection: number, generation: RestoreGeneration): Promise<boolean> {
      const enter = (next: RestoreAdmissionPhase) => { if (connection === epoch) phase = next; };
      let admission;
      enter('generation');
      try {
        admission = await barrier.acceptHello(connection, generation);
      } catch (error) {
        document.body.inert = false;
        throw error;
      }
      if (admission !== 'ready') return false;
      const current = () => connection === epoch && barrier.isReady(connection);
      enter('local-records');
      const [pending, unsent] = await Promise.all([readPendingUploadHistory(), readUnsentMessageStore()]);
      if (!current()) return false;
      enter('historical-sources');
      const historical = await captureHistoricalSources(generation, pending, unsent);
      if (!current()) return false;
      enter('journal');
      await store.journalHistorical(generation, historical, generateUuid(), readArchivedUploadBytes);
      if (!current()) return false;
      enter('recoveries');
      const records = await store.readRecoveries();
      if (!current()) return false;
      preserveRestoreSources(records.flatMap((r) => r.intent.drafts.flatMap((d) => d.uploads?.map((u) => u.localId) ?? [])),
        records.flatMap((r) => r.intent.unsentMessages?.map((s) => s.eventId) ?? []),
        records.flatMap((r) => r.intent.queuedUploadSends?.map(queuedRestoreSourceId) ?? []));
      if (generation !== null) {
        enter('draft-recovery');
        const result = await recoverRestoreDrafts(store, generation, { allocateId: generateUuid, isCurrent: current, readLiveOwners: liveOwnerIds,
          createDraftIfAbsent: (id, source) => createRecoveredDraft(id, generation, source) });
        if (result.status !== 'ready') return false;
      }
      if (!current()) return false;
      observeSourceGeneration(generation, barrier.baselineFromPageLoad);
      ready = true;
      admissionEpoch++;
      phase = 'admitted';
      restoreAdmissionChanged();
      const released = waiters;
      waiters = [];
      for (const resolve of released) resolve();
      return true;
    },
  };
}

export function installRestoreRuntime(): void { runtime.current ??= createRuntime(); }
export function hasRestoreRuntime(): boolean { return runtime.current !== undefined; }
export function beginRestoreConnection(): number { return runtime.current?.begin() ?? 0; }
export async function acceptRestoreHello(connection: number, generation: RestoreGeneration): Promise<boolean> {
  return await runtime.current?.hello(connection, generation) ?? true;
}

export async function readRetainedRestoreSources() {
  if (!runtime.current) throw new Error('Restore review is not ready');
  return runtime.current.reviewSources();
}

export async function copyRetainedRestoreSource(reference: RestoreSourceReference): Promise<string> {
  if (!runtime.current) throw new Error('Restore review is not ready');
  return runtime.current.copySource(reference);
}
