import { workspaceSignal } from './workspaceState';

export interface UploadSendIntent<TContext = unknown> {
  useCodingAgent: boolean;
  context: TContext | null;
  asSideQuestion?: boolean;
}

export const queuedUploadSends = workspaceSignal<Map<string, UploadSendIntent>>(() => new Map());

