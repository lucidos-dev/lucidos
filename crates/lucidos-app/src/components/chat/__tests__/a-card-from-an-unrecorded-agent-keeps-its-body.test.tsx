// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { renderExchanges } from '../CreateThreadView';
import { cancelingThreadIds, removingQueuedMessageIds, threadMap } from '../../../store/store';
import type { Exchange, StoredEvent, ThreadState } from '../../../store/thread-events';

const TS = '2026-10-23T12:00:00Z';

function unrecordedAgentThread(): ThreadState {
  return {
    meta: {
      id: 't1',
      title: 'Legacy thread',
      channel: 'claude_code',
      initiator: 'user',
      saved: false,
      createdAt: TS,
      updatedAt: TS,
      status: 'waiting_for_user_answer',
      summaryVersion: 0,
      messageCount: 0,
      section: 'inbox',
      activeChildrenCount: 0,
      totalChildrenCount: 0,
      blockingDescendantCount: 0,
      attentionDescendantCount: 0,
      archivableSubThreadCount: 0,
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

function openQuestion(): Exchange {
  return {
    userEvent: { type: 'UserQuestionAsked', tool_use_id: 'q-1', question: 'Which way?', options: [{ id: 'left', label: 'Left' }, { id: 'right', label: 'Right' }], created: TS, _eventId: 'q-1' } as StoredEvent,
    userSeq: 1,
    steps: [],
  };
}

function openPermission(): Exchange {
  return {
    userEvent: { type: 'CodingAgentPermissionRequest', request_id: 'p-1', tool_use_id: 'tu-1', tool_name: 'Edit', input: { file_path: '/tmp/x.txt' }, summary: 'Edit /tmp/x.txt', created: TS, _eventId: 'p-1' } as StoredEvent,
    userSeq: 1,
    steps: [],
  };
}

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  cancelingThreadIds.value = new Set();
  removingQueuedMessageIds.value = new Set();
  threadMap.value = new Map([['t1', unrecordedAgentThread()]]);
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
});

function draw(exchanges: Exchange[]): void {
  act(() => { render(<div>{renderExchanges(exchanges, 't1', '')}</div>, host); });
}

describe('a card from a session whose coding agent was never recorded', () => {
  it('draws the question and its options in the card, not behind a Details fold', () => {
    draw([openQuestion()]);
    const body = host.querySelector('.initiator-panel-lucidos .question-body');
    expect(body?.textContent).toContain('Which way?');
    expect(body?.querySelectorAll('.question-option')).toHaveLength(2);
    expect(host.querySelector('.initiator-label')?.textContent).toBe('Coding agent');
  });

  it('draws the permission request in the card, not behind a Details fold', () => {
    draw([openPermission()]);
    expect(host.querySelector('.initiator-panel-lucidos .permission-body')).not.toBeNull();
    expect(host.querySelector('.initiator-label')?.textContent).toBe('Coding agent');
  });
});
