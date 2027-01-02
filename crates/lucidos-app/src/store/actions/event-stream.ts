import { workspaceState } from '../workspaceState';

import type { EventStream, PongAnswer } from '@lucidos/event-stream';

const current = workspaceState<EventStream | null>(() => null);
const framesReceived = workspaceState(() => 0);

export function getEventStream(): EventStream | null {
  return current.current;
}

export function setEventStream(stream: EventStream | null): void {
  current.current = stream;
}

export function noteEventFrame(): void {
  framesReceived.current += 1;
}

export function eventFramesReceived(): number {
  return framesReceived.current;
}

export function restartEventStream(): 'direct' | 'shared' | null {
  if (!current.current) return null;
  const transport = current.current.ownsReconnect ? 'shared' : 'direct';
  current.current.restart();
  return transport;
}

export function submitPong(notificationId: string, answer: PongAnswer): void {
  if (!current.current) {
    // BEST-EFFORT: telemetry carve-out (.claude/rules/frontend.md). A
    // PresenceCheck can only have arrived over a stream, so this is
    // unreachable in practice and names
    // no user-facing operation. The engine's deadline-then-push fallback covers
    // the missing pong, so the user gets an OS notification rather than none.
    console.warn('[PresencePong] no live event stream to answer through');
    return;
  }
  current.current.submitPong(notificationId, answer);
}
