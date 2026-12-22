import type { ThreadEventsSnapshot, ThreadSummary } from '../api/threads';
import { noteBootPreloadHit } from './bootTiming';
import { noteProvisionalRead, restoreAdmissionProvisional } from './restoreAdmission';

export const PRELOAD_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const THREAD_HASH_UUID_RE = /^#thread=([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;

export interface DeepLinkPreloadHandle {
  threadId: string;
  summary: Promise<Response | null> | null;
  events: Promise<Response | null> | null;
  startedAt: number;
}

declare global {
  interface Window {
    __lucidosDeepLinkPreload?: DeepLinkPreloadHandle;
  }
}

export function extractPreloadThreadId(search: string, hash: string): string | null {
  const hashThread = THREAD_HASH_UUID_RE.exec(hash);
  if (hashThread) return hashThread[1];
  const hashParams = hash.startsWith('#') ? new URLSearchParams(hash.slice(1)) : new URLSearchParams();
  const searchParams = new URLSearchParams(search);
  const get = (key: string): string | null => {
    const fromHash = hashParams.get(key);
    return fromHash !== null ? fromHash : searchParams.get(key);
  };
  if (!get('notification')) return null;
  const rawTap = get('tap');
  if (!rawTap) return null;
  try {
    return preloadThreadIdForTap(JSON.parse(rawTap));
  } catch {
    return null;
  }
}

export function preloadThreadIdForTap(tap: unknown): string | null {
  const parsed = tap as { kind?: unknown; to?: { target?: unknown; id?: unknown; thread_id?: unknown } } | null;
  if (parsed?.kind !== 'navigate' || parsed.to?.target !== 'thread') return null;
  const candidate = typeof parsed.to.id === 'string' ? parsed.to.id : parsed.to.thread_id;
  return typeof candidate === 'string' && PRELOAD_UUID_RE.test(candidate) ? candidate : null;
}

async function readValidJson<T>(
  promise: Promise<Response | null>,
  isValid: (body: Record<string, unknown>) => boolean,
): Promise<T | null> {
  try {
    const res = await promise;
    if (!res || !res.ok || res.redirected) {
      noteBootPreloadHit(false);
      return null;
    }
    const contentType = res.headers?.get?.('content-type') ?? '';
    if (!contentType.toLowerCase().includes('application/json')) {
      noteBootPreloadHit(false);
      return null;
    }
    const body = await res.json() as Record<string, unknown> | null;
    if (!body || typeof body !== 'object' || !isValid(body)) {
      noteBootPreloadHit(false);
      return null;
    }
    noteBootPreloadHit(true);
    return body as T;
  } catch {
    noteBootPreloadHit(false);
    return null;
  }
}

function claimSlot(
  threadId: string,
  slot: 'summary' | 'events',
): Promise<Response | null> | null {
  if (typeof window === 'undefined') return null;
  const handle = window.__lucidosDeepLinkPreload;
  if (!handle || handle.threadId !== threadId) return null;
  if (!restoreAdmissionProvisional()) {
    delete window.__lucidosDeepLinkPreload;
    noteBootPreloadHit(false);
    return null;
  }
  const pending = handle[slot];
  if (!pending) return null;
  handle[slot] = null;
  if (!handle.summary && !handle.events) {
    delete window.__lucidosDeepLinkPreload;
  }
  noteProvisionalRead();
  return pending;
}

export function consumePreloadedThreadSummary(threadId: string): Promise<ThreadSummary | null> | null {
  const pending = claimSlot(threadId, 'summary');
  return pending ? readValidJson<ThreadSummary>(pending, (b) => typeof b.thread_id === 'string') : null;
}

export function consumePreloadedThreadEvents(threadId: string): Promise<ThreadEventsSnapshot | null> | null {
  const pending = claimSlot(threadId, 'events');
  return pending ? readValidJson<ThreadEventsSnapshot>(pending, (b) => Array.isArray(b.events)) : null;
}

export function clearDeepLinkPreload(): void {
  if (typeof window !== 'undefined') delete window.__lucidosDeepLinkPreload;
}
