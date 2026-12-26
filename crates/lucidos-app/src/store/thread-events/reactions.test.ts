import { describe, expect, it } from 'vitest';
import { drawsInitiatorPanel, exchangeResponseEvents, exchangeStatus, groupIntoExchanges, type StoredEvent } from '../thread-events';

function turn(...events: StoredEvent[]) {
  return groupIntoExchanges(new Map(events.map((event, i) => [i + 1, event])))[0];
}

const message = { type: 'MessageReceived', text: 'Thanks', _eventId: 'start' } as const;
const reaction = {
  type: 'ReactionAdded', target: { side: 'message', turn_event_id: 'start' },
  emoji: '👍', reactor: { type: 'agent', thread_id: 'thread' }, wakes: false, request_id: 'request',
} as const;

describe('reaction turns', () => {
  it('keeps the answer without drawing a synthetic message', () => {
    const exchange = turn({ ...message, reaction_event_id: 'reaction' }, { type: 'TextStreamed', text: 'Hello' });
    expect(drawsInitiatorPanel(exchange)).toBe(false);
    expect(exchangeResponseEvents(exchange, true, false)).toContainEqual(expect.objectContaining({ md: 'Hello' }));
  });

  it.each([reaction, { type: 'ReactionJoined', reaction_event_id: 'id', request_id: 'retry', actor: { kind: 'agent' } } as const])('finishes with no panel for $type', event => {
    const exchange = turn(message, { type: 'ToolCalled', name: 'react', args: {} }, event, { type: 'ResponseGenerated' });
    expect(exchangeStatus(exchange, '', true)).toBe('done');
    expect(exchangeResponseEvents(exchange, true, false)).toEqual([]);
  });

  it('does not let a user reaction hide a genuinely empty reply', () => {
    const exchange = turn(message, { ...reaction, reactor: { type: 'human', device_id: 'phone' } }, { type: 'ResponseGenerated' });
    expect(exchangeResponseEvents(exchange, true, false)).toContainEqual({ type: 'empty' });
  });
});
