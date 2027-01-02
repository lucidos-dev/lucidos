import { PANE_TRANSITION_MS } from '../components/layout/splitHelpers';
import { isReducedMotion, scaledDurationMs } from '../utils/motion';
import { runTimeout } from '../store/workspaceRun';

export const PANE_SETTLE_SLACK_MS = 100;

export function hostCanFit(host: HTMLElement): boolean {
  if (host.closest('.pane-collapsed')) return false;
  return host.clientWidth > 0 && host.clientHeight > 0;
}

function nextFrame(signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const finish = () => {
      signal.removeEventListener('abort', onAbort);
      resolve();
    };
    const onAbort = () => {
      cancelAnimationFrame(frame);
      finish();
    };
    const frame = requestAnimationFrame(finish);
    signal.addEventListener('abort', onAbort, { once: true });
  });
}

export async function waitForPaneSettle(host: HTMLElement, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return;
  const pane = host.closest<HTMLElement>('.pane-content');
  const split = pane?.closest('.split-layout');
  const fallbackMs = scaledDurationMs(PANE_TRANSITION_MS) + PANE_SETTLE_SLACK_MS;

  if (pane && split?.classList.contains('pane-animate') && !isReducedMotion()) {
    await new Promise<void>((resolve) => {
      let settled = false;
      const done = () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        pane.removeEventListener('transitionend', onTransitionEnd);
        signal.removeEventListener('abort', done);
        resolve();
      };
      const onTransitionEnd = (e: TransitionEvent) => {
        if (e.target !== pane) return;
        if (e.propertyName === 'flex-grow' || e.propertyName === 'flex-basis') done();
      };
      const timer = runTimeout(done, fallbackMs);
      pane.addEventListener('transitionend', onTransitionEnd);
      signal.addEventListener('abort', done, { once: true });
    });
    await nextFrame(signal);
    return;
  }

  if (hostCanFit(host)) return;

  await new Promise<void>((resolve) => {
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      observer?.disconnect();
      signal.removeEventListener('abort', done);
      resolve();
    };
    const observer = typeof ResizeObserver === 'function'
      ? new ResizeObserver(() => { if (hostCanFit(host)) done(); })
      : null;
    observer?.observe(host);
    const timer = runTimeout(done, fallbackMs);
    signal.addEventListener('abort', done, { once: true });
  });
}
