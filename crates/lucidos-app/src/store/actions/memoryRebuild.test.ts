import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { memoryRebuildProgress, toasts } from '../store';
import { beginMemoryRebuild } from './memoryRebuild';
import { handleGlobalEvent } from './thread-sync';

const STARTING = { processed: 0, total: 0, percent: 0 };
const FINAL = { processed: 5, total: 5, percent: 100 };

function shown(): [string, string][] {
  return toasts.value.map((t) => [t.type, t.message]);
}

describe('memory rebuild progress', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    memoryRebuildProgress.value = null;
    toasts.value = [];
  });
  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('clears the bar and says so when a run finishes', () => {
    beginMemoryRebuild();
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'completed', partly_stored: 0, not_stored: 0 });
    expect(memoryRebuildProgress.value).toBeNull();
    expect(shown()).toEqual([['success', 'Memory rebuild finished']]);
  });

  it('names the rebuild that repairs items that were not stored', () => {
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'completed', partly_stored: 0, not_stored: 3 });
    const [[type, message]] = shown();
    expect(type).toBe('warning');
    expect(message).toContain('3 items were not stored: run Rebuild memory again.');
    expect(message).not.toContain('Full rebuild');
  });

  it('names the rebuild that repairs items that were stored in part', () => {
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'completed', partly_stored: 1, not_stored: 0 });
    const [[type, message]] = shown();
    expect(type).toBe('warning');
    expect(message).toContain('1 item was stored as raw text or only in part: run a Full rebuild');
    expect(message).not.toContain('Rebuild memory again');
  });

  it('says a canceled run was canceled', () => {
    beginMemoryRebuild();
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'canceled', partly_stored: 0, not_stored: 2 });
    expect(memoryRebuildProgress.value).toBeNull();
    expect(shown()).toEqual([['info', 'Memory rebuild canceled']]);
  });

  it('shows the reason a run failed', () => {
    beginMemoryRebuild();
    const reason = 'The memory model did not answer. Your memories were not changed.';
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'failed', reason, partly_stored: 0, not_stored: 0 });
    expect(memoryRebuildProgress.value).toBeNull();
    expect(shown()).toEqual([['error', `Memory rebuild failed. ${reason}`]]);
  });

  it('clears the bar when the request is refused', () => {
    const undo = beginMemoryRebuild();
    expect(memoryRebuildProgress.value).toEqual(STARTING);
    undo();
    expect(memoryRebuildProgress.value).toBeNull();
  });

  it('keeps the bar of a run already going when the request is refused', () => {
    const undo = beginMemoryRebuild();
    const running = { processed: 1, total: 5, percent: 20 };
    handleGlobalEvent('MemoryRebuildProgress', running);
    undo();
    expect(memoryRebuildProgress.value).toEqual(running);
  });

  it('clears after a final frame when an older engine sends no end event', () => {
    handleGlobalEvent('MemoryRebuildProgress', FINAL);
    expect(memoryRebuildProgress.value).toEqual(FINAL);
    vi.advanceTimersByTime(2000);
    expect(memoryRebuildProgress.value).toBeNull();
  });

  it('keeps the bar of a new run started within two seconds of a final frame', () => {
    handleGlobalEvent('MemoryRebuildProgress', FINAL);
    beginMemoryRebuild();
    vi.advanceTimersByTime(2000);
    expect(memoryRebuildProgress.value).toEqual(STARTING);
  });

  it('keeps the bar of a new run another device started', () => {
    handleGlobalEvent('MemoryRebuildProgress', FINAL);
    const running = { processed: 1, total: 9, percent: 11 };
    handleGlobalEvent('MemoryRebuildProgress', running);
    vi.advanceTimersByTime(2000);
    expect(memoryRebuildProgress.value).toEqual(running);
  });
});
