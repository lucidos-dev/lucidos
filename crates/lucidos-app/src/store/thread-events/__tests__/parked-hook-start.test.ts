import { describe, expect, it } from 'vitest';
import { computeExchanges, groupIntoExchanges, handleEvent } from '../exchange-grouping';
import type { StoredEvent } from '../thread-event-types';
import type { ThreadState } from '../../thread-events';

const starter = { type: 'MessageReceived', text: 'Fix the header', user_image_hashes: ['image'] } as const;
const parked: StoredEvent = {
  type: 'HookStartParked', starter_id: 'starter', starter, _eventId: 'parked',
};
const card: StoredEvent = {
  type: 'UserQuestionAsked', tool_use_id: 'card', cc_session_id: '', question: 'Which project?',
  multi_select: false, _eventId: 'card',
  hook_input: { starter_id: 'starter', hook: 'team', argument: 'team', label: 'Which project?', choices: [], choices_timeout_secs: 1 },
};

describe('parked hook starts', () => {
  it('shows the opening message before the question and keeps its anchor after admission', () => {
    const events = new Map<number, StoredEvent>([[1, parked], [2, card]]);
    expect(groupIntoExchanges(events).map(exchange => exchange.userEvent._eventId)).toEqual(['starter', 'card']);

    events.set(3, { ...starter, user_image_hashes: ['image'], _eventId: 'starter' });
    const response: StoredEvent = { type: 'ResponseGenerated', text: 'Ready', request_event_id: 'starter' };
    events.set(4, response);
    const exchanges = groupIntoExchanges(events);
    expect(exchanges.map(exchange => exchange.userEvent._eventId)).toEqual(['starter', 'card']);
    expect(exchanges[0].userEvent).toMatchObject(starter);
    expect(exchanges[0].steps).toEqual([]);
    expect(exchanges[1].steps.map(step => step.event)).toContain(response);
  });

  it('retires the optimistic message as soon as the durable starter arrives', () => {
    const thread = {
      meta: {},
      events: new Map(),
      streamingBuffer: '',
      pendingUserMessages: [{ eventId: 'starter', text: starter.text }],
    } as unknown as ThreadState;
    const threads = new Map([['thread', thread]]);

    const result = handleEvent(threads, 'thread', 1, parked, '2026-01-01T00:00:00Z', 'parked');

    expect(result.clearedPendingUserMessage).toBe(true);
    expect(thread.pendingUserMessages).toEqual([]);
    expect(groupIntoExchanges(thread.events).map(exchange => exchange.userEvent._eventId)).toEqual(['starter']);
  });

  it('replays a backfilled starter ahead of the original card', () => {
    const events = new Map<number, StoredEvent>([
      [1, { ...card, created: '2026-01-01T00:00:00.123456Z' }],
      [2, { ...parked, created: '2026-01-01T00:00:00.123455Z' }],
    ]);
    expect(groupIntoExchanges(events).map(exchange => exchange.userEvent._eventId)).toEqual(['starter', 'card']);
  });

  it('preserves the starter after cancellation', () => {
    const failed: StoredEvent = { type: 'ResponseFailed', _eventId: 'starter', error: 'Canceled' };
    const removed: StoredEvent = {
      type: 'QueuedMessageRemoved', removed_message_id: 'starter', restore_to_compose: false,
    };
    const thread = {
      meta: {},
      events: new Map<number, StoredEvent>([[1, parked], [2, card], [3, failed], [4, removed]]),
      pendingUserMessages: [],
    } as unknown as ThreadState;
    const [exchange, question] = computeExchanges(thread);
    expect(exchange.userEvent).toMatchObject(starter);
    expect(exchange.steps).toEqual([]);
    expect(question.steps.map(step => step.event)).toContain(failed);
  });
});
