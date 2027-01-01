import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { signal } from '@preact/signals';
import type { Tap } from '@lucidos/sdk';
import type { Notification } from '../types';

const { isPageActive, isInViewport, isReplyEndInViewport, markReadOptimistic, markReplySeen } = vi.hoisted(() => ({
  isPageActive: vi.fn(() => true),
  isInViewport: vi.fn((_id: string) => false),
  isReplyEndInViewport: vi.fn((_threadId: string, _eventId?: string) => false),
  markReadOptimistic: vi.fn((_id: string) => {}),
  markReplySeen: vi.fn(async (_threadId: string, _sighting: unknown) => {}),
}));

vi.mock('../../utils/pageActive', () => ({ isPageActive }));
vi.mock('./notifications', () => ({ markReadOptimistic }));
vi.mock('../../api/threads', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/threads')>()),
  markReplySeen,
}));
vi.mock('../../utils/viewport', async () => {
  const { signal: sig } = await import('@preact/signals');
  const mobile = sig(false);
  return {
    isInViewport,
    isReplyEndInViewport,
    lastExchangeOf: () => null,
    viewportIsMobile: mobile,
    isMobile: () => mobile.value,
    isTouchDevice: () => false,
    isMobileOrTouch: () => mobile.value,
  };
});

import {
  activeMenuItem,
  focusedThreadId,
  mobileView,
  panelOverlay,
  readerDevices,
  settingsSubview,
  splitRatio,
  threadMap,
  servedUnreadNotifications,
} from '../store';
import { makeThreadState } from './threads-test-helpers';
import {
  MAX_HELD_ARRIVALS,
  RENDER_WATCH_MS,
  SEEN_DWELL_MS,
  _heldArrivalCountForTesting,
  _resetSeenTargetWatchForTesting,
  contentPaneOnScreen,
  emptySeenWaits,
  holdReadSeenWhileLanding,
  installSeenTargetWatch,
  nextDwellDueIn,
  noteArrivalWhileAway,
  noteArrivalWhilePresent,
  pruneSeenWaits,
  resampleSeenTargets,
  sampleSeen,
  threadPaneOnScreen,
  visitedKeys,
  type VisitLocation,
} from './seen-target';
import { viewportIsMobile as mobileSignal } from '../../utils/viewport';

const DESKTOP: VisitLocation = {
  focusedThreadId: null,
  overlay: null,
  activeMenuItem: 'files',
  settingsSubview: 'main',
  mobile: false,
  mobileView: 'thread',
  drawnSplitRatio: 0.4,
};

function at(patch: Partial<VisitLocation>): VisitLocation {
  return { ...DESKTOP, ...patch };
}

function unread(id: string, tap: Tap): Notification {
  return {
    id,
    title: 't',
    message: 'm',
    created_at: '2026-08-30T00:00:00Z',
    read: false,
    tap,
  } as Notification;
}

const threadTap = (threadId: string, eventId?: string): Tap =>
  ({ kind: 'navigate', to: { target: 'thread', id: threadId, event_id: eventId } } as Tap);


describe('which panes are on screen', () => {
  it('shows both panes on a desktop split', () => {
    expect(threadPaneOnScreen(at({}))).toBe(true);
    expect(contentPaneOnScreen(at({}))).toBe(true);
  });

  it('hides the pane a desktop collapse zeroed', () => {
    expect(threadPaneOnScreen(at({ drawnSplitRatio: 0 }))).toBe(false);
    expect(contentPaneOnScreen(at({ drawnSplitRatio: 0 }))).toBe(true);
    expect(threadPaneOnScreen(at({ drawnSplitRatio: 1 }))).toBe(true);
    expect(contentPaneOnScreen(at({ drawnSplitRatio: 1 }))).toBe(false);
  });

  it('shows one pane at a time on mobile', () => {
    const onThread = at({ mobile: true, mobileView: 'thread' });
    expect(threadPaneOnScreen(onThread)).toBe(true);
    expect(contentPaneOnScreen(onThread)).toBe(false);
    const onContent = at({ mobile: true, mobileView: 'content' });
    expect(threadPaneOnScreen(onContent)).toBe(false);
    expect(contentPaneOnScreen(onContent)).toBe(true);
  });

  it('shows neither pane while the mobile drawer is up', () => {
    const onDrawer = at({ mobile: true, mobileView: 'threads' });
    expect(threadPaneOnScreen(onDrawer)).toBe(false);
    expect(contentPaneOnScreen(onDrawer)).toBe(false);
  });
});

describe('visitedKeys', () => {
  it('names the focused thread and the panel beside it', () => {
    expect(visitedKeys(at({ focusedThreadId: 't-1', activeMenuItem: 'changes' })))
      .toEqual(['thread:t-1', 'panel:changes']);
  });

  it('drops the thread the mobile reader has swiped away from', () => {
    expect(visitedKeys(at({ focusedThreadId: 't-1', mobile: true, mobileView: 'content' })))
      .toEqual(['panel:files']);
  });

  it('resolves settings down to its sub-section', () => {
    expect(visitedKeys(at({ activeMenuItem: 'settings', settingsSubview: 'backup' })))
      .toEqual(['settings:backup']);
  });

  it('names the open app by its id, unlike the content view key', () => {
    const overlay = { type: 'app-ui', app: { id: 'habit-tracker', name: 'H', description: '' } };
    expect(visitedKeys(at({ overlay: overlay as never }))).toEqual(['app:habit-tracker']);
  });

  it('names the previewed file and the edited trigger', () => {
    expect(visitedKeys(at({ overlay: { type: 'file-preview', path: 'artifacts/x.md' } })))
      .toEqual(['file:artifacts/x.md']);
    const form = { type: 'form', form: { type: 'trigger', triggerId: 'tr-1' } };
    expect(visitedKeys(at({ overlay: form as never }))).toEqual(['trigger:tr-1']);
  });

  it('names nothing for an overlay no tap can point at', () => {
    expect(visitedKeys(at({ overlay: { type: 'url-preview', url: 'https://example.com' } })))
      .toEqual([]);
  });
});

describe('the dwell', () => {
  it('reports nothing on the first sample, however long the list', () => {
    const waits = emptySeenWaits();
    expect(sampleSeen(waits, 1000, ['a', 'b'])).toEqual([]);
  });

  it('reports a target that held the whole dwell', () => {
    const waits = emptySeenWaits();
    sampleSeen(waits, 1000, ['a']);
    expect(sampleSeen(waits, 1000 + SEEN_DWELL_MS, ['a'])).toEqual(['a']);
  });

  it('reports nothing for a target that left early', () => {
    const waits = emptySeenWaits();
    sampleSeen(waits, 1000, ['a']);
    expect(sampleSeen(waits, 1500, [])).toEqual([]);
    sampleSeen(waits, 1600, ['a']);
    expect(sampleSeen(waits, 1600 + SEEN_DWELL_MS - 1, ['a'])).toEqual([]);
    expect(sampleSeen(waits, 1600 + SEEN_DWELL_MS, ['a'])).toEqual(['a']);
  });

  it('reports a target once, even if it keeps holding', () => {
    const waits = emptySeenWaits();
    sampleSeen(waits, 0, ['a']);
    expect(sampleSeen(waits, SEEN_DWELL_MS, ['a'])).toEqual(['a']);
    expect(sampleSeen(waits, SEEN_DWELL_MS * 5, ['a'])).toEqual([]);
  });

  it('forgets a notification the page no longer holds as unread', () => {
    const waits = emptySeenWaits();
    sampleSeen(waits, 0, ['a']);
    sampleSeen(waits, SEEN_DWELL_MS, ['a']);
    pruneSeenWaits(waits, new Set());
    expect(waits.done.size).toBe(0);
    expect(waits.since.size).toBe(0);
  });

  it('says when the next dwell is due', () => {
    const waits = emptySeenWaits();
    expect(nextDwellDueIn(waits, 0)).toBeNull();
    sampleSeen(waits, 1000, ['a']);
    expect(nextDwellDueIn(waits, 1400)).toBe(SEEN_DWELL_MS - 400);
    expect(nextDwellDueIn(waits, 9999)).toBe(0);
  });

  it('reports nothing for a glimpse of half a second', () => {
    const waits = emptySeenWaits();
    sampleSeen(waits, 0, ['a']);
    expect(sampleSeen(waits, 500, ['a'])).toEqual([]);
  });
});


interface ObserverFakes {
  intersection: Array<() => void>;
  mutation: Array<() => void>;
  disconnected: number;
}

function installObserverFakes(): ObserverFakes {
  const fakes: ObserverFakes = { intersection: [], mutation: [], disconnected: 0 };
  const make = (into: Array<() => void>) => class {
    constructor(cb: () => void) { into.push(cb); }
    observe() {  }
    disconnect() { fakes.disconnected++; }
  };
  const g = globalThis as Record<string, unknown>;
  g.IntersectionObserver = make(fakes.intersection);
  g.MutationObserver = make(fakes.mutation);
  g.CSS = { escape: (s: string) => s };
  (globalThis.document as unknown as { body: unknown }).body = {};
  return fakes;
}

function stubQuerySelectorAll(rows: () => unknown[]): void {
  (globalThis.document as unknown as { querySelectorAll: unknown }).querySelectorAll =
    () => rows();
}

function removeObserverFakes(): void {
  const g = globalThis as Record<string, unknown>;
  delete g.IntersectionObserver;
  delete g.MutationObserver;
  delete g.CSS;
  (globalThis.document as unknown as { body: unknown }).body = undefined;
  (globalThis.document as unknown as { querySelectorAll: unknown }).querySelectorAll = () => [];
}

describe('the watch', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(0);
    isPageActive.mockReset().mockReturnValue(true);
    isInViewport.mockReset().mockReturnValue(false);
    markReadOptimistic.mockReset();
    (mobileSignal as ReturnType<typeof signal<boolean>>).value = false;
    focusedThreadId.value = null;
    panelOverlay.value = null;
    activeMenuItem.value = 'files';
    settingsSubview.value = 'main';
    splitRatio.value = 0.4;
    mobileView.value = 'thread';
    servedUnreadNotifications.value = { status: 'not-loaded' };
    readerDevices.value = { status: 'not-loaded' };
    _resetSeenTargetWatchForTesting();
    installSeenTargetWatch();
  });

  afterEach(() => {
    servedUnreadNotifications.value = { status: 'not-loaded' };
    readerDevices.value = { status: 'not-loaded' };
    _resetSeenTargetWatchForTesting();
    removeObserverFakes();
    vi.useRealTimers();
  });

  function dwell(): void {
    resampleSeenTargets();
    vi.setSystemTime(SEEN_DWELL_MS);
    resampleSeenTargets();
  }

  it('reads a notification whose event card is in the band', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('leaves a notification whose card is scrolled away', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(false);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  it('leaves a notification whose card is in another thread', () => {
    focusedThreadId.value = 't-2';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  it('leaves a notification whose card sits in a collapsed pane', () => {
    focusedThreadId.value = 't-1';
    splitRatio.value = 0;
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  it('reads a card-less notification once its place is on screen', () => {
    activeMenuItem.value = 'settings';
    settingsSubview.value = 'backup';
    const tap = { kind: 'navigate', to: { target: 'settings', settings_view: 'backup' } } as Tap;
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', tap)] };
    dwell();
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('does not consume a trigger summary just by opening the thread that sent it', () => {
    focusedThreadId.value = 'trigger-run';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = {
      status: 'loaded',
      data: [{ ...unread('summary', { kind: 'modal' }), thread_id: 'trigger-run' }],
    };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  describe('a notification that lands where the reader already is', () => {
    it('stays unread for the visit under way when it arrived', () => {
      focusedThreadId.value = 't-1';
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      vi.setSystemTime(SEEN_DWELL_MS * 5);
      resampleSeenTargets();
      expect(markReadOptimistic).not.toHaveBeenCalled();
    });

    it('is read by a later visit, once the reader leaves and comes back', () => {
      focusedThreadId.value = 't-1';
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      resampleSeenTargets();
      focusedThreadId.value = 't-2';
      resampleSeenTargets();
      focusedThreadId.value = 't-1';
      vi.setSystemTime(100);
      resampleSeenTargets();
      vi.setSystemTime(100 + SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('is read by a later visit after the page stops being active', () => {
      focusedThreadId.value = 't-1';
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      resampleSeenTargets();
      isPageActive.mockReturnValue(false);
      resampleSeenTargets();
      isPageActive.mockReturnValue(true);
      vi.setSystemTime(100);
      resampleSeenTargets();
      vi.setSystemTime(100 + SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('is not held when it arrives while the page is inactive', () => {
      focusedThreadId.value = 't-1';
      isPageActive.mockReturnValue(false);
      noteArrivalWhilePresent('n-1');
      isPageActive.mockReturnValue(true);
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('lets go once its presence check shows the page was away', () => {
      focusedThreadId.value = 't-1';
      noteArrivalWhilePresent('n-1');
      noteArrivalWhileAway('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('is held before the unread set lands', () => {
      focusedThreadId.value = 't-1';
      servedUnreadNotifications.value = { status: 'loaded', data: [] };
      noteArrivalWhilePresent('n-1');
      resampleSeenTargets();
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).not.toHaveBeenCalled();
    });

    it('is read by a visit that starts before the unread set lands', () => {
      focusedThreadId.value = 't-2';
      servedUnreadNotifications.value = { status: 'loaded', data: [] };
      noteArrivalWhilePresent('n-1');
      focusedThreadId.value = 't-1';
      resampleSeenTargets();
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('is read after a round trip away that ends before the unread set lands', () => {
      focusedThreadId.value = 't-1';
      servedUnreadNotifications.value = { status: 'loaded', data: [] };
      noteArrivalWhilePresent('n-1');
      focusedThreadId.value = 't-2';
      resampleSeenTargets();
      focusedThreadId.value = 't-1';
      resampleSeenTargets();
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('is forgotten once read, while the reader stays put', () => {
      focusedThreadId.value = 't-1';
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      resampleSeenTargets();
      expect(_heldArrivalCountForTesting()).toBe(1);
      servedUnreadNotifications.value = { status: 'loaded', data: [] };
      expect(_heldArrivalCountForTesting()).toBe(0);
    });

    it('keeps at most MAX_HELD_ARRIVALS, the newest, however long the reader stays', () => {
      focusedThreadId.value = 't-1';
      for (let i = 0; i <= MAX_HELD_ARRIVALS; i++) noteArrivalWhilePresent(`n-${i}`);
      expect(_heldArrivalCountForTesting()).toBe(MAX_HELD_ARRIVALS);
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-0', threadTap('t-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-0');
    });

    it('is read by the first visit when it arrived somewhere else', () => {
      focusedThreadId.value = 't-2';
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1'))] };
      resampleSeenTargets();
      focusedThreadId.value = 't-1';
      vi.setSystemTime(100);
      resampleSeenTargets();
      vi.setSystemTime(100 + SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });

    it('leaves an event target to its card, which Row 1 reads on arrival', () => {
      focusedThreadId.value = 't-1';
      isInViewport.mockReturnValue(true);
      noteArrivalWhilePresent('n-1');
      servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
      dwell();
      expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
    });
  });

  it('never reads a modal notification, whatever is on screen', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    const row = unread('n-1', { kind: 'modal' });
    (row as { thread_id?: string }).thread_id = 't-1';
    servedUnreadNotifications.value = { status: 'loaded', data: [row] };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  describe('a read request', () => {
    function asked(status: 'idle' | 'running' = 'idle'): void {
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status, readRequested: true, summaryVersion: 9, readRequestGeneration: 3 },
        })],
      ]);
    }

    beforeEach(() => {
      isReplyEndInViewport.mockReset().mockReturnValue(false);
      markReplySeen.mockReset().mockResolvedValue(undefined);
    });

    afterEach(() => {
      threadMap.value = new Map();
    });

    it('is reported once the end of the reply has held for the dwell', () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      asked();
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS - 100);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();
      vi.setSystemTime(SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
      expect(markReplySeen).toHaveBeenCalledWith('t-1', { summaryVersion: 9, readRequestGeneration: 3 });
    });

    it('reports again after a failed report while the reader holds still', async () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      markReplySeen.mockRejectedValueOnce(new Error('offline'));
      asked();
      await vi.advanceTimersByTimeAsync(50);
      resampleSeenTargets();
      vi.setSystemTime(Date.now() + SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(2 * SEEN_DWELL_MS + 100);
      expect(markReplySeen).toHaveBeenCalledTimes(2);
    });

    it('starts the dwell again when the end scrolls away', () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      asked();
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS / 2);
      isReplyEndInViewport.mockReturnValue(false);
      resampleSeenTargets();
      isReplyEndInViewport.mockReturnValue(true);
      vi.setSystemTime(SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();
    });

    it('waits for the turn to end', () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      asked('running');
      dwell();
      expect(markReplySeen).not.toHaveBeenCalled();
    });

    it('is reported while the thread still waits on an event', () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', { meta: { section: 'inbox', status: 'idle', readRequested: true, liveEventWaitCount: 1 } })],
      ]);
      dwell();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });

    it('ignores the reply of a thread the reader does not have open', () => {
      focusedThreadId.value = 't-2';
      isReplyEndInViewport.mockReturnValue(true);
      asked();
      dwell();
      expect(markReplySeen).not.toHaveBeenCalled();
    });

    it('watches the unread ThreadReadRequested exchange rather than a trailing No-read-needed turn', () => {
      focusedThreadId.value = 't-1';
      const events = new Map<number, unknown>([
        [1, { type: 'MessageReceived', text: 'q', mode: 'human', _eventId: 'start-1', created: '2026-08-06T10:00:00Z' }],
        [2, { type: 'ThreadReadRequested', _eventId: 'asked-1', created: '2026-08-06T10:00:01Z' }],
        [3, { type: 'ResponseGenerated', text: 'answer', _eventId: 'reply-1', created: '2026-08-06T10:00:02Z' }],
        [4, { type: 'ChildThreadCompleted', child_thread_id: 'c-1', child_thread_title: 'Fix', status: 'success', summary: 'x', _eventId: 'start-2', created: '2026-08-06T12:00:00Z' }],
        [5, { type: 'ThreadReadNotRequested', _eventId: 'no-read-2', created: '2026-08-06T12:00:01Z' }],
        [6, { type: 'ResponseGenerated', text: 'routine', _eventId: 'reply-2', created: '2026-08-06T12:00:02Z' }],
      ]);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true },
          events: events as never,
          eventsLoaded: true,
        })],
      ]);
      isReplyEndInViewport.mockImplementation((_tid, eventId) => eventId !== 'start-1');
      dwell();
      expect(markReplySeen).not.toHaveBeenCalled();

      isReplyEndInViewport.mockImplementation((_tid, eventId) => eventId === 'start-1');
      vi.setSystemTime(SEEN_DWELL_MS * 2);
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS * 3);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });

    it('watches the last unread ThreadReadRequested exchange when multiple unread turns precede a trailing update', () => {
      focusedThreadId.value = 't-1';
      const events = new Map<number, unknown>([
        [1, { type: 'ChildThreadCompleted', child_thread_id: 'c-1', child_thread_title: 'A', status: 'success', summary: 'a', _eventId: 'start-1', created: '2026-08-06T10:00:00Z' }],
        [2, { type: 'ThreadReadRequested', _eventId: 'asked-1', created: '2026-08-06T10:00:01Z' }],
        [3, { type: 'ResponseGenerated', text: 'first', _eventId: 'reply-1', created: '2026-08-06T10:00:02Z' }],
        [4, { type: 'ChildThreadCompleted', child_thread_id: 'c-2', child_thread_title: 'B', status: 'success', summary: 'b', _eventId: 'start-2', created: '2026-08-06T11:00:00Z' }],
        [5, { type: 'ThreadReadRequested', _eventId: 'asked-2', created: '2026-08-06T11:00:01Z' }],
        [6, { type: 'ResponseGenerated', text: 'second', _eventId: 'reply-2', created: '2026-08-06T11:00:02Z' }],
        [7, { type: 'ChildThreadCompleted', child_thread_id: 'c-3', child_thread_title: 'C', status: 'success', summary: 'c', _eventId: 'start-3', created: '2026-08-06T12:00:00Z' }],
        [8, { type: 'ThreadReadNotRequested', _eventId: 'no-read-3', created: '2026-08-06T12:00:01Z' }],
        [9, { type: 'ResponseGenerated', text: 'routine', _eventId: 'reply-3', created: '2026-08-06T12:00:02Z' }],
      ]);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true },
          events: events as never,
          eventsLoaded: true,
        })],
      ]);
      isReplyEndInViewport.mockImplementation((_tid, eventId) => eventId === 'start-2');
      dwell();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });

    it('does not mark seen while the unread ThreadReadRequested is still on an unloaded older page', () => {
      focusedThreadId.value = 't-1';
      const events = new Map<number, unknown>([
        [10, { type: 'ChildThreadCompleted', child_thread_id: 'c-2', child_thread_title: 'Fix', status: 'success', summary: 'x', _eventId: 'start-2', created: '2026-08-06T12:00:00Z' }],
        [11, { type: 'ThreadReadNotRequested', _eventId: 'no-read-2', created: '2026-08-06T12:00:01Z' }],
        [12, { type: 'ResponseGenerated', text: 'routine', _eventId: 'reply-2', created: '2026-08-06T12:00:02Z' }],
      ]);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true },
          events: events as never,
          eventsLoaded: true,
          hasOlderEvents: true,
        })],
      ]);
      isReplyEndInViewport.mockReturnValue(true);
      dwell();
      expect(markReplySeen).not.toHaveBeenCalled();
    });

    it('resets dwell when a newer unread ThreadReadRequested turn replaces the watched anchor', () => {
      focusedThreadId.value = 't-1';
      const events = new Map<number, unknown>([
        [1, { type: 'ChildThreadCompleted', child_thread_id: 'c-1', child_thread_title: 'A', status: 'success', summary: 'a', _eventId: 'start-1', created: '2026-08-06T10:00:00Z' }],
        [2, { type: 'ThreadReadRequested', _eventId: 'asked-1', created: '2026-08-06T10:00:01Z' }],
        [3, { type: 'ResponseGenerated', text: 'first', _eventId: 'reply-1', created: '2026-08-06T10:00:02Z' }],
      ]);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true, summaryVersion: 1 },
          events: events as never,
          eventsLoaded: true,
        })],
      ]);
      isReplyEndInViewport.mockReturnValue(true);
      vi.setSystemTime(0);
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS - 100);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();

      const updatedEvents = new Map(events);
      updatedEvents.set(4, { type: 'ChildThreadCompleted', child_thread_id: 'c-2', child_thread_title: 'B', status: 'success', summary: 'b', _eventId: 'start-2', created: '2026-08-06T11:00:00Z' });
      updatedEvents.set(5, { type: 'ThreadReadRequested', _eventId: 'asked-2', created: '2026-08-06T11:00:01Z' });
      updatedEvents.set(6, { type: 'ResponseGenerated', text: 'second', _eventId: 'reply-2', created: '2026-08-06T11:00:02Z' });
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true, summaryVersion: 2 },
          events: updatedEvents as never,
          eventsLoaded: true,
        })],
      ]);
      vi.setSystemTime(SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();

      vi.setSystemTime(SEEN_DWELL_MS + SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });

    it('rearms watched targets when readerDevices finishes loading', () => {
      focusedThreadId.value = 't-1';
      readerDevices.value = { status: 'loading' };
      const events = new Map<number, unknown>([
        [1, { type: 'MessageReceived', text: 'q', mode: 'human', _eventId: 'start-1', created: '2026-08-06T10:00:00Z' }],
        [2, { type: 'ThreadReadRequested', _eventId: 'asked-1', created: '2026-08-06T10:00:01Z' }],
        [3, { type: 'ResponseGenerated', text: 'first', _eventId: 'reply-1', created: '2026-08-06T10:00:02Z' }],
        [4, { type: 'ThreadReplySeen', personal: true, actor: { kind: 'device', device_id: 'dev-a' }, _eventId: 'seen-1', created: '2026-08-06T10:05:00Z' }],
        [5, { type: 'ChildThreadCompleted', child_thread_id: 'c-2', child_thread_title: 'B', status: 'success', summary: 'b', _eventId: 'start-2', created: '2026-08-06T11:00:00Z' }],
        [6, { type: 'ThreadReadRequested', _eventId: 'asked-2', created: '2026-08-06T11:00:01Z' }],
      ]);
      threadMap.value = new Map([
        ['t-1', makeThreadState('t-1', {
          meta: { section: 'inbox', status: 'idle', readRequested: true, replySeenDevices: ['dev-a'] },
          events: events as never,
          eventsLoaded: true,
        })],
      ]);
      isReplyEndInViewport.mockReturnValue(true);
      vi.setSystemTime(0);
      resampleSeenTargets();

      readerDevices.value = { status: 'loaded', data: { devices: ['dev-a'] } };
      vi.setSystemTime(SEEN_DWELL_MS);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();
    });

    it('holds off marking a reply seen while a landing navigation is loading history', () => {
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      asked();

      const release = holdReadSeenWhileLanding('t-1');
      vi.setSystemTime(0);
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS * 2);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();

      release();
      resampleSeenTargets();
      vi.setSystemTime(SEEN_DWELL_MS * 3);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });

    it('drops an in-flight reply dwell on hold even when notifications have not loaded and no other targets are watched', () => {
      servedUnreadNotifications.value = { status: 'not-loaded' };
      focusedThreadId.value = 't-1';
      isReplyEndInViewport.mockReturnValue(true);
      asked();

      vi.setSystemTime(0);
      resampleSeenTargets();

      const release = holdReadSeenWhileLanding('t-1');
      vi.setSystemTime(SEEN_DWELL_MS * 2);
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();

      release();
      resampleSeenTargets();
      expect(markReplySeen).not.toHaveBeenCalled();

      vi.setSystemTime(SEEN_DWELL_MS * 3);
      resampleSeenTargets();
      expect(markReplySeen).toHaveBeenCalledTimes(1);
    });
  });

  it('reads nothing while the page is hidden', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    isPageActive.mockReturnValue(false);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    expect(markReadOptimistic).not.toHaveBeenCalled();
  });

  it('starts the dwell again after a background, never resuming it', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();
    isPageActive.mockReturnValue(false);
    vi.setSystemTime(500);
    resampleSeenTargets();
    isPageActive.mockReturnValue(true);
    vi.setSystemTime(SEEN_DWELL_MS + 1);
    resampleSeenTargets();
    expect(markReadOptimistic).not.toHaveBeenCalled();
    vi.setSystemTime(SEEN_DWELL_MS * 2 + 2);
    resampleSeenTargets();
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('honours a place already on screen when the unread set lands late', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    resampleSeenTargets();
    vi.setSystemTime(5000);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();
    vi.setSystemTime(5000 + SEEN_DWELL_MS);
    resampleSeenTargets();
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('reads each notification once, however many samples land', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    dwell();
    for (let i = 2; i < 8; i++) {
      vi.setSystemTime(SEEN_DWELL_MS * i);
      resampleSeenTargets();
    }
    expect(markReadOptimistic).toHaveBeenCalledTimes(1);
  });

  it('keeps a dwell in flight while the unread set is not yet known', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    const data = [unread('n-1', threadTap('t-1', 'e-1'))];
    servedUnreadNotifications.value = { status: 'loaded', data };
    resampleSeenTargets();
    servedUnreadNotifications.value = { status: 'not-loaded' };
    vi.setSystemTime(500);
    servedUnreadNotifications.value = { status: 'loaded', data };
    vi.setSystemTime(SEEN_DWELL_MS);
    resampleSeenTargets();
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('keeps one card observer while the watched card holds still', () => {
    const observers = installObserverFakes();
    const card = {};
    stubQuerySelectorAll(() => [card]);

    focusedThreadId.value = 't-1';
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();
    resampleSeenTargets();
    resampleSeenTargets();

    expect(observers.intersection).toHaveLength(1);
  });

  const A_FRAME = 50;

  it('samples on its own when the location moves, and again when the dwell is up', () => {
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    focusedThreadId.value = 't-1';
    vi.advanceTimersByTime(A_FRAME);
    expect(markReadOptimistic).not.toHaveBeenCalled();
    vi.advanceTimersByTime(SEEN_DWELL_MS);
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('wakes when the card finally renders, with nothing else firing', () => {
    const observers = installObserverFakes();
    let cards: unknown[] = [];
    stubQuerySelectorAll(() => cards);

    focusedThreadId.value = 't-1';
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();

    expect(observers.intersection).toHaveLength(0);
    expect(observers.mutation).toHaveLength(1);

    cards = [{}];
    isInViewport.mockReturnValue(true);
    observers.mutation[0]();
    vi.advanceTimersByTime(A_FRAME);
    vi.advanceTimersByTime(SEEN_DWELL_MS);
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('gives the render watch up after its deadline, so it cannot outlive the gap', () => {
    const observers = installObserverFakes();
    stubQuerySelectorAll(() => []);

    focusedThreadId.value = 't-1';
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();
    expect(observers.mutation).toHaveLength(1);
    expect(observers.disconnected).toBe(0);

    vi.advanceTimersByTime(RENDER_WATCH_MS + 1);
    expect(observers.disconnected).toBe(1);
  });

  it('a blur drops the dwell in flight, and the paired focus starts a new one', () => {
    focusedThreadId.value = 't-1';
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    resampleSeenTargets();

    window.dispatchEvent(new Event('blur'));
    vi.advanceTimersByTime(SEEN_DWELL_MS * 2);
    expect(markReadOptimistic).not.toHaveBeenCalled();

    window.dispatchEvent(new Event('focus'));
    vi.advanceTimersByTime(A_FRAME);
    vi.advanceTimersByTime(SEEN_DWELL_MS);
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('samples on its own when the reader scrolls', () => {
    focusedThreadId.value = 't-1';
    servedUnreadNotifications.value = { status: 'loaded', data: [unread('n-1', threadTap('t-1', 'e-1'))] };
    vi.advanceTimersByTime(SEEN_DWELL_MS * 2);
    expect(markReadOptimistic).not.toHaveBeenCalled();
    isInViewport.mockReturnValue(true);
    document.dispatchEvent({ type: 'scroll' } as Event);
    vi.advanceTimersByTime(A_FRAME);
    vi.advanceTimersByTime(SEEN_DWELL_MS);
    expect(markReadOptimistic).toHaveBeenCalledWith('n-1');
  });

  it('reads nothing while stepping through threads faster than the dwell', () => {
    isInViewport.mockReturnValue(true);
    servedUnreadNotifications.value = {
      status: 'loaded',
      data: [
        unread('n-1', threadTap('t-1', 'e-1')),
        unread('n-2', threadTap('t-2', 'e-2')),
        unread('n-3', threadTap('t-3', 'e-3')),
      ],
    };
    for (const [i, id] of ['t-1', 't-2', 't-3'].entries()) {
      focusedThreadId.value = id;
      vi.setSystemTime(i * 200);
      resampleSeenTargets();
    }
    expect(markReadOptimistic).not.toHaveBeenCalled();
    vi.setSystemTime(400 + SEEN_DWELL_MS);
    resampleSeenTargets();
    expect(markReadOptimistic).toHaveBeenCalledTimes(1);
    expect(markReadOptimistic).toHaveBeenCalledWith('n-3');
  });
});
