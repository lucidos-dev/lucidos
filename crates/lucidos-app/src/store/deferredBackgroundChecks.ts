import { lazyModule } from '../utils/lazyComponent';
import { prefetchWhenIdle } from '../utils/idlePrefetch';
import { showToast, removeToast } from './store';
import { errorDetail } from '../utils/errorDetail';
import { isJoiningSliceLoads } from './bootstrapSliceLoads';

const background = lazyModule(() => import('./backgroundChecks'));
type Checks = ReturnType<typeof import('./backgroundChecks')['startBackgroundChecks']>;

export function startDeferredBackgroundChecks() {
  let checks: Checks | undefined;
  let stopped = false;
  let engineRefreshPending = false;
  let loading: Promise<void> | null = null;
  const start = (onDemand: boolean) => {
    if (stopped || checks) return Promise.resolve();
    return loading ??= initialize(onDemand).catch((error) => {
      if (stopped) return;
      showToast(`Background checks could not start: ${errorDetail(error)}`, 'error', {
        key: 'background-checks-startup', action: { label: 'Retry', pending: 'Starting background checks…', onClick: () => start(true) },
      });
    }).finally(() => { loading = null; });
  };
  async function initialize(onDemand: boolean) {
    const loaded = onDemand ? await background.preload() : await background.prefetch();
    if (!loaded) throw new Error('Code could not load. Retry or refresh Lucidos.');
    if (stopped) return;
    checks = background.get().startBackgroundChecks();
    removeToast('background-checks-startup');
    if (engineRefreshPending) {
      engineRefreshPending = false;
      checks.refreshEngine();
    }
  }
  prefetchWhenIdle({ preload: () => start(false) });
  return {
    refreshEngine: () => {
      if (stopped || isJoiningSliceLoads()) return;
      if (checks) checks.refreshEngine();
      else engineRefreshPending = true;
    },
    refreshRelease: () => checks?.refreshRelease(),
    refreshSlowness: () => checks?.refreshSlowness(),
    stop: () => { stopped = true; checks?.stop(); },
  };
}
