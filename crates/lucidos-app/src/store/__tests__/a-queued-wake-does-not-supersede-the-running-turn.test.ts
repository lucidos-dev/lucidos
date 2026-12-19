import { describe, it, expect } from 'vitest';
import {
  exchangeStatus,
  groupIntoExchanges,
  queuedFollowupRun,
  type StoredEvent,
  type ThreadEvent,
} from '../thread-events';

const WAKE_ORIGIN = {
  kind: 'engine' as const,
  reason: {
    kind: 'event_wait' as const,
    outcome: 'delivered' as const,
    watched: ['MainCheckPassed'],
    wait_reason: 'later findings on this repair',
  },
};

function ev(seq: number, event: ThreadEvent, created: string, id?: string): readonly [number, StoredEvent] {
  return [seq, { ...event, created, ...(id ? { _eventId: id } : {}) } as StoredEvent] as const;
}

describe('a queued event-wait wake does not supersede the running turn', () => {
  const beforeWakeRead: readonly (readonly [number, StoredEvent])[] = [
    ev(1, { type: 'MessageReceived', text: 'Fix the flake', channel: 'claude_code' }, '2026-12-05T12:04:34Z', 'msg-1'),
    ev(2, { type: 'CodingAgentInputRead', input_event_id: 'msg-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T12:04:35Z'),
    ev(3, {
      type: 'UserQuestionAsked',
      tool_use_id: 'ask-1',
      cc_session_id: 's1',
      channel: 'claude_code',
      question: 'How should we proceed?',
      options: [
        { id: 'opt-0', label: 'Land a stall diagnostic' },
        { id: 'opt-1', label: 'Stop, no change' },
      ],
    }, '2026-12-05T12:54:50Z', 'q-1'),
    ev(4, {
      type: 'EventWaitDelivered',
      wait_id: 'w-1',
      event_id: 'mc-1',
      event_type: 'MainCheckPassed',
      payload: {},
      matched_index: 1,
    } as ThreadEvent, '2026-12-05T12:58:16Z', 'del-1'),
    ev(5, {
      type: 'PromptInjected',
      mode: 'agent',
      text: 'An event you subscribed to has arrived.',
      origin: WAKE_ORIGIN,
      delivered_event_id: 'del-1',
    } as ThreadEvent, '2026-12-05T12:58:16.500Z', 'wake-1'),
    ev(6, {
      type: 'UserQuestionAnswered',
      tool_use_id: 'ask-1',
      channel: 'claude_code',
      answer: { kind: 'Selected', option_id: 'opt-0' },
    }, '2026-12-05T13:45:38Z', 'ans-1'),
    ev(7, { type: 'CodingAgentPromptSent', text: '', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:45:39Z'),
    ev(8, { type: 'ContinuationRequested', reason: 'answered_after_idle', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:45:39.100Z', 'cont-1'),
    ev(9, { type: 'SessionStarted', channel: 'claude_code', request_event_id: 'cont-1' } as ThreadEvent, '2026-12-05T13:45:45Z'),
    ev(10, { type: 'CodingAgentSettingsChanged', model: 'test-model', channel: 'claude_code', request_event_id: 'cont-1' } as ThreadEvent, '2026-12-05T13:45:50Z'),
    ev(11, { type: 'CodingAgentInputRead', input_event_id: 'cont-1', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:45:53Z'),
  ];

  it('keeps activeIndex on the running answered question card until CodingAgentInputRead reads the wake', () => {
    const exchanges = groupIntoExchanges(new Map(beforeWakeRead));
    const card = exchanges.findIndex(ex => ex.userEvent.type === 'UserQuestionAsked');
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');
    expect(card).toBeGreaterThan(-1);
    expect(wake).toBeGreaterThan(card);

    const run = queuedFollowupRun(exchanges, true, true);
    expect(run.activeIndex).toBe(card);
    expect(run.queuedOrder).toEqual([]);

    expect(exchangeStatus(exchanges[card], '', card === run.activeIndex, false, true, false, false))
      .toBe('coding-agent-working');
    expect(exchangeStatus(exchanges[wake], '', wake === run.activeIndex, false, true, false, false))
      .toBe('done');
  });

  it('hands activeIndex to the wake once CodingAgentInputRead marks it read', () => {
    const exchanges = groupIntoExchanges(new Map([
      ...beforeWakeRead,
      ev(12, { type: 'CodingAgentInputRead', input_event_id: 'wake-1', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:46:07Z'),
    ]));
    const card = exchanges.findIndex(ex => ex.userEvent.type === 'UserQuestionAsked');
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');

    const run = queuedFollowupRun(exchanges, true, true);
    expect(run.activeIndex).toBe(wake);
    expect(exchangeStatus(exchanges[card], '', card === run.activeIndex, false, true, false, false))
      .toBe('interrupted');
    expect(exchangeStatus(exchanges[wake], '', wake === run.activeIndex, false, true, false, false))
      .toBe('pending');
  });

  it('gives an event-wait wake activeIndex when it wakes an idle coding-agent thread', () => {
    const exchanges = groupIntoExchanges(new Map([
      ev(1, { type: 'MessageReceived', text: 'Watch main', channel: 'claude_code' }, '2026-12-05T12:00:00Z', 'msg-1'),
      ev(2, { type: 'CodingAgentInputRead', input_event_id: 'msg-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T12:00:01Z'),
      ev(3, { type: 'ResponseGenerated', text: 'Waiting.' }, '2026-12-05T12:00:05Z'),
      ev(4, { type: 'CodingAgentIdled', channel: 'claude_code' } as ThreadEvent, '2026-12-05T12:00:06Z'),
      ev(5, {
        type: 'PromptInjected',
        mode: 'agent',
        text: 'MainCheckPassed arrived.',
        origin: WAKE_ORIGIN,
      } as ThreadEvent, '2026-12-05T12:05:00Z', 'wake-1'),
    ]));
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');

    const run = queuedFollowupRun(exchanges, true, true);
    expect(run.activeIndex).toBe(wake);
    expect(exchangeStatus(exchanges[wake], '', true, false, true, false, false)).toBe('pending');
  });

  it('gives an event-wait wake activeIndex when the prior turn parked on EventWaitStarted', () => {
    const exchanges = groupIntoExchanges(new Map([
      ev(1, { type: 'MessageReceived', text: 'Watch main', channel: 'claude_code' }, '2026-12-05T12:00:00Z', 'msg-1'),
      ev(2, {
        type: 'EventWaitStarted',
        wait_id: 'w-1',
        tool_use_id: 'tu-wait',
        on: [{ event_type: 'MainCheckPassed' }],
        reason: 'check',
        expires_at: '2026-12-05T13:00:00Z',
        watermark: 1,
      } as ThreadEvent, '2026-12-05T12:00:05Z'),
      ev(3, {
        type: 'PromptInjected',
        mode: 'agent',
        text: 'MainCheckPassed arrived.',
        origin: WAKE_ORIGIN,
      } as ThreadEvent, '2026-12-05T12:05:00Z', 'wake-1'),
    ]));
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');

    const run = queuedFollowupRun(exchanges, true, true);
    expect(run.activeIndex).toBe(wake);
  });

  it('keeps activeIndex on the running chat turn when an unread event-wait wake sits behind it', () => {
    const exchanges = groupIntoExchanges(new Map([
      ev(1, { type: 'MessageReceived', text: 'Start' }, '2026-12-05T12:00:00Z', 'msg-1'),
      ev(2, {
        type: 'UserQuestionAsked',
        tool_use_id: 'ask-1',
        cc_session_id: '',
        question: 'Proceed?',
        options: [{ id: 'opt-0', label: 'Yes' }],
      }, '2026-12-05T12:01:00Z', 'q-1'),
      ev(3, {
        type: 'PromptInjected',
        mode: 'agent',
        text: 'MainCheckPassed arrived.',
        origin: WAKE_ORIGIN,
      } as ThreadEvent, '2026-12-05T12:02:00Z', 'wake-1'),
      ev(4, {
        type: 'UserQuestionAnswered',
        tool_use_id: 'ask-1',
        answer: { kind: 'Selected', option_id: 'opt-0' },
      }, '2026-12-05T12:10:00Z', 'ans-1'),
      ev(5, { type: 'TextStreamed', text: 'Working on your answer...' }, '2026-12-05T12:10:02Z'),
    ]));
    const card = exchanges.findIndex(ex => ex.userEvent.type === 'UserQuestionAsked');
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');

    const run = queuedFollowupRun(exchanges, true, false);
    expect(run.activeIndex).toBe(card);
    expect(exchangeStatus(exchanges[card], '', true, false, false, false, false)).toBe('streaming');
    expect(exchangeStatus(exchanges[wake], '', false, false, false, false, false)).toBe('done');
  });

  it('gives an event-wait wake activeIndex on an idle chat thread even when a typed follow-up queues behind it', () => {
    const exchanges = groupIntoExchanges(new Map([
      ev(1, { type: 'MessageReceived', text: 'Start' }, '2026-12-05T12:00:00Z', 'msg-1'),
      ev(2, { type: 'ResponseGenerated', text: 'Done.' }, '2026-12-05T12:00:05Z'),
      ev(3, {
        type: 'PromptInjected',
        mode: 'agent',
        text: 'MainCheckPassed arrived.',
        origin: WAKE_ORIGIN,
      } as ThreadEvent, '2026-12-05T12:05:00Z', 'wake-1'),
      ev(4, { type: 'MessageReceived', text: 'And also check logs' }, '2026-12-05T12:05:01Z', 'msg-2'),
    ]));
    const wake = exchanges.findIndex(ex => ex.userEvent.type === 'PromptInjected');
    const followup = exchanges.findIndex(ex => ex.userEvent._eventId === 'msg-2');

    const run = queuedFollowupRun(exchanges, true, false);
    expect(run.activeIndex).toBe(wake);
    expect(run.queuedOrder).toEqual([followup]);
  });

  it('keeps a typed follow-up queued behind a chat turn that continues running after EventWaitStarted', () => {
    const exchanges = groupIntoExchanges(new Map([
      ev(1, { type: 'MessageReceived', text: 'Watch main and summarize' }, '2026-12-05T12:00:00Z', 'msg-1'),
      ev(2, {
        type: 'EventWaitStarted',
        wait_id: 'w-1',
        tool_use_id: 'tu-wait',
        on: [{ event_type: 'MainCheckPassed' }],
        reason: 'check',
        expires_at: '2026-12-05T13:00:00Z',
        watermark: 1,
      } as ThreadEvent, '2026-12-05T12:00:02Z'),
      ev(3, { type: 'ToolResult', name: 'await_event', result: 'Nothing is blocking: finish this turn', success: true } as ThreadEvent, '2026-12-05T12:00:03Z'),
      ev(4, { type: 'TextStreamed', text: 'I registered the wait and am wrapping up...' }, '2026-12-05T12:00:04Z'),
      ev(5, { type: 'MessageReceived', text: 'Also check the logs' }, '2026-12-05T12:00:05Z', 'msg-2'),
    ]));

    const run = queuedFollowupRun(exchanges, true, false);
    expect(run.activeIndex).toBe(0);
    expect(run.queuedOrder).toEqual([1]);
  });

  it('advances through two queued wakes with EventWaitDelivered records one by one as each is read', () => {
    const base: readonly (readonly [number, StoredEvent])[] = [
      ...beforeWakeRead.slice(0, 5),
      ev(5.2, {
        type: 'EventWaitDelivered',
        wait_id: 'w-2',
        event_id: 'mc-2',
        event_type: 'MainCheckPassed',
        payload: {},
        matched_index: 2,
      } as ThreadEvent, '2026-12-05T12:58:59Z', 'del-2'),
      ev(5.5, {
        type: 'PromptInjected',
        mode: 'agent',
        text: 'Second wake arrived.',
        origin: WAKE_ORIGIN,
        delivered_event_id: 'del-2',
      } as ThreadEvent, '2026-12-05T12:59:00Z', 'wake-2'),
      ...beforeWakeRead.slice(5),
    ];

    const beforeAny = groupIntoExchanges(new Map(base));
    const card = beforeAny.findIndex(ex => ex.userEvent.type === 'UserQuestionAsked');
    expect(queuedFollowupRun(beforeAny, true, true).activeIndex).toBe(card);

    const afterFirst = groupIntoExchanges(new Map([
      ...base,
      ev(12, { type: 'CodingAgentInputRead', input_event_id: 'wake-1', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:46:07Z'),
      ev(12.5, { type: 'CodingAgentTextStreamed', text: 'Handling first wake.', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:46:07.500Z'),
    ]));
    const wake1 = afterFirst.findIndex(ex => ex.userEvent._eventId === 'wake-1');
    const wake2 = afterFirst.findIndex(ex => ex.userEvent._eventId === 'wake-2');
    expect(queuedFollowupRun(afterFirst, true, true).activeIndex).toBe(wake1);
    expect(afterFirst[wake1].steps.map(s => s.event.type)).toContain('CodingAgentTextStreamed');
    expect(exchangeStatus(afterFirst[wake2], '', false, false, true, false, false)).toBe('done');

    const afterSecond = groupIntoExchanges(new Map([
      ...base,
      ev(12, { type: 'CodingAgentInputRead', input_event_id: 'wake-1', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:46:07Z'),
      ev(13, { type: 'CodingAgentInputRead', input_event_id: 'wake-2', request_event_id: 'cont-1', channel: 'claude_code' } as ThreadEvent, '2026-12-05T13:46:08Z'),
    ]));
    expect(queuedFollowupRun(afterSecond, true, true).activeIndex).toBe(wake2);
  });
});
