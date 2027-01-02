import { workspaceOwned } from './workspaceState';
import { gapRefreshedVersion } from './eventGap';

export const pairingRequestsVersion = workspaceOwned(gapRefreshedVersion());
