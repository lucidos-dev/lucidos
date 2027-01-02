import { workspaceSignal } from '../workspaceState';

export const transcriptRenderRequest = workspaceSignal<{ threadId: string; key: string } | null>(() => null);
