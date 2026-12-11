
import { effect } from '@preact/signals';
import { focusedPane, mobileView, type MobileView } from '../store';
import { dashboardPanelOpen } from '../dashboards';
import { homeThreadId } from './homeThread';
import { bindingFor } from './keybindings';
import {
  focusOrToggleThreadDrawer, navigateToPane, toggleContentPane, toggleDashboardRail, toggleThreadPane,
} from './pane';
import { setDashboardPanelOpen } from './thread-navigation';
import {
  dashboardRailCanShow, drawnDrawerShown, drawnRailShown, drawnSplitRatio, threadListCanShow,
} from '../../components/layout/drawnLayout';
import { viewportIsMobile } from '../../utils/viewport';
import { isTauri } from '../../utils/platform';
import { formatMenuAccelerator, type ShortcutId } from '../../utils/shortcuts';
import {
  VIEW_MENU_ITEM_CLICKED_EVENT, VIEW_MENU_PANES, listen, setViewMenuState,
  type ViewMenuAction, type ViewMenuItemState, type ViewMenuPane,
} from '../../utils/tauri';

const PANE_SHORTCUTS: Record<ViewMenuPane, ShortcutId | null> = {
  'thread-drawer': 'toggleThreadDrawer',
  'thread-pane': 'toggleThreadPane',
  'content-pane': 'toggleContentPane',
  dashboard: null,
};

const MOBILE_PANES: Record<Exclude<ViewMenuPane, 'dashboard'>, { pane: MobileView; hideTo: MobileView }> = {
  'thread-drawer': { pane: 'threads', hideTo: 'thread' },
  'thread-pane': { pane: 'thread', hideTo: 'content' },
  'content-pane': { pane: 'content', hideTo: 'thread' },
};

interface PaneState {
  action: ViewMenuAction;
  enabled: boolean;
}

function focusableAction(shown: boolean, focused: boolean): ViewMenuAction {
  if (!shown) return 'show';
  return focused ? 'hide' : 'focus';
}

function mobileState(pane: ViewMenuPane): PaneState {
  const view = mobileView.value;
  const shown = pane === 'dashboard'
    ? dashboardPanelOpen.value && view === 'thread'
    : view === MOBILE_PANES[pane].pane;
  return { action: shown ? 'hide' : 'show', enabled: true };
}

function splitState(pane: ViewMenuPane): PaneState {
  const focused = focusedPane.value;
  switch (pane) {
    case 'thread-drawer': {
      const shown = drawnDrawerShown.value;
      return { action: focusableAction(shown, focused === 'drawer'), enabled: shown || threadListCanShow() };
    }
    case 'thread-pane':
      return { action: focusableAction(drawnSplitRatio.value > 0, focused === 'thread'), enabled: true };
    case 'content-pane':
      return { action: focusableAction(drawnSplitRatio.value < 1, focused === 'content'), enabled: true };
    case 'dashboard': {
      const shown = drawnRailShown.value;
      return { action: shown ? 'hide' : 'show', enabled: shown || (homeThreadId.value !== null && dashboardRailCanShow()) };
    }
  }
}

export function viewMenuItems(): ViewMenuItemState[] {
  const stateOf = viewportIsMobile.value ? mobileState : splitState;
  return VIEW_MENU_PANES.map((pane) => {
    const shortcut = PANE_SHORTCUTS[pane];
    const state = stateOf(pane);
    return {
      pane,
      shown: state.action !== 'show',
      ...state,
      accelerator: shortcut ? formatMenuAccelerator(bindingFor(shortcut)) : null,
    };
  });
}

function clickOnPhone(pane: ViewMenuPane): void {
  const shown = mobileState(pane).action === 'hide';
  if (pane === 'dashboard') {
    if (!shown && mobileView.value !== 'thread') navigateToPane('thread');
    setDashboardPanelOpen(!shown);
    return;
  }
  const { pane: view, hideTo } = MOBILE_PANES[pane];
  navigateToPane(shown ? hideTo : view);
}

export function handleViewMenuClick(pane: ViewMenuPane): void {
  if (viewportIsMobile.value) {
    clickOnPhone(pane);
    return;
  }
  switch (pane) {
    case 'thread-drawer': focusOrToggleThreadDrawer(); break;
    case 'thread-pane': toggleThreadPane(); break;
    case 'content-pane': toggleContentPane(); break;
    case 'dashboard': toggleDashboardRail(); break;
  }
}

export async function setupViewMenu(): Promise<() => void> {
  if (!isTauri()) return () => {};
  let pushed: string | null = null;
  const stopPushing = effect(() => {
    const items = viewMenuItems();
    const key = JSON.stringify(items);
    if (key === pushed) return;
    pushed = key;
    setViewMenuState(items).catch((err: unknown) => {
      // BEST-EFFORT: telemetry carve-out (.claude/rules/frontend.md). No user
      // intent rides on a push. The menu keeps its last state, and the next layout change
      // pushes again, since the failed state is no longer the one recorded.
      pushed = null;
      console.warn('[ViewMenu] Failed to push the View menu state:', err);
    });
  });
  try {
    const stopListening = await listen<ViewMenuPane>(VIEW_MENU_ITEM_CLICKED_EVENT, (e) => {
      handleViewMenuClick(e.payload);
    });
    return () => {
      stopPushing();
      stopListening();
    };
  } catch (err) {
    stopPushing();
    throw err;
  }
}

export function installViewMenu(): () => void {
  let stop: (() => void) | null = null;
  let stopped = false;
  setupViewMenu()
    .then((s) => {
      if (stopped) s();
      else stop = s;
    })
    .catch(() => {  });
  return () => {
    stopped = true;
    stop?.();
  };
}
