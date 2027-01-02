import { describe, expect, it } from 'vitest';
import { isMeaningfulText } from '../event-rendering';
import { drawsInitiatorPanel, exchangeResponseEvents, exchangeStatus, groupIntoExchanges, type Exchange, type StoredEvent } from '../thread-events';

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

const messageIds = (exchange: Exchange) => exchangeResponseEvents(exchange)
  .flatMap(event => (event.type === 'text' && event.message && isMeaningfulText(event) ? [event.message.ids] : []));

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
    expect(panels.map(panel => [panel.userEvent._eventId, messageIds(panel)]))
      .toEqual([['start', [['early']]], ['second', [['late']]]]);
  });

  it('lists every visible text of the message, progress notes included', () => {
    const note = text('note', 'Checking', { progress_note: true });
    expect(messageIds(turn(message, note))).toEqual([['note']]);
    expect(messageIds(turn(message, note, text('answer', 'Done')))).toEqual([['note', 'answer']]);
    expect(messageIds(turn(message, text('answer', 'Done'), text('blank', ' \n'), text('nested', 'Hidden', { parent_tool_use_id: 'tool' })))).toEqual([['answer']]);
  });

  it('stays apart when a retry that worked replaces the failed step between two texts', () => {
    const say = (id: string) => ({ type: 'TextStreamed', text: id, _eventId: id });
    const call = (id: string) => ({ type: 'ToolCalled', name: 'web_search', args: {}, _eventId: id });
    const result = (id: string, outcome: string, retry_of_tool_called_event_id?: string) => ({
      type: 'ToolResult', name: 'web_search', outcome, success: outcome === 'success', result: 'x', _eventId: `${id}-result`,
      tool_called_event_id: id, ...(retry_of_tool_called_event_id && { retry_of_tool_called_event_id }),
    });
    const before = [message, say('a'), call('failed'), result('failed', 'error'), say('b'), call('again')] as StoredEvent[];
    expect(messageIds(turn(...before))).toEqual([['a'], ['b']]);
    expect(messageIds(turn(...before, result('again', 'success', 'failed') as StoredEvent))).toEqual([['a'], ['b']]);
  });

  it('is the completion when a quiet answer is saved only there', () => {
    const quiet = [message, { type: 'UserQuestionAnswered', quiet: true, tool_use_id: 'q', _eventId: 'answered' },
      { type: 'ResponseGenerated', text: 'Noted', _eventId: 'completion' }] as StoredEvent[];
    expect(messageIds(turn(...quiet))).toEqual([['completion']]);
  });

  it('skips the streamed copy of a failure the panel hides', () => {
    const failure = { type: 'ResponseFailed', error: 'API Error: lost' } as StoredEvent;
    const echo = text('echo', '\n\nAPI Error: lost');
    expect(messageIds(turn(message, text('prose', 'Reading'), echo, failure))).toEqual([['prose']]);
    expect(messageIds(turn(message, echo, failure))).toEqual([]);
  });

  it('is absent until text is saved', () => {
    expect(messageIds(turn(message))).toEqual([]);
  });
});

describe('two messages drawn apart', () => {
  const chat = [
    message,
    { type: 'TextStreamed', text: 'One', _eventId: 'one' },
    { type: 'ThoughtStreamed', text: '', _eventId: 'thought' },
    { type: 'TextStreamed', text: 'Two', _eventId: 'two' },
    { type: 'ToolCalled', name: 'search', args: {}, _eventId: 'call' },
    { type: 'TextStreamed', text: 'Three', _eventId: 'three' },
  ] as StoredEvent[];
  const codingAgent = [
    message,
    { type: 'CodingAgentTextStreamed', text: 'One', _eventId: 'one' },
    { type: 'CodingAgentPromptSent', _eventId: 'prompt' },
    { type: 'CodingAgentTextStreamed', text: 'Two', _eventId: 'two' },
    { type: 'CodingAgentToolCalled', name: 'Read', args: {}, tool_use_id: 'tool', _eventId: 'call' },
    { type: 'CodingAgentTextStreamed', text: 'Three', _eventId: 'three' },
  ] as StoredEvent[];
  const promptMovesThePendingStep = [
    message,
    { type: 'CodingAgentTextStreamed', text: 'One', _eventId: 'one' },
    { type: 'CodingAgentPromptSent', _eventId: 'prompt' },
    { type: 'CodingAgentTextStreamed', text: ' ', _eventId: 'blank' },
    { type: 'CodingAgentPromptSent', _eventId: 'again' },
    { type: 'CodingAgentTextStreamed', text: 'Two', _eventId: 'two' },
  ] as StoredEvent[];

  it.each([
    ['chat', chat, ['one', 'two', 'three']],
    ['a coding-agent thread', codingAgent, ['one', 'two', 'three']],
    ['a coding-agent thread whose prompt lifts the step', promptMovesThePendingStep, ['one', 'two']],
  ])('never merge in %s', (_where, events, all) => {
    for (let end = 1; end <= events.length; end++) {
      const seen = events.slice(0, end).map(event => event._eventId!).filter(id => all.includes(id));
      expect(messageIds(turn(...events.slice(0, end)))).toEqual(seen.map(id => [id]));
    }
  });
});
