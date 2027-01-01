// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ChatExchange } from '../ChatExchange';
import { renderExchanges } from '../CreateThreadView';
import { HeldMessageRow } from '../chat-exchange-parts';
import { eventRowBody } from '../EventRow';
import { HELD_CALLBACK_NOTE, HELD_MESSAGE_NOTE, HELD_MESSAGE_RESUME_NOTE } from '../../../store/exchange-status';
import { cancelingThreadIds, removingQueuedMessageIds, threadMap } from '../../../store/store';
import type { Exchange, ThreadState } from '../../../store/thread-events';

const PROSE_DELIVERY: Exchange = {
  userEvent: {
    type: 'PromptInjected',
    text: 'An event you subscribed to has arrived',
    mode: 'agent',
    created: '2026-01-01T12:00:00Z',
    _eventId: 'anchor-1',
  },
  userSeq: 4,
  steps: [],
};

const CHILD_RETURNED = {
  userEvent: {
    type: 'ChildThreadCompleted',
    child_thread_id: 'c1',
    child_thread_title: 'Copy file path from editor',
    status: 'success',
    summary: 'done',
    created: '2026-01-01T12:00:00Z',
    _eventId: 'child-1',
  },
  userSeq: 5,
  steps: [],
} as Exchange;

const QUEUED: Exchange = {
  userEvent: {
    type: 'MessageReceived',
    text: 'Also check the diff view',
    created: '2026-01-01T12:01:00Z',
    _eventId: 'queued-1',
  },
  userSeq: 6,
  steps: [],
};

const QUEUED_FROM_PARENT: Exchange = {
  userEvent: {
    type: 'MessageReceived',
    text: 'Parent follow-up not read yet',
    mode: 'agent',
    origin: { kind: 'thread_link', thread_id: 'parent-1', title: 'Parent Thread' },
    created: '2026-01-01T12:02:00Z',
    _eventId: 'queued-parent-1',
  },
  userSeq: 7,
  steps: [],
};

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
  threadMap.value = new Map();
  cancelingThreadIds.value = new Set();
  removingQueuedMessageIds.value = new Set();
});

function draw(exchange: Exchange, awaitingAnswer: boolean, extra: { isQueued?: boolean; readMarker?: 'sent' | 'read' } = {}) {
  act(() => {
    render(
      <ChatExchange
        exchange={exchange}
        revision={0}
        streamingBuffer=""
        isLast={true}
        threadId="tid"
        threadIsCC={false}
        sessionCodingAgent="claude-code"
        threadIdle={awaitingAnswer}
        threadAwaitingAnswer={awaitingAnswer}
        threadCanceling={false}
        {...extra}
      />,
      host,
    );
  });
}

describe('a callback held behind an open question', () => {
  it('puts the note inside the child card and dims only the card', () => {
    draw(CHILD_RETURNED, true);
    const row = host.querySelector('.event-row');
    expect(row?.hasAttribute('data-held')).toBe(true);
    expect(row?.querySelector('.event-row-held-note')?.textContent)
      .toBe(HELD_CALLBACK_NOTE);
    expect(host.querySelector('.initiator-panel')?.hasAttribute('data-held')).toBe(false);
  });

  it('draws no response panel, so no empty agent header', () => {
    draw(CHILD_RETURNED, true);
    expect(host.querySelector('.response-panel')).toBeNull();
    expect(host.textContent).not.toContain('Requesting');
  });

  it('notes and dims a prose body that has no card', () => {
    draw(PROSE_DELIVERY, true);
    const panel = host.querySelector('.initiator-panel');
    expect(panel?.hasAttribute('data-held')).toBe(true);
    expect(panel?.querySelector('.initiator-held-note')?.textContent).toBe(HELD_CALLBACK_NOTE);
    expect(host.querySelector('.response-panel')).toBeNull();
  });

  it('drops the note and returns the panel once answered', () => {
    draw(CHILD_RETURNED, false);
    expect(host.textContent).not.toContain(HELD_CALLBACK_NOTE);
    expect(host.querySelector('[data-held]')).toBeNull();
    expect(host.querySelector('.response-panel')).not.toBeNull();
  });
});

describe('a queued message', () => {
  it('dims behind an open question, keeping Queued and its buttons', () => {
    draw(QUEUED, true, { isQueued: true });
    const panel = host.querySelector('.initiator-panel');
    expect(panel?.hasAttribute('data-held')).toBe(true);
    expect(panel?.querySelector('.initiator-held-note')).toBeNull();
    expect(host.textContent).toContain('Queued');
    expect(host.querySelector('.queued-message-edit')).not.toBeNull();
    expect(host.querySelector('.queued-message-remove')).not.toBeNull();
  });

  it('stays at full strength behind a running turn', () => {
    draw(QUEUED, false, { isQueued: true });
    expect(host.querySelector('[data-held]')).toBeNull();
  });

  it('shows Queued and dims for a queued message from a parent behind an open question', () => {
    draw(QUEUED_FROM_PARENT, true, { isQueued: true, readMarker: 'sent' });
    const panel = host.querySelector('.initiator-panel');
    expect(panel?.hasAttribute('data-held')).toBe(true);
    expect(host.querySelector('.exchange-status-queued')?.textContent).toBe('Queued');
    expect(host.querySelector('.exchange-status-sent')).toBeNull();
    expect(host.querySelector('.response-panel')).toBeNull();
    expect(host.querySelector('.queued-message-edit')).toBeNull();
    expect(host.querySelector('.queued-message-remove')).toBeNull();
  });

  it('shows Queued at full strength for a queued message from a parent behind a running turn', () => {
    draw(QUEUED_FROM_PARENT, false, { isQueued: true, readMarker: 'sent' });
    expect(host.querySelector('[data-held]')).toBeNull();
    expect(host.querySelector('.exchange-status-queued')?.textContent).toBe('Queued');
    expect(host.querySelector('.exchange-status-sent')).toBeNull();
    expect(host.querySelector('.response-panel')).toBeNull();
  });
});

describe('the coding-agent held message', () => {
  const held = { type: 'held_message', held_id: 'h1', sender: 'Lucidos Agent', text: 'hi', released: false } as const;

  it('dims with the delivery note while held', () => {
    act(() => { render(<HeldMessageRow event={held} />, host); });
    const row = host.querySelector('.event-row');
    expect(row?.hasAttribute('data-held')).toBe(true);
    expect(row?.querySelector('.event-row-held-note')?.textContent)
      .toBe(HELD_MESSAGE_NOTE);
    expect(row?.querySelector('.event-row-state')).toBeNull();
  });

  it('tells the user to continue the thread when held with no open card', () => {
    act(() => { render(<HeldMessageRow event={held} awaitingAnswer={false} />, host); });
    const row = host.querySelector('.event-row');
    expect(row?.hasAttribute('data-held')).toBe(true);
    expect(row?.querySelector('.event-row-held-note')?.textContent)
      .toBe(HELD_MESSAGE_RESUME_NOTE);
    expect(row?.querySelector('.event-row-state')).toBeNull();
  });

  it('reads Delivered at full strength once released', () => {
    act(() => { render(<HeldMessageRow event={{ ...held, released: true }} />, host); });
    const row = host.querySelector('.event-row');
    expect(row?.hasAttribute('data-held')).toBe(false);
    expect(row?.querySelector('.event-row-state')?.textContent).toBe('Delivered');
  });

  it('keeps the open-card note in ChatExchange even when CreateThreadView masks threadAwaitingAnswer to false', () => {
    const exchange: Exchange = {
      userEvent: {
        type: 'MessageReceived',
        text: 'Run git status',
        created: '2026-01-01T12:00:00Z',
        _eventId: 'msg-open-1',
      },
      userSeq: 1,
      steps: [
        {
          seq: 2,
          event: {
            type: 'CodingAgentPermissionRequest',
            request_id: 'perm-1',
            tool_use_id: 'tool-1',
            tool_name: 'Bash',
            input: { command: 'git status' },
            summary: 'git status',
            auto_resolved: false,
            created: '2026-01-01T12:00:01Z',
          },
        },
        {
          seq: 3,
          event: {
            type: 'MessageHeld',
            text: 'Parent follow-up',
            mode: 'agent',
            user_image_hashes: [],
            created: '2026-01-01T12:00:02Z',
            _eventId: 'held-open-1',
          },
        },
      ],
    };
    act(() => {
      render(
        <ChatExchange
          exchange={exchange}
          revision={0}
          streamingBuffer=""
          isLast={true}
          threadId="tid"
          threadIsCC={true}
          sessionCodingAgent="claude-code"
          threadIdle={false}
          threadAwaitingAnswer={false}
          threadCanceling={false}
        />,
        host,
      );
    });
    const notes = Array.from(host.querySelectorAll('.event-row-held-note')).map((n) => n.textContent);
    expect(notes).toContain(HELD_MESSAGE_NOTE);
    expect(notes).not.toContain(HELD_MESSAGE_RESUME_NOTE);
  });

  it('switches to the continue-thread note in ChatExchange once Stop closes the card', () => {
    const exchange: Exchange = {
      userEvent: {
        type: 'MessageReceived',
        text: 'Run git status',
        created: '2026-01-01T12:00:00Z',
        _eventId: 'msg-stopped-1',
      },
      userSeq: 1,
      steps: [
        {
          seq: 2,
          event: {
            type: 'CodingAgentPermissionRequest',
            request_id: 'perm-2',
            tool_use_id: 'tool-2',
            tool_name: 'Bash',
            input: { command: 'git status' },
            summary: 'git status',
            auto_resolved: false,
            created: '2026-01-01T12:00:01Z',
          },
        },
        {
          seq: 3,
          event: {
            type: 'MessageHeld',
            text: 'Parent follow-up',
            mode: 'agent',
            user_image_hashes: [],
            created: '2026-01-01T12:00:02Z',
            _eventId: 'held-stopped-1',
          },
        },
        {
          seq: 4,
          event: {
            type: 'CodingAgentPermissionResolved',
            request_id: 'perm-2',
            allowed: false,
            reason: 'session_ended',
            created: '2026-01-01T12:00:03Z',
          },
        },
        {
          seq: 5,
          event: {
            type: 'CodingAgentIdled',
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            coding_agent: 'claude-code',
            created: '2026-01-01T12:00:04Z',
          },
        },
      ],
    };
    act(() => {
      render(
        <ChatExchange
          exchange={exchange}
          revision={0}
          streamingBuffer=""
          isLast={true}
          threadId="tid"
          threadIsCC={true}
          sessionCodingAgent="claude-code"
          threadIdle={true}
          threadAwaitingAnswer={false}
          threadCanceling={false}
        />,
        host,
      );
    });
    const notes = Array.from(host.querySelectorAll('.event-row-held-note')).map((n) => n.textContent);
    expect(notes).toContain(HELD_MESSAGE_RESUME_NOTE);
    expect(notes).not.toContain(HELD_MESSAGE_NOTE);
  });

  function makeCodingThread(status: ThreadState['meta']['status']): ThreadState {
    return {
      meta: {
        id: 'tid',
        title: 'Held thread',
        channel: 'claude_code',
        initiator: 'user',
        saved: false,
        createdAt: '2026-01-01T12:00:00Z',
        updatedAt: '2026-01-01T12:00:00Z',
        status,
        summaryVersion: 0,
        messageCount: 0,
        section: 'inbox',
        activeChildrenCount: 0,
        totalChildrenCount: 0,
        blockingDescendantCount: 0,
        attentionDescendantCount: 0,
        archivableSubThreadCount: 0,
        codingAgent: 'claude-code',
        codingAgentChangeState: { kind: 'none' },
        codingAgentIsExternalRepo: false,
        lastRevivedAt: '',
        state: 'active',
        latestTodoList: null,
        liveEventWaitCount: 0,
        liveEventWaits: [],
      },
      events: new Map(),
      streamingBuffer: '',
      eventsLoaded: true,
      eventsLoadFailed: false,
      lastDbSeq: 0,
      pendingUserMessages: [],
    };
  }

  it('keeps the open-card note on an earlier answered question while a later batched question stays open', () => {
    const answeredFirstQuestion: Exchange = {
      userEvent: {
        type: 'UserQuestionAsked',
        tool_use_id: 'batch-q1',
        cc_session_id: 's1',
        question: 'First question?',
        options: [{ id: 'a', label: 'Yes' }],
        created: '2026-01-01T12:00:00Z',
        _eventId: 'q1-evt',
      },
      userSeq: 1,
      steps: [
        {
          seq: 2,
          event: {
            type: 'MessageHeld',
            text: 'Follow-up held behind the batch',
            mode: 'agent',
            user_image_hashes: [],
            created: '2026-01-01T12:00:01Z',
            _eventId: 'held-batch-1',
          },
        },
        {
          seq: 3,
          event: {
            type: 'UserQuestionAnswered',
            tool_use_id: 'batch-q1',
            answer: { kind: 'Selected', option_id: 'a' },
            created: '2026-01-01T12:00:02Z',
          },
        },
      ],
    };
    const openSecondQuestion: Exchange = {
      userEvent: {
        type: 'UserQuestionAsked',
        tool_use_id: 'batch-q2',
        cc_session_id: 's1',
        question: 'Second question?',
        options: [{ id: 'b', label: 'Continue' }],
        created: '2026-01-01T12:00:03Z',
        _eventId: 'q2-evt',
      },
      userSeq: 4,
      steps: [],
    };
    const canceledSecondQuestion: Exchange = {
      ...openSecondQuestion,
      revision: 1,
      steps: [
        {
          seq: 5,
          event: {
            type: 'UserQuestionAnswered',
            tool_use_id: 'batch-q2',
            answer: { kind: 'Canceled' },
            created: '2026-01-01T12:00:04Z',
          },
        },
      ],
    };

    threadMap.value = new Map([['tid', makeCodingThread('waiting_for_user_answer')]]);
    act(() => {
      render(<div>{renderExchanges([answeredFirstQuestion, openSecondQuestion], 'tid', '')}</div>, host);
    });
    const whileOpenNotes = Array.from(host.querySelectorAll('.event-row-held-note')).map((n) => n.textContent);
    expect(whileOpenNotes).toContain(HELD_MESSAGE_NOTE);
    expect(whileOpenNotes).not.toContain(HELD_MESSAGE_RESUME_NOTE);

    threadMap.value = new Map([['tid', makeCodingThread('idle')]]);
    act(() => {
      render(<div>{renderExchanges([answeredFirstQuestion, canceledSecondQuestion], 'tid', '')}</div>, host);
    });
    const afterStopNotes = Array.from(host.querySelectorAll('.event-row-held-note')).map((n) => n.textContent);
    expect(afterStopNotes).toContain(HELD_MESSAGE_RESUME_NOTE);
    expect(afterStopNotes).not.toContain(HELD_MESSAGE_NOTE);
  });

  it('keeps the continue-thread note when the only open card is a quiet trigger grant card', () => {
    const canceledAgentQuestion: Exchange = {
      userEvent: {
        type: 'UserQuestionAsked',
        tool_use_id: 'agent-q1',
        cc_session_id: 's1',
        question: 'Proceed?',
        options: [{ id: 'a', label: 'Yes' }],
        created: '2026-01-01T12:00:00Z',
        _eventId: 'agent-q1-evt',
      },
      userSeq: 1,
      steps: [
        {
          seq: 2,
          event: {
            type: 'MessageHeld',
            text: 'Agent follow-up held while question was open',
            mode: 'agent',
            user_image_hashes: [],
            created: '2026-01-01T12:00:01Z',
            _eventId: 'held-quiet-1',
          },
        },
        {
          seq: 3,
          event: {
            type: 'UserQuestionAnswered',
            tool_use_id: 'agent-q1',
            answer: { kind: 'Canceled' },
            created: '2026-01-01T12:00:02Z',
          },
        },
      ],
    };
    const openQuietGrantCard: Exchange = {
      userEvent: {
        type: 'UserQuestionAsked',
        tool_use_id: 'grant-1',
        cc_session_id: '',
        question: 'Allow curl for this trigger?',
        options: [{ id: 'allow', label: 'Always allow' }],
        permission_request: {
          action: 'grant-trigger-programs',
          choices: {},
          wakes_thread: false,
        },
        created: '2026-01-01T12:00:03Z',
        _eventId: 'grant-1-evt',
      },
      userSeq: 4,
      steps: [
        {
          seq: 5,
          event: {
            type: 'MessageHeld',
            text: 'Second follow-up held behind the unreleased backlog',
            mode: 'agent',
            user_image_hashes: [],
            created: '2026-01-01T12:00:04Z',
            _eventId: 'held-quiet-2',
          },
        },
      ],
    };

    threadMap.value = new Map([['tid', makeCodingThread('waiting_for_user_answer')]]);
    act(() => {
      render(<div>{renderExchanges([canceledAgentQuestion, openQuietGrantCard], 'tid', '')}</div>, host);
    });
    const notes = Array.from(host.querySelectorAll('.event-row-held-note')).map((n) => n.textContent);
    expect(notes).toEqual([HELD_MESSAGE_RESUME_NOTE, HELD_MESSAGE_RESUME_NOTE]);

    const canceledExchangeEl = host.querySelector('[data-event-id="agent-q1-evt"]');
    expect(canceledExchangeEl?.querySelector('.response-panel')).toBeNull();
    expect(canceledExchangeEl?.querySelector('.exchange-status-done')).toBeNull();
    expect(canceledExchangeEl?.querySelector('.exchange-status-canceled')?.textContent).toContain('Canceled');
    expect(canceledExchangeEl?.querySelector('.held-under-card [data-role="held-message-row"]')).not.toBeNull();
  });
});

it('an event row without a held note neither dims nor notes', () => {
  act(() => { render(eventRowBody({ kind: 'delivery', subject: 'x', stateLabel: 'Arrived' }), host); });
  expect(host.querySelector('[data-held]')).toBeNull();
  expect(host.querySelector('.event-row-held-note')).toBeNull();
});
