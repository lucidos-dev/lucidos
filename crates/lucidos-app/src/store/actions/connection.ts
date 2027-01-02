import { runInterval } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { connectionStatus, databaseReachable, dismissToast, removeToast, showToast, workspaceName, workspacePath, engineStartedAt, lucidosRelease, lucidosReleaseDirty, engineVersion, latestEngineVersion, latestTauriAppVersion, enginePackaged, llmConfigured, agentSandboxUnavailable, agentSandboxTruncationUnguarded, agentSandboxMetadataUnguarded, agentSandboxAppArmor, agentSandboxDockerReachable, configuredProviders, updateAvailable, focusedThreadId, threadMap, engineRestarting, threadsLoaded, threadListFetched, restartRequired, engineVersionReady, TOAST_AUTO_DISMISS_MS, THREAD_EVENTS_FETCH_CONCURRENCY, RESTART_PROBE_INTERVAL_MS } from '../store';
import { effect } from '@preact/signals';
import { checkHealth, readHealthNow } from '../../api/client';
import type { HealthInfo } from '../../api/client';
import type { ConnectionStatus } from '../types';
import { connectThreadEvents, reviveThreadEvents } from './thread-stream';
import { repairGapState } from '../eventGap';
import { requestBootstrap, reportBootstrapError } from '../bootstrap';
import { engineVersionStatusVersion } from '../engineVersionStatus';
import { loadAllThreads, loadThreadEvents, refreshThreadEvents, retryStaleOpenThreadEvents, clearThreadFetchGuards, markLoadedThreadsStale } from './thread-loading';
import { refreshThreadList } from './thread-list-refresh';
import { runWithConcurrency } from '../../utils/concurrentPool';
import { clearRestartInFlight, RESTART_LS_KEY, RESTART_FAILURE_TOAST_KEY } from './restartState';
import { reloadChangelogIfRead } from './whatsNew';
import { releaseNoticeDismissed } from '../releaseNotices';
import { flushUndeliveredComposeDrafts } from './compose';
import { isNewerBuildId } from '../../utils/version';
import { syncClientUpdateFromBuild } from './client-update';
import { gatewayPickerHref, homeWorkspaceIsBound } from '../../utils/basePath';
import { clientSupportsEngine } from '../../utils/workspaceClientContract';
import { refuseWorkspace, workspaceRefused } from '../workspaceRefusal';
import { postClientLog } from '../../utils/clientLog';
import { errorDetail } from '../../utils/errorDetail';
import { watchPageAway } from '../../utils/pageVisit';

const hasEverConnected = workspaceState(() => false);

const BOUNCE_GUARD_KEY = 'lucidos-picker-bounce';

export function shouldBounceToPicker(opts: {
  connectedEver: boolean;
  engineAnswered: boolean;
  pickerHref: string | null;
  alreadyBounced: boolean;
}): boolean {
  return !opts.connectedEver && !opts.engineAnswered && opts.pickerHref !== null && !opts.alreadyBounced;
}

export function bounceToPickerIfStranded(): void {
  if (!homeWorkspaceIsBound()) return;
  const pickerHref = gatewayPickerHref();
  let alreadyBounced = false;
  try {
    alreadyBounced = sessionStorage.getItem(BOUNCE_GUARD_KEY) === '1';
  } catch {
  }
  if (!shouldBounceToPicker({
    connectedEver: hasEverConnected.current,
    engineAnswered: threadListFetched.value,
    pickerHref,
    alreadyBounced,
  })) return;
  try {
    sessionStorage.setItem(BOUNCE_GUARD_KEY, '1');
  } catch {
  }
  window.location.replace(pickerHref as string);
}

const consecutiveFailures = workspaceState(() => 0);
const MAX_SUPPRESSED_FAILURES = 3;

const consecutiveSuccesses = workspaceState(() => 0);
const MIN_RECONNECT_SUCCESSES = 2;

export const START_SETTLE_MS = 20_000;

export const START_BOOT_MS = 240_000;

const startAcceptedAt = workspaceState<number | null>(() => null);

export function noteWorkspaceStartAccepted(): void {
  startAcceptedAt.current = Date.now();
  if (connectionStatus.peek() !== 'starting') recordConnectionTransition('starting', false);
  connectionStatus.value = 'starting';
}

function startStillBooting(probeStopped: boolean): boolean {
  if (startAcceptedAt.current === null) return false;
  const elapsed = Date.now() - startAcceptedAt.current;
  if (elapsed <= START_BOOT_MS && !(probeStopped && elapsed > START_SETTLE_MS)) return true;
  startAcceptedAt.current = null;
  return false;
}

const lastTransitionAt = workspaceState<number | null>(() => null);

/** Leave a breadcrumb in the engine log every time the dot actually changes
 *  colour, and only then.
 *
 *  It exists because the dot was, until this line, the one user-visible signal
 *  in the product with no record on either side. `/api/v1/health` is excluded
 *  from the engine's request log (`api/mod.rs`), correctly: the gateway probes
 *  every workspace every 2s for the picker badge, which would bury everything
 *  else. So a report of "a lot of red blinking" on a phone could be read from
 *  the source but not measured, and the thresholds below could only be tuned by
 *  guessing. A transition costs at least four polls to reach, so this cannot
 *  approach the rate of the gateway probe already in the log.
 *
 *  Three fields, each carrying something that cannot be derived from the other
 *  two. `probe_ok` is the RAW health result: alongside `to` it says whether the
 *  dot moved because the engine answered differently or because a counter
 *  crossed its threshold. `held_ms` is how long the previous colour lasted,
 *  which is the actual question behind "a lot of red blinking" (twenty seconds
 *  of red every other minute is a different fault from five minutes of it).
 *  `visible` separates the case that matters on iOS, flickering while the user
 *  is watching, from a transition noticed on a wake.
 *
 *  The two counters are deliberately NOT carried. Both are reset before this
 *  line runs and both sit at their threshold by definition when the dot flips,
 *  so they could only ever log a constant, and a constant that reads like a
 *  measurement is worse than no field at all.
 *
 *  Permanent observability, not a diagnostic to be removed once this bug is
 *  understood: the dot is a permanent surface, so a record of when it changed
 *  keeps its value. Same standing as the `[Client/lifecycle] startup`
 *  breadcrumb, which `docs/temporary-measures.md` retained on exactly that
 *  reasoning. Best-effort per `.claude/rules/frontend.md`: no user intent, no
 *  toast, nothing to recover. `postClientLog` never throws and never rejects,
 *  and is not awaited, so a slow or failing breadcrumb cannot delay or fail the
 *  probe it describes; if one is lost, the dot is still the user-facing surface
 *  and the next transition logs again. */
function recordConnectionTransition(to: Exclude<ConnectionStatus, 'connecting'>, probeOk: boolean): void {
  const now = Date.now();
  const heldMs = lastTransitionAt.current === null ? null : now - lastTransitionAt.current;
  lastTransitionAt.current = now;
  postClientLog('connection', 'state_changed', {
    from: connectionStatus.peek(),
    to,
    probe_ok: probeOk,
    held_ms: heldMs,
    ever_connected: hasEverConnected.current,
    visible: typeof document !== 'undefined' ? document.visibilityState === 'visible' : null,
  });
}

const resumePending = workspaceState(() => false);

const emptyRefreshState = workspaceState<{ id: string; count: number } | null>(() => null);
const MAX_EMPTY_REFRESHES = 3;

function runResumeSync(): void {
  clearThreadFetchGuards();
  markLoadedThreadsStale();
  void requestBootstrap({ gapRepair: repairGapState }).catch(reportBootstrapError);

  void reloadChangelogIfRead();
  flushUndeliveredComposeDrafts();
  reviveThreadEvents();

  const focused = focusedThreadId.value;
  const map = threadMap.value;
  const failedIds: string[] = [];
  for (const [id, t] of map.entries()) {
    if (!t.eventsLoaded && t.eventsLoadFailed) failedIds.push(id);
  }

  if (focused && map.get(focused)?.eventsLoaded) {
    void refreshThreadEvents(focused, { coalesce: true });
  }

  const retryIds = focused && failedIds.includes(focused)
    ? [focused, ...failedIds.filter(id => id !== focused)]
    : failedIds;
  void runWithConcurrency(retryIds, THREAD_EVENTS_FETCH_CONCURRENCY, loadThreadEvents);

  void refreshThreadList({ skipFilterFacets: true });
}

const resumeInFlight = workspaceState(() => false);

export async function handleResume(): Promise<void> {
  if (resumeInFlight.current) return;
  resumeInFlight.current = true;
  try {
    const healthy = await checkConnection();
    if (!healthy) {
      resumePending.current = true;
      return;
    }
    resumePending.current = false;
    runResumeSync();
  } finally {
    resumeInFlight.current = false;
  }
}

export async function handleRestartTimeout(): Promise<void> {
  const health = await checkHealth();
  engineRestarting.value = false;
  clearRestartInFlight();
  engineVersionStatusVersion.value++;
  if (health.status === 'loaded') {
    await checkConnection();
    return;
  }
  showToast('Engine restart timed out', 'error');
}

export const DATABASE_UNREACHABLE_TOAST_KEY = 'database-unreachable';

export function databaseUnreachableMessage(packaged: boolean, poolExhausted: boolean): string {
  if (poolExhausted) {
    return "All of Lucidos's database connections are busy, so nothing can load. If it lasts, restart Lucidos.";
  }
  const cause = "Lucidos can't reach its database, so nothing can load.";
  return packaged ? cause : `${cause} Check that Docker is running.`;
}

export function syncDatabaseReachability(health: HealthInfo): void {
  const reachable = health.database_reachable !== false;
  if (!reachable) {
    databaseReachable.value = false;
    const message = databaseUnreachableMessage(health.packaged === true, health.database_pool_exhausted === true);
    showToast(message, 'error', {
      key: DATABASE_UNREACHABLE_TOAST_KEY,
      showWhileUnavailable: true,
      dismissable: false,
    });
    return;
  }
  retireDatabaseClaim();
}

function retireDatabaseClaim(): void {
  removeToast(DATABASE_UNREACHABLE_TOAST_KEY);
  databaseReachable.value = true;
}

export function startRestartProbe(): () => void {
  let timer: ReturnType<typeof setInterval> | null = null;
  const stopTimer = () => {
    if (timer !== null) clearInterval(timer);
    timer = null;
  };
  const stopWatching = effect(() => {
    if (!engineRestarting.value) {
      stopTimer();
      return;
    }
    timer ??= runInterval(() => {
      checkConnection().catch((e: unknown) => {
        postClientLog('connection', 'restart probe failed', { error: errorDetail(e) });
      });
    }, RESTART_PROBE_INTERVAL_MS);
  });
  return () => {
    stopWatching();
    stopTimer();
  };
}

export class EngineFitUnreadError extends Error {
  constructor(cause: unknown) {
    super(`The engine did not say which page it fits: ${errorDetail(cause)}`);
    this.name = 'EngineFitUnreadError';
  }
}

export async function engineFitsThisPage(): Promise<boolean> {
  if (homeWorkspaceIsBound()) return true;
  let contract: unknown;
  try {
    contract = (await readHealthNow()).workspace_client;
  } catch (error) {
    if (workspaceRefused.peek()) return false;
    throw new EngineFitUnreadError(error);
  }
  if (!clientSupportsEngine(contract)) refuseWorkspace();
  return !workspaceRefused.peek();
}

const connectionCheckInFlight = workspaceState<Promise<boolean> | null>(() => null);

export function checkConnection(): Promise<boolean> {
  if (connectionCheckInFlight.current) return connectionCheckInFlight.current;
  connectionCheckInFlight.current = runConnectionCheck().finally(() => {
    connectionCheckInFlight.current = null;
  });
  return connectionCheckInFlight.current;
}

const awaySinceLastProbe = workspaceState(() => watchPageAway());

async function runConnectionCheck(): Promise<boolean> {
  if (workspaceRefused.peek()) return false;
  const wasConnected = connectionStatus.value === 'connected';
  const firstSinceReturn = awaySinceLastProbe.current();
  const awayDuringProbe = watchPageAway();
  awaySinceLastProbe.current = awayDuringProbe;
  const healthResult = await checkHealth();
  const health = healthResult.status === 'loaded' ? healthResult.data : null;
  if (health && !homeWorkspaceIsBound() && !clientSupportsEngine(health.workspace_client)) refuseWorkspace();
  if (workspaceRefused.peek()) return false;
  let connected = health !== null;

  const healthOk = connected;
  if (!connected && wasConnected) {
    if (!awayDuringProbe()) consecutiveFailures.current++;
    if (consecutiveFailures.current <= MAX_SUPPRESSED_FAILURES) {
      connected = true;
    }
  }

  if (healthOk) {
    consecutiveFailures.current = 0;
  }


  const prevStartedAt = engineStartedAt.value;
  const engineJustRestarted = health && prevStartedAt && health.started_at !== prevStartedAt;
  if (connected && !wasConnected && hasEverConnected.current && !engineJustRestarted && !firstSinceReturn) {
    consecutiveSuccesses.current++;
    if (consecutiveSuccesses.current < MIN_RECONNECT_SUCCESSES) {
      connected = false;
    }
  }

  if (connected || !health) {
    consecutiveSuccesses.current = 0;
  }

  const probeStopped = healthResult.status === 'stopped';
  if (connected) startAcceptedAt.current = null;
  const nextStatus = connected ? 'connected'
    : startStillBooting(probeStopped) ? 'starting'
    : probeStopped ? 'stopped' : 'disconnected';
  if (nextStatus !== connectionStatus.value) {
    recordConnectionTransition(nextStatus, healthOk);
  }
  connectionStatus.value = nextStatus;
  if (!connected && !health) retireDatabaseClaim();
  if (health) {
    workspaceName.value = health.workspace;
    workspacePath.value = health.workspace_path;
    engineStartedAt.value = health.started_at;
    if (health.release) {
      lucidosRelease.value = health.release;
    }
    lucidosReleaseDirty.value = health.release_dirty === true;
    enginePackaged.value = health.packaged ?? null;
    syncDatabaseReachability(health);
    llmConfigured.value = health.llm_configured !== false;
    agentSandboxUnavailable.value = health.agent_sandbox_unavailable ?? null;
    agentSandboxTruncationUnguarded.value = health.agent_sandbox_truncation_unguarded === true;
    agentSandboxMetadataUnguarded.value = health.agent_sandbox_metadata_unguarded === true;
    agentSandboxAppArmor.value = health.agent_sandbox_apparmor ?? null;
    agentSandboxDockerReachable.value = health.agent_sandbox_docker_reachable === true;
    if (health.configured_providers !== undefined) {
      configuredProviders.value = health.configured_providers;
    }
    if (health.engine_version) {
      engineVersion.value = health.engine_version;
    }
    if (health.latest_engine_version) {
      latestEngineVersion.value = health.latest_engine_version;
      if (health.engine_version && isNewerBuildId(health.latest_engine_version, health.engine_version)) {
        restartRequired.value = true;
      }
    }
    if (health.latest_tauri_app_version && health.latest_tauri_app_version !== 'unknown') {
      latestTauriAppVersion.value = health.latest_tauri_app_version;
      const appVersion = window.__LUCIDOS_APP_VERSION__;
      if (appVersion && homeWorkspaceIsBound() && isNewerBuildId(health.latest_tauri_app_version, appVersion)) {
        updateAvailable.value = true;
      }
    }
  }

  const everOrRestarting = hasEverConnected.current || engineRestarting.value;
  const reconnected = !wasConnected && connected && everOrRestarting;
  const engineRestarted = connected && everOrRestarting && !!health?.started_at && prevStartedAt !== health.started_at;
  if (engineRestarted) engineRestarting.value = false;

  if (connected && healthOk && !engineRestarting.value) {
    connectThreadEvents();
    if (!threadsLoaded.value) {
      loadAllThreads({ skipFilterFacets: true, ifIdle: true }).catch(() => {});
    }
    const focusedId = focusedThreadId.value;
    if (focusedId) {
      const catchingUp = retryStaleOpenThreadEvents(focusedId);
      const ft = threadMap.value.get(focusedId);
      if (!catchingUp && ft && ft.eventsLoaded && ft.events.size === 0 && ft.pendingUserMessages.length === 0) {
        if (!emptyRefreshState.current || emptyRefreshState.current.id !== focusedId) {
          emptyRefreshState.current = { id: focusedId, count: 1 };
          void refreshThreadEvents(focusedId);
        } else if (emptyRefreshState.current.count < MAX_EMPTY_REFRESHES) {
          emptyRefreshState.current.count++;
          void refreshThreadEvents(focusedId);
        }
      }
    }
  }

  if (engineRestarted) {
    localStorage.removeItem(RESTART_LS_KEY);
    clearRestartInFlight();
    restartRequired.value = false;
    engineVersionReady.value = false;
    dismissToast(RESTART_FAILURE_TOAST_KEY);
    showToast('Engine restarted', 'success', {
      autoDismissMs: TOAST_AUTO_DISMISS_MS,
    });
    void syncClientUpdateFromBuild();
    releaseNoticeDismissed.value = false;
  }
  if (!resumeInFlight.current && connected && (reconnected || engineRestarted || resumePending.current)) {
    resumePending.current = false;
    runResumeSync();
  }

  if (connected) {
    hasEverConnected.current = true;
    try {
      sessionStorage.removeItem(BOUNCE_GUARD_KEY);
    } catch {
    }
  }

  return connected;
}
