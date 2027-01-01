import { expect, it } from 'vitest';
import { ev, heard, said } from './call-fixtures';
import { groupIntoExchanges, type StoredEvent } from '../thread-events';

it('keeps each spoken request above its reply when the doer reads it later', () => {
  const session_id = 'sess-1';
  const request_event_id = 'original';
  const delegate = (seq: number, id: string) =>
    ev(seq, { type: 'WorkDelegated', session_id, reason: 'Check the list', _eventId: id });
  const call = (seq: number) =>
    ev(seq, { type: 'ToolCalled', name: 'read_file', args: {}, request_event_id });
  const result = (seq: number) =>
    ev(seq, { type: 'ToolResult', name: 'read_file', result: 'ok', request_event_id });
  const inject = (seq: number, injected_message_id: string, text: string) =>
    ev(seq, { type: 'PromptInjected', mode: 'human', text, injected_message_id, request_event_id });

  const events = new Map<number, StoredEvent>([
    ev(1, { type: 'VoiceSessionStarted', session_id }),
    heard(2, 'Check my list.'),
    said(3, 'One moment.'),
    heard(4, 'Yes.'),
    said(5, 'Which list?'),
    heard(6, 'Groceries.'),
    delegate(7, request_event_id),
    said(8, 'Checking.'),
    heard(9, 'The weekly one.'),
    delegate(10, 'clarification'),
    said(11, 'Understood.'),
    call(12), result(13), inject(14, 'clarification', 'The weekly one.'),
    call(15), result(16), call(17),
    heard(18, 'Start a separate check.'),
    delegate(19, 'next'),
    said(20, 'I will start that now.'),
    result(21), inject(22, 'next', 'Start a separate check.'),
  ]);

  const exchanges = groupIntoExchanges(events);
  const rows = exchanges.flatMap(e => [e.userSeq, ...e.steps.map(s => s.seq)]);
  expect(rows.filter(seq => [9, 11, 18, 20].includes(seq))).toEqual([9, 11, 18, 20]);
  for (const [spoken, injection] of [[9, 14], [18, 22]]) {
    expect(exchanges.find(e => e.userSeq === spoken)?.steps.map(s => s.seq)).toContain(injection);
  }
});
