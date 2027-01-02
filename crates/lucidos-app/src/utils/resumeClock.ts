/** When the page last came back to the foreground. The app frame load probe
 *  reads it, to tell a stall that follows a resume from one that does not. A
 *  temporary measure: see `docs/temporary-measures.md` § App frame load probe. */

import { onPageWake } from './pageVisit';
import { pageState } from '../store/workspaceState';

const lastResumeAt = pageState<number | null>(null);

export function sinceResumeMs(now = Date.now()): number | null {
  return lastResumeAt.current === null ? null : now - lastResumeAt.current;
}

export function installResumeClock(): () => void {
  return onPageWake(() => {
    lastResumeAt.current = Date.now();
  });
}

export function _resetResumeClockForTesting(): void {
  lastResumeAt.current = null;
}
