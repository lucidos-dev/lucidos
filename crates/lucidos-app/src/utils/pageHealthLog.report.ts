/** The page health log's reporter: one `[Client/page-health]` line every 30 s,
 *  sampled from the counters `pageHealthLog.ts` installed at boot. A temporary
 *  measure: see `docs/temporary-measures.md` § Page health log. */

import { startCrashMonitor } from './crashMonitor';
import { pageResources } from './pageResources';
import { focusedThreadId } from '../store/store';
import { postHomeClientLog } from './clientLog';
import { pageHealthCounters } from './pageHealthLog';
import { keyboardCloseState } from '../components/layout/keyboardCloseTracker';
import { pageState } from '../store/workspaceState';
import { pageInterval } from '../store/workspaceRun';

const REPORT_INTERVAL_MS = 30_000;
const LAG_TICK_MS = 500;
const FPS_WINDOW_MS = 1000;

export function topListeners(listeners: Map<string, number>, n = 6): Record<string, number> {
  return Object.fromEntries(Array.from(listeners).filter(([, c]) => c > 0).sort((a, b) => b[1] - a[1]).slice(0, n));
}

function framesPerSecond(): Promise<number> {
  return new Promise((resolve) => {
    let frames = 0;
    const end = performance.now() + FPS_WINDOW_MS;
    const tick = (t: number) => {
      frames += 1;
      if (t < end) requestAnimationFrame(tick);
      else resolve(frames);
    };
    requestAnimationFrame(tick);
  });
}

const started = pageState(false);

export function startPageHealthLog(): () => void {
  const counters = pageHealthCounters();
  if (!counters || started.current) return () => {};
  started.current = true;
  const crash = startCrashMonitor();
  const startedAt = performance.now();
  let lagMax = 0;
  let lagSum = 0;
  let lagTicks = 0;
  let dueAt = performance.now() + LAG_TICK_MS;
  let lastRafCalls = counters.rafCalls;
  let lastReportAt = performance.now();
  let resumes = 0;
  let suspended = document.visibilityState !== 'visible';
  const onVisibilityChange = () => {
    suspended = document.visibilityState !== 'visible';
    if (suspended) return;
    resumes += 1;
    dueAt = performance.now() + LAG_TICK_MS;
    lastRafCalls = counters.rafCalls;
    lastReportAt = performance.now();
  };
  document.addEventListener('visibilitychange', onVisibilityChange);
  const lagTimer = pageInterval(() => {
    const now = performance.now();
    const lag = Math.max(0, now - dueAt);
    dueAt = now + LAG_TICK_MS;
    if (suspended || document.visibilityState !== 'visible') return;
    crash.stall(lag);
    lagMax = Math.max(lagMax, lag);
    lagSum += lag;
    lagTicks += 1;
  }, LAG_TICK_MS);
  const reportTimer = pageInterval(() => {
    if (suspended || document.visibilityState !== 'visible') return;
    const rafCalls = counters.rafCalls;
    const windowStart = performance.now();
    const rafPerSec = Math.round((rafCalls - lastRafCalls) / Math.max(1, (windowStart - lastReportAt) / 1000));
    framesPerSecond().then((fps) => {
      try {
        const now = performance.now();
        const listeners = Array.from(counters.listeners.values()).reduce((a, b) => a + b, 0);
        postHomeClientLog('page-health', 'sample', {
          ...pageResources(focusedThreadId.peek()),
          uptimeMin: Math.round((now - startedAt) / 60_000),
          lagMaxMs: Math.round(lagMax),
          lagMeanMs: lagTicks ? Math.round(lagSum / lagTicks) : null,
          fps,
          rafPerSec,
          nodes: document.getElementsByTagName('*').length,
          animations: document.getAnimations?.().length ?? null,
          iframes: document.getElementsByTagName('iframe').length,
          listeners,
          topListeners: topListeners(counters.listeners),
          intervals: counters.intervals,
          observers: counters.observers,
          resumes,
          keyboardCloses: keyboardCloseState().closes,
          focused: document.activeElement?.tagName.toLowerCase() ?? null,
        });
      } finally {
        lagMax = 0;
        lagSum = 0;
        lagTicks = 0;
        lastRafCalls = counters.rafCalls;
        lastReportAt = performance.now();
      }
    }).catch(() => {
    });
  }, REPORT_INTERVAL_MS);
  return () => {
    crash.stop();
    document.removeEventListener('visibilitychange', onVisibilityChange);
    clearInterval(lagTimer);
    clearInterval(reportTimer);
    started.current = false;
  };
}
