import { useLayoutEffect } from 'preact/hooks';
import { pageSignal, pageState } from '../store/workspaceState';
import { pageInterval } from '../store/workspaceRun';

export const COARSE_TICK_MS = 30_000;

const coarseNow = pageSignal(Date.now());
const subscribers = pageState(0);
const ticker = pageState<ReturnType<typeof setInterval> | undefined>(undefined);

function advance(): void {
  coarseNow.value = Date.now();
}

export function useCoarseClock(): number {
  useLayoutEffect(() => {
    subscribers.current += 1;
    if (ticker.current === undefined) {
      advance();
      ticker.current = pageInterval(advance, COARSE_TICK_MS);
    }
    return () => {
      subscribers.current -= 1;
      if (subscribers.current === 0 && ticker.current !== undefined) {
        clearInterval(ticker.current);
        ticker.current = undefined;
      }
    };
  }, []);
  return coarseNow.value;
}
