/**
 * @vitest-environment jsdom
 *
 * How the shell drives its event-stream transport, and what it must do
 * differently when that transport is the shared worker rather than its own
 * EventSource.
 *
 * The frame path is deliberately identical: a relayed frame and a direct one
 * are the same string, so everything downstream is untouched. What differs is
 * who retries, and dropping our port on a shared connection would take the
 * stream down for every other document of the workspace.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { effect, signal } from '@preact/signals-core';
import type { StreamDrop, StreamHealth } from '@lucidos/event-stream';
import { gapClearedProgress, gapRefreshedVersion } from '../eventGap';
import { engineVersionStatusVersion } from '../engineVersionStatus';
import type { BootstrapRequestOptions, BootstrapSliceTable } from '../bootstrapRequester';
import { joinSliceLoadsDuring, startSliceLoad } from '../bootstrapSliceLoads';
import type { BootstrapRead } from '../../api/client/bootstrap';

const bootstrap = vi.hoisted(() => ({
  requestBootstrap: vi.fn((options?: BootstrapRequestOptions) => {
    const snapshot = Promise.resolve();
    if (options?.gapRepair) joinSliceLoadsDuring(snapshot, options.gapRepair);
    return snapshot;
  }),
  holdGlobalFrame: vi.fn((apply: () => void) => apply()),
  reportBootstrapError: vi.fn(),
}));
vi.mock('../bootstrap', () => bootstrap);
import type { RestoreAdmissionPhase } from '../../utils/restoreAdmission';
import type { Loadable } from '../types';

const postClientLog = vi.fn();
vi.mock('../../utils/clientLog', () => ({ postClientLog }));

const ERROR: StreamDrop = { reason: 'error' };
let restoreRuntimeActive = false;
let clearPhaseOnRestoreBegin = false;
let restoreEpoch = 0;
let admittedEpoch = 0;
const acceptRestoreHello = vi.fn(async (_epoch: number, _generation: string | null) => {
  admittedEpoch++;
  return true;
});
vi.mock('../restoreRuntime', () => ({
  hasRestoreRuntime: () => restoreRuntimeActive,
  beginRestoreConnection: () => {
    if (clearPhaseOnRestoreBegin) admissionPhase = 'admitted';
    return ++restoreEpoch;
  },
  acceptRestoreHello,
}));
afterEach(() => { restoreRuntimeActive = false; clearPhaseOnRestoreBegin = false; });

let admissionPhase: RestoreAdmissionPhase = 'admitted';
vi.mock('../../utils/restoreAdmission', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  restoreAdmissionPhase: () => admissionPhase,
  restoreAdmissionEpoch: () => restoreRuntimeActive ? admittedEpoch : 0,
}));
afterEach(() => { admissionPhase = 'admitted'; });

const refreshThreadEvents = vi.fn(async (_id: string) => {});
const markLoadedThreadsStale = vi.fn();
const clearPrefetchedThreadEvents = vi.fn();
const isThreadEventsLoading = vi.fn((_id: string) => false);
const refreshThreadSummaryById = vi.fn(async (_id: string) => true);
const threadNeedsFamilyRefresh = vi.fn((_id: string) => false);
vi.mock('./thread-loading', () => ({
  refreshThreadEvents,
  markLoadedThreadsStale,
  clearPrefetchedThreadEvents,
  isThreadEventsLoading,
  refreshThreadSummaryById,
  threadNeedsFamilyRefresh,
}));

const refreshThreadList = vi.fn(async () => {});
vi.mock('./thread-list-refresh', () => ({ refreshThreadList }));

let opened: {
  handlers: { onFrame: (d: string) => void; onOpen: () => void; onError: (drop: StreamDrop) => void };
  opts: { pongs: boolean };
  stream: {
    close: ReturnType<typeof vi.fn>;
    ownsReconnect: boolean;
    submitPong: ReturnType<typeof vi.fn>;
    revalidate: ReturnType<typeof vi.fn>;
    restart: ReturnType<typeof vi.fn>;
  };
} | null = null;

let nextOwnsReconnect = false;

let nextHealth: StreamHealth = 'live';

let openedTargets: { streamUrl: string; pongUrl: string; workerUrl: string } | null = null;

const openEventStream = vi.fn((targets, handlers, opts) => {
  const stream = {
    close: vi.fn(),
    ownsReconnect: nextOwnsReconnect,
    submitPong: vi.fn(),
    revalidate: vi.fn(() => nextHealth),
    restart: vi.fn(),
  };
  openedTargets = targets;
  opened = { handlers, opts, stream };
  return stream;
});
const openDirectEventStream = vi.fn((targets, handlers) => openEventStream(targets, handlers, {pongs: true}));
let remoteGateway: string | null = null;
vi.mock('../../utils/basePath', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  get REMOTE_GATEWAY() { return remoteGateway; },
  homeWorkspaceIsBound: () => homeBound,
}));
let homeBound = true;
afterEach(() => { remoteGateway = null; homeBound = true; });
vi.mock('@lucidos/event-stream', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  openEventStream,
  openDirectEventStream,
}));

const fanOutEventStreamStatus = vi.fn();
const fanOutEventFrame = vi.fn();
vi.mock('./app-frame-channel', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  fanOutEventStreamStatus,
  fanOutEventFrame,
}));

const threadMap = signal(new Map<string, { meta: { id: string }; eventsLoaded: boolean }>());
const focusedThreadId = signal<string | null>(null);
const recommendedCleanupProgress = gapClearedProgress<{ done: number; total: number }>();
const diskUsageVersion = gapRefreshedVersion();
const artifacts = signal<Loadable<string[]>>({ status: 'not-loaded' });
vi.mock('../store', () => ({
  artifacts,
  expandedFolders: signal(new Set()),
  engineRestarting: signal(false),
  threadMap,
  focusedThreadId,
  promptFootprintVersion: signal(0),
  changes: signal([]),
  appliedChanges: signal([]),
  changesHasMore: signal(false),
  updateAvailable: signal(false),
  applyingChangeIds: signal(new Set()),
  applyingNowThreadIds: signal(new Map()),
  generatedTitleIds: new Set(),
  codingAgentSessionVersion: signal(0),
  memoryRebuildProgress: signal(null),
  backupProgress: signal(null),
  recommendedCleanupProgress,
  diskUsageVersion,
  recoveryProgress: signal(null),
  panelOverlay: signal(null),
  notificationDetailPending: signal(false),
  showConfirm: vi.fn(),
  showToast: vi.fn(),
  dismissToast: vi.fn(),
  removeToast: vi.fn(),
  repoSource: signal(null),
}));

const readHealthNow = vi.fn();
vi.mock('../../api/client', async () => ({
  API: '/api/v1',
  postMcpConsent: vi.fn(),
  readHealthNow,
  checkHealth: vi.fn(async () => ({ status: 'failed', error: 'down' })),
  listArtifacts: (await vi.importActual<typeof import('../../api/client/apps')>('../../api/client/apps')).listArtifacts,
  isTransientFetchError: (await vi.importActual<typeof import('../../api/client/_core')>('../../api/client/_core')).isTransientFetchError,
}));
vi.mock('../thread-events', () => ({
  handleEvent: vi.fn(),
  isChannelDefiningEvent: vi.fn(() => false),
  makeOptimisticThreadState: vi.fn(),
  modeToInitiator: vi.fn(),
  PENDING_TITLE_PLACEHOLDER: '',
}));
const loadUnreadNotifications = vi.fn(async () => {});
vi.mock('./notifications', () => ({ handleNotificationSSE: vi.fn(), loadUnreadNotifications }));
const refreshChangesState = vi.fn(async () => {});
vi.mock('./chat-changes', () => ({ addRestartGroup: vi.fn(), refreshChangesState }));
const loadThreadQueue = vi.fn(async () => {});
vi.mock('./threadQueue', () => ({ loadThreadQueue }));
const loadPreferences = vi.fn(async () => {});
vi.mock('./preferences', () => ({ loadPreferences }));
const refreshArtifacts = vi.fn();
vi.mock('./artifacts', () => ({
  loadArtifacts: vi.fn(),
  refreshArtifacts,
  openFilePreview: vi.fn(),
  openUrl: vi.fn(),
  normalizeDataPath: vi.fn(),
}));
vi.mock('./triggers', () => ({ navigateToTrigger: vi.fn() }));
vi.mock('./apps', () => ({ refreshAppUI: vi.fn(), captureAppUI: vi.fn(), openAppById: vi.fn() }));
vi.mock('./wipPreview', () => ({ clearWipIfMatches: vi.fn() }));
vi.mock('./credentials', () => ({ openCredentialRequest: vi.fn() }));
vi.mock('./menu', () => ({
  setActiveMenu: vi.fn(),
  switchMenuItem: vi.fn(),
  openSettingsSubview: vi.fn(),
  openBackupSettings: vi.fn(),
}));
vi.mock('./navigation', () => ({ pushNavState: vi.fn(), replaceNavState: vi.fn() }));
vi.mock('./push', () => ({ setDevicePushEnabled: vi.fn() }));
vi.mock('./devices', () => ({ getDeviceId: vi.fn() }));
vi.mock('./threads', () => ({ focusThread: vi.fn() }));
vi.mock('./repositories', () => ({ refreshRepoView: vi.fn(), openEncodedRepoFilePreview: vi.fn(() => false) }));

const syncPendingFormRequests = vi.fn(async () => {});
vi.mock('./form-requests', () => ({
  syncPendingFormRequests,
  openFormRequest: vi.fn(),
  closeResolvedFormRequest: vi.fn(),
}));

const syncClientUpdateFromBuild = vi.fn(async () => {});
vi.mock('./client-update', () => ({ syncClientUpdateFromBuild }));

const processSSEForReferences = vi.fn();
vi.mock('./entityReferences', () => ({
  processSSEForReferences,
  refreshLlmConfigured: vi.fn(),
  PROVIDER_PREFERENCE_KEYS: new Set(['opencode_free_enabled', 'provider_enabled_openai']),
}));

let sinkLoaded = true;
const sinkPreload = vi.fn(async () => true);
const idleSinks: Array<{ preload(): Promise<unknown> }> = [];
vi.mock('../../utils/idlePrefetch', () => ({
  prefetchWhenIdle: (surface: { preload(): Promise<unknown> }) => idleSinks.push(surface),
}));
let sink: typeof import('./thread-sync');
vi.mock('../../utils/lazyComponent', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../utils/lazyComponent')>();
  return { ...actual, lazyModule: (loader: () => Promise<unknown>) =>
    loader.toString().includes('thread-sync')
      ? { isLoaded: () => sinkLoaded, prefetch: sinkPreload, preload: sinkPreload, get: () => sink }
      : actual.lazyModule(loader) };
});
sink = await import('./thread-sync');
const { connectThreadEvents, disconnectThreadEvents, reviveThreadEvents } = await import('./thread-stream');
const { NO_BACKFILL_PROGRESS, applyTreeBackfillProgress, treeBackfill } = await import('./treeBackfill');
const { RESTORE_ADMISSION_STALL_MS, noteRestoreAdmitted } = await import('../restoreAdmissionWatchdog');
const { DeviceDatabaseReleasedError, DeviceDatabaseStalledError } = await import('../deviceDatabase');
const { showToast, removeToast } = await import('../store');
const { workspaceRefused } = await import('../workspaceRefusal');
const { endRun, startRun } = await import('../workspaceRun');
const { WORKSPACE_CLIENT_ENGINE_CAPABILITIES, WORKSPACE_CLIENT_VERSION } = await import('@lucidos/engine-constants');
const { noteProvisionalRead } = await import('../../utils/restoreAdmission');

const status = () => document.documentElement.dataset.lucidosEventStream;

describe('production restore generation admission', () => {
  afterEach(() => { disconnectThreadEvents(); });

  it('queues domain frames behind durable hello admission and announces open afterward', async () => {
    vi.useRealTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    let admit!: (accepted: boolean) => void;
    acceptRestoreHello.mockImplementationOnce(() => new Promise<boolean>((resolve) => { admit = resolve; }));
    connectThreadEvents();
    opened!.handlers.onOpen();
    const hello = JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } });
    opened!.handlers.onFrame(hello);
    opened!.handlers.onFrame(JSON.stringify({ type: 'RestoreAdmissionTestFrame', data: { value: 1 } }));
    await vi.waitFor(() => expect(acceptRestoreHello).toHaveBeenCalled());
    expect(fanOutEventStreamStatus).not.toHaveBeenCalledWith('open');
    expect(processSSEForReferences).not.toHaveBeenCalled();
    admit(true);
    await vi.waitFor(() => expect(processSSEForReferences).toHaveBeenCalledWith('RestoreAdmissionTestFrame', { value: 1 }, undefined));
    expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open');
  });

  it('reconnects to retry admission after a hello fails', async () => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    acceptRestoreHello.mockRejectedValueOnce(new Error('storage full'));
    connectThreadEvents();
    const first = opened!;
    first.handlers.onOpen();
    first.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(first.stream.close).toHaveBeenCalled());
    expect(openEventStream).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(2);
    vi.useRealTimers();
  });

  it('reconciles the gap on the connection that retries a failed hello', async () => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    acceptRestoreHello.mockRejectedValueOnce(new Error('storage full'));
    connectThreadEvents();
    const first = opened!;
    first.handlers.onOpen();
    first.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(first.stream.close).toHaveBeenCalled());
    await vi.advanceTimersByTimeAsync(10_000);
    const retry = opened!;
    retry.handlers.onOpen();
    retry.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    await vi.runAllTimersAsync();
    expect(refreshThreadList).toHaveBeenCalledTimes(1);
    vi.useRealTimers();
  });

  it('reconciles only the provisionally-read focused thread on first admission and re-reads the snapshot', async () => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    const targetId = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';
    focusedThreadId.value = targetId;
    threadMap.value = new Map([[targetId, { eventsLoaded: true } as never]]);
    const beforeGap = gapRefreshedVersion().value;

    connectThreadEvents();
    noteProvisionalRead();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    await vi.runAllTimersAsync();

    expect(clearPrefetchedThreadEvents).toHaveBeenCalledTimes(1);
    expect(markLoadedThreadsStale).toHaveBeenCalledTimes(1);
    expect(refreshThreadSummaryById).toHaveBeenCalledWith(targetId);
    expect(refreshThreadEvents).toHaveBeenCalledWith(targetId, { coalesce: true });
    expect(syncPendingFormRequests).toHaveBeenCalledTimes(1);
    expect(refreshThreadList).not.toHaveBeenCalled();
    expect(bootstrap.requestBootstrap).toHaveBeenCalledTimes(1);
    expect(refreshArtifacts).toHaveBeenCalledTimes(1);
    expect(gapRefreshedVersion().value).toBe(beforeGap);

    focusedThreadId.value = null;
    threadMap.value = new Map();
    vi.useRealTimers();
  });

  it('triggers a thread list refresh on first admission when the provisionally-read deep-link target is missing its family', async () => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    threadNeedsFamilyRefresh.mockReturnValueOnce(true);
    const targetId = 'aaaaaaaa-bbbb-4ccc-8ddd-ffffffffffff';
    focusedThreadId.value = targetId;
    threadMap.value = new Map([[targetId, { eventsLoaded: false } as never]]);

    connectThreadEvents();
    noteProvisionalRead();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    await vi.runAllTimersAsync();

    expect(refreshThreadSummaryById).toHaveBeenCalledWith(targetId);
    expect(refreshThreadList).toHaveBeenCalledWith({ skipFilterFacets: true });

    focusedThreadId.value = null;
    threadMap.value = new Map();
    vi.useRealTimers();
  });

  it.each(['success', 'rejected'])('handles %s startup HTTP reads, stale revival and error reconnect', async (outcome) => {
    vi.useRealTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    nextOwnsReconnect = true;
    sinkLoaded = false;
    artifacts.value = { status: 'not-loaded' };
    const { createBootstrapRequester } = await import('../bootstrapRequester');
    const realArtifacts = await vi.importActual<typeof import('./artifacts')>('./artifacts');
    const requester = createBootstrapRequester({} as BootstrapSliceTable);
    const originalRequest = bootstrap.requestBootstrap.getMockImplementation()!;
    bootstrap.requestBootstrap.mockImplementation(requester.requestBootstrap);
    refreshArtifacts.mockImplementation(realArtifacts.refreshArtifacts);
    const routes = ['/bootstrap', '/data'] as const;
    type PendingRead = { resolve: (response: Response) => void; reject: (error: Error) => void };
    const pending = { '/bootstrap': [], '/data': [] } as Record<typeof routes[number], PendingRead[]>;
    const reply = (route: typeof routes[number]) => Response.json(route === '/data' ? [] : {});
    const respond = (index: number) => {
      for (const route of routes) pending[route][index].resolve(reply(route));
    };
    const expectReads = async (count: number) => vi.waitFor(() => {
      for (const route of routes) expect(pending[route], route).toHaveLength(count);
    });
    vi.stubGlobal('fetch', (url: string) => new Promise<Response>((resolve, reject) => {
      const route = new URL(url, 'http://localhost').pathname.split('/api/v1')[1];
      if (route !== '/bootstrap' && route !== '/data') throw new Error(`Unexpected request: ${url}`);
      pending[route].push({ resolve, reject });
    }));
    const hello = JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } });
    const admit = () => {
      opened!.handlers.onOpen();
      opened!.handlers.onFrame(hello);
    };
    try {
      connectThreadEvents();
      admit();
      await vi.waitFor(() => expect(status()).toBe('connected'));
      const snapshot = requester.requestBootstrap();
      const listing = realArtifacts.loadArtifacts();
      await expectReads(1);
      await idleSinks[idleSinks.length - 1].preload();
      expect(bootstrap.requestBootstrap).toHaveBeenCalledExactlyOnceWith({ forAdmissionEpoch: admittedEpoch });
      expect(refreshArtifacts).toHaveBeenCalledExactlyOnceWith(admittedEpoch);
      const startupCount = outcome === 'rejected' ? 2 : 1;
      if (outcome === 'rejected') {
        for (const route of routes) pending[route][0].reject(new Error(`${route} fetch failed`));
        await expectReads(startupCount);
      }
      respond(startupCount - 1);
      await Promise.all([snapshot, listing]);
      await expectReads(startupCount);
      expect(artifacts.peek().status).toBe('loaded');

      nextHealth = 'stale';
      reviveThreadEvents();
      admit();
      await expectReads(startupCount + 1);
      respond(startupCount);
      await bootstrap.requestBootstrap.mock.results[1].value;

      opened!.handlers.onError(ERROR);
      admit();
      await expectReads(startupCount + 2);
      respond(startupCount + 1);
      await bootstrap.requestBootstrap.mock.results[2].value;
      expect(refreshThreadList).toHaveBeenCalledOnce();
    } finally {
      for (const route of routes) for (const read of pending[route]) read.resolve(reply(route));
      bootstrap.requestBootstrap.mockImplementation(originalRequest);
      refreshArtifacts.mockReset();
      vi.unstubAllGlobals();
      nextHealth = 'live';
      nextOwnsReconnect = false;
      sinkLoaded = true;
    }
  });

  it('requests a snapshot and artifacts for each admitted epoch', async () => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;

    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    await vi.runAllTimersAsync();

    expect(bootstrap.requestBootstrap).toHaveBeenCalledTimes(1);
    expect(refreshArtifacts).toHaveBeenCalledTimes(1);
    expect(refreshThreadList).not.toHaveBeenCalled();

    nextHealth = 'stale';
    reviveThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(
      fanOutEventStreamStatus.mock.calls.filter(([s]) => s === 'open'),
    ).toHaveLength(2));
    await vi.runAllTimersAsync();

    expect(bootstrap.requestBootstrap).toHaveBeenNthCalledWith(1, { forAdmissionEpoch: admittedEpoch - 1 });
    expect(bootstrap.requestBootstrap).toHaveBeenNthCalledWith(2, { forAdmissionEpoch: admittedEpoch });
    expect(refreshArtifacts).toHaveBeenNthCalledWith(1, admittedEpoch - 1);
    expect(refreshArtifacts).toHaveBeenNthCalledWith(2, admittedEpoch);
    nextHealth = 'live';
    vi.useRealTimers();
  });

  it('discards frames when a restore hello requests reload instead of admission', async () => {
    vi.useRealTimers();
    vi.clearAllMocks();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    acceptRestoreHello.mockResolvedValueOnce(false);
    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    opened!.handlers.onFrame(JSON.stringify({ type: 'RestoreAdmissionTestFrame', data: {} }));
    await vi.waitFor(() => expect(acceptRestoreHello).toHaveBeenCalled());
    await Promise.resolve(); await Promise.resolve();
    expect(fanOutEventStreamStatus).not.toHaveBeenCalledWith('open');
    expect(processSSEForReferences).not.toHaveBeenCalled();
  });
});

describe('an engine replaced behind another workspace', () => {
  const HELLO = JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } });
  const engineOf = (version: number) => ({
    workspace_client: { min: version, max: version, capabilities: WORKSPACE_CLIENT_ENGINE_CAPABILITIES },
  });

  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    disconnectThreadEvents();
    restoreRuntimeActive = true;
    homeBound = false;
  });
  afterEach(() => {
    disconnectThreadEvents();
    workspaceRefused.value = false;
    vi.useRealTimers();
  });

  const greet = async () => {
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(HELLO);
    await vi.advanceTimersByTimeAsync(0);
  };

  it('admits nothing from an engine this page does not fit', async () => {
    readHealthNow.mockResolvedValueOnce(engineOf(WORKSPACE_CLIENT_VERSION + 1));
    connectThreadEvents();
    await greet();
    expect(acceptRestoreHello).not.toHaveBeenCalled();
    expect(workspaceRefused.value).toBe(true);
  });

  it('asks again on a new stream when the engine does not say, without a toast', async () => {
    readHealthNow.mockRejectedValueOnce(new Error('503')).mockResolvedValueOnce(engineOf(WORKSPACE_CLIENT_VERSION));
    connectThreadEvents();
    await greet();
    expect(acceptRestoreHello).not.toHaveBeenCalled();
    expect(showToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(2);
    await greet();
    expect(acceptRestoreHello).toHaveBeenCalledOnce();
  });

  it('asks the home engine nothing', async () => {
    homeBound = true;
    connectThreadEvents();
    await greet();
    expect(readHealthNow).not.toHaveBeenCalled();
    expect(acceptRestoreHello).toHaveBeenCalledOnce();
  });
});

describe('a stalled restore admission', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    disconnectThreadEvents();
    noteRestoreAdmitted();
    vi.clearAllMocks();
    restoreRuntimeActive = true;
  });
  afterEach(() => {
    disconnectThreadEvents();
    vi.useRealTimers();
  });

  const restoreLogs = () => postClientLog.mock.calls.filter(([category]) => category === 'restore-admission');

  it('restarts a stream whose hello has not come, once per connection epoch', async () => {
    admissionPhase = 'awaiting-hello';
    nextOwnsReconnect = true;
    connectThreadEvents();
    const shared = opened!;
    shared.handlers.onOpen();
    await vi.advanceTimersByTimeAsync(RESTORE_ADMISSION_STALL_MS * 3);
    expect(shared.stream.restart).toHaveBeenCalledTimes(1);
    expect(restoreLogs()).toEqual([['restore-admission', 'stalled',
      { phase: 'awaiting-hello', waited_ms: RESTORE_ADMISSION_STALL_MS }]]);
    shared.handlers.onError(ERROR);
    shared.handlers.onOpen();
    await vi.advanceTimersByTimeAsync(RESTORE_ADMISSION_STALL_MS);
    expect(shared.stream.restart).toHaveBeenCalledTimes(2);
    nextOwnsReconnect = false;
  });

  it('reports the total wait when the hello finally admits', async () => {
    admissionPhase = 'awaiting-hello';
    connectThreadEvents();
    opened!.handlers.onOpen();
    await vi.advanceTimersByTimeAsync(RESTORE_ADMISSION_STALL_MS);
    admissionPhase = 'admitted';
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.advanceTimersByTimeAsync(0);
    expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open');
    expect(restoreLogs().slice(-1)[0]).toEqual(['restore-admission', 'admitted_after_stall',
      { waited_ms: RESTORE_ADMISSION_STALL_MS }]);
  });

  it('costs a healthy admission no restart and no log line', async () => {
    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    admissionPhase = 'awaiting-hello';
    await vi.advanceTimersByTimeAsync(RESTORE_ADMISSION_STALL_MS * 3);
    expect(opened!.stream.restart).not.toHaveBeenCalled();
    expect(restoreLogs()).toEqual([]);
  });

  it('names the step a failed hello stopped in', async () => {
    admissionPhase = 'journal';
    acceptRestoreHello.mockRejectedValueOnce(new Error('storage stalled'));
    connectThreadEvents();
    const first = opened!;
    first.handlers.onOpen();
    first.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(first.stream.close).toHaveBeenCalled());
    expect(restoreLogs()).toEqual([['restore-admission', 'failed',
      { phase: 'journal', error: 'storage stalled' }]]);
  });

  it('logs the step a failed hello stopped in before the disconnect resets it', async () => {
    connectThreadEvents();
    const first = opened!;
    first.handlers.onOpen();
    admissionPhase = 'journal';
    clearPhaseOnRestoreBegin = true;
    acceptRestoreHello.mockRejectedValueOnce(new Error('storage stalled'));
    first.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(first.stream.close).toHaveBeenCalled());
    expect(restoreLogs()).toEqual([['restore-admission', 'failed',
      { phase: 'journal', error: 'storage stalled' }]]);
  });

  async function failHello(error: Error) {
    acceptRestoreHello.mockRejectedValueOnce(error);
    if (!opened || opened.stream.close.mock.calls.length > 0) await vi.advanceTimersByTimeAsync(10_000);
    const connection = opened!;
    connection.handlers.onOpen();
    connection.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(connection.stream.close).toHaveBeenCalled());
  }
  const stalled = () => new DeviceDatabaseStalledError('lucidos-restore-generation:ws', 'transaction');

  it('retries a device storage stall without a toast', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(stalled());
    expect(showToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(2);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    expect(showToast).not.toHaveBeenCalled();
  });

  it('says nothing about steps released when the page hid, and does not count them as stalls', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(new DeviceDatabaseReleasedError('lucidos-restore-generation:ws'));
    await failHello(new DeviceDatabaseReleasedError('lucidos-restore-generation:ws'));
    await failHello(stalled());
    expect(showToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(10_000);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
  });

  it('offers Retry once device storage keeps stalling, and clears it on admission', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(stalled());
    await failHello(stalled());
    expect(showToast).toHaveBeenCalledOnce();
    const [message, type, opts] = vi.mocked(showToast).mock.calls[0];
    expect(type).toBe('warning');
    expect(message).not.toContain('lucidos-restore-generation');
    expect(message).not.toMatch(/restore|corrupt|lost/i);
    expect(opts).toMatchObject({ title: 'Device storage', key: expect.any(String) });

    opts!.action!.onClick();
    expect(openEventStream).toHaveBeenCalledTimes(3);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    expect(removeToast).toHaveBeenCalledWith(opts!.key);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(3);
  });

  it('restarts an attempt still waiting on storage when Retry is tapped', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(stalled());
    await failHello(stalled());
    const [, , opts] = vi.mocked(showToast).mock.calls[0];
    await vi.advanceTimersByTimeAsync(10_000);
    const waiting = opened!;
    acceptRestoreHello.mockReturnValueOnce(new Promise<boolean>(() => {}));
    waiting.handlers.onOpen();
    waiting.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(acceptRestoreHello).toHaveBeenCalledTimes(3));
    expect(openEventStream).toHaveBeenCalledTimes(3);

    opts!.action!.onClick();
    expect(waiting.stream.close).toHaveBeenCalled();
    expect(openEventStream).toHaveBeenCalledTimes(4);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    expect(removeToast).toHaveBeenCalledWith(opts!.key);
  });

  it('starts counting storage stalls again after an admission', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(stalled());
    await vi.advanceTimersByTimeAsync(10_000);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    opened!.handlers.onError(ERROR);
    await failHello(stalled());
    expect(showToast).not.toHaveBeenCalled();
  });

  it('still reports a failure that is not a storage stall', async () => {
    opened = null;
    connectThreadEvents();
    await failHello(new Error('storage full'));
    expect(showToast).toHaveBeenCalledWith(expect.stringContaining('storage full'), 'error', { title: 'Workspace recovery' });
  });

  it.each([
    ['cancelled by a backgrounded page', new DOMException('Fetch is aborted', 'AbortError')],
    ['timed out', new DOMException('Request timed out after 10000ms', 'TimeoutError')],
    ['dropped by the transport', new TypeError('Load failed')],
  ])('retries a hello whose fetch was %s without a toast', async (_, err) => {
    opened = null;
    connectThreadEvents();
    await failHello(err);
    expect(showToast).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(2);
  });
});

describe('the shell attaching to a transport', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    opened = null;
    nextOwnsReconnect = false;
    nextHealth = 'live';
    threadMap.value = new Map();
    focusedThreadId.value = null;
  });

  afterEach(() => {
    disconnectThreadEvents();
    vi.useRealTimers();
  });

  it('registers as a ponger, because the shell is what answers a PresenceCheck', () => {
    connectThreadEvents();
    expect(opened?.opts).toEqual({ pongs: true });
  });

  it('opens a direct remote stream without requesting a foreign shared worker', () => {
    remoteGateway = 'cloud';
    connectThreadEvents();
    expect(openDirectEventStream).toHaveBeenCalledOnce();
    expect(openedTargets?.streamUrl).toBe('/api/v1/events');
  });

  it('builds its three URLs off the one versioned API base', () => {
    connectThreadEvents();
    expect(openedTargets).toEqual({
      streamUrl: '/api/v1/events',
      pongUrl: '/api/v1/presence-pong',
      workerUrl: '/api/v1/sse-worker.js',
    });
  });

  it('routes a frame into the store whichever transport delivered it', () => {
    connectThreadEvents();
    opened?.handlers.onFrame('{"type":"NotificationCreated","data":{"id":"n-1"}}');

    expect(processSSEForReferences).toHaveBeenCalledWith('NotificationCreated', { id: 'n-1' }, undefined);
  });

  it('passes stable system identity through the production host dispatch without changing target ids', () => {
    connectThreadEvents();
    const data = { event_id: 'tap-target', provider: 'example' };
    for (const event_id of ['request-one', 'request-one', 'request-two']) {
      opened!.handlers.onFrame(JSON.stringify({ type: 'OAuthAccountConnected', event_id, data }));
    }
    expect(processSSEForReferences.mock.calls.map((call) => call[2]))
      .toEqual(['request-one', 'request-one', 'request-two']);
    expect(processSSEForReferences).toHaveBeenCalledWith('OAuthAccountConnected', data, 'request-one');
  });

  it('marks connected on open and disconnected on error', () => {
    connectThreadEvents();
    expect(status()).toBe('connecting');

    opened?.handlers.onOpen();
    expect(status()).toBe('connected');

    opened?.handlers.onError(ERROR);
    expect(status()).toBe('disconnected');
  });

  it('tells app frames about a teardown it makes itself, then the reopen', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    expect(fanOutEventStreamStatus).toHaveBeenLastCalledWith('open');

    disconnectThreadEvents();
    expect(fanOutEventStreamStatus).toHaveBeenLastCalledWith('error');

    connectThreadEvents();
    opened?.handlers.onOpen();
    expect(fanOutEventStreamStatus).toHaveBeenLastCalledWith('open');
  });

  describe('reviving the stream on a resume', () => {
    it('opens a stream when there is none', () => {
      reviveThreadEvents();
      expect(openEventStream).toHaveBeenCalledTimes(1);
    });

    it.each<StreamHealth>(['live', 'checking'])('keeps a %s stream, so a frame emitted meanwhile still arrives', (health) => {
      connectThreadEvents();
      opened?.handlers.onOpen();
      const first = opened!;
      nextHealth = health;
      fanOutEventStreamStatus.mockClear();

      reviveThreadEvents();

      expect(first.stream.close).not.toHaveBeenCalled();
      expect(openEventStream).toHaveBeenCalledTimes(1);
      expect(fanOutEventStreamStatus).not.toHaveBeenCalled();
      first.handlers.onFrame('{"type":"NotificationCreated","data":{"id":"n-2"}}');
      expect(processSSEForReferences).toHaveBeenCalledWith('NotificationCreated', { id: 'n-2' }, undefined);
    });

    it('replaces a stale stream with a fresh one', () => {
      connectThreadEvents();
      opened?.handlers.onOpen();
      const first = opened!;
      first.stream.revalidate.mockReturnValue('stale');

      reviveThreadEvents();

      expect(first.stream.close).toHaveBeenCalledTimes(1);
      expect(openEventStream).toHaveBeenCalledTimes(2);
      first.handlers.onFrame('{"type":"NotificationCreated","data":{"id":"n-3"}}');
      expect(processSSEForReferences).not.toHaveBeenCalledWith('NotificationCreated', { id: 'n-3' }, undefined);
    });
  });

  it('leaves a replaced transport error alone, so the new connection stays open', () => {
    connectThreadEvents();
    const stale = opened!;
    disconnectThreadEvents();
    connectThreadEvents();
    const current = opened!;

    stale.handlers.onError(ERROR);

    expect(current.stream.close).not.toHaveBeenCalled();
    expect(openEventStream).toHaveBeenCalledTimes(2);
  });

  it('repairs nothing on the first open, which startup already loads', async () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();

    expect(refreshThreadList).not.toHaveBeenCalled();
    expect(refreshChangesState).not.toHaveBeenCalled();
    expect(loadThreadQueue).not.toHaveBeenCalled();
  });

  it('reconciles on the open that follows an error, not on the first one', async () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    expect(refreshThreadList).not.toHaveBeenCalled();

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();

    expect(refreshThreadList).toHaveBeenCalledTimes(1);
  });

  describe('the backfill frame order', () => {
    const at = (seq: number, done: number) => ({ ...NO_BACKFILL_PROGRESS, total: 2, done, seq });
    const shows = (progress: ReturnType<typeof at>) =>
      expect(treeBackfill.value).toEqual({ status: 'loaded', data: { state: 'running', progress } });

    it('takes a restarted engine\'s frames after a resume sync', () => {
      connectThreadEvents();
      opened?.handlers.onOpen();
      applyTreeBackfillProgress(at(40, 0));

      disconnectThreadEvents();
      connectThreadEvents();
      opened?.handlers.onOpen();
      applyTreeBackfillProgress(at(1, 1));
      shows(at(1, 1));
    });

    it('takes a restarted engine\'s frames after a dropped stream', () => {
      connectThreadEvents();
      opened?.handlers.onOpen();
      applyTreeBackfillProgress(at(40, 0));

      opened?.handlers.onError(ERROR);
      vi.runOnlyPendingTimers();
      opened?.handlers.onOpen();
      applyTreeBackfillProgress(at(1, 1));
      shows(at(1, 1));
    });

    it('keeps the order a snapshot set before the first open', () => {
      applyTreeBackfillProgress(at(5, 1));
      connectThreadEvents();
      opened?.handlers.onOpen();
      applyTreeBackfillProgress(at(4, 0));
      shows(at(5, 1));
    });
  });

  it('re-checks the served client build on the open that follows an error', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    expect(syncClientUpdateFromBuild).not.toHaveBeenCalled();

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();
    expect(syncClientUpdateFromBuild).toHaveBeenCalledTimes(1);
  });

  it('drops a stale cleanup cue and has Disk Usage re-read on the open that follows an error', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    recommendedCleanupProgress.value = { done: 4, total: 10 };
    const before = diskUsageVersion.value;

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();

    expect(recommendedCleanupProgress.value).toBeNull();
    expect(diskUsageVersion.value).toBe(before + 1);
  });

  it('refreshes the Files list on EVERY open, the first one included', () => {
    connectThreadEvents();
    expect(refreshArtifacts).not.toHaveBeenCalled();
    opened?.handlers.onOpen();
    expect(refreshArtifacts).toHaveBeenCalledTimes(1);

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();
    expect(refreshArtifacts).toHaveBeenCalledTimes(2);
  });

  it('requests the snapshot on first open without a narrow unread, preferences or version read', () => {
    connectThreadEvents();
    const before = engineVersionStatusVersion.value;
    expect(bootstrap.requestBootstrap).not.toHaveBeenCalled();
    opened?.handlers.onOpen();
    expect(bootstrap.requestBootstrap).toHaveBeenCalledOnce();
    expect(loadUnreadNotifications).not.toHaveBeenCalled();
    expect(loadPreferences).not.toHaveBeenCalled();
    expect(engineVersionStatusVersion.value).toBe(before);
  });

  it('holds global frames and their references during bootstrap but dispatches thread frames', async () => {
    let land!: (value: BootstrapRead) => void;
    const { createBootstrapRequester } = await import('../bootstrapRequester');
    const requester = createBootstrapRequester({} as BootstrapSliceTable, () => new Promise((resolve) => { land = resolve; }));
    const snapshot = requester.requestBootstrap();
    bootstrap.holdGlobalFrame.mockImplementation(requester.holdGlobalFrame);
    try {
      connectThreadEvents();
      opened?.handlers.onFrame('{"type":"NotificationCreated","event_id":"global","data":{"id":"n-held"}}');
      opened?.handlers.onFrame('{"type":"ThreadEvent","event_id":"thread","data":{"thread_id":"t","event":{"type":"ThreadArchived"}}}');
      expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['thread']);
      expect(syncPendingFormRequests).toHaveBeenCalledOnce();
      land({ kind: 'route-missing' });
      await snapshot;
      expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['thread', 'global']);
    } finally {
      bootstrap.holdGlobalFrame.mockImplementation((apply) => apply());
    }
  });

  it('dispatches deadline-bound notification frames immediately during bootstrap', async () => {
    let land!: (value: BootstrapRead) => void;
    const { createBootstrapRequester } = await import('../bootstrapRequester');
    const requester = createBootstrapRequester({} as BootstrapSliceTable, () => new Promise((resolve) => { land = resolve; }));
    const snapshot = requester.requestBootstrap();
    bootstrap.holdGlobalFrame.mockImplementation(requester.holdGlobalFrame);
    try {
      connectThreadEvents();
      opened?.handlers.onFrame('{"type":"PresenceCheck","event_id":"presence","data":{"notification_id":"n1","sent_at_ms":0,"deadline_ms":0}}');
      opened?.handlers.onFrame('{"type":"NativePushRequested","event_id":"push","data":{"notification_id":"n2"}}');
      opened?.handlers.onFrame('{"type":"NativePushDismissRequested","event_id":"dismiss","data":{"notification_id":"n2"}}');
      opened?.handlers.onFrame('{"type":"NotificationCreated","event_id":"global","data":{"id":"n-held"}}');
      expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['presence', 'push', 'dismiss']);
      land({ kind: 'route-missing' });
      await snapshot;
      expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['presence', 'push', 'dismiss', 'global']);
    } finally {
      bootstrap.holdGlobalFrame.mockImplementation((apply) => apply());
    }
  });

  it('reads the open form requests on EVERY open, the first one included', () => {
    connectThreadEvents();
    expect(syncPendingFormRequests).not.toHaveBeenCalled();
    opened?.handlers.onOpen();
    expect(syncPendingFormRequests).toHaveBeenCalledTimes(1);

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();
    expect(syncPendingFormRequests).toHaveBeenCalledTimes(2);
  });

  it('refreshes form eligibility on archive and unarchive without reconnecting', () => {
    connectThreadEvents();
    for (const type of ['ThreadArchived', 'ThreadUnarchived']) {
      opened?.handlers.onFrame(JSON.stringify({
        type: 'ThreadEvent',
        data: { thread_id: 'archive-form-thread', seq: null, event: { type } },
      }));
    }
    expect(syncPendingFormRequests).toHaveBeenCalledTimes(2);
  });

  it('reads the open form requests when the broadcast lags', () => {
    connectThreadEvents();
    opened?.handlers.onFrame('{"type":"Lagged","data":{"count":12}}');
    expect(syncPendingFormRequests).toHaveBeenCalledTimes(1);
  });

});

describe('the one repair after an event gap', () => {
  const version = gapRefreshedVersion();
  const progress = gapClearedProgress<{ done: number }>();

  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    opened = null;
    threadMap.value = new Map();
    focusedThreadId.value = null;
    progress.value = { done: 1 };
  });

  afterEach(() => {
    disconnectThreadEvents();
    vi.useRealTimers();
  });

  it('repairs on the open that follows an error, once', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    const before = version.value;
    expect(progress.value).not.toBeNull();

    opened?.handlers.onError(ERROR);
    opened?.handlers.onOpen();

    expect(version.value).toBe(before + 1);
    expect(progress.value).toBeNull();
  });

  it('leaves the first open alone', () => {
    const before = version.value;
    connectThreadEvents();
    opened?.handlers.onOpen();

    expect(version.value).toBe(before);
    expect(progress.value).not.toBeNull();
  });

  it('repairs when the broadcast lags, with the stream still open', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    const before = version.value;

    opened?.handlers.onFrame('{"type":"Lagged","data":{"count":12}}');

    expect(version.value).toBe(before + 1);
    expect(progress.value).toBeNull();
  });

  it.each(['lag', 'reconnect'])('joins %s repair to one snapshot and keeps unrelated repairs', async (gap) => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();
    vi.clearAllMocks();
    const narrowRead = vi.fn();
    let seen = version.peek();
    const dispose = effect(() => {
      const current = version.value;
      if (current === seen) return;
      seen = current;
      if (!startSliceLoad('changes_state')) narrowRead();
    });
    try {
      if (gap === 'lag') opened?.handlers.onFrame('{"type":"Lagged","data":{"count":12}}');
      else {
        opened?.handlers.onError(ERROR);
        opened?.handlers.onOpen();
      }
      await vi.runAllTimersAsync();

      expect(bootstrap.requestBootstrap).toHaveBeenCalledExactlyOnceWith({ gapRepair: expect.any(Function) });
      expect(narrowRead).not.toHaveBeenCalled();
      expect(refreshThreadList).toHaveBeenCalledExactlyOnceWith({ skipFilterFacets: true });
      for (const repair of [markLoadedThreadsStale, syncPendingFormRequests, syncClientUpdateFromBuild, refreshArtifacts]) {
        expect(repair).toHaveBeenCalledOnce();
      }
      for (const read of [refreshChangesState, loadThreadQueue, loadUnreadNotifications, loadPreferences]) {
        expect(read).not.toHaveBeenCalled();
      }
    } finally {
      dispose();
    }
  });
});

describe('who retries after a drop', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    opened = null;
    threadMap.value = new Map();
    focusedThreadId.value = null;
  });

  afterEach(() => {
    disconnectThreadEvents();
    vi.useRealTimers();
  });

  it('tears its own direct stream down and rebuilds it', () => {
    nextOwnsReconnect = false;
    connectThreadEvents();
    const first = opened!.stream;

    opened?.handlers.onError(ERROR);
    expect(first.close).toHaveBeenCalledOnce();

    vi.advanceTimersByTime(3000);
    expect(openEventStream).toHaveBeenCalledTimes(2);
  });

  it('keeps no hold on the streams it replaced', () => {
    nextOwnsReconnect = false;
    connectThreadEvents();
    const first = opened!.stream;
    opened?.handlers.onError(ERROR);
    vi.advanceTimersByTime(3000);
    endRun();
    startRun();
    expect(first.close).toHaveBeenCalledOnce();
  });

  it('leaves a shared stream alone, because the worker owns the retry', () => {
    nextOwnsReconnect = true;
    connectThreadEvents();
    const only = opened!.stream;

    opened?.handlers.onError(ERROR);

    expect(only.close).not.toHaveBeenCalled();
    vi.advanceTimersByTime(10_000);
    expect(openEventStream).toHaveBeenCalledTimes(1);
  });

  it('still reports disconnected and still reconciles on the worker next open', async () => {
    nextOwnsReconnect = true;
    connectThreadEvents();
    opened?.handlers.onOpen();

    opened?.handlers.onError(ERROR);
    expect(status()).toBe('disconnected');

    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();

    expect(status()).toBe('connected');
    expect(refreshThreadList).toHaveBeenCalledTimes(1);
  });
});

describe('a stalled stream', () => {
  const stalled: StreamDrop = { reason: 'stalled', silentMs: 35_000, transport: 'direct' };

  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    opened = null;
    nextOwnsReconnect = false;
    threadMap.value = new Map();
    focusedThreadId.value = null;
  });

  afterEach(() => {
    disconnectThreadEvents();
    vi.useRealTimers();
  });

  it('posts one log line with the silence length and the transport', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();

    opened?.handlers.onError(stalled);

    expect(postClientLog).toHaveBeenCalledOnce();
    expect(postClientLog).toHaveBeenCalledWith('event-stream', 'stalled', { silentMs: 35_000, transport: 'direct' });
  });

  it('posts nothing for a plain error', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();

    opened?.handlers.onError(ERROR);

    expect(postClientLog).not.toHaveBeenCalled();
  });

  it('posts one log line when the shared worker forgot the page or stopped answering', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();

    opened?.handlers.onError({ reason: 'worker-restarted' });
    opened?.handlers.onError({ reason: 'worker-unresponsive' });

    expect(postClientLog.mock.calls).toEqual([
      ['event-stream', 'worker-restarted', {}],
      ['event-stream', 'worker-unresponsive', {}],
    ]);
  });

  it('ignores an error the old transport raises while it is being closed', () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    const first = opened!;
    first.stream.close.mockImplementation(() => first.handlers.onError(stalled));

    disconnectThreadEvents();

    expect(postClientLog).not.toHaveBeenCalled();
    expect(status()).toBe('disconnected');
  });

  it('posts nothing from a handler a newer connection replaced', () => {
    connectThreadEvents();
    const stale = opened!.handlers;
    disconnectThreadEvents();
    connectThreadEvents();

    stale.onError(stalled);

    expect(postClientLog).not.toHaveBeenCalled();
  });

  it('arms the resync, so the next open re-reads loaded threads', async () => {
    connectThreadEvents();
    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();
    expect(refreshThreadList).not.toHaveBeenCalled();

    opened?.handlers.onError(stalled);
    expect(status()).toBe('disconnected');
    opened?.handlers.onOpen();
    await vi.runAllTimersAsync();

    expect(refreshThreadList).toHaveBeenCalledTimes(1);
  });
});


describe('cold store dispatch behind eager restore admission', () => {
  beforeEach(() => {
    disconnectThreadEvents();
    vi.clearAllMocks();
    idleSinks.length = 0;
    sinkLoaded = false;
    sinkPreload.mockReset().mockResolvedValue(true);
    nextOwnsReconnect = true;
    threadMap.value = new Map();
    focusedThreadId.value = null;
  });
  afterEach(() => { disconnectThreadEvents(); sinkLoaded = true; });
  const frame = (id: string) => JSON.stringify({ type: 'NotificationCreated', event_id: id, data: { id } });

  it('retains early frames in arrival order and does not load before idle', async () => {
    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(frame('first'));
    opened!.handlers.onFrame(frame('second'));
    expect(processSSEForReferences).not.toHaveBeenCalled();
    expect(sinkPreload).not.toHaveBeenCalled();
    expect(fanOutEventFrame.mock.calls.map((call) => JSON.parse(call[0]).event_id)).toEqual(['first', 'second']);
    await idleSinks[idleSinks.length - 1]!.preload();
    expect(fanOutEventFrame).toHaveBeenCalledTimes(2);
    expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['first', 'second']);
  });

  it('keeps admitted frames across a routine reconnect while the chunk waits', async () => {
    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(frame('before-reconnect'));
    opened!.handlers.onError(ERROR);
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(frame('after-reconnect'));
    await idleSinks[idleSinks.length - 1]!.preload();
    expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['before-reconnect', 'after-reconnect']);
  });

  it('keeps admitted frames when a dedicated transport reconnects before idle', async () => {
    vi.useFakeTimers();
    try {
      nextOwnsReconnect = false;
      connectThreadEvents();
      opened!.handlers.onOpen();
      opened!.handlers.onFrame(frame('before-replacement'));
      opened!.handlers.onError(ERROR);
      await vi.advanceTimersByTimeAsync(10_000);
      opened!.handlers.onOpen();
      opened!.handlers.onFrame(frame('after-replacement'));
      await idleSinks[idleSinks.length - 1]!.preload();
      expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['before-replacement', 'after-replacement']);
    } finally { vi.useRealTimers(); }
  });

  it('keeps admitted frames when wake replaces a stale stream before idle', async () => {
    nextHealth = 'stale';
    connectThreadEvents();
    opened!.handlers.onFrame(frame('before-wake'));
    reviveThreadEvents();
    opened!.handlers.onFrame(frame('after-wake'));
    await idleSinks[idleSinks.length - 1]!.preload();
    expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['before-wake', 'after-wake']);
    nextHealth = 'live';
  });

  it('retains frames after a failed chunk fetch and Retry drains them once', async () => {
    sinkPreload.mockResolvedValueOnce(false);
    connectThreadEvents();
    opened!.handlers.onFrame(frame('waiting'));
    await idleSinks[idleSinks.length - 1]!.preload();
    expect(processSSEForReferences).not.toHaveBeenCalled();
    expect(fanOutEventFrame).toHaveBeenCalledWith(frame('waiting'));
    const options = vi.mocked(showToast).mock.calls[vi.mocked(showToast).mock.calls.length - 1]![2]!;
    expect(options.key).toBe('event-dispatch-error');
    options.action!.onClick();
    await vi.waitFor(() => expect(processSSEForReferences).toHaveBeenCalledTimes(1));
    expect(processSSEForReferences.mock.calls[0][2]).toBe('waiting');
  });

  async function freshWindowStorage() {
    const windowStorage = await import('../../utils/windowStorage');
    localStorage.clear();
    windowStorage._resetWindowStorageForTests();
    return windowStorage;
  }

  async function failDispatchOnQuota(): Promise<void> {
    processSSEForReferences.mockImplementationOnce(() => {
      throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
    });
    connectThreadEvents();
    opened!.handlers.onFrame(frame('storage-failure'));
    await idleSinks[idleSinks.length - 1]!.preload();
  }

  it('frees closed windows on a storage quota failure and reconnects by itself', async () => {
    const { WINDOW_LAST_SEEN_KEY } = await freshWindowStorage();
    const closed = 'closed-window';
    localStorage.setItem(WINDOW_LAST_SEEN_KEY, JSON.stringify({ [closed]: { seen: 0, keys: ['lucidos-nav-history'] } }));
    localStorage.setItem(`lucidos-nav-history@window:${closed}`, 'history');

    await failDispatchOnQuota();

    expect(localStorage.getItem(`lucidos-nav-history@window:${closed}`)).toBeNull();
    expect(showToast).toHaveBeenCalledWith(
      expect.stringContaining('cleared saved state from closed windows'),
      'warning',
      expect.objectContaining({ key: 'event-dispatch-error' }),
    );
    await vi.waitFor(() => expect(openEventStream).toHaveBeenCalledTimes(2));
  });

  it('tells the user how to clear storage when no window state can be freed', async () => {
    await freshWindowStorage();

    await failDispatchOnQuota();

    expect(showToast).toHaveBeenCalledWith(
      expect.stringContaining("clear this site's data"),
      'error',
      expect.objectContaining({ action: expect.objectContaining({ label: 'Reconnect' }) }),
    );
  });

  it('rejects late dispatch from a disconnected connection', async () => {
    let finish!: (loaded: boolean) => void;
    sinkPreload.mockImplementationOnce(() => new Promise<boolean>((resolve) => { finish = resolve; }));
    connectThreadEvents();
    opened!.handlers.onFrame(frame('stale'));
    const loading = idleSinks[idleSinks.length - 1]!.preload();
    disconnectThreadEvents();
    finish(true);
    await loading;
    expect(processSSEForReferences).not.toHaveBeenCalled();
  });

  it('admits restore hello without waiting for the dispatcher chunk', async () => {
    restoreRuntimeActive = true;
    connectThreadEvents();
    opened!.handlers.onOpen();
    opened!.handlers.onFrame(JSON.stringify({ type: 'StreamHello', data: { restore_generation: null } }));
    opened!.handlers.onFrame(frame('admitted'));
    await vi.waitFor(() => expect(fanOutEventStreamStatus).toHaveBeenCalledWith('open'));
    expect(acceptRestoreHello).toHaveBeenCalled();
    expect(sinkPreload).not.toHaveBeenCalled();
    expect(processSSEForReferences).not.toHaveBeenCalled();
    await idleSinks[idleSinks.length - 1]!.preload();
    expect(processSSEForReferences.mock.calls.map((call) => call[2])).toEqual(['admitted']);
  });
});
