import type { QueuedUploadSendRecord } from '../store/pendingUploadRecords';
import { workspaceSet, workspaceSignal, workspaceState } from '../store/workspaceState';

export function queuedRestoreSourceId(record: QueuedUploadSendRecord): string {
  const canonical = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(canonical);
    if (value !== null && typeof value === 'object') {
      return Object.fromEntries(Object.entries(value).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0)
        .map(([key, entry]) => [key, canonical(entry)]));
    }
    return value;
  };
  return JSON.stringify(canonical({ threadId: record.threadId, ownerId: record.ownerId,
    text: record.text, localIds: record.localIds, intent: record.intent }));
}
export type RestoreAdmissionPhase =
  | 'awaiting-hello'
  | 'generation'
  | 'local-records'
  | 'historical-sources'
  | 'journal'
  | 'recoveries'
  | 'draft-recovery'
  | 'admitted';

export interface RestoreAdmission {
  wait(): Promise<void>;
  ready(): boolean;
  phase(): RestoreAdmissionPhase;
  epoch?(): number;
  provisional?(): boolean;
}

const admission = workspaceState<RestoreAdmission | undefined>(() => undefined);
const revision = workspaceSignal(() => 0);

export function restoreAdmissionChanged(): void { revision.value = revision.peek() + 1; }
const preservedUploads = workspaceSet<string>();
const preservedSends = workspaceSet<string>();
const preservedQueuedSends = workspaceSet<string>();

export function preserveRestoreSources(uploads: string[], sends: string[], queued: string[]): void {
  for (const id of uploads) preservedUploads.add(id);
  for (const id of sends) preservedSends.add(id);
  for (const id of queued) preservedQueuedSends.add(id);
}

export function restoreSourcePreserved(kind: 'upload' | 'send' | 'queued', id: string): boolean {
  return (kind === 'upload' ? preservedUploads : kind === 'send' ? preservedSends : preservedQueuedSends).has(id);
}

export function installRestoreAdmission(next: RestoreAdmission): void {
  admission.current = next;
  restoreAdmissionChanged();
}

export function restoreAdmissionReady(): boolean {
  void revision.value;
  return admission.current?.ready() ?? true;
}

export function restoreAdmissionPhase(): RestoreAdmissionPhase {
  return admission.current?.phase() ?? 'admitted';
}

export function restoreAdmissionEpoch(): number {
  return admission.current?.epoch?.() ?? 0;
}

export function restoreAdmissionProvisional(): boolean {
  return admission.current?.provisional?.() ?? false;
}

export async function waitForRestoreAdmission(): Promise<void> {
  await admission.current?.wait();
}

export function isRestoreBootstrapRequest(url: string): boolean {
  return /\/(health|devices\/register|internal\/client-log)(\?|$)/.test(url);
}

const PROVISIONAL_READ = /\/api\/v1\/threads\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(\/events)?(\?|$)/i;
const provisionalReadApplied = workspaceState(() => false);

export function isProvisionalRead(url: string, method: string): boolean {
  return method === 'GET' && PROVISIONAL_READ.test(url) && restoreAdmissionProvisional();
}

export function noteProvisionalRead(): void { provisionalReadApplied.current = true; }

export function consumeProvisionalReads(): boolean {
  const applied = provisionalReadApplied.current;
  provisionalReadApplied.current = false;
  return applied;
}
