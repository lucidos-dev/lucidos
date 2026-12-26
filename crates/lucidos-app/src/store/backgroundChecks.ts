import { refreshReleaseCheck, resumeUpdateRelay } from './actions/app-update';
import { checkEngineVersion, cancelEngineVersionReads } from './actions/engine-update';
import { refreshSlowness, startSlownessChecks, stopSlownessChecks } from './actions/slowness';

export function startBackgroundChecks() {
  void refreshReleaseCheck();
  resumeUpdateRelay();
  startSlownessChecks();
  return {
    refreshEngine: () => { void checkEngineVersion(); },
    refreshRelease: () => { void refreshReleaseCheck(); },
    refreshSlowness: () => { void refreshSlowness(); },
    stop: () => {
      cancelEngineVersionReads();
      stopSlownessChecks();
    },
  };
}
