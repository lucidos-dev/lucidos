import { pageOwned, workspaceSignal } from './workspaceState';
import { type Signal } from '@preact/signals';


const versions: Signal<number>[] = pageOwned([]);
const progresses: Signal<unknown>[] = pageOwned([]);

export function gapRefreshedVersion(): Signal<number> {
  const version = workspaceSignal(() => 0);
  versions.push(version);
  return version;
}

export function gapClearedProgress<T>(): Signal<T | null> {
  const progress = workspaceSignal<T | null>(() => null);
  progresses.push(progress);
  return progress;
}

export function repairGapState(): void {
  for (const version of versions) version.value++;
  for (const progress of progresses) progress.value = null;
}
