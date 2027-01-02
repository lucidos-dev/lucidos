import { runInterval, runTimeout } from './workspaceRun';
import { subscribeEngineVersionStatus } from './engineVersionStatus';
import { dismissedEngineVersion } from '../hooks/sw-update';
import { provideReleaseCheck, refreshReleaseCheckIfShown } from './releaseCheckHandle';
import { startDeferredBackgroundChecks } from './deferredBackgroundChecks';
import { installDeferredInteractiveDelivery } from './interactiveDeliveryStartup';
import { requestBootstrap, reportBootstrapError } from './bootstrap';
import { hasOwnWindowItem, OPEN_FILE_PREVIEW_KEY, pruneClosedWindows, readWindowItem } from '../utils/windowStorage';
import { pruneSavedScrolls } from './savedScroll';
import { installRestoreRuntime } from './restoreRuntime';
import { watchResume } from './resumeWatch';
import { checkConnection, handleResume, bounceToPickerIfStranded, startRestartProbe } from './actions/connection';
import { ensureArtifactsLoaded } from './actions/artifacts';
import { loadNotifications } from './actions/notifications';
import {
  syncWorkspaceAppBadge,
  refreshOtherWorkspacesUnread,
  startCrossWorkspaceBadgeEvents,
} from './actions/app-badge';
import { startRelocationCards } from './actions/workspace-relocation';
import { loadCredentials } from './actions/credentials';
import { loadLastSuccessfulBackup } from './actions/backup';
import { loadChatLadder } from './actions/models';
import { registerCurrentDevice } from './actions/devices';
import { loadPairedDevices } from './actions/pairedDevices';
import { loadGatewayUsers } from './actions/gatewayUsers';
import { reopenDashboardPanelFromHistory } from './actions/thread-navigation';
import { preferencesSettled, flushPendingPreferenceWrites } from './actions/preferences';
import { loadWorkspaceDisplayName } from './actions/workspace-label';
import { connectThreadEvents, disconnectThreadEvents } from './actions/thread-stream';
import { loadAllThreads } from './actions/thread-loading';
import { startDevicePresenceTracking } from './actions/device-presence';
import {
  subscribeToTailscaleServeProgress,
  unsubscribeFromTailscaleServeProgress,
} from './actions/backgroundActivity';
import { isTauri } from '../utils/platform';
import { restoreRestartState } from './actions/restartState';
import { offerWithheldThread, openHomeOnColdStart, releaseWithheldToLiveWindow, windowHadStoredFocus } from './actions/coldStartHome';
import { announceWindow, installWindowPeers } from './windowPeers';
import { oauthAuthFlow } from './actions/oauth';
import { installRestoreGuard, takeWithheldThread } from './restoreGuard';
import { installDevWindowFollow } from './actions/dev-window';
import { restoreRepoSelectionFromStorage } from './actions/repoSelectionRestore';
import { effect, untracked } from '@preact/signals';
import { markBoot } from '../utils/bootTiming';
import { activeMenuItem, appUpdateCommitted, backupStatusVersion, connectionStatus, intelligenceLadderVersion, notificationsFilter, settingsSubview, threadsLoaded, CONNECTION_POLL_INTERVAL_MS, FOCUSED_THREAD_KEY, focusedThreadId, setFocusedThread, currentApp } from './store';
import { syncClientUpdateFromBuild } from './actions/client-update';
import { flushUndeliveredComposeDrafts } from './actions/compose';
import {
  startFrameCapabilityRenewal,
  stopFrameCapabilityRenewal,
} from './actions/frame-capability';

const COLD_START_BOUNCE_MS = 10_000;

function watchShellVersion(version: { readonly value: number; peek(): number }, load: () => Promise<void>): () => void {
  let observed = version.peek();
  return effect(() => {
    const current = version.value;
    if (current === observed) return;
    observed = current;
    untracked(() => { void load(); });
  });
}

export function startClient(land?: () => void): () => void {
  installRestoreRuntime();
  const backgroundChecks = startDeferredBackgroundChecks();
  const stopEngineVersionReads = subscribeEngineVersionStatus(
    () => backgroundChecks.refreshEngine(), () => preferencesSettled.value, dismissedEngineVersion);
  provideReleaseCheck(async () => { backgroundChecks.refreshRelease(); });
  markBoot('clientStarted');
  const stopBootMarks = effect(() => {
    if (connectionStatus.value === 'connected') markBoot('connected');
    if (threadsLoaded.value) markBoot('threadsLoaded');
  });

  startFrameCapabilityRenewal();

  pruneClosedWindows();
  pruneSavedScrolls();
  const savedThreadId = readWindowItem(FOCUSED_THREAD_KEY);
  if (savedThreadId) {
    setFocusedThread(savedThreadId);
  }
  reopenDashboardPanelFromHistory();
  const withheld = takeWithheldThread();
  const stopColdStartHome = openHomeOnColdStart(
    windowHadStoredFocus({
      savedThreadId,
      hasOwnFocusSlot: hasOwnWindowItem(FOCUSED_THREAD_KEY),
      withheld: withheld !== null,
    }),
  );
  const authorizingNow = () => {
    const flow = oauthAuthFlow.peek();
    return flow === null ? null : { provider: flow.provider };
  };
  const stopWindowPeers = installWindowPeers(() => ({
    focusedThreadId: focusedThreadId.peek(),
    appId: currentApp.peek()?.id ?? null,
    authorizing: authorizingNow(),
  }));
  const stopInteractiveDelivery = installDeferredInteractiveDelivery();
  const stopAnnouncingWindow = effect(() => {
    void focusedThreadId.value;
    void currentApp.value;
    void oauthAuthFlow.value;
    announceWindow();
  });
  const stopReleasingWithheld = releaseWithheldToLiveWindow(withheld);
  const stopRestoreOffer = offerWithheldThread(withheld?.threadId ?? null);
  const stopRestoreGuard = installRestoreGuard(
    () => focusedThreadId.peek(),
    isTauri() ? appUpdateCommitted : undefined,
  );

  restoreRestartState();

  connectThreadEvents();
  checkConnection().then((connected) => {
    if (connected) {
      connectThreadEvents();
    }
  }).catch(() => {  });
  const stopBadgeEvents = startCrossWorkspaceBadgeEvents();
  const stopRelocationCards = startRelocationCards();
  const filterBeforePreferences = notificationsFilter.value;
  if (activeMenuItem.value === 'notifications' && filterBeforePreferences === 'all') {
    void loadNotifications();
  }
  void requestBootstrap().then(() => {
    if (
      activeMenuItem.value === 'notifications' &&
      notificationsFilter.value === 'all' &&
      filterBeforePreferences !== 'all'
    ) {
      void loadNotifications();
    }
    return syncClientUpdateFromBuild();
  }).catch(reportBootstrapError);
  const stopChatLadderReads = watchShellVersion(intelligenceLadderVersion, loadChatLadder);
  const stopLastBackupReads = watchShellVersion(backupStatusVersion, loadLastSuccessfulBackup);
  void loadWorkspaceDisplayName();
  void subscribeToTailscaleServeProgress();
  land?.();
  loadAllThreads({ skipFilterFacets: true }).catch(() => {
    runTimeout(() => loadAllThreads({ skipFilterFacets: true }).catch(() => {}), 3000);
  });
  registerCurrentDevice();
  const stopDevicePresence = startDevicePresenceTracking();

  void loadPairedDevices();
  void loadGatewayUsers();

  const tab = activeMenuItem.value;
  if (tab === 'settings') {
    if (settingsSubview.value === 'accounts') loadCredentials();
  }
  if (tab === 'files' || readWindowItem(OPEN_FILE_PREVIEW_KEY)) {
    ensureArtifactsLoaded();
  }
  if (tab === 'files') restoreRepoSelectionFromStorage();
  function onResume() {
    if (!threadsLoaded.value) return;
    handleResume();
    syncWorkspaceAppBadge();
    void refreshOtherWorkspacesUnread({ fresh: true });
    void flushPendingPreferenceWrites();
    refreshReleaseCheckIfShown();
    backgroundChecks.refreshSlowness();
    void loadWorkspaceDisplayName();
    flushUndeliveredComposeDrafts();
  }

  const stopResume = watchResume(onResume);

  const connectionInterval = runInterval(() => {
    checkConnection();
  }, CONNECTION_POLL_INTERVAL_MS);
  const stopRestartProbe = startRestartProbe();

  const coldStartBounceTimer = runTimeout(() => {
    bounceToPickerIfStranded();
  }, COLD_START_BOUNCE_MS);

  const stopDevWindowFollow = installDevWindowFollow();

  return () => {
    stopBootMarks();
    stopChatLadderReads();
    stopLastBackupReads();
    stopEngineVersionReads();
    stopColdStartHome();
    stopRestoreOffer();
    stopReleasingWithheld();
    stopAnnouncingWindow();
    stopInteractiveDelivery();
    stopWindowPeers();
    stopRestoreGuard();
    stopDevWindowFollow();
    stopFrameCapabilityRenewal();
    clearInterval(connectionInterval);
    stopRestartProbe();
    clearTimeout(coldStartBounceTimer);
    stopBadgeEvents();
    stopRelocationCards();
    backgroundChecks.stop();
    unsubscribeFromTailscaleServeProgress();
    disconnectThreadEvents();
    stopDevicePresence();
    stopResume();
  };
}
