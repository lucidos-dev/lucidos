import { whileRun } from './workspaceRun';
import { workspaceMap, workspaceSet, workspaceState } from './workspaceState';

import { signal, type Signal } from '@preact/signals';

const perThread = workspaceMap<string, Signal<number>>();

function getOrCreateSignal(threadId: string): Signal<number> {
  let s = perThread.get(threadId);
  if (!s) {
    s = signal(0);
    perThread.set(threadId, s);
  }
  return s;
}

const pending = workspaceSet<string>();
const rafId = workspaceState<number | null>(() => null);

export function flushThreadEventsBumpsNow(): void {
  if (rafId.current !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(rafId.current);
  }
  rafId.current = null;
  if (pending.size === 0) return;
  for (const id of pending) {
    const s = getOrCreateSignal(id);
    s.value = s.value + 1;
  }
  pending.clear();
}

export function bumpThreadEvents(threadId: string): void {
  pending.add(threadId);
  if (rafId.current !== null) return;
  if (typeof requestAnimationFrame === 'function') {
    rafId.current = requestAnimationFrame(whileRun(() => {
      rafId.current = null;
      flushThreadEventsBumpsNow();
    }));
  } else {
    flushThreadEventsBumpsNow();
  }
}

export function getThreadEventsBump(threadId: string): number {
  return getOrCreateSignal(threadId).value;
}

export function _resetThreadEventsBumpForTesting(): void {
  pending.clear();
  if (rafId.current !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(rafId.current);
  }
  rafId.current = null;
  perThread.clear();
}
