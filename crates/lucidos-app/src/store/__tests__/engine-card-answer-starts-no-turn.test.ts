import { describe, expect, it } from 'vitest';
import { computeExchanges, type ThreadEvent } from '../thread-events';
import { exchangeStatus } from '../thread-events/exchange-render';
import { wakesNoAgent } from '../thread-events/thread-event-types';
import { makeThreadState } from './thread-events-helpers';

const OPENED = 'evt-review-opened';
const at = (s: number) => `2026-06-01T00:00:${String(s).padStart(2, '0')}Z`;

interface CardKind { action?: string; prepared?: string; wakesThread?: boolean }

function card(id: string, { action = 'run-batch', prepared, wakesThread }: CardKind): ThreadEvent {
  return {
    type: 'UserQuestionAsked',
    tool_use_id: id,
    cc_session_id: '',
    question: `Choose grants for ${id}`,
    options: [{ id: 'Bash(curl:*)', label: 'curl' }],
    multi_select: true,
    permission_request: { action, choices: {}, ...(prepared ? { prepared } : {}), wakes_thread: wakesThread },
    request_event_id: OPENED,
    channel: 'chat',
    created: at(1),
  } as unknown as ThreadEvent;
}

function reviewThread(kind: CardKind) {
  const thread = makeThreadState(new Map<number, ThreadEvent>([
    [1, { type: 'MessageReceived', text: 'Review trigger grants', channel: 'chat', _eventId: OPENED, created: at(1) } as unknown as ThreadEvent],
    [2, { type: 'ResponseGenerated', text: 'Category grants ended.', request_event_id: OPENED, channel: 'chat', created: at(1) } as unknown as ThreadEvent],
    [3, card('first', kind)],
    [4, card('second', kind)],
    [5, {
      type: 'UserQuestionAnswered',
      tool_use_id: 'first',
      answer: { kind: 'MultiSelected', option_ids: ['Bash(curl:*)'] },
      quiet: !kind.wakesThread,
      channel: 'chat',
      created: at(9),
    } as unknown as ThreadEvent],
  ]));
  thread.meta = { ...thread.meta, status: 'waiting_for_user_answer' };
  return thread;
}

function rows(kind: CardKind = {}) {
  const exchanges = computeExchanges(reviewThread(kind));
  return exchanges.map((exchange, i) => ({
    card: (exchange.userEvent as { tool_use_id?: string }).tool_use_id ?? exchange.userEvent.type,
    status: exchangeStatus(exchange, '', i === exchanges.length - 1, false, false, false, true),
  }));
}

describe('answering an engine card', () => {
  it('keeps the card in place, settled, under the card still waiting', () => {
    expect(rows()).toEqual([
      { card: 'MessageReceived', status: 'done' },
      { card: 'first', status: 'done' },
      { card: 'second', status: 'awaiting-answer' },
    ]);
  });

  it('treats an opt-in engine card as the start of a turn', () => {
    expect(rows({ wakesThread: true }).slice(-1)[0]).toEqual({ card: 'first', status: 'pending' });
  });

  it('still resumes the turn for a card an agent prepared', () => {
    expect(rows({ prepared: 'toolu-1' }).slice(-1)[0]).toEqual({ card: 'first', status: 'pending' });
  });

  it('still resumes the turn for an engine step card, whose answer runs the step', () => {
    expect(rows({ action: 'harden' }).slice(-1)[0]).toEqual({ card: 'first', status: 'pending' });
  });

  it('keeps a parked intent trigger card streaming while the resumed run executes', () => {
    const fireId = 'evt-trigger-fire';
    const cardId = 'permission-request:parked-intent';
    const parkedCard = {
      type: 'UserQuestionAsked',
      tool_use_id: cardId,
      cc_session_id: '',
      question: 'Let "Keep prices current" run `Bash(psql:*)`?',
      options: [
        { id: 'opt-0', label: 'Allow once' },
        { id: 'opt-1', label: 'Always allow' },
        { id: 'opt-2', label: 'Always deny' },
        { id: 'opt-3', label: "Don't allow" },
      ],
      multi_select: false,
      permission_request: {
        action: 'run-batch',
        holds_a_turn: true,
        choices: {
          'opt-0': { kind: 'grant', holder: { kind: 'thread', thread_id: 't1' }, lifetime: 'once' },
          'opt-1': { kind: 'grant', holder: { kind: 'trigger', trigger_id: 'tr1' }, lifetime: 'once' },
          'opt-2': { kind: 'refuse_standing' },
          'opt-3': { kind: 'refuse' },
        },
        batch: {
          digest: 'd1',
          items: [{
            kind: 'trigger_program_grant',
            trigger_id: 'tr1',
            definition_digest: 'def1',
            pattern: 'Bash(psql:*)',
            run_thread_id: 't1',
          }],
        },
      },
      channel: 'trigger',
      created: at(2),
    } as unknown as Extract<ThreadEvent, { type: 'UserQuestionAsked' }>;
    expect(wakesNoAgent(parkedCard)).toBe(false);

    const thread = makeThreadState(new Map<number, ThreadEvent>([
      [1, { type: 'TriggerStarted', prompt: 'Check prices', channel: 'trigger', _eventId: fireId, created: at(1) } as unknown as ThreadEvent],
      [2, { type: 'ToolCalled', name: 'run_bash', description: 'Running: psql...', request_event_id: fireId, channel: 'trigger', _eventId: 'tc-1', created: at(1) } as unknown as ThreadEvent],
      [3, { type: 'ToolResult', name: 'run_bash', result: 'Blocked', success: false, outcome: 'error', request_event_id: fireId, tool_called_event_id: 'tc-1', channel: 'trigger', created: at(2) } as unknown as ThreadEvent],
      [4, parkedCard],
      [5, { type: 'UserQuestionAnswered', tool_use_id: cardId, answer: { kind: 'Selected', option_id: 'opt-1' }, quiet: false, channel: 'trigger', created: at(5) } as unknown as ThreadEvent],
      [6, { type: 'ToolCalled', name: 'run_bash', description: 'Running: psql...', request_event_id: fireId, channel: 'trigger', _eventId: 'tc-2', created: at(6) } as unknown as ThreadEvent],
      [7, { type: 'ToolResult', name: 'run_bash', result: 'ok', success: true, outcome: 'success', request_event_id: fireId, tool_called_event_id: 'tc-2', channel: 'trigger', created: at(7) } as unknown as ThreadEvent],
      [8, { type: 'ToolCalled', name: 'run_bash', description: 'Running: python3...', request_event_id: fireId, channel: 'trigger', _eventId: 'tc-3', created: at(8) } as unknown as ThreadEvent],
    ]));
    thread.meta = { ...thread.meta, status: 'running' };
    const exchanges = computeExchanges(thread);
    const last = exchanges[exchanges.length - 1];
    expect(exchangeStatus(last, '', true, false, false, false, false, false, true)).toBe('streaming');

    thread.events.set(9, { type: 'ResponseGenerated', text: 'All good.', request_event_id: fireId, channel: 'trigger', created: at(10) } as unknown as ThreadEvent);
    thread.meta = { ...thread.meta, status: 'idle' };
    const settled = computeExchanges(thread);
    expect(exchangeStatus(settled[settled.length - 1], '', true, false, false, true, false, false, false)).toBe('done');
  });

  it('still treats a failed script fire grant card (with queue_entry_id) as waking no agent in its thread', () => {
    const scriptCard = {
      type: 'UserQuestionAsked',
      tool_use_id: 'permission-request:script',
      cc_session_id: '',
      question: 'Let script run `Bash(curl:*)`?',
      options: [{ id: 'opt-0', label: 'Grant and run again' }],
      multi_select: false,
      permission_request: {
        action: 'run-batch',
        holds_a_turn: true,
        choices: { 'opt-0': { kind: 'grant', holder: { kind: 'thread', thread_id: 't1' }, lifetime: 'once' } },
        batch: {
          digest: 'd2',
          items: [{
            kind: 'trigger_program_grant',
            trigger_id: 'tr1',
            definition_digest: 'def1',
            pattern: 'Bash(curl:*)',
            queue_entry_id: 'q-123',
            run_thread_id: 't1',
          }],
        },
      },
      channel: 'trigger',
      created: at(2),
    } as unknown as Extract<ThreadEvent, { type: 'UserQuestionAsked' }>;
    expect(wakesNoAgent(scriptCard)).toBe(true);
  });
});
