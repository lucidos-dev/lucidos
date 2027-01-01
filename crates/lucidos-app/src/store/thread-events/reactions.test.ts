import { describe, expect, it } from 'vitest';
import { drawsInitiatorPanel, exchangeReplyEventId, exchangeResponseEvents, exchangeStatus, groupIntoExchanges, type StoredEvent } from '../thread-events';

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

  it('finishes with no empty panel when a reaction wake ends silently', () => {
    const exchange = turn({ ...message, reaction_event_id: 'reaction' }, { type: 'ResponseGenerated' });
    expect(exchangeStatus(exchange, '', true)).toBe('done');
    expect(exchangeResponseEvents(exchange, true, false)).toEqual([]);
  });

  it('does not let a user reaction hide a genuinely empty reply', () => {
    const exchange = turn(message, { ...reaction, reactor: { type: 'human', device_id: 'phone' } }, { type: 'ResponseGenerated' });
    expect(exchangeResponseEvents(exchange, true, false)).toContainEqual({ type: 'empty' });
  });
});

describe('the reply a reaction names', () => {
  const text = (id: string, value: string, extra = {}) =>
    ({ type: 'CodingAgentTextStreamed', text: value, _eventId: id, ...extra }) as StoredEvent;

  it('belongs to the panel that shows it when a message splits the turn', () => {
    const events: StoredEvent[] = [
      message,
      { type: 'TextStreamed', text: 'Early', _eventId: 'early', request_event_id: 'start' },
      { type: 'MessageReceived', text: 'Also this', _eventId: 'second', request_event_id: 'start' },
      { type: 'PromptInjected', text: 'Also this', _eventId: 'injected', injected_message_id: 'second', request_event_id: 'start', mode: 'human' },
      { type: 'TextStreamed', text: 'Late', _eventId: 'late', request_event_id: 'start' },
    ] as StoredEvent[];
    const panels = groupIntoExchanges(new Map(events.map((event, i) => [i + 1, event])));
    expect(panels.map(panel => [panel.userEvent._eventId, exchangeReplyEventId(panel)]))
      .toEqual([['start', 'early'], ['second', 'late']]);
  });

  it('is the newest visible text, progress notes included', () => {
    const note = text('note', 'Checking', { progress_note: true });
    expect(exchangeReplyEventId(turn(message, note))).toBe('note');
    expect(exchangeReplyEventId(turn(message, note, text('answer', 'Done')))).toBe('answer');
    expect(exchangeReplyEventId(turn(message, text('answer', 'Done'), text('blank', ' \n'), text('nested', 'Hidden', { parent_tool_use_id: 'tool' })))).toBe('answer');
  });

  it('is the completion when a quiet answer is saved only there', () => {
    const quiet = [message, { type: 'UserQuestionAnswered', quiet: true, tool_use_id: 'q', _eventId: 'answered' },
      { type: 'ResponseGenerated', text: 'Noted', _eventId: 'completion' }] as StoredEvent[];
    expect(exchangeReplyEventId(turn(...quiet))).toBe('completion');
  });

  it('skips the streamed copy of a failure the panel hides', () => {
    const failure = { type: 'ResponseFailed', error: 'API Error: lost' } as StoredEvent;
    const echo = text('echo', '\n\nAPI Error: lost');
    expect(exchangeReplyEventId(turn(message, text('prose', 'Reading'), echo, failure))).toBe('prose');
    expect(exchangeReplyEventId(turn(message, echo, failure))).toBeUndefined();
  });

  it('is absent until text is saved', () => {
    expect(exchangeReplyEventId(turn(message))).toBeUndefined();
  });
});
