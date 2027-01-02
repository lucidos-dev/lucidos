import { runSignal, runTimeout, whileRun } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { API, isTransientFetchError } from '../../api/client';
import { beginRestoreConnection, acceptRestoreHello, hasRestoreRuntime } from '../restoreRuntime';
import { noteRestoreAdmitted, stopWatchingRestoreAdmission, watchRestoreAdmission } from '../restoreAdmissionWatchdog';
import { DeviceDatabaseReleasedError, DeviceDatabaseStalledError } from '../deviceDatabase';
import { consumeProvisionalReads, restoreAdmissionEpoch, restoreAdmissionPhase } from '../../utils/restoreAdmission';
import { EVENT_STREAM_RETRY_MS, eventStreamTargets, openEventStream, openDirectEventStream, SSE_WORKER_NAME, type EventStreamTargets, type StreamDrop } from '@lucidos/event-stream';
import { REMOTE_GATEWAY, WORKSPACE_ID, homeWorkspaceIsBound, withHomeBase } from '../../utils/basePath';
import { workspaceRefused } from '../workspaceRefusal';
import { postClientLog } from '../../utils/clientLog';
import { getEventStream, noteEventFrame, setEventStream } from './event-stream';
import { fanOutEventFrame, fanOutEventStreamStatus } from './app-frame-channel';
import { showToast, removeToast } from '../store';
import { errorDetail } from '../../utils/errorDetail';
import { forgetTreeBackfillOrder } from './treeBackfill';
import { checkConnection, EngineFitUnreadError, engineFitsThisPage } from './connection';
import { lazyModule } from '../../utils/lazyComponent';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { pruneClosedWindows } from '../../utils/windowStorage';
import { knownWindows } from '../windowPeers';
import { isStorageQuotaError } from '../../utils/workspaceStorage';
import { loadThreadSync } from './thread-sync-module';

const eventSink = lazyModule(loadThreadSync);

const STORAGE_STALL_TOAST_KEY = 'restore-admission-storage-stall';

const storageStalls = workspaceState(() => 0);

const reconnectTimer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);

function reportAdmissionFailure(err: unknown): void {
  if (err instanceof DeviceDatabaseReleasedError || err instanceof EngineFitUnreadError || isTransientFetchError(err)) return;
  if (!(err instanceof DeviceDatabaseStalledError)) {
    showToast(`Workspace restore recovery could not finish: ${errorDetail(err)}`, 'error', { title: 'Workspace recovery' });
    return;
  }
  if (++storageStalls.current < 2) return;
  showToast("This device's storage did not respond. You can read, but sending waits until it answers. Lucidos keeps trying.", 'warning', {
    key: STORAGE_STALL_TOAST_KEY,
    title: 'Device storage',
    action: { label: 'Retry', onClick: retryEventStreamNow },
  });
}

function retryEventStreamNow(): void {
  disconnectThreadEvents({ preserveAdmitted: true });
  needsResyncOnOpen.current = true;
  connectThreadEvents();
}

function hostTargets(): EventStreamTargets {
  const targets = eventStreamTargets(API);
  if (homeWorkspaceIsBound()) return targets;
  // INVARIANT: Code loads only from the home workspace, and a worker serves one stream, so its name carries the workspace.
  return { ...targets, workerUrl: eventStreamTargets(withHomeBase('/api/v1')).workerUrl, workerName: `${SSE_WORKER_NAME} ${WORKSPACE_ID}` };
}

function markEventStreamStatus(status: 'connecting' | 'connected' | 'disconnected'): void {
  if (typeof document === 'undefined') return;
  document.documentElement.dataset.lucidosEventStream = status;
}

const needsResyncOnOpen = workspaceState(() => false);

const sseGeneration = workspaceState(() => 0);

const dispatchEpoch = workspaceState(() => 0);
const lastAdmittedGeneration = workspaceState<string | null | undefined>(() => undefined);
const pending = workspaceState<Array<(sink: typeof import('./thread-sync')) => void>>(() => []);
const draining = workspaceState(() => false);
const sinkReady = workspaceState(() => false);
const drain = () => {
  if (draining.current) return;
  const sink = eventSink.get();
  draining.current = true;
  try {
    while (pending.current.length) pending.current.shift()!(sink);
  } catch (error) {
    const storageQuotaExceeded = isStorageQuotaError(error);
    if (storageQuotaExceeded && pruneClosedWindows(Date.now(), 1, new Set(knownWindows().map((peer) => peer.id))) > 0) {
      showToast("This device's browser storage was full. Lucidos cleared saved state from closed windows and is refreshing your threads.", 'warning', {
        title: 'Storage freed', key: 'event-dispatch-error',
      });
      queueMicrotask(whileRun(retryEventStreamNow));
      return;
    }
    const message = storageQuotaExceeded
      ? "This device's browser storage is full, so some threads may be out of date. Reconnect to refresh them. If this keeps coming back, clear this site's data in your browser settings."
      : `Live updates could not be applied: ${errorDetail(error)}`;
    showToast(message, 'error', {
      title: storageQuotaExceeded ? 'Live updates interrupted' : undefined,
      key: 'event-dispatch-error', action: { label: 'Reconnect', onClick: retryEventStreamNow },
    });
  } finally { draining.current = false; }
};

const loadSink = async (onDemand: boolean) => {
  const epoch = dispatchEpoch.current;
  const loaded = onDemand ? await eventSink.preload() : await eventSink.prefetch();
  if (!loaded) {
    if (epoch !== dispatchEpoch.current) return;
    showToast('Live update code could not load. Your updates are waiting.', 'error', {
      key: 'event-dispatch-error', action: { label: 'Retry', pending: 'Loading live updates…', onClick: () => loadSink(true) },
    });
    return;
  }
  if (epoch !== dispatchEpoch.current) return;
  sinkReady.current = true;
  removeToast('event-dispatch-error');
  drain();
};
const enqueue = (task: (sink: typeof import('./thread-sync')) => void) => {
  pending.current.push(task);
  if (sinkReady.current) drain();
};

export function connectThreadEvents(): void {
  if (getEventStream() || workspaceRefused.peek()) return;

  const run = runSignal();
  const gen = ++sseGeneration.current;
  sinkReady.current ||= eventSink.isLoaded();
  const epoch = dispatchEpoch.current;
  prefetchWhenIdle({ preload: () => !run.aborted && epoch === dispatchEpoch.current ? loadSink(false) : Promise.resolve() });
  let restoreEpoch = 0;
  let admitted = true;
  const beginEpoch = () => {
    restoreEpoch = beginRestoreConnection();
    admitted = !hasRestoreRuntime();
    if (!admitted) watchRestoreAdmission(() => { if (gen === sseGeneration.current) getEventStream()?.restart(); });
  };
  beginEpoch();
  let frames: Promise<void> = Promise.resolve();
  markEventStreamStatus('connecting');

  const admittedOpen = (hadProvisionalReads = false) => {
    if (run.aborted || gen !== sseGeneration.current) return;
    const admissionEpoch = restoreAdmissionEpoch();
    markEventStreamStatus('connected');
    fanOutEventStreamStatus('open');
    const reopenedAfterError = needsResyncOnOpen.current;
    needsResyncOnOpen.current = false;
    enqueue((sink) => sink.onStreamOpen(reopenedAfterError, { hadProvisionalReads, admissionEpoch }));
  };
  const dispatchFrame = (data: string) => {
    fanOutEventFrame(data);
    enqueue((sink) => sink.handleHostFrame(data));
  };
  const handlers = {
    onFrame: (data: string) => {
      if (run.aborted || gen !== sseGeneration.current) return;
      noteEventFrame();
      if (!hasRestoreRuntime()) { dispatchFrame(data); return; }
      const frameEpoch = restoreEpoch;
      frames = frames.then(async () => {
        if (run.aborted || gen !== sseGeneration.current || frameEpoch !== restoreEpoch) return;
        const frame = JSON.parse(data) as { type?: string; data?: { restore_generation?: unknown } };
        if (frame.type === 'StreamHello') {
          const generation = frame.data?.restore_generation;
          if (generation !== null && (typeof generation !== 'string'
            || !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(generation))) {
            throw new Error('The event stream did not identify its restore generation');
          }
          if (!await engineFitsThisPage() || gen !== sseGeneration.current || frameEpoch !== restoreEpoch) return;
          const accepted = await acceptRestoreHello(frameEpoch, generation);
          if (!accepted || gen !== sseGeneration.current || frameEpoch !== restoreEpoch) return;
          if (lastAdmittedGeneration.current !== undefined && lastAdmittedGeneration.current !== generation) pending.current.length = 0;
          lastAdmittedGeneration.current = generation as string | null;
          admitted = true;
          noteRestoreAdmitted();
          storageStalls.current = 0;
          removeToast(STORAGE_STALL_TOAST_KEY);
          enqueue((sink) => sink.flushAdmittedComposeDrafts());
          const hadProvisionalReads = consumeProvisionalReads();
          admittedOpen(hadProvisionalReads);
        } else if (admitted) dispatchFrame(data);
      }).catch((err: unknown) => {
        if (run.aborted || gen !== sseGeneration.current || frameEpoch !== restoreEpoch) return;
        postClientLog('restore-admission', 'failed', { phase: restoreAdmissionPhase(), error: errorDetail(err) });
        reportAdmissionFailure(err);
        disconnectThreadEvents({ preserveAdmitted: true });
        needsResyncOnOpen.current = true;
        reconnectTimer.current = runTimeout(() => {
          reconnectTimer.current = null;
          connectThreadEvents();
        }, EVENT_STREAM_RETRY_MS);
      });
    },

    onOpen: () => {
      if (run.aborted || gen !== sseGeneration.current) return;
      beginEpoch();
      if (admitted) admittedOpen();
    },

    onError: (drop: StreamDrop) => {
      if (run.aborted || gen !== sseGeneration.current) return;
      beginEpoch();

      if (drop.reason !== 'error') {
        const { reason, ...detail } = drop;
        postClientLog('event-stream', reason, detail);
      }

      needsResyncOnOpen.current = true;
      forgetTreeBackfillOrder();
      markEventStreamStatus('disconnected');
      fanOutEventStreamStatus('error');
      if (REMOTE_GATEWAY !== null || !homeWorkspaceIsBound()) {
        void checkConnection().catch((e: unknown) => {
          postClientLog('event-stream', 'remote recovery read failed', { error: errorDetail(e) });
        });
      }

      if (getEventStream()?.ownsReconnect) return;

      getEventStream()?.close();
      setEventStream(null);
      if (reconnectTimer.current) clearTimeout(reconnectTimer.current);
      reconnectTimer.current = runTimeout(() => {
        reconnectTimer.current = null;
        connectThreadEvents();
      }, EVENT_STREAM_RETRY_MS);
    },
  };

  setEventStream(REMOTE_GATEWAY === null
    ? openEventStream(hostTargets(), handlers, { pongs: true })
    : openDirectEventStream(hostTargets(), handlers));
}

export function reviveThreadEvents(): void {
  const stream = getEventStream();
  if (stream && stream.revalidate() !== 'stale') return;
  disconnectThreadEvents({ preserveAdmitted: true });
  connectThreadEvents();
}

export function disconnectThreadEvents({ preserveAdmitted = false }: { preserveAdmitted?: boolean } = {}): void {
  if (!preserveAdmitted) {
    dispatchEpoch.current++;
    sinkReady.current = false;
    pending.current.length = 0;
    lastAdmittedGeneration.current = undefined;
  }
  beginRestoreConnection();
  stopWatchingRestoreAdmission();
  sseGeneration.current++;
  needsResyncOnOpen.current = false;
  forgetTreeBackfillOrder();
  if (reconnectTimer.current) {
    clearTimeout(reconnectTimer.current);
    reconnectTimer.current = null;
  }
  markEventStreamStatus('disconnected');
  fanOutEventStreamStatus('error');
  getEventStream()?.close();
  setEventStream(null);
}

