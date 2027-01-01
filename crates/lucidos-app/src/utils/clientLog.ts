import { effect } from '@preact/signals';
import { API, IS_PICKER } from './basePath';
import { sourceGeneration } from './restoreSourceGeneration';
import { pickerSession } from '../store/pickerSession';
import { BOOT_CLIENT_LOG_QUEUE_CAP, type BootClientLogEntry } from '../../../../packages/lucidos-sdk/src/boot/clientLogQueue';

export type ClientLogAdmission = 'open' | 'held' | 'closed';

export function clientLogAdmission(): ClientLogAdmission {
  if (!IS_PICKER) return 'open';
  switch (pickerSession.value) {
    case 'paired': return 'open';
    case 'checking': return 'held';
    default: return 'closed';
  }
}

interface HeldEntry {
  category: string;
  message: string;
  data: Record<string, unknown>;
  generation: string | null;
}

let held: HeldEntry[] = [];

export function closeOnRefusal(response: Response): void {
  if (IS_PICKER && response.status === 401) pickerSession.value = 'unpaired';
}

function send(category: string, message: string, data: Record<string, unknown>, generation: string | null): void {
  try {
    fetch(`${API}/internal/client-log`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-lucidos-restore-generation': generation ?? 'none' },
      body: JSON.stringify({ category, code: message, message, data }),
      keepalive: true,
    }).then(closeOnRefusal, () => {  });
  } catch {
  }
}

export function postClientLog(category: string, message: string, data: Record<string, unknown>): void {
  const admission = clientLogAdmission();
  if (admission === 'closed') return;
  const generation = sourceGeneration();
  if (admission === 'open') {
    send(category, message, data, generation);
    return;
  }
  if (held.length < BOOT_CLIENT_LOG_QUEUE_CAP) held.push({ category, message, data, generation });
}

function postBootEntry(entry: BootClientLogEntry): void {
  postClientLog(entry.category, entry.code, entry.data);
}

if (IS_PICKER && typeof window !== 'undefined') {
  const queued = window.__clientLogBootQueue ?? [];
  window.__clientLogBootQueue = undefined;
  window.__clientLogBootSink = postBootEntry;
  for (const entry of queued) postBootEntry(entry);
  effect(() => {
    const admission = clientLogAdmission();
    if (admission === 'held') return;
    const release = held;
    held = [];
    if (admission === 'open') for (const e of release) send(e.category, e.message, e.data, e.generation);
  });
}
