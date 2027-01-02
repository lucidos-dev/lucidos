import { workspaceOwned, workspaceSignal, workspaceState } from './workspaceState';
import { API, json } from '../api/client/_core';
import type { DiagnosticContext } from '../api/client/diagnostics';
import { threadDisplayTitle } from '../utils/threadTitle';
import { threadMap } from './store';
import { gapRefreshedVersion } from './eventGap';
import { setLoadingIfFresh, toFailed, type Loadable } from './types';

export const diagnosticFaultVersion = workspaceOwned(gapRefreshedVersion());
export const diagnosticFaults = workspaceSignal<Loadable<number>>(() => ({ status: 'not-loaded' }));
const countRequest = workspaceState(() => 0);

export async function loadDiagnosticFaults(): Promise<void> {
  const ticket = ++countRequest.current;
  setLoadingIfFresh(diagnosticFaults);
  try {
    const { count } = await json<{ count: number }>(`${API}/diagnostic-bundles/fault-count`);
    if (ticket === countRequest.current) diagnosticFaults.value = { status: 'loaded', data: count };
  } catch (err) {
    if (ticket === countRequest.current) diagnosticFaults.value = toFailed(err);
  }
}

interface DiagnosticDialogRequest {
  context: DiagnosticContext | null;
  about?: string;
  anchor: HTMLElement | null;
}

export const diagnosticDialog = workspaceSignal<DiagnosticDialogRequest | null>(() => null);

export function openDiagnosticDialog(anchor: HTMLElement | null, context: DiagnosticContext | null = null, about?: string): void {
  diagnosticDialog.value = { anchor, context, about };
}

export function reportFailedReply(anchor: HTMLElement, threadId: string, eventId?: string): void {
  const thread = threadMap.peek().get(threadId);
  openDiagnosticDialog(anchor, { thread_id: threadId, failed_event_id: eventId },
    thread ? `Failed reply in ${threadDisplayTitle(thread)}` : 'Failed reply');
}
