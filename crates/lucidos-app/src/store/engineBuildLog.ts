import { signal } from '@preact/signals';
import { gapRefreshedVersion } from './eventGap';

export type BuildLogSource = 'engine' | 'build-watch';

export const openBuildLog = signal<BuildLogSource | null>(null);

export const engineBuildLogVersion = gapRefreshedVersion();
