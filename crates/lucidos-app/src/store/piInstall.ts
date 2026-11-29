import { gapClearedProgress, gapRefreshedVersion } from './eventGap';

export const piInstallProgress = gapClearedProgress<{ downloaded: number; total: number | null; updating?: boolean }>();
export const piInstallRevision = gapRefreshedVersion();
