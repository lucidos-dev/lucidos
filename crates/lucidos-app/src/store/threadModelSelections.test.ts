import { afterEach, describe, expect, it } from 'vitest';
import {
  chatTurnSelection,
  lastThreadModel,
  resolveActiveThreadModel,
  resolveActiveThreadProvider,
  resolveActiveThreadReasoningEffort,
} from './threadModelSelections';
import { currentModel, preferences, threadMap } from './store';
import type { StoredEvent } from './thread-events';
import type { ThreadState } from './thread-events';
import type { PairStamp } from '../api/threads';

function seedThread(
  id: string,
  events: Array<[number, Partial<StoredEvent>]>,
  pairStamps?: PairStamp[],
): void {
  const map = new Map<number, StoredEvent>(events.map(([seq, e]) => [seq, e as StoredEvent]));
  const next = new Map(threadMap.value);
  next.set(id, { events: map, pairStamps } as unknown as ThreadState);
  threadMap.value = next;
}

const ACCOUNT_EFFORTS = 'account-model=high';

function resetAccount(): void {
  currentModel.value = 'account-model';
  preferences.value = { status: 'loaded', data: { chat_reasoning_efforts: ACCOUNT_EFFORTS } };
}

resetAccount();

afterEach(() => {
  threadMap.value = new Map();
  resetAccount();
});

describe('resolveActiveThreadModel: newest starter or pick ?? account default', () => {
  it('falls back to the account default with no override and no messages', () => {
    currentModel.value = 'account-model';
    expect(resolveActiveThreadModel('t-1')).toBe('account-model');
    expect(resolveActiveThreadModel(null)).toBe('account-model');
    expect(resolveActiveThreadModel(undefined)).toBe('account-model');
  });

  it("uses the thread's most recent MessageReceived model over the account default", () => {
    currentModel.value = 'account-model';
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'old-model' }],
      [2, { type: 'ResponseGenerated' }],
      [3, { type: 'MessageReceived', model: 'newer-model' }],
    ]);
    expect(resolveActiveThreadModel('t-1')).toBe('newer-model');
  });

  it('ignores MessageReceived rows without a model (synthetic failed sends)', () => {
    currentModel.value = 'account-model';
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'real-model' }],
      [-99, { type: 'MessageReceived', text: 'failed' }],
    ]);
    expect(resolveActiveThreadModel('t-1')).toBe('real-model');
  });

  it("uses a trigger thread's TriggerStarted model, which is its only starter event", () => {
    seedThread('t-trigger', [
      [1, { type: 'TriggerStarted', model: 'gemini-3.8-flash', reasoning_effort: 'low' }],
      [2, { type: 'ResponseGenerated' }],
    ]);
    expect(resolveActiveThreadModel('t-trigger')).toBe('gemini-3.8-flash');
    expect(resolveActiveThreadReasoningEffort('t-trigger', 'gemini-3.8-flash')).toBe('low');
  });

  it('a legacy TriggerStarted without a model still falls back to the account default', () => {
    currentModel.value = 'account-model';
    seedThread('t-legacy', [[1, { type: 'TriggerStarted', trigger_id: 't-1' }]]);
    expect(resolveActiveThreadModel('t-legacy')).toBe('account-model');
  });

  it('a ChatSettingsChanged pick after the last message wins over it', () => {
    currentModel.value = 'account-model';
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'last-model' }],
      [2, { type: 'ChatSettingsChanged', model: 'picked-model' }],
    ]);
    expect(resolveActiveThreadModel('t-1')).toBe('picked-model');
  });

  it('a message after a pick wins over the pick', () => {
    seedThread('t-1', [
      [1, { type: 'ChatSettingsChanged', model: 'picked-model' }],
      [2, { type: 'MessageReceived', model: 'later-model' }],
    ]);
    expect(resolveActiveThreadModel('t-1')).toBe('later-model');
  });
});

describe('resolveActiveThreadReasoningEffort: memory for the model ?? account', () => {
  it('last tier on the same model ?? account tier; a later pick wins', () => {
    expect(resolveActiveThreadReasoningEffort('t-1', 'account-model')).toBe('high');
    seedThread('t-1', [[1, { type: 'MessageReceived', model: 'account-model', reasoning_effort: 'low' }]]);
    expect(resolveActiveThreadReasoningEffort('t-1', 'account-model')).toBe('low');
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'account-model', reasoning_effort: 'low' }],
      [2, { type: 'ChatSettingsChanged', model: 'account-model', reasoning_effort: 'max' }],
    ]);
    expect(resolveActiveThreadReasoningEffort('t-1', 'account-model')).toBe('max');
  });

  it('a thread that stamped no model keeps its tier on the model it runs on', () => {
    seedThread('t-1', [[1, { type: 'TriggerStarted', reasoning_effort: 'max' }]]);
    expect(resolveActiveThreadReasoningEffort('t-1', 'account-model')).toBe('max');
    expect(resolveActiveThreadReasoningEffort('t-1', 'other-model')).toBeNull();
  });

  it('a model-less thread tier stops once the account names a chat model', () => {
    seedThread('t-1', [[1, { type: 'TriggerStarted', reasoning_effort: 'max' }]]);
    preferences.value = {
      status: 'loaded',
      data: { chat_model: 'account-model', chat_reasoning_efforts: ACCOUNT_EFFORTS },
    };
    expect(resolveActiveThreadReasoningEffort('t-1', 'account-model')).toBe('high');
  });

  it('a remembered tier never follows the thread to another model', () => {
    seedThread('t-1', [[1, { type: 'MessageReceived', model: 'account-model', reasoning_effort: 'low' }]]);
    expect(resolveActiveThreadReasoningEffort('t-1', 'other-model')).toBeNull();
  });

  it('lastThreadModel returns undefined for an unknown thread', () => {
    expect(lastThreadModel('nope')).toBeUndefined();
    expect(lastThreadModel(null)).toBeUndefined();
  });
});

describe('a pick is per-thread and never writes the account preference', () => {
  it('picking on thread A leaves thread B and the account default untouched', () => {
    seedThread('A', [[1, { type: 'ChatSettingsChanged', model: 'A-model', reasoning_effort: 'low' }]]);
    expect(resolveActiveThreadModel('A')).toBe('A-model');
    expect(resolveActiveThreadModel('B')).toBe('account-model');
    expect(resolveActiveThreadReasoningEffort('B', 'account-model')).toBe('high');
    expect(currentModel.value).toBe('account-model');
    expect(preferences.value).toEqual({ status: 'loaded', data: { chat_reasoning_efforts: ACCOUNT_EFFORTS } });
  });
});

describe('resolveActiveThreadProvider: a backend is remembered with its model', () => {
  it("reads the thread's pick for the model it runs on, and drops it on a switch", () => {
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'opus', provider: 'vertex' }],
      [2, { type: 'MessageReceived', model: 'sonnet' }],
    ]);
    expect(resolveActiveThreadProvider('t-1', 'opus')).toBe('vertex');
    expect(resolveActiveThreadProvider('t-1', 'sonnet')).toBeNull();
  });

  it("prefers this thread's newer pick for the same model", () => {
    seedThread('t-1', [
      [1, { type: 'MessageReceived', model: 'opus', provider: 'vertex' }],
      [2, { type: 'ChatSettingsChanged', model: 'opus', provider: 'anthropic' }],
    ]);
    expect(resolveActiveThreadProvider('t-1', 'opus')).toBe('anthropic');
    expect(resolveActiveThreadProvider('t-2', 'opus')).toBeNull();
  });
});

describe('a paged thread reads its pair from the server stamps', () => {
  const stamp = (sequence: number, model: string, reasoning_effort = '', provider = ''): PairStamp => ({
    sequence,
    model,
    reasoning_effort,
    provider,
  });

  it('a stamp older than every loaded event decides the pair, not the account default', () => {
    seedThread(
      't-1',
      [[900, { type: 'ResponseGenerated' }]],
      [stamp(5, 'stamped-model', 'high', 'vertex')],
    );
    expect(resolveActiveThreadModel('t-1')).toBe('stamped-model');
    expect(resolveActiveThreadReasoningEffort('t-1', 'stamped-model')).toBe('high');
    expect(resolveActiveThreadProvider('t-1', 'stamped-model')).toBe('vertex');
  });

  it("each model keeps its own tier when both reach the stamps", () => {
    seedThread('t-1', [], [stamp(3, 'model-a', 'low'), stamp(8, 'model-b', 'max')]);
    expect(resolveActiveThreadModel('t-1')).toBe('model-b');
    expect(resolveActiveThreadReasoningEffort('t-1', 'model-b')).toBe('max');
    expect(resolveActiveThreadReasoningEffort('t-1', 'model-a')).toBe('low');
  });

  it('a live pick newer than the snapshot wins over every stamp', () => {
    seedThread(
      't-1',
      [[40, { type: 'ChatSettingsChanged', model: 'picked-model', reasoning_effort: 'low' }]],
      [stamp(5, 'stamped-model', 'high')],
    );
    expect(resolveActiveThreadModel('t-1')).toBe('picked-model');
    expect(resolveActiveThreadReasoningEffort('t-1', 'picked-model')).toBe('low');
  });
});

describe('pending chat rung picks', () => {
  it('ignores injected live stamps and reconstructs the same pair from a paged snapshot', () => {
    const applied = { type: 'ChatTurnSettingsResolved', model: 'live', reasoning_effort: 'low', request_event_id: 'turn' };
    const pick = { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'high' };
    seedThread('pending', [[1, applied as never], [2, pick as never],
      [3, { type: 'MessageReceived', model: 'live', request_event_id: 'turn' } as never]]);
    expect(resolveActiveThreadModel('pending')).toBe('next');
    expect(chatTurnSelection('pending').live?.model).toBe('live');
    expect(chatTurnSelection('pending').pending?.model).toBe('next');
    seedThread('pending', [], [
      { sequence: 1, event_type: 'ChatTurnSettingsResolved', request_event_id: 'turn', model: 'live', reasoning_effort: 'low', provider: '' },
      { sequence: 2, event_type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'high', provider: '' },
    ]);
    expect(resolveActiveThreadModel('pending')).toBe('next');
    expect(chatTurnSelection('pending').live?.model).toBe('live');
    expect(chatTurnSelection('pending').pending?.model).toBe('next');
    seedThread('pending', [[4, { ...pick, type: 'ChatTurnSettingsResolved', request_event_id: 'next-turn' } as never]], threadMap.value.get('pending')!.pairStamps);
    expect(chatTurnSelection('pending').pending).toBeUndefined();
    expect(chatTurnSelection('pending').live?.model).toBe('next');
  });

  it('reads a re-pick of the running pair as no pending pick', () => {
    seedThread('repick', [
      [1, { type: 'ChatTurnSettingsResolved', model: 'live', reasoning_effort: 'low', request_event_id: 'turn' } as never],
      [2, { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'high' } as never],
      [3, { type: 'ChatSettingsChanged', model: 'live', reasoning_effort: 'low', provider: '' } as never],
    ]);
    expect(chatTurnSelection('repick').live?.model).toBe('live');
    expect(chatTurnSelection('repick').pending).toBeUndefined();
  });

  it.each([
    'ResponseGenerated',
    'ResponseCanceled',
    'ResponseAborted',
    'ResponseFailed',
    'TriggerCompleted',
  ] as const)('drops the old live pair once %s ends that turn', (ending) => {
    seedThread('ended', [
      [1, { type: 'ChatTurnSettingsResolved', model: 'old', reasoning_effort: 'medium', request_event_id: 'turn-1' } as never],
      [2, { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'low' } as never],
      [3, { type: ending } as never],
    ]);
    expect(chatTurnSelection('ended')).toEqual({ live: undefined, pending: undefined });
  });

  it('drops the old live pair while meta.status is idle during an optimistic send on a paged thread', () => {
    const next = new Map(threadMap.value);
    next.set('paged-send', {
      meta: { status: 'idle' },
      events: new Map(),
      pendingUserMessages: [{ text: 'hello', eventId: 'ev-2' }],
      pairStamps: [
        { sequence: 1, event_type: 'ChatTurnSettingsResolved', request_event_id: 'turn-1', model: 'old', reasoning_effort: 'medium', provider: '' },
        { sequence: 2, event_type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'low', provider: '' },
      ],
    } as unknown as ThreadState);
    threadMap.value = next;
    expect(chatTurnSelection('paged-send')).toEqual({ live: undefined, pending: undefined });
  });

  it('prefers a newer turn starter MessageReceived over an older turn ChatTurnSettingsResolved', () => {
    seedThread('new-turn', [
      [1, { type: 'ChatTurnSettingsResolved', model: 'old', reasoning_effort: 'medium', request_event_id: 'turn-1' } as never],
      [2, { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'low' } as never],
      [3, { type: 'ResponseCanceled' } as never],
      [4, { type: 'MessageReceived', model: 'next', reasoning_effort: 'low' } as never],
    ]);
    expect(chatTurnSelection('new-turn').live?.model).toBe('next');
    expect(chatTurnSelection('new-turn').pending).toBeUndefined();
  });

  it('keeps the applied pair and pending pick when a follow-up is queued behind a permission card', () => {
    seedThread('queued-perm', [
      [1, { type: 'MessageReceived', model: 'old', reasoning_effort: 'medium' } as never],
      [2, { type: 'ChatTurnSettingsResolved', model: 'old', reasoning_effort: 'medium', request_event_id: 'turn-1' } as never],
      [3, { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'low' } as never],
      [4, { type: 'MessageReceived', text: 'follow-up', queued_for_permission: true } as never],
    ]);
    expect(chatTurnSelection('queued-perm').live?.model).toBe('old');
    expect(chatTurnSelection('queued-perm').pending?.model).toBe('next');
  });

  it('keeps ChatTurnSettingsResolved authoritative over another MessageReceived in the same open turn', () => {
    seedThread('open-turn', [
      [1, { type: 'ChatTurnSettingsResolved', model: 'old', reasoning_effort: 'medium', request_event_id: 'turn-1' } as never],
      [2, { type: 'ChatSettingsChanged', model: 'next', reasoning_effort: 'low' } as never],
      [3, { type: 'MessageReceived', text: 'extra' } as never],
    ]);
    expect(chatTurnSelection('open-turn').live?.model).toBe('old');
    expect(chatTurnSelection('open-turn').pending?.model).toBe('next');
  });
});
