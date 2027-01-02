import { workspaceOwned } from './workspaceState';
import { gapRefreshedVersion } from './eventGap';
import { effect, untracked } from '@preact/signals';

export const engineVersionStatusVersion = workspaceOwned(gapRefreshedVersion());

export function subscribeEngineVersionStatus(
  refresh: () => void,
  ready: () => boolean = () => true,
  dismissal: () => unknown = () => undefined,
): () => void {
  let observedVersion = engineVersionStatusVersion.peek();
  let observedReady = untracked(ready);
  let observedDismissal = untracked(dismissal);
  return effect(() => {
    const version = engineVersionStatusVersion.value;
    const dismissed = dismissal();
    if (!ready()) return;
    if (!observedReady) {
      observedReady = true;
      observedDismissal = dismissed;
    }
    if (version === observedVersion && dismissed === observedDismissal) return;
    observedVersion = version;
    observedDismissal = dismissed;
    untracked(refresh);
  });
}
