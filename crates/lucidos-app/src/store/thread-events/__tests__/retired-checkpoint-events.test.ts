import { describe, expect, it } from 'vitest';
import { exchangeResponseEvents, groupIntoExchanges, type StoredEvent } from '../../thread-events';
import { TS } from '../../__tests__/thread-events-helpers';

type Row = Record<string, unknown> & { type: string };

const FIRST: Row[] = [
  { type: 'MessageReceived', text: 'Clean up the staging folder', _eventId: 'm1' },
  { type: 'ToolCalled', name: 'run_bash', args: { command: 'rm -rf data/tmp' }, request_event_id: 'm1' },
];
const CHECKPOINTED: Row = {
  type: 'CommandCheckpointed', checkpoint_id: 'c1', command: 'rm -rf data/tmp', summary: 'Deletes files.', restores: 3, removes: 1, request_event_id: 'm1',
};
const FIRST_ENDS: Row[] = [
  { type: 'ToolResult', name: 'run_bash', result: 'ok', request_event_id: 'm1' },
  { type: 'TextStreamed', text: 'The folder is clean.', request_event_id: 'm1' },
  { type: 'ResponseGenerated', text: 'The folder is clean.', request_event_id: 'm1' },
];
const SECOND: Row[] = [
  { type: 'MessageReceived', text: 'Thanks', _eventId: 'm2' },
];
const REVERTED: Row = { type: 'CommandCheckpointReverted', checkpoint_id: 'c1' };
const SECOND_ENDS: Row[] = [
  { type: 'TextStreamed', text: 'You are welcome.', request_event_id: 'm2' },
  { type: 'ResponseGenerated', text: 'You are welcome.', request_event_id: 'm2' },
];

const RETIRED = new Set([CHECKPOINTED, REVERTED]);
const OLD_THREAD = [...FIRST, CHECKPOINTED, ...FIRST_ENDS, ...SECOND, REVERTED, ...SECOND_ENDS];

function turns(skipRetired: boolean) {
  const events = new Map<number, StoredEvent>();
  OLD_THREAD.forEach((event, i) => {
    if (skipRetired && RETIRED.has(event)) return;
    events.set(i + 1, { _eventId: `e${i + 1}`, ...event, created: TS } as unknown as StoredEvent);
  });
  return groupIntoExchanges(events).map(turn => ({
    starter: turn.userEvent._eventId,
    steps: turn.steps.map(step => step.event.type),
    rows: exchangeResponseEvents(turn),
  }));
}

describe('a thread stored with the retired checkpoint events', () => {
  it('renders as if they were not there', () => {
    expect(turns(false)).toEqual(turns(true));
  });

  it('keeps both turns and their replies', () => {
    const rendered = turns(false);
    expect(rendered.map(turn => turn.starter)).toEqual(['m1', 'm2']);
    expect(rendered[0].rows).toContainEqual(expect.objectContaining({ type: 'text', md: 'The folder is clean.' }));
    expect(rendered[1].rows).toContainEqual(expect.objectContaining({ type: 'text', md: 'You are welcome.' }));
  });
});
