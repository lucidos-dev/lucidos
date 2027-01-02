import { homeStorageKey } from '../utils/workspaceStorage';
import { runTimeout } from './workspaceRun';
import { pageEffect, pageSetup, workspaceEffect, workspaceState } from './workspaceState';
import { removeWindowItem, writeWindowItem } from '../utils/windowStorage';
import { untracked } from '@preact/signals';
import { pageTitle, visibleWorkspaceName, animationSpeed, durationScale, stepsExpanded, detailsExpanded, expandedFolders, threadDrawerOpen, selectedScope, notificationsFilter, NOTIFICATIONS_FILTER_STORAGE_KEY, collapsedExchanges, collapsedInitiators, openSubAgentGroups, OPEN_SUB_AGENT_GROUPS_KEY, filePreviewSource, filePreviewWrap, diffWholeFile, diffSideBySide, filePreviewEditing, previewFile, viewingNotification, repoSelectedChangeId, inputMode, showToast, removeToast, engineRestarting, SELECTED_CHANGE_KEY, STEPS_EXPANDED_KEY, DETAILS_EXPANDED_KEY, persistTurnControl } from './store';
import { clientRefreshing } from '../hooks/sw-update';
import { handleRestartTimeout } from './actions/connection';
import { disconnectThreadEvents } from './actions/thread-stream';
import { workspaceRefused } from './workspaceRefusal';
import { onNotificationDetailClosed } from './actions/notifications';
import { installAppAppearanceSync } from './actions/app-appearance';
import { installAppFullscreenWindowSync } from './actions/apps';
import { installNotificationToastLifetime } from './actions/in-app-notification-toast';
import { installUnregisteredRepoTargetReset } from './actions/compose';
import { installLiveUtteranceRow } from './liveUtterance';
import { syncWorkspaceAppBadge } from './actions/app-badge';
import { pushNativeWindowTitle } from '../utils/windowTitle';
import { REMOTE_GATEWAY } from '../utils/basePath';
import { installMotionAttribute } from '../utils/motion';
import { installThemeEffectsAttribute } from '../utils/themeEffects';
import { ANIMATION_SPEED_STORAGE_KEY } from '@lucidos/appearance';
import { drawerGrouping, appsList } from './store';
import { threadFilterPanelOpen, closeThreadFilterPanel } from './threadFilterPanel';
import { appIdsMissingFromFacets } from './appFilters';
import { reloadFacetsForApps } from './actions/thread-loading';
import { appById } from './appsById';
import { forgetAppById, readAppsById } from './actions/appsById';

workspaceEffect(() => {
  document.title = pageTitle.value;
});

workspaceEffect(() => {
  void pushNativeWindowTitle(visibleWorkspaceName.value, REMOTE_GATEWAY);
});

workspaceEffect(() => {
  syncWorkspaceAppBadge();
});

workspaceEffect(() => {
  if (drawerGrouping.value === 'ongoing' && untracked(() => threadFilterPanelOpen.value)) closeThreadFilterPanel();
});

workspaceEffect(() => {
  const ids = appIdsMissingFromFacets.value;
  if (ids.length > 0) untracked(() => reloadFacetsForApps(ids));
});

workspaceEffect(() => {
  const appId = viewingNotification.value?.app_id;
  if (appId && untracked(() => appById(appId).status) === 'failed') forgetAppById(appId);
});

workspaceEffect(() => {
  const appId = viewingNotification.value?.app_id;
  const apps = appsList.value;
  if (!appId || apps.status !== 'loaded' || apps.data.some(a => a.id === appId)) return;
  if (appById(appId).status === 'not-loaded') untracked(() => void readAppsById([appId]));
});

// The retired status filter's choice, and the open group of the grouping once
// called Status. A device that held either lands on Folders. A temporary
// measure: docs/temporary-measures.md § Retired drawer keys cleared at load.
pageSetup(() => localStorage.removeItem('lucidos-alt-view'));
pageSetup(() => localStorage.removeItem('lucidos-drawer-open-status-group'));

pageSetup(() => localStorage.removeItem('lucidos-model'));
pageSetup(() => localStorage.removeItem('lucidos-reasoning-effort'));
pageSetup(() => localStorage.removeItem('lucidos-unread-count'));
pageSetup(() => localStorage.removeItem('lucidos-input-target'));

workspaceEffect(() => {
  localStorage.setItem('lucidos-input-mode', JSON.stringify(inputMode.value));
});

pageEffect(() => {
  localStorage.setItem(homeStorageKey(ANIMATION_SPEED_STORAGE_KEY), String(animationSpeed.value));
});

pageSetup(() => installMotionAttribute());

pageSetup(() => installThemeEffectsAttribute());

pageEffect(() => {
  document.documentElement.style.setProperty('--duration-scale', String(durationScale.value));
});

workspaceEffect(() => {
  persistTurnControl(STEPS_EXPANDED_KEY, stepsExpanded.value);
});

workspaceEffect(() => {
  persistTurnControl(DETAILS_EXPANDED_KEY, detailsExpanded.value);
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-expanded-folders', JSON.stringify([...expandedFolders.value]));
});

pageEffect(() => {
  localStorage.setItem(homeStorageKey('lucidos-thread-drawer-open'), String(threadDrawerOpen.value));
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-coding-agent-last-scope', JSON.stringify(selectedScope.value));
});

workspaceEffect(() => {
  localStorage.setItem(NOTIFICATIONS_FILTER_STORAGE_KEY, notificationsFilter.value);
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-collapsed-exchanges', JSON.stringify([...collapsedExchanges.value]));
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-collapsed-initiators', JSON.stringify([...collapsedInitiators.value]));
});

workspaceEffect(() => {
  localStorage.setItem(OPEN_SUB_AGENT_GROUPS_KEY, JSON.stringify([...openSubAgentGroups.value]));
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-file-preview-source', String(filePreviewSource.value));
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-diff-side-by-side', String(diffSideBySide.value));
});

workspaceEffect(() => {
  localStorage.setItem('lucidos-file-preview-wrap', String(filePreviewWrap.value));
});

const lastPreviewFile = workspaceState<string | null>(() => previewFile.value);
workspaceEffect(() => {
  const path = previewFile.value;
  if (path !== lastPreviewFile.current) {
    lastPreviewFile.current = path;
    filePreviewEditing.value = false;
    diffWholeFile.value = null;
  }
});

const lastViewingNotificationId = workspaceState<string | null>(() => viewingNotification.value?.id ?? null);
workspaceEffect(() => {
  const id = viewingNotification.value?.id ?? null;
  if (id === lastViewingNotificationId.current) return;
  const closed = id === null && lastViewingNotificationId.current !== null;
  lastViewingNotificationId.current = id;
  if (closed) untracked(() => onNotificationDetailClosed());
});

workspaceEffect(() => {
  const id = repoSelectedChangeId.value;
  if (id) {
    writeWindowItem(SELECTED_CHANGE_KEY, id);
  } else {
    removeWindowItem(SELECTED_CHANGE_KEY);
  }
});

pageEffect(() => {
  if (!clientRefreshing.value) return;
  untracked(() => {
    removeToast('update-available');
    showToast('Refreshing...', 'info', { key: 'refreshing', spinning: true, dismissable: false, showWhileUnavailable: true });
  });
});

const RESTART_TIMEOUT_MS = 300_000;
const restartTimer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);
workspaceEffect(() => {
  if (engineRestarting.value) {
    if (restartTimer.current === null) {
      restartTimer.current = runTimeout(() => {
        restartTimer.current = null;
        void handleRestartTimeout();
      }, RESTART_TIMEOUT_MS);
    }
  } else if (restartTimer.current !== null) {
    clearTimeout(restartTimer.current);
    restartTimer.current = null;
  }
});

pageSetup(installAppAppearanceSync);
pageSetup(installAppFullscreenWindowSync);

pageSetup(installNotificationToastLifetime);

workspaceEffect(installUnregisteredRepoTargetReset);

workspaceEffect(installLiveUtteranceRow);

workspaceEffect(() => {
  if (workspaceRefused.value) untracked(() => disconnectThreadEvents());
});
