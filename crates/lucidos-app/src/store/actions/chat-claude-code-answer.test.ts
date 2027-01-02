import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { ApprovalAttestationCancelled, ApprovalAttestationError } from '../approvalPrompt';

const showToast = vi.fn();
const apiAnswerThreadQuestion = vi.fn(async () => true);
const scrollToBottom = vi.fn();
const markThreadAnswering = vi.fn();
const clearThreadAnswering = vi.fn();
const markThreadRerenderStart = vi.fn();
const clearThreadRerenderStart = vi.fn();
const focusedThreadId = { value: 't1' };
const threadMap = { value: new Map(), peek() { return this.value; } };

class ApiError extends Error {
  constructor(public readonly httpCode: number, public readonly reason: string) {
    super(`${httpCode} ${reason}`);
  }
}

vi.mock('../store', () => ({ showToast, markThreadAnswering, clearThreadAnswering, focusedThreadId, threadMap }));
vi.mock('../../api/client', () => ({
  answerThreadQuestion: apiAnswerThreadQuestion,
  ApiError,
  isTransientFetchError: (err: unknown) =>
    err instanceof TypeError && /Load failed|Failed to fetch|NetworkError/i.test(err.message),
}));
vi.mock('../../utils/clientLog', () => ({ postClientLog: vi.fn() }));
vi.mock('../../components/chat/scrollState', () => ({ scrollToBottom }));
vi.mock('../../utils/threadOpenMarks', () => ({ markThreadRerenderStart, clearThreadRerenderStart }));
vi.mock('../../utils/renderPhaseTimers', () => ({ currentPerfBaseline: () => ({ start: 0, md: 0, link: 0 }) }));
const probeStreamAfterSend = vi.fn();
vi.mock('./send-probe', () => ({ probeStreamAfterSend }));
vi.mock('./thread-sync', () => ({}));
vi.mock('./threads', () => ({}));
const position = { input_chain: 'page-chain', input_seq: 7 };
let knownEpoch = 12;
let nextSeq = 7;
beforeEach(() => { knownEpoch = 12; nextSeq = 7; });
vi.mock('./sendChain', () => ({
  enterSendChain: () => ({
    waitForTurn: null, position: { ...position, input_seq: nextSeq++ }, epochForPost: () => knownEpoch, release: vi.fn(), accepted: vi.fn(),
  }),
}));

vi.mock('../composeSync', () => ({ knownComposeEpoch: () => knownEpoch, parseComposeReport: vi.fn(), acceptComposeReport: vi.fn() }));

const { answerThreadQuestion, answerFailureMessage, retryUnsentPick } = await import('./chat-claude-code');
const { pendingAnswers, unsentPicks } = await import('../pendingDecisions');
const { SEND_RETRY_BACKOFF_MS } = await import('./sendRetry');

const ALL_RETRIES_MS = SEND_RETRY_BACKOFF_MS.reduce((a, b) => a + b, 0);
const ATTEMPTS = SEND_RETRY_BACKOFF_MS.length + 1;
const pick = { kind: 'Selected', option_id: 'opt-a' } as const;

describe('answerThreadQuestion', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    apiAnswerThreadQuestion.mockResolvedValue(true);
  });

  it.each([true, false])('leaves a question unanswered after attestation (cancelled: %s)', async cancelled => {
    const error = cancelled ? new ApprovalAttestationCancelled() : new ApprovalAttestationError('Gateway unavailable');
    apiAnswerThreadQuestion.mockRejectedValueOnce(error);
    expect(await answerThreadQuestion('t1', 'approval-question', pick)).toBe('refused');
    expect(clearThreadAnswering).toHaveBeenCalledWith('t1');
    expect(unsentPicks.map.value.has('approval-question')).toBe(false);
    if (cancelled) expect(showToast).not.toHaveBeenCalled();
    else expect(showToast).toHaveBeenCalledWith(expect.stringContaining(error.message), 'error');
  });

  it('sends the answer without moving the transcript', async () => {
    await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });

    expect(apiAnswerThreadQuestion).toHaveBeenCalledTimes(1);
    expect(scrollToBottom).not.toHaveBeenCalled();
  });

  it('probes the stream after an accepted answer, confirmed by the card\'s UserQuestionAnswered', async () => {
    await answerThreadQuestion('t1', 'tool-use-1', pick);

    expect(probeStreamAfterSend).toHaveBeenCalledTimes(1);
    const [threadId, confirmed] = probeStreamAfterSend.mock.calls[0] as unknown as [string, () => boolean];
    expect(threadId).toBe('t1');

    threadMap.value = new Map([['t1', { events: new Map([[1, { type: 'UserQuestionAnswered', tool_use_id: 'other' }]]) }]]);
    expect(confirmed()).toBe(false);
    threadMap.value = new Map([['t1', { events: new Map([[2, { type: 'UserQuestionAnswered', tool_use_id: 'tool-use-1' }]]) }]]);
    expect(confirmed()).toBe(true);
    threadMap.value = new Map();
  });

  it('never probes an answer the engine refused', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new ApiError(500, 'boom'));

    await answerThreadQuestion('t1', 'tool-use-1', pick);

    expect(probeStreamAfterSend).not.toHaveBeenCalled();
  });

  it('optimistically marks the thread answering before the request, and does NOT clear on success', async () => {
    await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });

    expect(markThreadAnswering).toHaveBeenCalledWith('t1');
    const markOrder = markThreadAnswering.mock.invocationCallOrder[0];
    const apiOrder = apiAnswerThreadQuestion.mock.invocationCallOrder[0];
    expect(markOrder).toBeLessThan(apiOrder);
    expect(clearThreadAnswering).not.toHaveBeenCalled();
    expect(markThreadRerenderStart).toHaveBeenCalledWith('t1', expect.objectContaining({ cause: 'answer' }));
    expect(clearThreadRerenderStart).not.toHaveBeenCalled();
  });

  it('leaves a quiet pick unmarked, since no resume follows it', async () => {
    threadMap.value = new Map([['t1', { events: new Map([[1, {
      type: 'UserQuestionAsked',
      tool_use_id: 'tool-use-1',
      options: [{ id: 'opt-a', label: 'Apply now' }, { id: 'opt-b', label: 'Not now', quiet: true }],
    }]]) }]]);
    try {
      expect(await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-b' })).toBe('sent');
      expect(markThreadAnswering).not.toHaveBeenCalled();
      await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });
      expect(markThreadAnswering).toHaveBeenCalledWith('t1');
    } finally {
      threadMap.value = new Map();
    }
  });

  it.each([undefined, false, true])('marks a trigger grant card answering only if wakes_thread is true (%s)', async (wakesThread) => {
    threadMap.value = new Map([['t1', { events: new Map([[1, {
      type: 'UserQuestionAsked', tool_use_id: 'tool-use-1',
      options: [{ id: 'opt-a', label: 'Always allow' }],
      permission_request: { action: 'grant-trigger-programs', choices: {}, wakes_thread: wakesThread },
    }]]) }]]);
    try {
      expect(await answerThreadQuestion('t1', 'tool-use-1', pick)).toBe('sent');
      expect(markThreadAnswering).toHaveBeenCalledTimes(wakesThread ? 1 : 0);
    } finally {
      threadMap.value = new Map();
    }
  });

  it('marks a parked intent trigger card answering on a grant pick, not on refusal', async () => {
    threadMap.value = new Map([['t1', { events: new Map([[1, {
      type: 'UserQuestionAsked', tool_use_id: 'tool-use-1',
      options: [
        { id: 'opt-allow', label: 'Always allow' },
        { id: 'opt-deny', label: "Don't allow" },
      ],
      permission_request: {
        action: 'run-batch',
        holds_a_turn: true,
        choices: {
          'opt-allow': { kind: 'grant', holder: { kind: 'trigger', trigger_id: 'tr1' }, lifetime: 'once' },
          'opt-deny': { kind: 'refuse' },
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
    }]]) }]]);
    try {
      await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-deny' });
      expect(markThreadAnswering).not.toHaveBeenCalled();
      await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-allow' });
      expect(markThreadAnswering).toHaveBeenCalledWith('t1');
    } finally {
      threadMap.value = new Map();
    }
  });

  it('lets a waking engine card override option-level quiet, but never wakes on teardown', async () => {
    threadMap.value = new Map([['t1', { events: new Map([[1, {
      type: 'UserQuestionAsked', tool_use_id: 'tool-use-1',
      options: [{ id: 'opt-a', label: 'Deny', quiet: true }],
      permission_request: { action: 'apply', choices: {}, wakes_thread: true },
    }]]) }]]);
    try {
      await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Canceled' });
      await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Superseded' });
      expect(markThreadAnswering).not.toHaveBeenCalled();
      await answerThreadQuestion('t1', 'tool-use-1', pick);
      expect(markThreadAnswering).toHaveBeenCalledOnce();
    } finally {
      threadMap.value = new Map();
    }
  });

  it('clears the optimistic answering flag on a 409 (stale/duplicate, no resume coming)', async () => {
    apiAnswerThreadQuestion.mockResolvedValueOnce(false);
    const outcome = await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });

    expect(outcome).toBe('refused');
    expect(markThreadAnswering).toHaveBeenCalledWith('t1');
    expect(clearThreadAnswering).toHaveBeenCalledWith('t1');
    expect(clearThreadRerenderStart).toHaveBeenCalledWith('t1');
  });

  it('clears the flag and shows the error toast on API failure, still without scrolling', async () => {
    apiAnswerThreadQuestion.mockRejectedValueOnce(new ApiError(500, 'boom'));
    const outcome = await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });

    expect(outcome).toBe('refused');
    expect(scrollToBottom).not.toHaveBeenCalled();
    expect(clearThreadAnswering).toHaveBeenCalledWith('t1');
    expect(clearThreadRerenderStart).toHaveBeenCalledWith('t1');
    expect(showToast).toHaveBeenCalledTimes(1);
    expect(showToast.mock.calls[0][0]).toContain('boom');
  });
});

describe('the one failure message', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    apiAnswerThreadQuestion.mockResolvedValue(true);
  });

  it('is raised on a 409 too, which used to be the caller-only case', async () => {
    apiAnswerThreadQuestion.mockResolvedValueOnce(false);
    await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-a' });

    expect(showToast).toHaveBeenCalledTimes(1);
    expect(showToast.mock.calls[0][0]).toContain('no longer waiting');
  });


  it('does not ask for a retry that would conflict forever', () => {
    expect(answerFailureMessage({ kind: 'conflict' })).not.toMatch(/try again/i);
  });

  it('keeps the engine reason for a real HTTP verdict', () => {
    expect(answerFailureMessage({ kind: 'error', err: new ApiError(500, 'boom') }))
      .toBe('Could not send answer: boom');
  });

  it('falls back to the error detail for anything else', () => {
    expect(answerFailureMessage({ kind: 'error', err: new Error('kaboom') }))
      .toContain('kaboom');
  });
});

describe('a tapped answer that gets no answer', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    unsentPicks.clear('tool-use-1');
    pendingAnswers.clear('tool-use-1');
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  async function answerSettled(): Promise<string> {
    const outcome = answerThreadQuestion('t1', 'tool-use-1', pick);
    await vi.advanceTimersByTimeAsync(ALL_RETRIES_MS + 1);
    return outcome;
  }

  it('retries quietly and is sent when a retry gets through, with no toast', async () => {
    apiAnswerThreadQuestion
      .mockRejectedValueOnce(new TypeError('Load failed'))
      .mockResolvedValueOnce(true);
    expect(await answerSettled()).toBe('sent');
    expect(apiAnswerThreadQuestion).toHaveBeenCalledTimes(2);
    expect(showToast).not.toHaveBeenCalled();
    expect(clearThreadAnswering).not.toHaveBeenCalled();
  });

  it('carries an event id and its input position, the same on every quiet retry', async () => {
    apiAnswerThreadQuestion
      .mockRejectedValueOnce(new TypeError('Load failed'))
      .mockResolvedValueOnce(true);
    expect(await answerSettled()).toBe('sent');
    const [first, retry] = apiAnswerThreadQuestion.mock.calls.map(call => (call as unknown[])[3]);
    expect(first).toEqual({ event_id: expect.any(String), ...position, compose_epoch: 12 });
    expect(retry).toEqual(first);
  });

  it('keeps an uncertain explicit Retry at its original identity and epoch', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    expect(await answerSettled()).toBe('unsent');
    const first = (apiAnswerThreadQuestion.mock.calls[0] as unknown[])[3];
    knownEpoch = 99;
    apiAnswerThreadQuestion.mockReset();
    apiAnswerThreadQuestion.mockResolvedValueOnce(true);
    expect(await retryUnsentPick('tool-use-1')).toBe('sent');
    expect((apiAnswerThreadQuestion.mock.calls[0] as unknown[])[3]).toEqual(first);
  });

  it('journals a composer answer and keeps it after a refused card Retry', async () => {
    const { readUnsentMessageStore, _resetUnsentMessageRecordsForTesting } = await import('../unsentMessageRecords');
    _resetUnsentMessageRecordsForTesting();
    const answer = { kind: 'MultiSelected', option_ids: ['opt-a'], text: 'held text', image_hashes: ['image', 'image'] } as const;
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    const sending = answerThreadQuestion('t1', 'tool-use-1', structuredClone(answer) as unknown as import('../thread-events').AnswerKind);
    await vi.advanceTimersByTimeAsync(ALL_RETRIES_MS + 1);
    expect(await sending).toBe('unsent');
    const [stored] = await readUnsentMessageStore();
    expect(stored.questionPick).toEqual({ toolUseId: 'tool-use-1', answer, placement: expect.any(Object) });
    apiAnswerThreadQuestion.mockReset().mockRejectedValue(new ApiError(500, 'unavailable'));
    expect(await retryUnsentPick('tool-use-1')).toBe('unsent');
    expect(unsentPicks.map.value.get('tool-use-1')?.answer).toEqual(answer);
    expect((await readUnsentMessageStore())[0].questionPick?.answer).toEqual(answer);
  });

  it('retains a refused uncertain answer and gives only its next explicit Retry a fresh fence', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    expect(await answerSettled()).toBe('unsent');
    const original = (apiAnswerThreadQuestion.mock.calls[0] as unknown[])[3] as { event_id: string; input_seq: number };
    knownEpoch = 99;
    apiAnswerThreadQuestion.mockReset();
    apiAnswerThreadQuestion.mockRejectedValueOnce(Object.assign(new ApiError(409, 'Another send was accepted first.'), { body: { reason: 'compose_snapshot_stale' } }));
    expect(await retryUnsentPick('tool-use-1')).toBe('unsent');
    expect(unsentPicks.map.value.get('tool-use-1')).toMatchObject({ answer: pick, refusal: { reason: 'compose_snapshot_stale' } });
    apiAnswerThreadQuestion.mockReset();
    apiAnswerThreadQuestion.mockResolvedValueOnce(true);
    expect(await retryUnsentPick('tool-use-1')).toBe('sent');
    const posting = (apiAnswerThreadQuestion.mock.calls[0] as unknown[])[3] as { event_id: string; input_seq: number; compose_epoch: number };
    expect(posting.event_id).not.toBe(original.event_id);
    expect(posting.input_seq).toBeGreaterThan(original.input_seq);
    expect(posting.compose_epoch).toBe(99);
  });

  it('keeps composer content when an explicit Retry meets a duplicate conflict', async () => {
    const { readUnsentMessageStore, _resetUnsentMessageRecordsForTesting } = await import('../unsentMessageRecords');
    _resetUnsentMessageRecordsForTesting();
    const answer = { kind: 'FreeText' as const, text: 'keep this answer', image_hashes: ['image'] };
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    const sending = answerThreadQuestion('t1', 'tool-use-1', answer);
    await vi.advanceTimersByTimeAsync(ALL_RETRIES_MS + 1);
    expect(await sending).toBe('unsent');
    apiAnswerThreadQuestion.mockReset().mockResolvedValue(false);
    expect(await retryUnsentPick('tool-use-1')).toBe('unsent');
    expect(unsentPicks.map.value.get('tool-use-1')?.answer).toEqual(answer);
    expect((await readUnsentMessageStore())[0].questionPick?.answer).toEqual(answer);
  });

  it('freezes answer content before its first attempt', async () => {
    apiAnswerThreadQuestion.mockRejectedValueOnce(new TypeError('Load failed')).mockResolvedValueOnce(true);
    const answer = { kind: 'MultiSelected' as const, option_ids: ['first'], text: 'original', image_hashes: ['image'] };
    const sending = answerThreadQuestion('t1', 'tool-use-1', answer);
    answer.option_ids.push('later');
    answer.image_hashes.push('later-image');
    answer.text = 'later';
    await vi.advanceTimersByTimeAsync(ALL_RETRIES_MS + 1);
    expect(await sending).toBe('sent');
    for (const call of apiAnswerThreadQuestion.mock.calls) {
      expect((call as unknown[])[2]).toEqual({ kind: 'MultiSelected', option_ids: ['first'], text: 'original', image_hashes: ['image'] });
    }
  });

  it('stays answering while it retries', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    const outcome = answerThreadQuestion('t1', 'tool-use-1', pick);
    await vi.advanceTimersByTimeAsync(SEND_RETRY_BACKOFF_MS[0]);
    expect(clearThreadAnswering).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(ALL_RETRIES_MS);
    await outcome;
  });

  it('counts a 409 on a retry as landed: the first attempt got there', async () => {
    apiAnswerThreadQuestion
      .mockRejectedValueOnce(new TypeError('Load failed'))
      .mockResolvedValueOnce(false);
    expect(await answerSettled()).toBe('sent');
    expect(showToast).not.toHaveBeenCalled();
  });

  it('keeps the pick as unsent after the last attempt, with no toast', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    expect(await answerSettled()).toBe('unsent');
    expect(apiAnswerThreadQuestion).toHaveBeenCalledTimes(ATTEMPTS);
    expect(showToast).not.toHaveBeenCalled();
    expect(clearThreadAnswering).toHaveBeenCalledWith('t1');
    expect(unsentPicks.map.value.get('tool-use-1')).toEqual({
      threadId: 't1',
      answer: pick,
      placement: { event_id: expect.any(String), ...position, compose_epoch: 12 },
      failure: { attempts: ATTEMPTS, reason: 'Load failed' },
    });
  });

  it('Retry sends the same answer again, sending on the card meanwhile', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    await answerSettled();
    apiAnswerThreadQuestion.mockReset();
    let answer!: (ok: boolean) => void;
    apiAnswerThreadQuestion.mockReturnValueOnce(new Promise<boolean>(resolve => { answer = resolve; }));

    const retried = retryUnsentPick('tool-use-1');
    expect(pendingAnswers.map.value.get('tool-use-1')).toEqual(pick);
    expect(unsentPicks.map.value.has('tool-use-1')).toBe(false);
    expect(apiAnswerThreadQuestion).toHaveBeenCalledWith('t1', 'tool-use-1', pick, expect.objectContaining(position), expect.any(Function));
    answer(true);
    expect(await retried).toBe('sent');
  });

  it('a new answer to the card replaces the unsent pick', async () => {
    apiAnswerThreadQuestion.mockRejectedValue(new TypeError('Load failed'));
    await answerSettled();
    apiAnswerThreadQuestion.mockReset();
    apiAnswerThreadQuestion.mockResolvedValueOnce(true);
    await answerThreadQuestion('t1', 'tool-use-1', { kind: 'Selected', option_id: 'opt-b' });
    expect(unsentPicks.map.value.has('tool-use-1')).toBe(false);
  });

  it('Retry on a pick that is no longer unsent does nothing', async () => {
    expect(await retryUnsentPick('tool-use-1')).toBeNull();
    expect(apiAnswerThreadQuestion).not.toHaveBeenCalled();
  });
});
