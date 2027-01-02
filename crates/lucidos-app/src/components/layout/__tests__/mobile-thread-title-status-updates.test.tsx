// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { MobileThreadTitleBar } from '../MobileAppHeader';
import { SubThreadRow } from '../../chat/WaitingPanel';
import { focusedThreadId, threadMap } from '../../../store/store';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';

const THREAD = 'thread-mobile-status-1';
let host: HTMLDivElement;

beforeEach(() => {
  threadMap.value = new Map();
  focusedThreadId.value = THREAD;
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  threadMap.value = new Map();
  focusedThreadId.value = null;
});

describe('MobileThreadTitleBar status updates on in-place thread mutation', () => {
  it('switches from running spinner to question badge when status changes to waiting_for_user_answer', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Parked question check', status: 'running', channel: 'claude_code', codingAgent: 'pi' },
    })]]);

    await act(() => {
      render(<MobileThreadTitleBar />, host);
    });

    expect(host.querySelector('.thread-status-running')).not.toBeNull();
    expect(host.querySelector('.mini-spinner')).not.toBeNull();
    expect(host.querySelector('.thread-status-question-badge')).toBeNull();

    await act(() => {
      const thread = threadMap.value.get(THREAD)!;
      (thread.meta as { status: string }).status = 'waiting_for_user_answer';
      threadMap.value = new Map(threadMap.value);
    });

    expect(host.querySelector('.thread-status-running')).toBeNull();
    expect(host.querySelector('.mini-spinner')).toBeNull();
    expect(host.querySelector('.thread-status-question')).not.toBeNull();
    expect(host.querySelector('.thread-status-question-badge')).not.toBeNull();

    await act(() => {
      const thread = threadMap.value.get(THREAD)!;
      (thread.meta as { status: string }).status = 'idle';
      threadMap.value = new Map(threadMap.value);
    });

    expect(host.querySelector('.thread-status-question')).toBeNull();
    expect(host.querySelector('.thread-status-idle')).not.toBeNull();
  });

  it('updates SubThreadRow status icon when child meta mutates in place with a stable onOpen callback', async () => {
    const child = makeThreadState('child-1', {
      meta: { title: 'Child task', status: 'running' },
    });
    threadMap.value = new Map([['child-1', child]]);
    const onOpen = () => {};

    await act(() => {
      render(<ul><SubThreadRow child={child} onOpen={onOpen} /></ul>, host);
    });

    expect(host.querySelector('.thread-status-running .mini-spinner')).not.toBeNull();

    await act(() => {
      (child.meta as { status: string }).status = 'waiting_for_user_answer';
      threadMap.value = new Map(threadMap.value);
    });

    expect(host.querySelector('.thread-status-running')).toBeNull();
    expect(host.querySelector('.thread-status-question-badge')).not.toBeNull();
  });
});
