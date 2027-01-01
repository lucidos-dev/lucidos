import { signal } from '@preact/signals';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  RESTORE_GUARD_KEY,
  RESTORE_GUARD_SURVIVAL_MS,
  armRestoreGuard,
  disarmAllRestoreGuards,
  disarmRestoreGuard,
  installRestoreGuard,
  readGuardedFocus,
  restoredFocus,
  takeWithheldThread,
} from './restoreGuard';
import {
  _resetWindowStorageForTests, readWindowItem, windowId, writeWindowItem,
} from '../utils/windowStorage';
import { TAB_WINDOW_ID_KEY } from '../utils/windowIdKey';

const FOCUS_KEY = 'test-focused-thread';

function markerThread(): string | null {
  return readWindowItem(RESTORE_GUARD_KEY)?.split(' ')[0] ?? null;
}

function becomeAnotherWindow(): void {
  sessionStorage.clear();
  _resetWindowStorageForTests();
}

function setVisibility(state: DocumentVisibilityState): void {
  Object.defineProperty(document, 'visibilityState', { value: state, configurable: true });
  document.dispatchEvent(new Event('visibilitychange'));
}

describe('restoredFocus', () => {
  it('withholds a stored focus the marker names', () => {
    expect(restoredFocus('t1', 't1')).toEqual({ focus: null, withheld: 't1' });
  });

  it('restores the focus when the marker names another thread or is absent', () => {
    expect(restoredFocus('t1', 't2')).toEqual({ focus: 't1', withheld: null });
    expect(restoredFocus('t1', null)).toEqual({ focus: 't1', withheld: null });
  });

  it('has nothing to withhold without a stored focus', () => {
    expect(restoredFocus(null, 't1')).toEqual({ focus: null, withheld: null });
  });
});

describe('readGuardedFocus', () => {
  beforeEach(() => {
    localStorage.clear();
    takeWithheldThread();
  });

  it('drops a withheld focus from storage and offers it once', () => {
    localStorage.setItem(FOCUS_KEY, 't1');
    localStorage.setItem(RESTORE_GUARD_KEY, 't1');
    expect(readGuardedFocus(FOCUS_KEY)).toBeNull();
    expect(readWindowItem(FOCUS_KEY)).toBeNull();
    expect(markerThread()).toBeNull();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBeNull();
    expect(takeWithheldThread()).toEqual({ threadId: 't1', armedBy: '' });
    expect(takeWithheldThread()).toBeNull();
  });

  it('clears the shared seed marker when the same window reloads after a crash', () => {
    writeWindowItem(FOCUS_KEY, 't1');
    armRestoreGuard('t1');
    const own = windowId();
    expect(readGuardedFocus(FOCUS_KEY)).toBeNull();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBeNull();
    expect(takeWithheldThread()).toEqual({ threadId: 't1', armedBy: own });
  });

  it("preserves another window's newer seed marker when the original window reloads", () => {
    writeWindowItem(FOCUS_KEY, 't1');
    armRestoreGuard('t1');
    const own = windowId();
    localStorage.setItem(RESTORE_GUARD_KEY, 't2 other-window');
    expect(readGuardedFocus(FOCUS_KEY)).toBeNull();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBe('t2 other-window');
    expect(markerThread()).toBeNull();
    expect(takeWithheldThread()).toEqual({ threadId: 't1', armedBy: own });
  });

  it('names the window that armed the marker, so a live one can release it', () => {
    writeWindowItem(FOCUS_KEY, 't1');
    armRestoreGuard('t1');
    const armedBy = windowId();
    becomeAnotherWindow();
    expect(readGuardedFocus(FOCUS_KEY)).toBeNull();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBe(`t1 ${armedBy}`);
    expect(takeWithheldThread()).toEqual({ threadId: 't1', armedBy });
  });

  it('restores an unguarded focus and withholds nothing', () => {
    localStorage.setItem(FOCUS_KEY, 't1');
    expect(readGuardedFocus(FOCUS_KEY)).toBe('t1');
    expect(readWindowItem(FOCUS_KEY)).toBe('t1');
    expect(takeWithheldThread()).toBeNull();
  });
});

describe('arming', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('names the focused thread until the page survives the window', () => {
    armRestoreGuard('t1');
    expect(markerThread()).toBe('t1');
    vi.advanceTimersByTime(RESTORE_GUARD_SURVIVAL_MS - 1);
    expect(markerThread()).toBe('t1');
    vi.advanceTimersByTime(1);
    expect(markerThread()).toBeNull();
  });

  it('restarts the window on a new focus', () => {
    armRestoreGuard('t1');
    vi.advanceTimersByTime(RESTORE_GUARD_SURVIVAL_MS - 1);
    armRestoreGuard('t2');
    vi.advanceTimersByTime(1);
    expect(markerThread()).toBe('t2');
  });

  it("never disarms another window's marker", () => {
    armRestoreGuard('t1');
    becomeAnotherWindow();
    disarmRestoreGuard();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)?.split(' ')[0]).toBe('t1');
  });

  it('clears markers across every window when disarming for a process-wide restart', () => {
    writeWindowItem(FOCUS_KEY, 't1');
    armRestoreGuard('t1');
    const firstWindow = windowId();

    becomeAnotherWindow();
    writeWindowItem(FOCUS_KEY, 't2');
    armRestoreGuard('t2');

    disarmAllRestoreGuards();
    expect(markerThread()).toBeNull();
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBeNull();
    expect(readGuardedFocus(FOCUS_KEY)).toBe('t2');

    sessionStorage.setItem(TAB_WINDOW_ID_KEY, firstWindow);
    _resetWindowStorageForTests();
    expect(markerThread()).toBeNull();
    expect(readGuardedFocus(FOCUS_KEY)).toBe('t1');
    expect(takeWithheldThread()).toBeNull();
  });

  it('clears markers stored under other workspace and peer scopes', () => {
    localStorage.setItem('ws:other:lucidos-restore-guard', JSON.stringify({ threadId: 't-other', armedAt: Date.now() }));
    localStorage.setItem('ws:other:lucidos-restore-guard@window:win-2', JSON.stringify({ threadId: 't-other', armedAt: Date.now() }));
    localStorage.setItem('peer:cloud:ws:remote:lucidos-restore-guard@window:win-3', JSON.stringify({ threadId: 't-remote', armedAt: Date.now() }));
    localStorage.setItem('ws:other:lucidos-focused-thread@window:win-2', 't-other');

    disarmAllRestoreGuards();

    expect(localStorage.getItem('ws:other:lucidos-restore-guard')).toBeNull();
    expect(localStorage.getItem('ws:other:lucidos-restore-guard@window:win-2')).toBeNull();
    expect(localStorage.getItem('peer:cloud:ws:remote:lucidos-restore-guard@window:win-3')).toBeNull();
    expect(localStorage.getItem('ws:other:lucidos-focused-thread@window:win-2')).toBe('t-other');
  });

  it('clears the marker when the focus goes', () => {
    armRestoreGuard('t1');
    armRestoreGuard(null);
    expect(markerThread()).toBeNull();
  });
});

describe('installRestoreGuard', () => {
  let stop: (() => void) | null = null;
  let focus: string | null = 't1';

  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    focus = 't1';
    setVisibility('visible');
    stop = installRestoreGuard(() => focus);
  });
  afterEach(() => {
    stop?.();
    stop = null;
    vi.useRealTimers();
  });

  it('arms for the focus it boots with', () => {
    expect(markerThread()).toBe('t1');
  });

  it('clears the marker on pagehide, so a reload restores the thread', () => {
    window.dispatchEvent(new Event('pagehide'));
    expect(markerThread()).toBeNull();
  });

  it('clears the marker when the page is hidden, and arms again on return', () => {
    setVisibility('hidden');
    expect(markerThread()).toBeNull();
    vi.advanceTimersByTime(RESTORE_GUARD_SURVIVAL_MS);
    focus = 't2';
    setVisibility('visible');
    expect(markerThread()).toBe('t2');
  });

  it('keeps background focus changes disarmed until the page returns', () => {
    setVisibility('hidden');
    focus = 't2';
    writeWindowItem(FOCUS_KEY, focus);
    armRestoreGuard(focus);
    expect(markerThread()).toBeNull();
    expect(readGuardedFocus(FOCUS_KEY)).toBe('t2');
    expect(takeWithheldThread()).toBeNull();

    setVisibility('visible');
    expect(markerThread()).toBe('t2');
    vi.advanceTimersByTime(RESTORE_GUARD_SURVIVAL_MS);
    expect(markerThread()).toBeNull();
  });

  it('does not clear a live peer marker on a hidden focus change', () => {
    const ownWindow = windowId();
    becomeAnotherWindow();
    armRestoreGuard('peer-thread');
    const peerMarker = localStorage.getItem(RESTORE_GUARD_KEY);
    sessionStorage.setItem(TAB_WINDOW_ID_KEY, ownWindow);
    _resetWindowStorageForTests();
    setVisibility('hidden');
    armRestoreGuard('background-thread');
    expect(localStorage.getItem(RESTORE_GUARD_KEY)).toBe(peerMarker);
  });

  it('stops listening after teardown', () => {
    stop?.();
    stop = null;
    window.dispatchEvent(new Event('pagehide'));
    expect(markerThread()).toBe('t1');
  });

  it('disarms and stays disarmed while suspended for a planned restart', () => {
    stop?.();
    const suspended = signal(false);
    stop = installRestoreGuard(() => focus, suspended);
    writeWindowItem(FOCUS_KEY, 't1');
    expect(markerThread()).toBe('t1');

    suspended.value = true;
    expect(markerThread()).toBeNull();

    focus = 't2';
    writeWindowItem(FOCUS_KEY, focus);
    armRestoreGuard(focus);
    expect(markerThread()).toBeNull();

    setVisibility('hidden');
    setVisibility('visible');
    expect(markerThread()).toBeNull();

    expect(readGuardedFocus(FOCUS_KEY)).toBe('t2');
    expect(takeWithheldThread()).toBeNull();

    suspended.value = false;
    expect(markerThread()).toBe('t2');
  });

  it('keeps the marker disarmed when suspension lifts while hidden', () => {
    stop?.();
    const suspended = signal(false);
    stop = installRestoreGuard(() => focus, suspended);
    suspended.value = true;
    setVisibility('hidden');
    suspended.value = false;
    expect(markerThread()).toBeNull();
  });

  it('does not arm on install when already suspended', () => {
    stop?.();
    localStorage.clear();
    const suspended = signal(true);
    stop = installRestoreGuard(() => focus, suspended);
    expect(markerThread()).toBeNull();
  });
});
