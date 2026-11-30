// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { DesktopThreadTitleBar } from '../ThreadView';
import { MobileThreadTitleBar } from '../../layout/MobileAppHeader';
import { focusedThreadId, inputMode, threadMap } from '../../../store/store';
import { patchComposeSelection, clearComposeSelection } from '../../../store/composeSelections';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';

const THREAD = 'thread-harness-1';
let host: HTMLDivElement;

function badge(): HTMLElement | null {
  return host.querySelector('.thread-harness-badge');
}

beforeEach(() => {
  threadMap.value = new Map();
  focusedThreadId.value = THREAD;
  inputMode.value = { type: 'do' };
  clearComposeSelection(THREAD);
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  threadMap.value = new Map();
  focusedThreadId.value = null;
  inputMode.value = { type: 'do' };
  clearComposeSelection(THREAD);
});

describe('ThreadHarnessBadge', () => {
  it('shows the current coding agent pill after the title on desktop and updates when the harness changes', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Refactor auth', channel: 'claude_code', codingAgent: 'claude-code' },
    })]]);

    await act(() => {
      render(<DesktopThreadTitleBar threadId={THREAD} />, host);
    });

    const titleEl = host.querySelector('.thread-view-header .thread-title-menu');
    const pill = badge();
    expect(pill).not.toBeNull();
    expect(titleEl?.nextElementSibling).toBe(pill);
    expect(pill?.getAttribute('data-coding-agent')).toBe('claude-code');
    expect(pill?.textContent?.trim()).toBe('Claude Code');
    expect(pill?.querySelector('.claude-icon')).not.toBeNull();

    await act(() => {
      const thread = threadMap.value.get(THREAD)!;
      thread.meta.codingAgent = 'pi';
      threadMap.value = new Map(threadMap.value);
    });

    expect(badge()?.getAttribute('data-coding-agent')).toBe('pi');
    expect(badge()?.textContent?.trim()).toBe('Pi');
    expect(badge()?.querySelector('.pi-icon')).not.toBeNull();

    await act(() => {
      const thread = threadMap.value.get(THREAD)!;
      thread.meta.codingAgent = 'codex';
      threadMap.value = new Map(threadMap.value);
    });

    expect(badge()?.getAttribute('data-coding-agent')).toBe('codex');
    expect(badge()?.textContent?.trim()).toBe('Codex');
    expect(badge()?.querySelector('.codex-icon')).not.toBeNull();
  });

  it('shows the pill in the mobile thread title row as well', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Mobile check', channel: 'claude_code', codingAgent: 'pi' },
    })]]);

    await act(() => {
      render(<MobileThreadTitleBar />, host);
    });

    const titleEl = host.querySelector('.mobile-thread-title-row .thread-title-menu');
    const pill = badge();
    expect(pill).not.toBeNull();
    expect(titleEl?.nextElementSibling).toBe(pill);
    expect(pill?.getAttribute('data-coding-agent')).toBe('pi');
    expect(pill?.textContent?.trim()).toBe('Pi');
  });

  it('reflects live coding-agent selection while composing and hides in chat mode', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'New thread', state: 'composing', channel: 'chat' },
    })]]);
    inputMode.value = { type: 'coding_agent' };
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<DesktopThreadTitleBar threadId={THREAD} />, host);
    });

    expect(badge()?.getAttribute('data-coding-agent')).toBe('pi');
    expect(badge()?.textContent?.trim()).toBe('Pi');

    await act(() => {
      patchComposeSelection(THREAD, { codingAgent: 'codex' });
    });

    expect(badge()?.getAttribute('data-coding-agent')).toBe('codex');
    expect(badge()?.textContent?.trim()).toBe('Codex');

    await act(() => {
      inputMode.value = { type: 'do' };
    });

    expect(badge()).toBeNull();
  });

  it('does not render for non-coding-agent threads', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Plain chat', channel: 'chat' },
    })]]);

    await act(() => {
      render(<DesktopThreadTitleBar threadId={THREAD} />, host);
    });

    expect(badge()).toBeNull();
  });
});
