import { usePiInstallStatus } from '../../hooks/usePiInstallStatus';
import { piInstallProgress } from '../../store/piInstall';

export function usePiUsable(enabled = true): { usable: boolean; known: boolean; recheck: () => void } {
  const { loadable, recheck } = usePiInstallStatus(enabled);
  const known = enabled && ((loadable.status === 'loaded' && loadable.data !== null) || loadable.status === 'failed');
  const state = loadable.status === 'loaded' ? loadable.data?.state : null;
  return {
    usable: enabled && piInstallProgress.value === null && state === 'installed',
    known,
    recheck,
  };
}
