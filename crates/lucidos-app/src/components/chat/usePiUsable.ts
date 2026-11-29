import { usePiInstallStatus } from '../../hooks/usePiInstallStatus';
import { piInstallProgress } from '../../store/piInstall';

export function usePiUsable(coding: boolean): { usable: boolean; recheck: () => void } {
  const { loadable, recheck } = usePiInstallStatus(coding);
  const state = loadable.status === 'loaded' ? loadable.data?.state : null;
  return {
    usable: coding && piInstallProgress.value === null && state === 'installed',
    recheck,
  };
}
