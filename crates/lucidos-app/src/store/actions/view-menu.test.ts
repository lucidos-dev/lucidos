// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

const isTauri = vi.hoisted(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = { invoke: () => Promise.resolve() };
  return vi.fn(() => true);
});
vi.mock('../../utils/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/platform')>()),
  isTauri: () => isTauri(),
}));

const setViewMenuState = vi.fn((_items: unknown) => Promise.resolve());
let clickHandler: ((e: { payload: string }) => void) | null = null;
const stopListening = vi.fn();
const listen = vi.fn((_event: string, handler: (e: { payload: string }) => void) => {
  clickHandler = handler;
  return Promise.resolve(stopListening);
});
vi.mock('../../utils/tauri', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/tauri')>()),
  setViewMenuState: (items: unknown) => setViewMenuState(items),
  listen: (event: string, handler: (e: { payload: string }) => void) => listen(event, handler),
}));

import {
  focusedPane, mobileView, preferences, setMobileView, splitRatio, threadDrawerOpen, threadDrawerWidth, threadMap,
} from '../store';
import type { ThreadState } from '../thread-events';
import { dashboardRailShown, dashboardRailWidth } from '../dashboardRail';
import { dispatchForwardedChord } from '../../hooks/useKeyboardShortcuts';
import { dashboardPanelOpen } from '../dashboards';
import { dividerBandPx, paneFloors } from '../paneMinimums';
import { DEFAULT_SPLIT_RATIO } from '../../components/layout/splitHelpers';
import { drawnSplitRatio, layoutGeometry } from '../../components/layout/drawnLayout';
import { viewportIsMobile } from '../../utils/viewport';
import { KEYBINDINGS_PREF_KEY } from './keybindings';
import { VIEW_MENU_ITEM_CLICKED_EVENT, type ViewMenuItemState, type ViewMenuPane } from '../../utils/tauri';
import { handleViewMenuClick, installViewMenu, setupViewMenu, viewMenuItems } from './view-menu';

const FLOORS = paneFloors();
const DIVIDER = dividerBandPx();
const DRAWER_ONLY = FLOORS.minThreadPx + FLOORS.drawerPx + DIVIDER;
const RAIL_ONLY = FLOORS.minThreadPx + FLOORS.railPx;
const ROOMY = DRAWER_ONLY + FLOORS.railPx + FLOORS.minContentPx + 400;
const TOO_NARROW_FOR_SIDES = Math.min(DRAWER_ONLY, RAIL_ONLY) - 1;

function resize(windowPx: number) {
  layoutGeometry.value = { windowPx, floors: FLOORS, dividerPx: DIVIDER };
}

function withHome() {
  const home = { meta: { id: 'home', home: true } } as unknown as ThreadState;
  threadMap.value = new Map([['home', home]]);
}

function item(pane: ViewMenuPane): ViewMenuItemState {
  return viewMenuItems().find((i) => i.pane === pane)!;
}

function actionFlags() {
  return viewMenuItems().map((i) => [i.pane, i.action]);
}

describe('the View menu items', () => {
  beforeEach(() => {
    (globalThis as any).innerWidth = 1280;
    viewportIsMobile.value = false;
    splitRatio.value = DEFAULT_SPLIT_RATIO;
    threadDrawerWidth.value = FLOORS.drawerPx;
    dashboardRailWidth.value = FLOORS.railPx;
    threadDrawerOpen.value = true;
    dashboardRailShown.value = false;
    dashboardPanelOpen.value = false;
    focusedPane.value = 'thread';
    preferences.value = { status: 'loaded', data: {} };
    withHome();
    resize(ROOMY);
  });

  afterEach(() => {
    layoutGeometry.value = null;
    threadMap.value = new Map();
    preferences.value = { status: 'not-loaded' };
    viewportIsMobile.value = false;
  });

  describe('state in the split layout', () => {
    it('reads each pane as drawn and focused, in menu order', () => {
      expect(actionFlags()).toEqual([
        ['thread-drawer', 'focus'], ['thread-pane', 'hide'], ['content-pane', 'focus'], ['dashboard', 'show'],
      ]);
      expect(viewMenuItems().map((i) => i.shown)).toEqual([true, true, true, false]);
      expect(viewMenuItems().every((i) => i.enabled)).toBe(true);
    });

    it('tracks the focused pane verb across drawer, thread and content', () => {
      focusedPane.value = 'drawer';
      expect(actionFlags()).toEqual([
        ['thread-drawer', 'hide'], ['thread-pane', 'focus'], ['content-pane', 'focus'], ['dashboard', 'show'],
      ]);
      focusedPane.value = 'content';
      expect(actionFlags()).toEqual([
        ['thread-drawer', 'focus'], ['thread-pane', 'focus'], ['content-pane', 'hide'], ['dashboard', 'show'],
      ]);
    });

    it('a maximised Canvas hides the thread pane and the drawer that rides it', () => {
      splitRatio.value = 0;
      focusedPane.value = 'content';
      expect(actionFlags()).toEqual([
        ['thread-drawer', 'show'], ['thread-pane', 'show'], ['content-pane', 'hide'], ['dashboard', 'show'],
      ]);
      expect(item('thread-drawer').enabled).toBe(true);
    });

    it('a Canvas that yields for room reads hidden', () => {
      resize(FLOORS.minThreadPx + FLOORS.minContentPx - 1);
      threadDrawerOpen.value = false;
      expect(drawnSplitRatio.value).toBe(1);
      expect(item('content-pane').action).toBe('show');
      expect(item('thread-pane').action).toBe('hide');
    });

    it('disables a hidden side pane the window has no room for', () => {
      threadDrawerOpen.value = false;
      resize(TOO_NARROW_FOR_SIDES);
      expect(item('thread-drawer')).toMatchObject({ action: 'show', enabled: false });
      expect(item('dashboard')).toMatchObject({ action: 'show', enabled: false });
      expect(item('thread-pane').enabled).toBe(true);
      expect(item('content-pane').enabled).toBe(true);
    });

    it('disables a hidden dashboard until Home exists', () => {
      threadMap.value = new Map();
      expect(item('dashboard')).toMatchObject({ action: 'show', enabled: false });
      dashboardRailShown.value = true;
      expect(item('dashboard')).toMatchObject({ action: 'hide', enabled: true });
    });
  });

  describe('state in the phone layout', () => {
    beforeEach(() => {
      viewportIsMobile.value = true;
    });

    afterEach(() => {
      setMobileView('thread');
    });

    it('shows only the pane on screen, and enables every item', () => {
      setMobileView('threads');
      expect(actionFlags()).toEqual([
        ['thread-drawer', 'hide'], ['thread-pane', 'show'], ['content-pane', 'show'], ['dashboard', 'show'],
      ]);
      expect(viewMenuItems().every((i) => i.enabled)).toBe(true);
    });

    it('counts the dashboard panel as shown only over the thread pane', () => {
      dashboardPanelOpen.value = true;
      setMobileView('thread');
      expect(item('dashboard').action).toBe('hide');
      setMobileView('content');
      expect(item('dashboard').action).toBe('show');
    });
  });

  describe('accelerators', () => {
    it('carries each pane binding in menu syntax', () => {
      expect(viewMenuItems().map((i) => i.accelerator)).toEqual([
        'Ctrl+Shift+1', 'Ctrl+Shift+2', 'Ctrl+Shift+3', 'Ctrl+Shift+4',
      ]);
    });

    it('toggles the dashboard from a shifted digit only when Home exists', () => {
      const chord = { ctrlKey: true, metaKey: false, shiftKey: true, altKey: false, key: '$', code: 'Digit4' };
      dispatchForwardedChord(chord);
      expect(dashboardRailShown.value).toBe(true);
      dispatchForwardedChord(chord);
      expect(dashboardRailShown.value).toBe(false);
      threadMap.value = new Map();
      dispatchForwardedChord(chord);
      expect(dashboardRailShown.value).toBe(false);
    });

    it('follows a rebind', () => {
      preferences.value = {
        status: 'loaded',
        data: { [KEYBINDINGS_PREF_KEY]: JSON.stringify({ toggleThreadDrawer: 'mod+alt+ArrowLeft' }) },
      };
      expect(item('thread-drawer').accelerator).toBe('Cmd+Alt+ArrowLeft');
    });

    it('sends none for a key the menu cannot draw', () => {
      preferences.value = {
        status: 'loaded',
        data: { [KEYBINDINGS_PREF_KEY]: JSON.stringify({ toggleThreadPane: 'mod+F13' }) },
      };
      expect(item('thread-pane').accelerator).toBeNull();
    });
  });

  describe('clicks in the split layout', () => {
    it('the drawer item focuses an open unfocused drawer, then hides it, then opens and focuses it', () => {
      expect(focusedPane.value).toBe('thread');
      handleViewMenuClick('thread-drawer');
      expect(threadDrawerOpen.value).toBe(true);
      expect(focusedPane.value).toBe('drawer');
      expect(item('thread-drawer').action).toBe('hide');

      handleViewMenuClick('thread-drawer');
      expect(threadDrawerOpen.value).toBe(false);
      expect(focusedPane.value).toBe('thread');
      expect(item('thread-drawer').action).toBe('show');

      handleViewMenuClick('thread-drawer');
      expect(threadDrawerOpen.value).toBe(true);
      expect(focusedPane.value).toBe('drawer');
      expect(item('thread-drawer').action).toBe('hide');
    });

    it('the drawer item brings back and focuses a drawer a maximised Canvas hid', () => {
      splitRatio.value = 0;
      focusedPane.value = 'content';
      handleViewMenuClick('thread-drawer');
      expect(item('thread-drawer').action).toBe('hide');
      expect(item('thread-pane').action).toBe('focus');
      expect(focusedPane.value).toBe('drawer');
    });

    it('the thread pane item focuses when unfocused, hides when focused, and shows + focuses when hidden', () => {
      focusedPane.value = 'content';
      handleViewMenuClick('thread-pane');
      expect(drawnSplitRatio.value).toBeGreaterThan(0);
      expect(focusedPane.value).toBe('thread');
      expect(item('thread-pane').action).toBe('hide');

      handleViewMenuClick('thread-pane');
      expect(splitRatio.value).toBe(0);
      expect(focusedPane.value).toBe('content');
      expect(item('thread-pane').action).toBe('show');

      handleViewMenuClick('thread-pane');
      expect(drawnSplitRatio.value).toBeGreaterThan(0);
      expect(focusedPane.value).toBe('thread');
      expect(item('thread-pane').action).toBe('hide');
    });

    it('the content pane item focuses when unfocused, hides when focused, and shows + focuses when hidden', () => {
      expect(focusedPane.value).toBe('thread');
      handleViewMenuClick('content-pane');
      expect(drawnSplitRatio.value).toBeLessThan(1);
      expect(focusedPane.value).toBe('content');
      expect(item('content-pane').action).toBe('hide');

      handleViewMenuClick('content-pane');
      expect(splitRatio.value).toBe(1);
      expect(focusedPane.value).toBe('thread');
      expect(item('content-pane').action).toBe('show');

      handleViewMenuClick('content-pane');
      expect(drawnSplitRatio.value).toBeLessThan(1);
      expect(focusedPane.value).toBe('content');
      expect(item('content-pane').action).toBe('hide');
    });

    describe('in a window too narrow for both panes', () => {
      beforeEach(() => {
        threadDrawerOpen.value = false;
        resize(FLOORS.minThreadPx + FLOORS.minContentPx - 1);
      });

      it('showing the content pane hides the thread pane and focuses content', () => {
        expect(drawnSplitRatio.value).toBe(1);
        handleViewMenuClick('content-pane');
        expect(item('thread-pane').action).toBe('show');
        expect(item('content-pane').action).toBe('hide');
        expect(focusedPane.value).toBe('content');
      });

      it('showing the thread pane makes the Canvas yield and focuses thread', () => {
        splitRatio.value = 0;
        focusedPane.value = 'content';
        handleViewMenuClick('thread-pane');
        expect(item('content-pane').action).toBe('show');
        expect(item('thread-pane').action).toBe('hide');
        expect(focusedPane.value).toBe('thread');
      });
    });

    it('the dashboard item toggles the rail', () => {
      handleViewMenuClick('dashboard');
      expect(dashboardRailShown.value).toBe(true);
      handleViewMenuClick('dashboard');
      expect(dashboardRailShown.value).toBe(false);
    });
  });

  describe('clicks in the phone layout', () => {
    beforeEach(() => {
      viewportIsMobile.value = true;
      setMobileView('thread');
    });

    afterEach(() => {
      setMobileView('thread');
    });

    it('a hidden pane item swipes to its pane', () => {
      handleViewMenuClick('thread-drawer');
      expect(mobileView.value).toBe('threads');
      handleViewMenuClick('content-pane');
      expect(mobileView.value).toBe('content');
    });

    it('the shown pane item hides it, as the split layout does', () => {
      handleViewMenuClick('thread-pane');
      expect(mobileView.value).toBe('content');
      handleViewMenuClick('content-pane');
      expect(mobileView.value).toBe('thread');
    });

    it('the dashboard item opens the panel over the thread pane, then closes it', () => {
      setMobileView('content');
      handleViewMenuClick('dashboard');
      expect(mobileView.value).toBe('thread');
      expect(dashboardPanelOpen.value).toBe(true);
      handleViewMenuClick('dashboard');
      expect(dashboardPanelOpen.value).toBe(false);
    });
  });

  describe('setupViewMenu', () => {
    beforeEach(() => {
      setViewMenuState.mockClear();
      listen.mockClear();
      stopListening.mockClear();
      clickHandler = null;
    });

    it('does nothing off Tauri', async () => {
      isTauri.mockReturnValueOnce(false);
      const stop = await setupViewMenu();
      stop();
      expect(setViewMenuState).not.toHaveBeenCalled();
      expect(listen).not.toHaveBeenCalled();
    });

    it('pushes on change only, and routes a click to its pane', async () => {
      const stop = await setupViewMenu();
      expect(setViewMenuState).toHaveBeenCalledTimes(1);
      expect(setViewMenuState).toHaveBeenLastCalledWith(viewMenuItems());
      expect(listen).toHaveBeenCalledWith(VIEW_MENU_ITEM_CLICKED_EVENT, expect.any(Function));

      threadDrawerWidth.value = FLOORS.drawerPx + 10;
      expect(setViewMenuState).toHaveBeenCalledTimes(1);

      clickHandler!({ payload: 'dashboard' });
      expect(dashboardRailShown.value).toBe(true);
      expect(setViewMenuState).toHaveBeenCalledTimes(2);
      expect(item('dashboard').action).toBe('hide');

      focusedPane.value = 'drawer';
      expect(setViewMenuState).toHaveBeenCalledTimes(3);
      expect(item('thread-drawer').action).toBe('hide');

      stop();
      expect(stopListening).toHaveBeenCalled();
      dashboardRailShown.value = false;
      expect(setViewMenuState).toHaveBeenCalledTimes(3);
    });
  });

  describe('installViewMenu', () => {
    const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

    beforeEach(() => {
      setViewMenuState.mockClear();
      listen.mockClear();
      stopListening.mockClear();
    });

    it('ends a setup that resolves after its stop', async () => {
      const stop = installViewMenu();
      stop();
      expect(stopListening).not.toHaveBeenCalled();
      await settled();
      expect(stopListening).toHaveBeenCalledTimes(1);
      dashboardRailShown.value = !dashboardRailShown.value;
      expect(setViewMenuState).toHaveBeenCalledTimes(1);
    });

    it('stops a setup that already resolved', async () => {
      const stop = installViewMenu();
      await settled();
      expect(listen).toHaveBeenCalledTimes(1);
      expect(stopListening).not.toHaveBeenCalled();
      stop();
      expect(stopListening).toHaveBeenCalledTimes(1);
    });
  });
});
