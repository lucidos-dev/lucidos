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

    const header = host.querySelector('.thread-view-header');
    const titleEl = host.querySelector('.thread-view-header .thread-title-menu');
    const pill = badge();
    expect(pill).not.toBeNull();
    expect(titleEl).not.toBeNull();
    expect(header?.lastElementChild).toBe(pill);
    expect(pill?.getAttribute('data-coding-agent')).toBe('claude-code');
    expect(pill?.textContent?.trim()).toBe('Claude Code');
    expect(pill?.getAttribute('aria-label')).toBe('Claude Code');
    expect(pill?.getAttribute('data-tooltip')).toBe('Claude Code');
    expect(pill?.hasAttribute('aria-hidden')).toBe(false);
    expect(pill?.querySelector('.claude-icon')).not.toBeNull();

    await act(() => {
      const thread = threadMap.value.get(THREAD)!;
      thread.meta.codingAgent = 'pi';
      threadMap.value = new Map(threadMap.value);
    });

    expect(badge()?.getAttribute('data-coding-agent')).toBe('pi');
    expect(badge()?.textContent?.trim()).toBe('Pi');
    expect(badge()?.getAttribute('aria-label')).toBe('Pi');
    expect(badge()?.getAttribute('data-tooltip')).toBe('Pi');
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

  it('places the mobile badge in the trailing flex cluster outside the title button with no inline spacer', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Mobile check', channel: 'claude_code', codingAgent: 'pi' },
    })]]);

    await act(() => {
      render(<MobileThreadTitleBar />, host);
    });

    const titleBtn = host.querySelector('.mobile-thread-title-row .thread-title-menu');
    const trailingEl = host.querySelector('.mobile-thread-title-row .mobile-thread-title-trailing');
    const pill = badge();
    expect(pill).not.toBeNull();
    expect(host.querySelector('.thread-title-trailing-spacer')).toBeNull();
    expect(trailingEl?.contains(pill!)).toBe(true);
    expect(titleBtn?.contains(pill!)).toBe(false);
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
