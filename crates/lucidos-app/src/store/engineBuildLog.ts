import { workspaceOwned, workspaceSignal } from './workspaceState';
import { gapRefreshedVersion } from './eventGap';

export type BuildLogSource = 'engine' | 'build-watch';

export const openBuildLog = workspaceSignal<BuildLogSource | null>(() => null);

export const engineBuildLogVersion = workspaceOwned(gapRefreshedVersion());
