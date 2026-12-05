import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./threads', () => ({ focusThread: vi.fn(), focusThreadOrBootstrap: vi.fn() }));

import { coldStartFocus, offerWithheldThread, openHomeOnColdStart, windowHadStoredFocus } from './coldStartHome';
import { focusThread, focusThreadOrBootstrap } from './threads';
import { FOCUSED_THREAD_KEY, focusedThreadId, setFocusedThread, threadMap, threadsLoaded, toasts } from '../store';
import { makeThreadState } from './threads-test-helpers';
import { toastTap } from '../../components/shared/toastTap';
import { _resetWindowStorageForTests, hasOwnWindowItem, readWindowItem } from '../../utils/windowStorage';
import { armRestoreGuard, readGuardedFocus, takeWithheldThread } from '../restoreGuard';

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
});

describe('offerWithheldThread', () => {
  let stop: (() => void) | null = null;

  beforeEach(() => {
    vi.mocked(focusThread).mockClear();
    vi.mocked(focusThreadOrBootstrap).mockClear();
    toasts.value = [];
    threadsLoaded.value = false;
    threadMap.value = new Map([
      ['t1', makeThreadState('t1', { meta: { title: 'Widget layout' } })],
    ]);
  });

  afterEach(() => {
    stop?.();
    stop = null;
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

  it('opens the thread from an explicit button, not a tap on the card', () => {
    stop = offerWithheldThread('t1');
    threadsLoaded.value = true;
    expect(toastTap(toasts.value[0])).toBeNull();
    expect(toasts.value[0].action?.label).toBe('Open thread');
    toasts.value[0].action?.onClick();
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('t1');
  });

  it('offers nothing when the launch withheld nothing', () => {
    stop = offerWithheldThread(null);
    threadsLoaded.value = true;
    expect(toasts.value).toHaveLength(0);
  });
});
