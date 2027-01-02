
import { onPerfEnabledChange, perfRecordingOn, recordPerfSample } from './perfQueue';
import { pageState } from '../store/workspaceState';
import { pageInterval } from '../store/workspaceRun';

export const TICK_MS = 250;

export const STALL_MS = 150;

export function stallOf(
  now: number,
  dueAt: number,
  threshold = STALL_MS,
): { overshootMs: number; stalled: boolean } {
  const overshootMs = Math.max(0, Math.round(now - dueAt));
  return { overshootMs, stalled: overshootMs >= threshold };
}

const timer = pageState<ReturnType<typeof setInterval> | null>(null);
const dueAt = pageState(0);

function nowMs(): number {
  return performance.now();
}

function hidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

function tick(): void {
  const now = nowMs();
  if (!perfRecordingOn()) { stop(); return; }
  if (hidden()) { dueAt.current = now + TICK_MS; return; }
  const { overshootMs, stalled } = stallOf(now, dueAt.current);
  dueAt.current = now + TICK_MS;
  if (stalled) recordPerfSample('main-thread-stall', { overshootMs });
}

function start(): void {
  if (timer.current !== null || typeof setInterval === 'undefined') return;
  dueAt.current = nowMs() + TICK_MS;
  timer.current = pageInterval(tick, TICK_MS);
}

function stop(): void {
  if (timer.current === null) return;
  clearInterval(timer.current);
  timer.current = null;
}

const installed = pageState(false);
const unsubscribeGate = pageState<(() => void) | null>(null);

export function installMainThreadStallProbe(): void {
  if (installed.current) return;
  installed.current = true;
  unsubscribeGate.current = onPerfEnabledChange((on) => (on ? start() : stop()));
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisible, { passive: true });
  }
  if (perfRecordingOn()) start();
}

function onVisible(): void {
  if (hidden()) return;
  dueAt.current = nowMs() + TICK_MS;
  if (perfRecordingOn()) start();
}

export function _resetMainThreadStallForTesting(): void {
  stop();
  unsubscribeGate.current?.();
  unsubscribeGate.current = null;
  if (typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', onVisible);
  }
  installed.current = false;
  dueAt.current = 0;
}

export function _stallProbeRunningForTesting(): boolean {
  return timer.current !== null;
}
