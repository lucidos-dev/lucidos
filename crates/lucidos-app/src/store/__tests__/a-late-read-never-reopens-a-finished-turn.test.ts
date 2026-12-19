import { describe, it, expect } from 'vitest';
import { makeThreadState } from './thread-events-helpers';
import {
  computeExchanges,
  groupIntoExchanges,
  handleEvent,
  renderOrderViolations,
  type ThreadEvent,
} from '../thread-events';

const at = (n: number) =>
  new Date(Date.UTC(2026, 11, 5, 4, 0, 0, 0) + n * 1000).toISOString();

const cc = { channel: 'claude_code' } as const;
const childDone = (child: string) =>
  ({ type: 'ChildThreadCompleted', child_thread_id: child, status: 'success', ...cc }) as unknown as ThreadEvent;

const childReportTakenMidTurnThenReadDuringTheNextFollowUp: ThreadEvent[] = [
  childDone('child-a'),
  { type: 'CodingAgentInputRead', input_event_id: 'evt-1', ...cc } as ThreadEvent,
  { type: 'CodingAgentToolCalled', name: 'Bash', args: { command: 'make lint' }, tool_use_id: 'tu1', ...cc } as ThreadEvent,
  childDone('child-b'),
  { type: 'ChildReportTaken', input_event_id: 'evt-4' } as unknown as ThreadEvent,
  { type: 'CodingAgentToolResult', name: 'Bash', result: 'ok', tool_use_id: 'tu1', ...cc } as ThreadEvent,
  { type: 'ResponseGenerated', text: 'Both rule checks are on main.', ...cc } as ThreadEvent,
  { type: 'CodingAgentIdled', ...cc } as ThreadEvent,
  { type: 'MessageReceived', text: 'Henlo', mode: 'human', ...cc } as ThreadEvent,
  { type: 'CodingAgentInputRead', input_event_id: 'evt-9', ...cc } as ThreadEvent,
  { type: 'CodingAgentToolCalled', name: 'Bash', args: { command: 'git log' }, tool_use_id: 'tu2', ...cc } as ThreadEvent,
  { type: 'CodingAgentToolResult', name: 'Bash', result: 'ok', tool_use_id: 'tu2', ...cc } as ThreadEvent,
  { type: 'CodingAgentInputRead', input_event_id: 'evt-4', ...cc } as ThreadEvent,
  { type: 'ResponseGenerated', text: 'Henlo! Since you last heard from me...', ...cc } as ThreadEvent,
  { type: 'CodingAgentIdled', ...cc } as ThreadEvent,
];

function replay() {
  const thread = makeThreadState();
  thread.meta.channel = 'claude_code';
  const threads = new Map([['thread-1', thread]]);
  childReportTakenMidTurnThenReadDuringTheNextFollowUp.forEach((event, i) => handleEvent(threads, 'thread-1', i + 1, event, at(i + 1), `evt-${i + 1}`));
  return thread;
}

const isHenlo = (row: { userEvent: ThreadEvent }) =>
  row.userEvent.type === 'MessageReceived' && row.userEvent.text === 'Henlo';

describe('a late read of an input whose turn already ran', () => {
  it('keeps the follow-up below every earlier exchange', () => {
    const rows = computeExchanges(replay());
    expect(rows.findIndex(isHenlo)).toBe(rows.length - 1);
    expect(renderOrderViolations(rows)).toEqual([]);
  });

  it('leaves the follow-up its own reply', () => {
    const henlo = computeExchanges(replay()).find(isHenlo)!;
    const replies = henlo.steps.filter(({ event }) => event.type === 'ResponseGenerated');
    expect(replies.map(({ event }) => (event as { text: string }).text)).toEqual([
      'Henlo! Since you last heard from me...',
    ]);
    expect(henlo.continuationMoved).toBeFalsy();
  });

  it('leaves the live turn where it is when an input is read again', () => {
    const thread = makeThreadState();
    thread.meta.channel = 'claude_code';
    const threads = new Map([['thread-1', thread]]);
    const events: ThreadEvent[] = [
      { type: 'MessageReceived', text: 'Start', mode: 'human', ...cc } as ThreadEvent,
      { type: 'CodingAgentInputRead', input_event_id: 'evt-1', ...cc } as ThreadEvent,
      { type: 'CodingAgentToolCalled', name: 'Bash', args: { command: 'ls' }, tool_use_id: 'tu1', ...cc } as ThreadEvent,
      { type: 'MessageReceived', text: 'First', mode: 'human', ...cc } as ThreadEvent,
      { type: 'MessageReceived', text: 'Second', mode: 'human', ...cc } as ThreadEvent,
      { type: 'CodingAgentToolResult', name: 'Bash', result: 'ok', tool_use_id: 'tu1', ...cc } as ThreadEvent,
      { type: 'CodingAgentInputRead', input_event_id: 'evt-4', ...cc } as ThreadEvent,
      { type: 'CodingAgentInputRead', input_event_id: 'evt-5', ...cc } as ThreadEvent,
      { type: 'CodingAgentToolCalled', name: 'Bash', args: { command: 'pwd' }, tool_use_id: 'tu2', ...cc } as ThreadEvent,
      { type: 'CodingAgentInputRead', input_event_id: 'evt-4', ...cc } as ThreadEvent,
      { type: 'ResponseGenerated', text: 'Both done.', ...cc } as ThreadEvent,
    ];
    events.forEach((event, i) => handleEvent(threads, 'thread-1', i + 1, event, at(i + 1), `evt-${i + 1}`));
    const rows = computeExchanges(thread);
    const second = rows.find(row => row.userEvent.type === 'MessageReceived' && row.userEvent.text === 'Second')!;
    expect(second.continuationMoved).toBeFalsy();
    expect(second.steps.map(({ event }) => event.type)).toContain('ResponseGenerated');
    expect(renderOrderViolations(rows)).toEqual([]);
  });

  it('folds the same incrementally as from scratch', () => {
    const thread = replay();
    expect(computeExchanges(thread)).toEqual(groupIntoExchanges(new Map(thread.events)));
  });
});
