import { describe, it, expect } from 'vitest';
import { queuedFollowupRun, queuedMessagesFromExchanges } from './exchange-queue';
import type { Exchange } from './exchange';
import type { SequencedEvent } from './thread-event-types';

const TS = '2026-07-19T00:00:00Z';

function streamStep(): SequencedEvent {
  return { seq: 2, event: { type: 'TextStreamed', text: 'working', created: TS } as SequencedEvent['event'] };
}

function queued(text: string, id?: string, images?: string[]): Exchange {
  return {
    userEvent: {
      type: 'MessageReceived', text, created: TS,
      ...(id ? { _eventId: id } : {}),
      ...(images ? { user_image_hashes: images } : {}),
    } as Exchange['userEvent'],
    userSeq: 1,
    steps: [],
  };
}

function activeStreaming(): Exchange {
  return {
    userEvent: { type: 'MessageReceived', text: 'active', created: TS, _eventId: 'mr-active' } as Exchange['userEvent'],
    userSeq: 1,
    steps: [streamStep()],
  };
}

describe('queuedFollowupRun', () => {
  it('does not queue a fresh turn behind an older unclosed question once a later turn settled', () => {
    const oldQuestion: Exchange = {
      userEvent: { type: 'UserQuestionAsked' } as Exchange['userEvent'], userSeq: 1, steps: [],
    };
    const settled = activeStreaming();
    settled.steps.push({ seq: 3, event: { type: 'ResponseGenerated' } as SequencedEvent['event'] });
    const run = queuedFollowupRun([oldQuestion, settled, queued('fresh', 'q1')], true);
    expect(run.activeIndex).toBe(2);
    expect(run.queuedOrder).toEqual([]);
  });

  it('gives the oldest delegated utterance the live turn without making it retractable', () => {
    const delegated = queued('spoken request', 'voice');
    delegated.userEvent = { ...delegated.userEvent, voice_session_id: 'call-a' } as Exchange['userEvent'];
    delegated.steps = [{ seq: 2, event: { type: 'WorkDelegated' } as SequencedEvent['event'] }];
    const run = queuedFollowupRun([delegated, queued('typed follow-up', 'q1')], true);
    expect(run.activeIndex).toBe(0);
    expect(run.queuedOrder).toEqual([1]);
  });

  it('keeps queued indices on both sides of an interleaved divider', () => {
    const divider: Exchange = {
      userEvent: { type: 'UserQuestionAsked' } as Exchange['userEvent'], userSeq: 3, steps: [],
    };
    const run = queuedFollowupRun([activeStreaming(), queued('first', 'q1'), divider, queued('second', 'q2')], true);
    expect(run.activeIndex).toBe(2);
    expect(run.queuedOrder).toEqual([1, 3]);
    expect(run.queuedIndices).toEqual(new Set([1, 3]));
  });
});

describe('queuedMessagesFromExchanges', () => {
  it('returns queued follow-ups in FIFO order with id, text and images', () => {
    const list = [activeStreaming(), queued('first queued', 'q1', ['img-a']), queued('second queued', 'q2')];
    expect(queuedMessagesFromExchanges(list, true, false)).toEqual([
      { id: 'q1', text: 'first queued', imageHashes: ['img-a'] },
      { id: 'q2', text: 'second queued', imageHashes: [] },
    ]);
  });

  it('returns nothing when the thread is not busy', () => {
    const list = [activeStreaming(), queued('q', 'q1')];
    expect(queuedMessagesFromExchanges(list, false, false)).toEqual([]);
  });

  it('returns nothing for CC/Codex threads (follow-ups go to stdin, never queued)', () => {
    const list = [activeStreaming(), queued('q', 'q1')];
    expect(queuedMessagesFromExchanges(list, true, true)).toEqual([]);
  });

  it('skips a queued exchange with no _eventId (cannot be retracted by id)', () => {
    const list = [activeStreaming(), queued('no id'), queued('has id', 'q2')];
    expect(queuedMessagesFromExchanges(list, true, false)).toEqual([{ id: 'q2', text: 'has id', imageHashes: [] }]);
  });

  it('keeps a queued follow-up queued when an async row merely landed in it', () => {
    const withAsyncRow = queued('follow up', 'q1');
    withAsyncRow.steps = [{
      seq: 3,
      event: { type: 'BackgroundBashCompleted', created: TS } as SequencedEvent['event'],
    }];
    const list = [activeStreaming(), withAsyncRow];
    expect(queuedMessagesFromExchanges(list, true, false)).toEqual([
      { id: 'q1', text: 'follow up', imageHashes: [] },
    ]);
  });

  it('treats the first of several stepless messages (no active turn) as active, the rest queued', () => {
    const list = [queued('first', 'q1'), queued('second', 'q2')];
    expect(queuedMessagesFromExchanges(list, true, false)).toEqual([{ id: 'q2', text: 'second', imageHashes: [] }]);
  });
});
