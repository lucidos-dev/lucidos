
import { API } from './basePath';
import { clientLogAdmission, closeOnRefusal } from './clientLog';
import { enginePackaged } from '../store/enginePackaging';
import { CLIENT_LOG_MAX_BATCH } from '@lucidos/engine-constants';
import { pageOwned, pageSetup, pageState, workspaceState } from '../store/workspaceState';
import { runFetch, runInterval } from '../store/workspaceRun';

interface PerfSample {
  message: string;
  data: Record<string, unknown>;
}

const FLUSH_SIZE = 20;
const FLUSH_INTERVAL_MS = 10_000;

const buffer = workspaceState<PerfSample[]>(() => []);
const timer = workspaceState<ReturnType<typeof setInterval> | null>(() => null);

export const PERF_FLAG_KEY = 'lucidos:perf';
const perfEnabledOverride = pageState<boolean | null>(null);

export function isPerfEnabled(): boolean {
  try {
    return typeof localStorage !== 'undefined' && localStorage.getItem(PERF_FLAG_KEY) === '1';
  } catch {
    return false;
  }
}

const gateListeners = pageOwned(new Set<(on: boolean) => void>());

export function onPerfEnabledChange(listener: (on: boolean) => void): () => void {
  gateListeners.add(listener);
  return () => { gateListeners.delete(listener); };
}

const optInListeners = pageOwned(new Set<(on: boolean) => void>());

export function onPerfOptInChange(listener: (on: boolean) => void): () => void {
  optInListeners.add(listener);
  return () => { optInListeners.delete(listener); };
}

function storeOptIn(on: boolean): void {
  const previous = isPerfEnabled();
  try {
    if (typeof localStorage !== 'undefined') {
      if (on) localStorage.setItem(PERF_FLAG_KEY, '1');
      else localStorage.removeItem(PERF_FLAG_KEY);
    }
  } catch {
  }
  perfRecordingOn();
  const current = isPerfEnabled();
  if (current !== previous) notifyListeners(optInListeners, current);
}

export function setPerfEnabled(on: boolean): void {
  if (enginePackaged.peek() !== true) return;
  storeOptIn(on);
}

export function clearPerfOptIn(): void {
  storeOptIn(false);
}

function notifyListeners(listeners: Set<(on: boolean) => void>, on: boolean): void {
  for (const listener of listeners) {
    try {
      listener(on);
    } catch {
    }
  }
}

export function perfRecordingOn(): boolean {
  const packaged = enginePackaged.peek();
  const on = perfEnabledOverride.current ?? (packaged === false || (packaged === true && isPerfEnabled()));
  if (announcedGate.current !== on) {
    announcedGate.current = on;
    notifyListeners(gateListeners, on);
  }
  return on;
}

const announcedGate = pageState<boolean | null>(null);

pageSetup(() => enginePackaged.subscribe(() => perfRecordingOn()));

export function _setPerfEnabledForTesting(value: boolean | null): void {
  perfEnabledOverride.current = value;
  perfRecordingOn();
}

export function trimToCap<T>(buf: T[], cap: number): T[] {
  return buf.length > cap ? buf.slice(buf.length - cap) : buf;
}

export function _resetPerfQueueForTesting(): void {
  announcedGate.current = null;
  buffer.current = [];
  if (timer.current !== null) {
    clearInterval(timer.current);
    timer.current = null;
  }
}

function ensureTimer(): void {
  if (timer.current !== null || typeof setInterval === 'undefined') return;
  timer.current = runInterval(() => flushPerfQueue(), FLUSH_INTERVAL_MS);
}

export function recordPerfSample(message: string, data: Record<string, unknown>): void {
  if (!perfRecordingOn()) return;
  try {
    buffer.current.push({ message, data });
    if (buffer.current.length > CLIENT_LOG_MAX_BATCH) buffer.current = trimToCap(buffer.current, CLIENT_LOG_MAX_BATCH);
    ensureTimer();
    if (buffer.current.length >= FLUSH_SIZE) flushPerfQueue();
  } catch {
  }
}

function requeueFailed(failed: PerfSample[]): void {
  buffer.current = trimToCap([...failed, ...buffer.current], CLIENT_LOG_MAX_BATCH);
}

export function flushPerfQueue(keepalive = false): void {
  if (buffer.current.length === 0) return;
  const admission = clientLogAdmission();
  if (admission === 'held') return;
  if (admission === 'closed') {
    buffer.current = [];
    return;
  }
  const batch = buffer.current;
  buffer.current = [];
  const samples = batch.map((s) => ({ category: 'perf', code: s.message, message: s.message, data: s.data }));
  try {
    runFetch(`${API}/internal/client-logs`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(samples),
      keepalive,
    })
      .then(closeOnRefusal, () => requeueFailed(batch));
  } catch {
    requeueFailed(batch);
  }
}

pageSetup(() => {
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'hidden') flushPerfQueue(true);
    });
  }
});
pageSetup(() => {
  if (typeof window !== 'undefined') {
    window.addEventListener('pagehide', () => flushPerfQueue(true));
    window.addEventListener('storage', (event) => {
      if (event.key !== PERF_FLAG_KEY && event.key !== null) return;
      try {
        if (event.storageArea !== window.localStorage) return;
      } catch {
        return;
      }
      if (event.key === null || (event.oldValue === '1') !== (event.newValue === '1')) {
        notifyListeners(optInListeners, isPerfEnabled());
      }
    });
  }
});
