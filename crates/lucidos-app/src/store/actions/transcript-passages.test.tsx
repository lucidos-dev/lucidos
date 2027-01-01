// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { collectPageText } from '@lucidos/find';
import { ChatExchange } from '../../components/chat/ChatExchange';
import { SideQuestionCard } from '../../components/chat/SideQuestionCard';
import { makeThreadState } from '../__tests__/thread-events-helpers';
import { activeMenuItem, detailsExpanded, openSubAgentGroups, settingsScrollTarget, settingsSubview, stepsExpanded, threadMap } from '../store';
import { computeExchanges, handleEvent, isOpenQuestionCard } from '../thread-events/exchange-grouping';
import { renderExchanges } from '../../components/chat/CreateThreadView';
import { exchangeKey } from '../thread-events/exchange';
import { queuedFollowupRun } from '../thread-events/exchange-queue';
import { UNSAVED_GRANT_NOTE } from '../../generated/permission-notes';
import type { SideQuestion } from '../sideQuestions';
import type { StoredEvent, ThreadEvent } from '../thread-events';
import { freshText, transcriptPassages, type TranscriptPassage } from './transcript-passages';

const ID = 'thread-1';
const at = (s: number) => `2026-10-06T10:00:${String(s).padStart(2, '0')}Z`;

const events: ThreadEvent[] = [
  { type: 'MessageReceived', text: 'Review the **plan**' } as ThreadEvent,
  { type: 'CodingAgentPromptSent' } as ThreadEvent,
  { type: 'CodingAgentTextStreamed', text: 'Reading it first.' } as ThreadEvent,
  { type: 'CodingAgentToolCalled', name: 'Read', args: { file_path: '/repo/plan.md' }, tool_use_id: 't1' } as ThreadEvent,
  { type: 'CodingAgentToolResult', name: '', result: 'ok', tool_use_id: 't1' } as ThreadEvent,
  { type: 'CodingAgentToolCalled', name: 'Agent', args: { description: 'Plan review' }, tool_use_id: 'ag' } as ThreadEvent,
  { type: 'CodingAgentToolCalled', name: 'Grep', args: { pattern: 'approve' }, tool_use_id: 'c1', parent_tool_use_id: 'ag' } as ThreadEvent,
  { type: 'CodingAgentToolResult', name: '', result: 'ok', tool_use_id: 'c1', parent_tool_use_id: 'ag' } as ThreadEvent,
  { type: 'CodingAgentToolResult', name: '', result: 'done', tool_use_id: 'ag' } as ThreadEvent,
  { type: 'CodingAgentTextStreamed', text: 'The plan reads well.' } as ThreadEvent,
  { type: 'SpokenReplyGenerated', text: 'The plan is sound.', interrupted: true } as ThreadEvent,
  { type: 'EventWaitStarted', wait_id: 'w1', tool_use_id: 'aw', watermark: 0, on: [], reason: 'the plan review', expires_at: '2026-10-06T11:00:00Z' } as ThreadEvent,
  { type: 'ResponseFailed', error: 'The model ran out of plan.' } as ThreadEvent,
  {
    type: 'UserQuestionAsked', tool_use_id: 'q1', cc_session_id: '', question: 'Which **plan** wins?', multi_select: false,
    options: [
      { id: 'a', label: 'Implement here', description: 'Approves the *plan*.' },
      { id: 'b', label: 'Fresh session' },
    ],
  } as ThreadEvent,
  { type: 'UserQuestionAnswered', tool_use_id: 'q1', answer: { kind: 'FreeText', text: 'Do *both*', image_hashes: [] } } as ThreadEvent,
  {
    type: 'CodingAgentPermissionRequest', request_id: 'r1', tool_use_id: 'tu1', tool_name: 'Bash',
    input: { command: 'git status', description: 'Show the working tree' }, summary: 'Bash git status',
  } as ThreadEvent,
  { type: 'CodingAgentPermissionResolved', request_id: 'r1', allowed: false, reason: 'Interrupted by an engine restart' } as ThreadEvent,
  {
    type: 'CommandPermissionRequested', request_id: 'r2', tool_use_id: 'tu2', tool_name: 'run_bash',
    command: 'ls -la', summary: 'Lists files.',
  } as ThreadEvent,
  {
    type: 'McpPermissionRequested', request_id: 'r3', tool_use_id: 'tu3', server_id: 's', server_name: 'docs',
    tool_name: 'search', arguments_summary: '{"q":"plan"}',
  } as ThreadEvent,
  {
    type: 'UserQuestionAsked', tool_use_id: 'q2', cc_session_id: '', question: 'Ship it?', multi_select: false,
    options: [{ id: 'y', label: 'Yes' }],
  } as ThreadEvent,
  { type: 'UserQuestionAnswered', tool_use_id: 'q2', answer: { kind: 'Superseded' } } as ThreadEvent,
];

const sideQuestion: SideQuestion = {
  id: 'sq1', threadId: ID, question: 'Why the *plan*?', imageHashes: [], afterSeq: 3, dismissed: false, asks: 1,
  status: 'answered', answer: 'Because it **approves**.',
};

let host: HTMLDivElement;

function threadState(list: ThreadEvent[] = events) {
  const map = new Map<number, StoredEvent>(list.map((e, i) => [i + 1, { ...e, created: at(i), _eventId: `e${i + 1}` } as StoredEvent]));
  const state = makeThreadState(map);
  threadMap.value = new Map([[ID, state]]);
  return state;
}

function drawThread(sideQuestions: SideQuestion[] = [sideQuestion]) {
  const state = threadMap.value.get(ID)!;
  act(() => {
    render(
      <div class="thread-feed">
        {computeExchanges(state).map((exchange) => (
          <ChatExchange
            key={exchangeKey(exchange)}
            exchange={exchange}
            revision={0}
            streamingBuffer=""
            isLast={false}
            threadId={ID}
            threadIsCC={true}
            sessionCodingAgent="claude-code"
            threadIdle={true}
            threadAwaitingAnswer={false}
            threadCanceling={false}
          />
        ))}
        {sideQuestions.map((item) => <SideQuestionCard key={item.id} item={item} />)}
      </div>,
      host,
    );
  });
}

function drawnText(passage: TranscriptPassage): string | null {
  const container = passage.where.inFeed
    ? host.querySelector('.thread-feed')!
    : host.querySelector(`.chat-exchange[data-user-seq="${passage.userSeq}"]`);
  const roots = [...(container?.querySelectorAll(passage.where.selector) ?? [])];
  const root = roots[passage.where.nth ?? 0];
  return root ? collectPageText(root).text : null;
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  stepsExpanded.value = true;
  detailsExpanded.value = true;
  openSubAgentGroups.value = new Set(['ag']);
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
  threadMap.value = new Map();
});

describe('thread find passages', () => {
  it('count each card, step row and side question, as drawn', () => {
    const passages = transcriptPassages(threadState(), freshText, [sideQuestion]);
    drawThread();
    expect(passages.length).toBeGreaterThan(0);
    for (const passage of passages) {
      expect(drawnText(passage), passage.where.selector).toBe(passage.text);
    }
  });

  it('has no find passage for the removed permission note', () => {
    const passages = transcriptPassages(threadState([
      {
        type: 'UserQuestionAsked', tool_use_id: 'apply-card', cc_session_id: '', question: 'Apply the change?',
        multi_select: false, options: [{ id: 'no', label: "Don't allow" }],
        permission_request: { action: 'apply', choices: { no: { kind: 'refuse' } } },
      },
      { type: 'UserQuestionAnswered', tool_use_id: 'apply-card', answer: { kind: 'Selected', option_id: 'no' }, quiet: true },
    ]), freshText);
    drawThread([]);
    expect(host.querySelector('button[aria-pressed="true"]')?.textContent).toBe('✓ Deny');
    expect(host.querySelector('.permission-resolution-note')).toBeNull();
    expect(passages.some(passage => passage.where.selector.endsWith('.permission-resolution-note'))).toBe(false);
  });

  it('count the note on a grant that was not saved, as drawn', () => {
    const passages = transcriptPassages(threadState([
      { type: 'CommandPermissionRequested', request_id: 'r1', tool_use_id: 'tu1', tool_name: 'run_bash', command: 'ls', summary: '' } as ThreadEvent,
      { type: 'CommandPermissionResolved', request_id: 'r1', allowed: true, unsaved_scope: 'narrow' } as ThreadEvent,
    ]), freshText);
    drawThread([]);
    const note = passages.find((p) => p.where.selector.endsWith('.permission-resolution-note'));
    expect(note?.text).toBe(UNSAVED_GRANT_NOTE);
    expect(drawnText(note!)).toBe(note!.text);
  });

  it('count the turn-limit card, as drawn', () => {
    const passages = transcriptPassages(threadState([
      { type: 'MessageReceived', text: 'Go on' } as ThreadEvent,
      { type: 'ResponseGenerated', text: '[ENGINE-LIMIT] Per-turn limit of 50 tool calls reached.' } as ThreadEvent,
    ]), freshText);
    drawThread([]);
    const limit = passages.find((p) => p.where.selector.startsWith('.exchange-engine-limit'));
    expect(limit?.text).toContain('Per-turn limit');
    expect(drawnText(limit!)).toBe(limit!.text);
  });

  it('count the reason on a coding agent exit card, as drawn', () => {
    const passages = transcriptPassages(threadState([
      { type: 'MessageReceived', text: 'Go on' } as ThreadEvent,
      { type: 'ResponseFailed', error: 'segfault', agent_exit: { stage: 'mid_turn', code: 139 } } as ThreadEvent,
    ]), freshText);
    drawThread([]);
    const reason = passages.find((p) => p.where.selector === '.exchange-error-reason');
    expect(reason?.text).toContain('exited with code 139');
    expect(drawnText(reason!)).toBe(reason!.text);
  });

  it('reach every kind the transcript draws', () => {
    const text = transcriptPassages(threadState(), freshText, [sideQuestion])
      .map((p) => p.text.replace(/\u0000/g, ' ').trim());
    expect(text).toEqual(expect.arrayContaining([
      'Which plan wins?',
      'Implement here',
      'Approves the plan.',
      'Do both',
      'No longer active',
      'Closed when Lucidos restarted. Nobody denied it.',
      'Why the plan?',
      'Because it approves.',
    ]));
    const joined = text.join('\n');
    for (const fragment of ['The plan is sound.', 'The plan review', 'The model ran out of plan.', 'git status', 'Show the working tree', 'ls -la', 'Lists files.', '{"q":"plan"}', 'search', 'Plan review']) {
      expect(joined).toContain(fragment);
    }
  });

  it('say what hides them', () => {
    const passages = transcriptPassages(threadState(), freshText, [{ ...sideQuestion, dismissed: true }]);
    const unfoldOf = (text: string) => passages.find((p) => p.text.replace(/\u0000/g, ' ').includes(text))?.unfold;
    expect(unfoldOf('Approves the plan.')).toEqual({ initiator: true });
    expect(unfoldOf('Show the working tree')).toEqual({ initiator: true });
    expect(unfoldOf('Plan review')).toMatchObject({ steps: true });
    expect(unfoldOf('Plan review')).not.toHaveProperty('subAgent');
    expect(unfoldOf('approve')).toMatchObject({ steps: true, subAgent: 'ag' });
    expect(unfoldOf('Because it approves.')).toEqual({ sideQuestion: 'sq1' });
  });
});

describe('command judge failure in the transcript', () => {
  const command: ThreadEvent = {
    type: 'CommandPermissionRequested', request_id: 'r', tool_use_id: 'tu', tool_name: 'run_bash',
    command: 'git status', summary: 'The command guard could not classify this command.', grant_offer: {},
  };

  it.each([true, false])('renders the chat and trigger notices with permanent=%s', (permanent) => {
    const reason = permanent ? 'The selected model is no longer served by its provider.' : 'The command judge timed out.';
    const judge_failure = { reason, permanent };
    const state = threadState([
      { ...command, judge_failure },
      {
        type: 'UserQuestionAsked', cc_session_id: '', tool_use_id: 'trigger-permission', channel: 'trigger',
        question: 'Allow the trigger to run this command?', multi_select: false, options: [{ id: 'once', label: 'Allow once' }],
        permission_request: {
          action: 'run-batch', judge_failure,
          choices: { once: { kind: 'grant', lifetime: 'once', holder: { kind: 'thread', thread_id: ID } } },
        },
      },
    ]);
    drawThread([]);
    for (const requestId of ['r', 'trigger-permission']) {
      const card = host.querySelector(`.permission-body[data-request-id="${requestId}"]`)!;
      const notice = card.querySelector('.permission-text + .judge-fail-notice:has(+ .permission-actions)');
      expect(notice?.querySelector('strong')?.textContent).toBe('Command judge failed — asking you instead');
      expect(notice?.querySelector('p')?.textContent).toBe(reason);
      const button = notice?.querySelector<HTMLButtonElement>('button.action-btn');
      expect(button?.textContent).toBe('Change judge model');
      expect(button?.classList.contains('action-btn-secondary')).toBe(!permanent);
      expect(button?.hasAttribute('data-not-choice')).toBe(true);
    }
    const passages = transcriptPassages(state, freshText);
    for (const text of ['Command judge failed — asking you instead', reason]) {
      const matches = passages.filter(p => p.text === text);
      expect(matches.map(p => p.userSeq)).toEqual([1, 2]);
      for (const match of matches) expect(drawnText(match)).toBe(text);
    }
  });

  it('opens the Command judge row from a command card', () => {
    threadState([{ ...command, judge_failure: { reason: 'The command judge timed out.', permanent: false } }]);
    drawThread([]);
    try {
      const button = host.querySelector<HTMLButtonElement>('.judge-fail-notice button');
      expect(button).not.toBeNull();
      act(() => button?.click());
      expect(activeMenuItem.value).toBe('settings');
      expect(settingsSubview.value).toBe('models');
      expect(settingsScrollTarget.value).toBe('models:command-judge');
    } finally {
      settingsScrollTarget.value = null;
      settingsSubview.value = 'main';
      activeMenuItem.value = 'files';
    }
  });

  it('leaves historical cards without a failure notice', () => {
    threadState([command]);
    drawThread([]);
    expect(host.querySelector('.permission-body')).not.toBeNull();
    expect(host.querySelector('.judge-fail-notice')).toBeNull();
  });
});

describe('script retry outcome in the transcript', () => {
  const refused = 'The trigger was refused a write in artifacts/reports.';
  type Report = Extract<ThreadEvent, { type: 'ScriptTriggerRetryFinished' }>;

  it.each<{ outcome: Report['outcome']; title: string; detail: string }>([
    { outcome: { kind: 'success', summary: 'Wrote the report.' }, title: 'Retry completed (exit 0)', detail: 'Wrote the report.' },
    { outcome: { kind: 'failure', reason: 'The script exited with code 1.' }, title: 'Retry failed', detail: 'The script exited with code 1.' },
  ])('shows $title live and on reload without taking the foreground turn', ({ outcome, title, detail }) => {
    const history: ThreadEvent[] = [
      { type: 'MessageReceived', text: 'Run the report script.', mode: 'engine', channel: 'trigger' },
      { type: 'ResponseFailed', error: refused, request_event_id: 'e1', channel: 'trigger' },
      {
        type: 'UserQuestionAsked', cc_session_id: '', tool_use_id: 'folder-permission', channel: 'trigger',
        question: 'Let the trigger write to this folder?', multi_select: false,
        options: [{ id: 'grant', label: 'Grant and run again' }],
        permission_request: {
          action: 'run-batch',
          choices: { grant: { kind: 'grant', lifetime: 'once', holder: { kind: 'thread', thread_id: ID } } },
        },
      },
      { type: 'UserQuestionAnswered', tool_use_id: 'folder-permission', answer: { kind: 'Selected', option_id: 'grant' }, quiet: true },
      { type: 'MessageReceived', text: 'Explain the refusal.' },
      { type: 'TextStreamed', text: 'Foreground reply', request_event_id: 'e5' },
    ];
    const report: Report = { type: 'ScriptTriggerRetryFinished', trigger_id: 'report', queue_entry_id: 'retry-entry', outcome };
    const finalText: ThreadEvent = { type: 'TextStreamed', text: ' finished.', request_event_id: 'e5' };
    const done: ThreadEvent = { type: 'ResponseGenerated', text: 'Foreground reply finished.', images: [], request_event_id: 'e5' };
    const state = threadState(history);
    state.meta = { ...state.meta, status: 'running' };
    const append = (seq: number, event: ThreadEvent) => handleEvent(threadMap.value, ID, seq, event, at(seq - 1), `e${seq}`);
    const draw = (current: typeof state) => act(() => render(
      <div class="thread-feed">{renderExchanges(computeExchanges(current), ID, current.streamingBuffer)}</div>, host,
    ));
    const row = (seq: number) => host.querySelector(`.chat-exchange[data-user-seq="${seq}"]`);

    draw(state);
    handleEvent(threadMap.value, ID, null, { type: 'CumulativeTextUpdated', text: 'Foreground reply still streaming' });
    append(7, report);
    draw(state);
    expect(state.streamingBuffer).toBe('Foreground reply still streaming');
    const running = computeExchanges(state);
    expect(running[queuedFollowupRun(running, true).activeIndex]?.userSeq).toBe(5);
    expect(row(5)?.textContent).toContain('Foreground reply');
    expect(row(7)?.textContent).not.toContain('Foreground reply');
    expect(row(7)?.textContent).toContain(title);
    expect(row(7)?.textContent).toContain(detail);

    append(8, finalText);
    append(9, done);
    state.meta = { ...state.meta, status: 'idle' };
    for (const reload of [false, true]) {
      const current = reload ? threadState([...history, report, finalText, done]) : state;
      draw(current);
      expect(row(1)?.querySelector('.exchange-error')?.textContent).toContain(refused);
      expect(row(5)?.textContent).toContain('Foreground reply finished.');
      expect(row(7)?.textContent).toContain(title);
      expect(row(7)?.textContent).toContain(detail);
      expect(row(7)?.querySelector('.exchange-status-label, .exchange-status-dot')).toBeNull();
      expect(row(7)?.querySelector('.exchange-error') !== null).toBe(outcome.kind === 'failure');
      const passage = transcriptPassages(current, freshText).find(p => p.userSeq === 7 && p.text.includes(detail));
      expect(passage).toBeDefined();
      expect(drawnText(passage!)).toBe(passage!.text);
      expect(host.querySelector('.permission-actions button[aria-pressed="true"]')?.textContent).toBe('✓ Grant and run again');
      expect(host.querySelector('.permission-resolution-note')).toBeNull();
    }
  });

  it('draws the retry result while the foreground card is still open', () => {
    const state = threadState([
      { type: 'MessageReceived', text: 'Explain the refusal.' },
      {
        type: 'UserQuestionAsked', tool_use_id: 'foreground', cc_session_id: '',
        question: 'What should I explain?', multi_select: false, request_event_id: 'e1',
        options: [{ id: 'first', label: 'The first run' }],
      },
    ]);
    state.meta = { ...state.meta, status: 'waiting_for_user_answer' };
    computeExchanges(state);
    handleEvent(threadMap.value, ID, 3, {
      type: 'ScriptTriggerRetryFinished', trigger_id: 'report', queue_entry_id: 'retry-entry',
      outcome: { kind: 'success', summary: 'Wrote the report.' },
    }, at(2), 'e3');
    const exchanges = computeExchanges(state);
    act(() => render(<div>{renderExchanges(exchanges, ID, '')}</div>, host));
    expect(exchanges.find(isOpenQuestionCard)?.userSeq).toBe(2);
    expect(host.textContent).toContain('What should I explain?');
    expect(host.textContent).toContain('Retry completed (exit 0)');
  });

  it('draws a side question asked after the retry result below it', () => {
    const state = threadState([
      { type: 'MessageReceived', text: 'Run the report script.', mode: 'engine', channel: 'trigger' },
      { type: 'ResponseFailed', error: 'The trigger was refused.', request_event_id: 'e1', channel: 'trigger' },
      {
        type: 'ScriptTriggerRetryFinished', trigger_id: 'report', queue_entry_id: 'retry-entry',
        outcome: { kind: 'success', summary: 'Wrote the report.' },
      },
    ]);
    const side: SideQuestion = {
      id: 'after-retry', threadId: ID, question: 'Where did it write?', imageHashes: [], afterSeq: 3,
      dismissed: false, asks: 1, status: 'answered', answer: 'To artifacts/reports.',
    };
    const exchanges = computeExchanges(state);
    act(() => render(<div class="thread-feed">{renderExchanges(exchanges, ID, '', 0, 0, [side])}</div>, host));
    const retryRow = host.querySelector('.chat-exchange[data-user-seq="3"]');
    expect(retryRow?.textContent).toContain('Retry completed (exit 0)');
    const card = retryRow?.querySelector('.side-question-card[data-side-question-id="after-retry"]');
    expect(card?.textContent).toContain('Where did it write?');
    expect(card?.textContent).toContain('To artifacts/reports.');
    const passage = transcriptPassages(state, freshText, [side]).find(p => p.text.includes('To artifacts/reports.'));
    expect(passage).toBeDefined();
    expect(drawnText(passage!)).toBe(passage!.text);
  });
});

describe('cached passage text', () => {
  it('reads a markdown text afresh once the engine lands, never serving the plain read', async () => {
    vi.resetModules();
    const passages = await import('./transcript-passages');
    const { provideMarkdownEngine } = await import('../../utils/renderMarkdown');
    const read = passages.cachedText(new Map<string, string>());
    const words = (text: string) => text.split('\u0000').map((b) => b.trim()).filter(Boolean);
    expect(words(read.markdown('**bold**'))).toEqual(['**bold**']);
    const engine = await import('../../utils/markdownEngine');
    await engine.loadMarkdownLibraries();
    provideMarkdownEngine(engine);
    expect(words(read.markdown('**bold**'))).toEqual(['bold']);
  });
});
