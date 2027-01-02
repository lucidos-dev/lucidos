import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./threads', () => ({ focusThread: vi.fn(), focusThreadOrBootstrap: vi.fn() }));

import { coldStartFocus, offerWithheldThread, openHomeOnColdStart, windowHadStoredFocus } from './coldStartHome';
import { focusThread, focusThreadOrBootstrap } from './threads';
import { appUpdateCommitted, appUpdateProgress, FOCUSED_THREAD_KEY, focusedThreadId, setFocusedThread, threadMap, threadsLoaded, toasts } from '../store';
import { makeThreadState } from './threads-test-helpers';
import { toastTap } from '../../components/shared/toastTap';
import { _resetWindowStorageForTests, hasOwnWindowItem, readWindowItem } from '../../utils/windowStorage';
import { armRestoreGuard, installRestoreGuard, readGuardedFocus, takeWithheldThread } from '../restoreGuard';

describe('coldStartFocus', () => {
  it('opens Home when this device stored no focus', () => {
    expect(coldStartFocus({ storedFocus: false, focusedNow: null, homeId: 'home' })).toBe('home');
  });

  it('leaves a returning user on their stored thread', () => {
    expect(coldStartFocus({ storedFocus: true, focusedNow: 'last', homeId: 'home' })).toBeNull();
    expect(coldStartFocus({ storedFocus: true, focusedNow: null, homeId: 'home' })).toBeNull();
  });

  it('never overrides a focus the user made while the list loaded', () => {
    expect(coldStartFocus({ storedFocus: false, focusedNow: 'draft', homeId: 'home' })).toBeNull();
  });

  it('does nothing when there is no Home', () => {
    expect(coldStartFocus({ storedFocus: false, focusedNow: null, homeId: null })).toBeNull();
  });
});

describe('windowHadStoredFocus', () => {
  it('is false on a fresh window with no focus stored', () => {
    expect(windowHadStoredFocus({ savedThreadId: null, hasOwnFocusSlot: false, withheld: false })).toBe(false);
  });

  it('is true when a thread id is stored', () => {
    expect(windowHadStoredFocus({ savedThreadId: 't1', hasOwnFocusSlot: true, withheld: false })).toBe(true);
    expect(windowHadStoredFocus({ savedThreadId: 't1', hasOwnFocusSlot: false, withheld: false })).toBe(true);
  });

  it('is true when this window explicitly cleared focus to stay in the composer', () => {
    expect(windowHadStoredFocus({ savedThreadId: null, hasOwnFocusSlot: true, withheld: false })).toBe(true);
  });

  it('is false when focus was withheld by the crash restore guard', () => {
    expect(windowHadStoredFocus({ savedThreadId: null, hasOwnFocusSlot: true, withheld: true })).toBe(false);
  });
});

describe('openHomeOnColdStart', () => {
  let stop: (() => void) | null = null;

  beforeEach(() => {
    vi.mocked(focusThread).mockClear();
    focusedThreadId.value = null;
    threadsLoaded.value = false;
    threadMap.value = new Map([
      ['home', makeThreadState('home', { meta: { title: 'Home', home: true } })],
    ]);
  });

  afterEach(() => {
    stop?.();
    stop = null;
    threadsLoaded.value = false;
    threadMap.value = new Map();
  });

  it('opens Home once, as the thread list first lands, without moving the pane', () => {
    stop = openHomeOnColdStart(false);
    expect(focusThread).not.toHaveBeenCalled();
    threadsLoaded.value = true;
    expect(focusThread).toHaveBeenCalledTimes(1);
    expect(focusThread).toHaveBeenCalledWith('home', { revealPane: false });
    threadsLoaded.value = false;
    threadsLoaded.value = true;
    expect(focusThread).toHaveBeenCalledTimes(1);
  });

  it('does not pull the user back to Home after they left it before the list landed', () => {
    stop = openHomeOnColdStart(false);
    focusedThreadId.value = 'home';
    focusedThreadId.value = null;
    threadsLoaded.value = true;
    expect(focusThread).not.toHaveBeenCalled();
  });

  it('does not pull the user back to Home after they left a deep-linked thread before the list landed', () => {
    stop = openHomeOnColdStart(false);
    focusedThreadId.value = 'deep-linked';
    focusedThreadId.value = null;
    threadsLoaded.value = true;
    expect(focusThread).not.toHaveBeenCalled();
  });

  it('leaves a stored focus alone', () => {
    stop = openHomeOnColdStart(true);
    threadsLoaded.value = true;
    expect(focusThread).not.toHaveBeenCalled();
  });

  it('stays in the composer when reloading after unfocusing to the composer', () => {
    localStorage.clear();
    sessionStorage.clear();
    _resetWindowStorageForTests();
    setFocusedThread('home');
    setFocusedThread(null);

    _resetWindowStorageForTests();
    const savedThreadId = readWindowItem(FOCUSED_THREAD_KEY);
    const withheld = takeWithheldThread();
    stop = openHomeOnColdStart(
      windowHadStoredFocus({
        savedThreadId,
        hasOwnFocusSlot: hasOwnWindowItem(FOCUSED_THREAD_KEY),
        withheld: withheld !== null,
      }),
    );
    threadsLoaded.value = true;
    expect(focusThread).not.toHaveBeenCalled();
  });

  it('still opens Home when the restore guard withheld a crashed thread', () => {
    localStorage.clear();
    sessionStorage.clear();
    _resetWindowStorageForTests();
    setFocusedThread('t1');
    armRestoreGuard('t1');

    _resetWindowStorageForTests();
    expect(readGuardedFocus(FOCUSED_THREAD_KEY)).toBeNull();
    focusedThreadId.value = null;
    const savedThreadId = readWindowItem(FOCUSED_THREAD_KEY);
    const withheld = takeWithheldThread();
    stop = openHomeOnColdStart(
      windowHadStoredFocus({
        savedThreadId,
        hasOwnFocusSlot: hasOwnWindowItem(FOCUSED_THREAD_KEY),
        withheld: withheld !== null,
      }),
    );
    threadsLoaded.value = true;
    expect(focusThread).toHaveBeenCalledTimes(1);
    expect(focusThread).toHaveBeenCalledWith('home', { revealPane: false });
  });

  it('restores the open thread without starting on Home after an update & restart', () => {
    localStorage.clear();
    sessionStorage.clear();
    _resetWindowStorageForTests();
    appUpdateProgress.value = null;
    const stopGuard = installRestoreGuard(() => focusedThreadId.peek(), appUpdateCommitted);
    try {
      setFocusedThread('t1');
      appUpdateProgress.value = { version: '1.2.3', phase: 'installing' };
      appUpdateProgress.value = { version: '1.2.3', phase: 'restarting-services' };
      appUpdateProgress.value = { version: '1.2.3', phase: 'relaunching' };
    } finally {
      stopGuard();
      appUpdateProgress.value = null;
    }

    _resetWindowStorageForTests();
    expect(readGuardedFocus(FOCUSED_THREAD_KEY)).toBe('t1');
    expect(takeWithheldThread()).toBeNull();
  });
});

describe('offerWithheldThread', () => {
  let stop: (() => void) | null = null;

  beforeEach(() => {
    vi.mocked(focusThread).mockClear();
    vi.mocked(focusThreadOrBootstrap).mockClear();
    focusedThreadId.value = null;
    toasts.value = [];
    threadsLoaded.value = false;
    threadMap.value = new Map([
      ['home', makeThreadState('home', { meta: { title: 'Home', home: true } })],
      ['t1', makeThreadState('t1', { meta: { title: 'Widget layout' } })],
      ['t2', makeThreadState('t2', { meta: { title: 'Notification target' } })],
    ]);
  });

  afterEach(() => {
    stop?.();
    stop = null;
    focusedThreadId.value = null;
    toasts.value = [];
    threadsLoaded.value = false;
    threadMap.value = new Map();
  });

  it('offers the withheld thread once, by title, as the list lands', () => {
    stop = offerWithheldThread('t1');
    expect(toasts.value).toHaveLength(0);
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(1);
    expect(toasts.value[0].message).toContain('“Widget layout”');
    threadsLoaded.value = false;
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(1);
  });

  it('opens the thread from an explicit button and dismisses the toast', () => {
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toastTap(toasts.value[0])).toBeNull();
    expect(toasts.value[0].action?.label).toBe('Open thread');
    toasts.value[0].action?.onClick();
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('t1');
    expect(toasts.value).toHaveLength(0);
  });

  it('offers nothing when navigation already landed on another thread before threadsLoaded', () => {
    focusedThreadId.value = 't2';
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(0);
  });

  it('offers nothing when the withheld thread is already focused', () => {
    focusedThreadId.value = 't1';
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(0);
  });

  it('dismisses the toast once focus moves away from Home (e.g. a notification tap)', () => {
    focusedThreadId.value = 'home';
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(1);

    focusedThreadId.value = 't2';
    expect(toasts.value).toHaveLength(0);
  });

  it('dismisses the toast when leaving Home for the new-thread composer', () => {
    focusedThreadId.value = 'home';
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(1);

    focusedThreadId.value = null;
    expect(toasts.value).toHaveLength(0);
  });

  it('keeps the toast while focus stays on Home', () => {
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(1);

    focusedThreadId.value = 'home';
    expect(toasts.value).toHaveLength(1);
  });

  it('offers nothing when the launch withheld nothing', () => {
    stop = offerWithheldThread(null);
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(0);
  });
});
