import { describe, expect, it } from 'vitest';
import type { ToolResultOutcome } from '../../generated/thread-event-wire';
import { makeThreadState } from '../__tests__/thread-events-helpers';
import { _applyEventRowsForTest } from '../actions/thread-loading';
import { exchangeResponseEvents, exchangeSteps, groupIntoExchanges, handleEvent, type ThreadEvent } from '../thread-events';

type ReplayEvent = { type: string; [key: string]: unknown };

const created = '2026-12-01T12:00:00Z';
const rateLimited = 'Rate-limited (HTTP 429)';
const search = { type: 'ToolCalled', name: 'web_search', description: 'Search for train times', args: { query: 'train times' } };
const lookup = { type: 'ToolCalled', name: 'http_request', description: 'Fetch from transit.example', args: { url: 'https://transit.example/times' } };
const bash = { type: 'CodingAgentToolCalled', name: 'Bash', tool_use_id: 'bash-1', description: 'Run command', args: { command: 'false' } };

function replay(reopened: boolean, ...events: ReplayEvent[]) {
  const thread = makeThreadState();
  const map = new Map([[thread.meta.id, thread]]);
  const messages: ReplayEvent[] = [{ type: 'MessageReceived', text: 'Find the train schedule' }, ...events];
  const rows = messages.map(({ type, result, args, ...fields }, index) => ({
    created,
    sequence: index + 1,
    event_id: `event-${index + 1}`,
    event_type: type,
    payload: {
      ...fields,
      ...(args !== undefined && { args_stripped: true }),
      ...(result !== undefined && (reopened || type === 'CodingAgentToolResult' ? { result_stripped: true } : { result })),
    },
  }));
  if (reopened) _applyEventRowsForTest(map, thread, rows);
  else for (const row of rows) {
    handleEvent(map, thread.meta.id, row.sequence, { type: row.event_type, ...row.payload } as ThreadEvent, row.created, row.event_id);
  }
  const [exchange] = groupIntoExchanges(thread.events);
  const steps = exchangeResponseEvents(exchange, false).filter(event => event.type === 'step');
  const identity = (step: { outcome: string; detail?: string; call_event_id?: string }) =>
    [step.call_event_id, step.outcome, step.detail];
  expect(exchangeSteps(exchange, false).map(identity)).toEqual(steps.map(identity));
  return steps;
}

function result(name: string, outcome: ToolResultOutcome, summary?: string, call = 'event-2') {
  return { type: 'ToolResult', name, outcome, success: outcome !== 'error', summary, result: 'tool payload', tool_called_event_id: call };
}

const failedLookup = result(lookup.name, 'error', rateLimited);
const recovery = (outcome: ToolResultOutcome, call = 'event-4', summary?: string) => ({
  ...result(lookup.name, outcome, summary, call),
  retry_of_tool_called_event_id: 'event-2',
});

describe.each([false, true])('tool result replay (reopened: %s)', reopened => {
  it('distinguishes results from a valid empty search', () => {
    expect(replay(reopened, search, result(search.name, 'success'))).toMatchObject([{ outcome: 'success' }]);
    expect(replay(reopened, search, result(search.name, 'empty', 'No search results found.')))
      .toMatchObject([{ outcome: 'empty', detail: 'No search results found.' }]);
  });

  it('shows a 429 reason without a model reply or a loaded result body', () => {
    expect(replay(reopened, lookup, { ...failedLookup, failure_kind: 'actionable' }))
      .toMatchObject([{ outcome: 'error', detail: rateLimited, result_event_id: 'event-3' }]);
  });

  it('groups a failed lookup followed by a successful retry once', () => {
    const steps = replay(reopened, lookup, failedLookup, lookup, recovery('success'));
    expect(steps).toMatchObject([{
      outcome: 'partial', call_event_id: 'event-4', result_event_id: 'event-5',
      detail: `${rateLimited}; retry succeeded`,
    }]);
    expect(steps[0].args_stripped).toBe(true);
    expect(steps[0].result_stripped).toBe(reopened ? true : undefined);
    expect(steps[0].result).toBe(reopened ? undefined : 'tool payload');
  });

  it('reports the status of a retry that returned partial results or no results', () => {
    expect(replay(reopened, lookup, failedLookup, lookup, recovery('partial', 'event-4', 'Only cached data was available')))
      .toMatchObject([{ outcome: 'partial', detail: `${rateLimited}; retry: Only cached data was available` }]);
    expect(replay(reopened, lookup, failedLookup, lookup, recovery('empty', 'event-4', 'No results')))
      .toMatchObject([{ outcome: 'partial', detail: `${rateLimited}; retry returned no results` }]);
  });

  it('retains a fallback already reported as partial by a single tool call', () => {
    const summary = `${rateLimited}; recovered via fallback`;
    expect(replay(reopened, search, result(search.name, 'partial', summary)))
      .toMatchObject([{ outcome: 'partial', detail: summary }]);
  });

  it('keeps an unrelated success from the same origin separate without a retry link', () => {
    const other = { ...lookup, args: { url: 'https://transit.example/fares' } };
    expect(replay(reopened, lookup, failedLookup, other, result(lookup.name, 'success', undefined, 'event-4')))
      .toMatchObject([{ outcome: 'error', detail: rateLimited }, { outcome: 'success' }]);
  });

  it('pairs interleaved calls by ID without hiding the earlier failure', () => {
    expect(replay(reopened, lookup, lookup, result(lookup.name, 'success', undefined, 'event-3'), failedLookup))
      .toMatchObject([{ outcome: 'error', result_event_id: 'event-5' }, { outcome: 'success', result_event_id: 'event-4' }]);
  });

  it('leaves failures visible when the retry fails or the link skips another call', () => {
    expect(replay(reopened, lookup, failedLookup, lookup, recovery('error', 'event-4', 'Timed out')))
      .toMatchObject([{ outcome: 'error', detail: rateLimited }, { outcome: 'error', detail: 'Timed out' }]);
    expect(replay(reopened, lookup, failedLookup, search, result(search.name, 'success', undefined, 'event-4'), lookup,
      recovery('success', 'event-6'))).toMatchObject([{ outcome: 'error' }, { outcome: 'success' }, { outcome: 'success' }]);
  });

  it('does not attach results with unmatched IDs to a pending call', () => {
    expect(replay(reopened, lookup, result(lookup.name, 'error', rateLimited, 'unknown')))
      .toMatchObject([{ outcome: 'pending' }]);
    expect(replay(reopened, bash,
      { type: 'CodingAgentToolResult', name: 'Bash', tool_use_id: 'unknown', result: 'Error: exit 1', success: false },
    )).toMatchObject([{ outcome: 'pending' }]);
  });

  it('uses the success bit for legacy results and never parses the raw result as a summary', () => {
    const old = { type: 'ToolResult', name: lookup.name, result: 'Error: example data' };
    const legacy = (success: boolean) => replay(reopened, lookup, { ...old, success });
    expect(legacy(true)).toMatchObject([{ outcome: 'success' }]);
    expect(legacy(false)).toMatchObject([{ outcome: 'error' }]);
    expect(legacy(false)[0].detail).toBeUndefined();
    expect(replay(reopened, bash, { type: 'CodingAgentToolResult', name: 'Bash', result: '' }))
      .toMatchObject([{ outcome: 'success' }]);
  });

  it.each([bash, { ...bash, type: 'ToolCalled', name: 'run_bash' }])(
    'shows routine $name failures as completed without losing result access', call => {
      const failure = {
        ...result(call.name, 'error', 'Command exited with code 1'),
        failure_kind: 'routine',
        ...(call === bash && { type: 'CodingAgentToolResult', tool_use_id: 'bash-1' }),
      };
      const [step] = replay(reopened, call, failure);
      expect(step).toMatchObject({ outcome: 'success', result_event_id: 'event-3' });
      expect(step.detail).toBeUndefined();
      const stripped = reopened || call === bash;
      expect(step.result_stripped).toBe(stripped ? true : undefined);
      expect(step.result).toBe(stripped ? undefined : failure.result);
    },
  );

  it('keeps an actionable failure red without inventing a summary', () => {
    const [step] = replay(reopened, lookup, { ...result(lookup.name, 'error'), failure_kind: 'actionable' });
    expect(step).toMatchObject({ outcome: 'error', result_event_id: 'event-3' });
    expect(step.detail).toBeUndefined();
  });

  it('preserves a legacy coding-agent failure even when its output is stripped', () => {
    expect(replay(reopened,
      bash,
      { type: 'CodingAgentToolResult', name: 'Bash', tool_use_id: 'bash-1', outcome: 'error', success: false,
        summary: 'Command exited with code 1', result: 'exit_code: 1' },
    )).toMatchObject([{ outcome: 'error', detail: 'Command exited with code 1', result_event_id: 'event-3' }]);
  });
});
