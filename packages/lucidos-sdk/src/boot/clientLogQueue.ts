import { GATEWAY_SIGIL } from '../generated/engine-constants';

export const BOOT_CLIENT_LOG_QUEUE_CAP = 50;

export interface BootClientLogEntry {
  category: string;
  code: string;
  data: Record<string, unknown>;
}

declare global {
  interface Window {
    __clientLogBootQueue?: BootClientLogEntry[];
    __clientLogBootSink?: (entry: BootClientLogEntry) => void;
  }
}

export function isPickerBase(baseURI: string): boolean {
  try {
    return new URL(baseURI).pathname.replace(/\/+$/, '') === `/${GATEWAY_SIGIL}`;
  } catch {
    return false;
  }
}

export function sendBootClientLog(entry: BootClientLogEntry): void {
  const sink = window.__clientLogBootSink;
  if (sink) {
    sink(entry);
    return;
  }
  if (isPickerBase(document.baseURI)) {
    const queue = (window.__clientLogBootQueue ??= []);
    if (queue.length < BOOT_CLIENT_LOG_QUEUE_CAP) queue.push(entry);
    return;
  }
  fetch('api/v1/internal/client-log', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ category: entry.category, code: entry.code, message: entry.code, data: entry.data }),
    keepalive: true,
  }).catch(() => {});
}
