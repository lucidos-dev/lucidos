import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { getPiInstallStatus, type PiInstallStatus } from '../api/client';
import { piInstallProgress, piInstallRevision } from '../store/piInstall';
import { configuredProviders, connectionStatus } from '../store/store';
import { useLoadableFetch, type LoadableFetchResult } from './useLoadableFetch';

export const PI_STATUS_POLL_MS = 3000;

export function usePiInstallStatus(
  enabled = true,
  refresh = 0,
): LoadableFetchResult<PiInstallStatus | null> & { recheck: () => void } {
  const [rechecks, setRechecks] = useState(0);
  const recheck = useCallback(() => setRechecks(n => n + 1), []);
  const fetched = useLoadableFetch(
    () => enabled ? getPiInstallStatus() : Promise.resolve(null),
    [enabled, refresh, rechecks, piInstallRevision.value, connectionStatus.value, configuredProviders.value],
    { keepLoadedWhileRefetching: true },
  );
  const { loadable } = fetched;
  const lastReadState = useRef<PiInstallStatus['state'] | null>(null);
  if (loadable.status === 'loaded') lastReadState.current = loadable.data?.state ?? null;
  const settled = loadable.status === 'loaded' || loadable.status === 'failed';
  const installingWithoutEvents = settled
    && lastReadState.current === 'installing'
    && piInstallProgress.value === null;
  useEffect(() => {
    if (!installingWithoutEvents) return;
    const timer = setTimeout(recheck, PI_STATUS_POLL_MS);
    return () => clearTimeout(timer);
  }, [installingWithoutEvents, loadable, recheck]);
  return { ...fetched, recheck };
}
