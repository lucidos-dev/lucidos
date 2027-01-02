import type { ServerFrame } from './frames';
import type { CaptionClock } from './ports';
import { PLAYBACK_LEAD_MAX_SECONDS } from './schedule';
import { runTimeout } from '../store/workspaceRun';

const ORIGIN_WAIT_MS = PLAYBACK_LEAD_MAX_SECONDS * 1_000;
const MAX_TIMEOUT_MS = 2 ** 31 - 1;

type DeltaTiming =
  | { kind: 'offset'; ms: number }
  | { kind: 'legacy'; at?: number }
  | { kind: 'previous' };

interface CaptionReply {
  ended: boolean;
  eventId?: string;
  maxOffsetMs?: number;
  pending: { text: string; timing: DeltaTiming; fallbackAt: number }[];
}

export function followCaptions(clock: CaptionClock, reveal: (text: string, eventId?: string) => void, drained: () => void) {
  const replies = new Map<number, CaptionReply>();
  let timer: ReturnType<typeof setTimeout> | undefined;

  function wait(delayMs: number): void {
    timer = runTimeout(pump, Math.min(MAX_TIMEOUT_MS, Math.max(1, Math.ceil(delayMs))));
  }

  function pump(): void {
    clearTimeout(timer);
    timer = undefined;
    for (const [id, row] of replies) {
      const now = clock.now();
      const origin = clock.origin(id);
      const end = clock.endsAt(id);
      const finished = row.ended && (end === undefined || end <= now);
      let nextWakeMs = row.ended && end !== undefined ? (end - now) * 1_000 : Infinity;
      let consumed = 0;
      let text = '';
      for (const { timing, text: delta, fallbackAt } of row.pending) {
        const at = timing.kind === 'offset'
          ? clock.at(id, timing.ms / 1_000)
          : timing.kind === 'legacy' ? timing.at ?? origin : now;
        const delay = at === undefined ? fallbackAt - Date.now() : (at - now) * 1_000;
        if (!finished && delay > 0) {
          nextWakeMs = Math.min(nextWakeMs, delay);
          break;
        }
        text += delta;
        consumed++;
      }
      if (consumed) {
        row.pending.splice(0, consumed);
        reveal(text, row.eventId);
      }
      if (!finished) {
        if (Number.isFinite(nextWakeMs)) wait(nextWakeMs);
        return;
      }
      replies.delete(id);
      drained();
    }
  }

  const unsubscribe = clock.subscribe(id => {
    if (replies.has(id)) pump();
  });

  function cancel(): void {
    clearTimeout(timer);
    timer = undefined;
    replies.clear();
  }

  return {
    add(id: number, { text, at_ms, reply_event_id }: Extract<ServerFrame, { type: 'talker_transcript' }>): void {
      let row = replies.get(id);
      if (!row) {
        row = { ended: false, pending: [] };
        replies.set(id, row);
      }
      row.eventId ??= reply_event_id;
      if (at_ms !== undefined) {
        row.maxOffsetMs = row.maxOffsetMs === undefined ? at_ms : Math.max(row.maxOffsetMs, at_ms);
      }
      const timing: DeltaTiming = at_ms !== undefined
        ? { kind: 'offset', ms: at_ms }
        : row.pending.length ? { kind: 'previous' } : { kind: 'legacy', at: clock.endsAt(id) };
      row.pending.push({ text, timing, fallbackAt: Date.now() + ORIGIN_WAIT_MS });
      pump();
    },
    end(id: number, splitAfterMs?: number): void {
      const row = replies.get(id);
      if (splitAfterMs !== undefined && splitAfterMs > 0) {
        const lastOffset = row?.maxOffsetMs !== undefined ? row.maxOffsetMs / 1_000 : undefined;
        clock.handOff?.(id, id + 1, splitAfterMs / 1_000, lastOffset);
      }
      if (!row) return;
      row.ended = true;
      pump();
    },
    cancel,
    close(): void {
      cancel();
      unsubscribe();
    },
  };
}
