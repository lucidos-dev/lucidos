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
    expect(pill?.hasAttribute('aria-hidden')).toBe(false);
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

  it('places the mobile pill in the unified trailing cluster outside the title button with an inline spacer', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Mobile check', channel: 'claude_code', codingAgent: 'pi' },
    })]]);

    await act(() => {
      render(<MobileThreadTitleBar />, host);
    });

    const titleBtn = host.querySelector('.mobile-thread-title-row .thread-title-menu');
    const labelEl = titleBtn?.querySelector('.thread-title-label');
    const spacerEl = labelEl?.querySelector('.thread-title-trailing-spacer');
    const trailingEl = host.querySelector('.mobile-thread-title-row .mobile-thread-title-trailing');
    const pill = badge();
    expect(pill).not.toBeNull();
    expect(spacerEl).not.toBeNull();
    expect(spacerEl?.getAttribute('aria-hidden')).toBe('true');
    expect(trailingEl?.contains(pill!)).toBe(true);
    expect(titleBtn?.contains(pill!)).toBe(false);
    expect(pill?.getAttribute('data-coding-agent')).toBe('pi');
    expect(pill?.textContent?.trim()).toBe('Pi');
  });

  it('sets data-pill-below on the mobile title bar when wrapped and clears it cleanly when unwrapped (even with tall users button)', async () => {
    threadMap.value = new Map([[THREAD, makeThreadState(THREAD, {
      meta: { title: 'Short', channel: 'claude_code', codingAgent: 'claude-code' },
    })]]);

    const origGetComputedStyle = window.getComputedStyle;
    const origGetRect = HTMLElement.prototype.getBoundingClientRect;
    let mockLabelHeight = 16.9;
    let mockSpacerHeight = 0;
    let mockSpacerPaddingTop = '0px';
    window.getComputedStyle = ((el: Element, pseudo?: string | null) => {
      const base = origGetComputedStyle.call(window, el, pseudo);
      if (el.classList.contains('thread-title-label')) {
        return new Proxy(base, {
          get(target, prop) {
            if (prop === 'lineHeight') return '16.9px';
            const val = Reflect.get(target, prop);
            return typeof val === 'function' ? val.bind(target) : val;
          },
        });
      }
      if (el.classList.contains('thread-title-trailing-spacer')) {
        return new Proxy(base, {
          get(target, prop) {
            if (prop === 'paddingTop') return mockSpacerPaddingTop;
            const val = Reflect.get(target, prop);
            return typeof val === 'function' ? val.bind(target) : val;
          },
        });
      }
      return base;
    }) as typeof window.getComputedStyle;
    HTMLElement.prototype.getBoundingClientRect = function () {
      if (this.classList.contains('thread-title-label')) {
        return { width: 320, height: mockLabelHeight, top: 0, left: 0, right: 320, bottom: mockLabelHeight, x: 0, y: 0, toJSON() {} } as DOMRect;
      }
      if (this.classList.contains('mobile-thread-title-trailing')) {
        return { width: 120, height: 28, top: 0, left: 200, right: 320, bottom: 28, x: 200, y: 0, toJSON() {} } as DOMRect;
      }
      if (this.classList.contains('thread-title-trailing-spacer')) {
        return { width: 128, height: mockSpacerHeight, top: 0, left: 0, right: 128, bottom: mockSpacerHeight, x: 0, y: 0, toJSON() {} } as DOMRect;
      }
      return origGetRect.call(this);
    };

    try {
      await act(() => {
        render(<MobileThreadTitleBar />, host);
      });
      const barEl = host.querySelector('.mobile-thread-title-bar') as HTMLElement;
      expect(barEl.getAttribute('data-pill-below')).toBeNull();
      expect(barEl.style.getPropertyValue('--trailing-width')).toBe('120px');
      expect(barEl.style.getPropertyValue('--trailing-height')).toBe('28px');

      mockLabelHeight = 33.8;
      await act(() => {
        const thread = threadMap.value.get(THREAD)!;
        thread.meta.title = 'Longer title that wraps onto a second row';
        threadMap.value = new Map(threadMap.value);
      });
      expect(barEl.getAttribute('data-pill-below')).toBe('true');

      const usersButtonHeightPx = 28;
      const wrappedSpacerTopPaddingPx = 2;
      mockSpacerPaddingTop = `${wrappedSpacerTopPaddingPx}px`;
      mockSpacerHeight = usersButtonHeightPx + wrappedSpacerTopPaddingPx;
      mockLabelHeight = usersButtonHeightPx + wrappedSpacerTopPaddingPx;
      await act(() => {
        const thread = threadMap.value.get(THREAD)!;
        thread.meta.title = 'Short again';
        threadMap.value = new Map(threadMap.value);
      });
      expect(barEl.getAttribute('data-pill-below')).toBeNull();
    } finally {
      window.getComputedStyle = origGetComputedStyle;
      HTMLElement.prototype.getBoundingClientRect = origGetRect;
    }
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
