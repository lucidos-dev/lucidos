import { workspaceSignal } from '../store/workspaceState';
export const remoteConnectionFailure = workspaceSignal<{ reason: string; reason_kind: string } | null>(() => null);
