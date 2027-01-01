import { describe, expect, it } from 'vitest';
import {
  computeExchanges, drawsInitiatorPanel, exchangeError, exchangeStatus, groupIntoExchanges, handleEvent,
  makeOptimisticThreadState, queuedFollowupRun, type Exchange, type StoredEvent, type ThreadEvent,
} from '../thread-events';

const at = (second: number) => `2026-10-03T14:00:${String(second).padStart(2, '0')}.000Z`;

type Row = { type: string; id: string } & Record<string, unknown>;

const message = (id: string, text = id): Row => ({ type: 'MessageReceived', id, text });
const requested = (id: string): Row => ({ type: 'ContinuationRequested', id, reason: 'user_clicked_continue' });
const started = (id: string, request?: string): Row => ({ type: 'ContinuationStarted', id, request_event_id: request });
const late = (request?: string, error = 'the old run failed'): Row =>
  ({ type: 'SupersededRunFailed', id: `late-${request}`, error, request_event_id: request });
const failed = (request?: string, error = 'the old run failed'): Row =>
  ({ type: 'ResponseFailed', id: `failed-${request}`, error, request_event_id: request });
const text = (words: string): Row => ({ type: 'CodingAgentTextStreamed', id: `text-${words}`, text: words });
const removed = (id: string): Row => ({ type: 'QueuedMessageRemoved', id: `removed-${id}`, removed_message_id: id });

const stored = ({ id, ...event }: Row, second: number) =>
  ({ ...event, channel: 'claude_code', _eventId: id, created: at(second) }) as unknown as StoredEvent;

function reloaded(rows: Row[], paged = false): Exchange[] {
  return groupIntoExchanges(new Map(rows.map((row, i) => [i + 1, stored(row, i)])), paged);
}

const liveThread = () => makeOptimisticThreadState({
  id: 't1', title: '', channel: 'claude_code', initiator: 'user', eventsLoaded: true,
});

function live(rows: Row[]): Exchange[] {
  const thread = liveThread();
  const threads = new Map([['t1', thread]]);
  let exchanges: Exchange[] = [];
  rows.forEach((row, i) => {
    const { id, ...event } = row;
    handleEvent(threads, 't1', i + 1, { ...event, channel: 'claude_code' } as unknown as ThreadEvent, at(i), id);
    exchanges = computeExchanges(thread);
  });
  return exchanges;
}

const failures = (exchanges: Exchange[]) =>
  exchanges.flatMap(ex => (exchangeError(ex) ? [ex.userEvent._eventId] : []));

for (const [how, fold] of [['live', live], ['after a reload', reloaded]] as const) {
  describe(`a late run failure, ${how}`, () => {
    it('shows on the message whose run failed, and leaves the newer turn working', () => {
      const exchanges = fold([message('old'), requested('again'), started('new', 'again'), late('old'), text('working')]);
      expect(failures(exchanges)).toEqual(['old']);
      expect(exchangeStatus(exchanges[0], '', false, false, true)).toBe('error');
      const newer = exchanges[exchanges.length - 1];
      expect(newer.steps.map(({ event }) => event.type)).toEqual(['CodingAgentTextStreamed']);
      expect(exchangeStatus(newer, '', true, false, true)).toBe('coding-agent-working');
    });

    it('shows on the turn a failed Continue opened', () => {
      const exchanges = fold([
        message('first'), requested('r1'), started('c1', 'r1'), requested('r2'), started('c2', 'r2'), late('r1'),
      ]);
      expect(failures(exchanges)).toEqual(['c1']);
      expect(exchanges).toHaveLength(3);
    });

    it('stands on its own row when its turn already has an answer', () => {
      const exchanges = fold([
        message('first'), { type: 'ResponseGenerated', id: 'done', text: 'Done.' }, message('newer'), late('first'),
      ]);
      expect(failures(exchanges)).toEqual(['late-first']);
    });

    it('stands on its own row beside an engine prompt that works in the same turn', () => {
      const exchanges = fold([
        message('first'), { type: 'CodingAgentPromptSent', id: 'engine', text: 'Fix the conflict' }, late('first'), text('working'),
      ]);
      expect(failures(exchanges)).toEqual(['late-first']);
      expect(exchanges[0].steps.map(({ event }) => event.type)).toContain('CodingAgentTextStreamed');
    });

    it('stands alone when it names no turn, and takes no turn', () => {
      const exchanges = fold([message('newer'), late(undefined), text('working')]);
      const own = exchanges.find(ex => ex.userEvent.type === 'SupersededRunFailed')!;
      expect(failures(exchanges)).toEqual([own.userEvent._eventId]);
      expect(drawsInitiatorPanel(own)).toBe(false);
      expect(exchanges[0].steps.map(({ event }) => event.type)).toEqual(['CodingAgentTextStreamed']);
      expect(queuedFollowupRun(exchanges, true, true).activeIndex).toBe(0);
    });

    it.each([['old'], [undefined]])('shows once when removing the waiting message ends the thread (anchor %s)', (request) => {
      const exchanges = fold([message('old'), message('waiting'), late(request), removed('waiting'), failed(request)]);
      expect(failures(exchanges)).toHaveLength(1);
      expect(failures(exchanges)).not.toContain('waiting');
    });

    it("shows a waiting message's own failure on that message", () => {
      const read = { type: 'CodingAgentInputRead', id: 'read', input_event_id: 'old', started_turn: true };
      const exchanges = fold([
        message('old'), read, message('waiting'), message('after'), late('old'), failed('waiting', 'refused'),
      ]);
      expect(failures(exchanges)).toEqual(['old', 'waiting']);
      expect(exchangeError(exchanges.find(ex => ex.userEvent._eventId === 'waiting')!)?.message).toBe('refused');
    });

    it("shows a newer run's own failure on the newer turn", () => {
      const exchanges = fold([message('old'), requested('r1'), started('c1', 'r1'), late('old'), failed('r1')]);
      expect(failures(exchanges)).toEqual(['old', 'c1']);
    });
  });
}

describe('a late run failure', () => {
  it('stands on its own row while its turn is not loaded', () => {
    const exchanges = reloaded([started('new', 'again'), late('older'), text('working')], true);
    expect(failures(exchanges)).toEqual(['late-older']);
    expect(exchanges[0].steps.map(({ event }) => event.type)).toEqual(['CodingAgentTextStreamed']);
  });

  it("keeps the newer run's streamed text", () => {
    const thread = liveThread();
    thread.streamingBuffer = 'half a sentence';
    const { id, ...event } = late('old');
    handleEvent(new Map([['t1', thread]]), 't1', 1, event as unknown as ThreadEvent, at(1), id);
    expect(thread.streamingBuffer).toBe('half a sentence');
  });
});
