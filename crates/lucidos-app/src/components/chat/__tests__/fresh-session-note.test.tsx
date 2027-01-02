import { describe, expect, it } from 'vitest';
import { FreshSessionRow } from '../chat-exchange-parts';
import { drawsResponseRow, getCollapsedVisibleEvents } from '../../../store/event-rendering';
import { exchangeResponseEvents } from '../../../store/thread-events';
import type { Exchange, StoredEvent } from '../../../store/thread-events';
import type { SessionContinuity } from '../../../generated/thread-event-wire';
import type { ResponseEvent } from '../../../store/types';


function turnStartingWith(continuity?: SessionContinuity): Exchange {
  const started = { type: 'SessionStarted', session_id: 's1', channel: 'claude_code', ...(continuity ? { continuity } : {}) };
  return {
    userEvent: { type: 'MessageReceived', text: 'carry on', channel: 'claude_code' } as StoredEvent,
    userSeq: 0,
    steps: [
      { seq: 1, event: started as StoredEvent },
      { seq: 2, event: { type: 'CodingAgentTextStreamed', text: 'On it.' } as StoredEvent },
    ],
  };
}

const notes = (exchange: Exchange) =>
  exchangeResponseEvents(exchange).filter(e => e.type === 'fresh_session');

describe('a fresh session is noted in the thread', () => {
  it('draws the note, with its reason, before the turn says anything', () => {
    const events = exchangeResponseEvents(turnStartingWith({ kind: 'fresh', reason: 'branch-gone' }));
    const at = events.findIndex(e => e.type === 'fresh_session');
    expect(events[at]).toMatchObject({ type: 'fresh_session', reason: 'branch-gone' });
    expect(at).toBeLessThan(events.findIndex(e => e.type === 'text'));
  });

  it('draws the note for a session started because the provider blocked the last one', () => {
    const events = exchangeResponseEvents(turnStartingWith({ kind: 'fresh', reason: 'provider-blocked' }));
    expect(events.find(e => e.type === 'fresh_session')).toMatchObject({ reason: 'provider-blocked' });
    const s = JSON.stringify(FreshSessionRow({ event: { type: 'fresh_session', reason: 'provider-blocked' } }));
    expect(s).toContain('The provider blocked the previous session');
  });

  it('discloses that a workspace move started a fresh coding-agent session', () => {
    const [note] = notes(turnStartingWith({ kind: 'fresh', reason: 'workspace-relocated' }));
    expect(note).toMatchObject({ reason: 'workspace-relocated' });
    expect(JSON.stringify(FreshSessionRow({ event: note })))
      .toContain('The workspace moved, and this coding-agent session could not be resumed there.');
  });

  it.each([
    ['a first session', { kind: 'first' } as const],
    ['a resumed session', { kind: 'resumed' } as const],
    ['an event that predates the field', undefined],
  ])('draws nothing for %s', (_, continuity) => {
    expect(notes(turnStartingWith(continuity))).toEqual([]);
  });

  it('draws with the steps control off, and survives the collapse', () => {
    const note: ResponseEvent = { type: 'fresh_session', reason: 'change-applied' };
    expect(drawsResponseRow(note, false)).toBe(true);
    const events: ResponseEvent[] = [note, { type: 'text', md: 'Earlier.' }, { type: 'text', md: 'Done.' }];
    expect(getCollapsedVisibleEvents(events)).toContainEqual(note);
  });
});

describe('the note reads as an event card', () => {
  it('names the new session, says the context did not carry over, and says why', () => {
    const s = JSON.stringify(FreshSessionRow({ event: { type: 'fresh_session', reason: 'branch-gone' } }));
    expect(s).toContain('New session');
    expect(s).toContain('Context not carried over');
    expect(s).toContain('The branch was renamed or deleted.');
    expect(s).toContain('Details');
  });
});
