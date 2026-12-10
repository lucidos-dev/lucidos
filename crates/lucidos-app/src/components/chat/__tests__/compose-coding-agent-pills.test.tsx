// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

const mockSelectAgent = vi.fn();

vi.mock('../../../api/client/settings', async (original) => ({
  ...(await original<typeof import('../../../api/client/settings')>()),
  getCodingAgentUpdates: vi.fn(),
}));

vi.mock('../../../store/actions/compose', async () => {
  const actual = await vi.importActual<typeof import('../../../store/actions/compose')>('../../../store/actions/compose');
  return {
    ...actual,
    selectComposeCodingAgent: (...args: unknown[]) => mockSelectAgent(...args),
  };
});

import { ComposeDestinationRow } from '../ComposeDestinationRow';
import { repositories, appsList } from '../../../store/store';
import { patchComposeSelection, clearComposeSelection } from '../../../store/composeSelections';

import { getCodingAgentUpdates, type CodingAgentUpdateStatus } from '../../../api/client/settings';
import { codingAgentUpdates } from '../../../store/codingAgentUpdates';

function managedStatus(agent: 'pi' | 'copilot'): CodingAgentUpdateStatus {
  return {
    agent,
    state: 'installed',
    source: 'managed',
    provider_missing: false,
    path: '/opt/agent',
    installed_version: '1.0.0',
    latest_version: null,
    archive_size_bytes: null,
    source_host: 'api.github.com',
    update_pending: false,
    skipped: false,
    last_error: null,
    check_error: null,
  };
}

const THREAD = 'compose-pills-thread';
let host: HTMLDivElement;

beforeEach(() => {
  vi.mocked(getCodingAgentUpdates).mockReset().mockResolvedValue([managedStatus('pi')]);
  codingAgentUpdates.value = { status: 'loaded', data: [managedStatus('pi')] };
  mockSelectAgent.mockReset();
  repositories.value = { status: 'loaded', data: [] };
  appsList.value = { status: 'loaded', data: [] };
  clearComposeSelection(THREAD);
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  clearComposeSelection(THREAD);
  vi.useRealTimers();
});

describe('ComposeDestinationRow coding-agent pills', () => {
  it('renders shared CodingAgentPill buttons in the destination row after the picker when a coding target is selected', async () => {
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const destRow = host.querySelector('.compose-destination-row');
    const picker = destRow?.querySelector('.compose-destination-picker');
    const pillsWrap = destRow?.querySelector('.compose-coding-agent-pills');
    expect(destRow).not.toBeNull();
    expect(picker).not.toBeNull();
    expect(pillsWrap).not.toBeNull();
    expect(picker?.nextElementSibling).toBe(pillsWrap);

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.map(p => p.textContent?.trim())).toEqual(['Claude Code', 'Codex', 'Pi']);
    expect(pills.map(p => p.getAttribute('aria-pressed'))).toEqual(['false', 'false', 'true']);

    await act(() => {
      pills[1].click();
    });
    expect(mockSelectAgent).toHaveBeenCalledWith(THREAD, 'codex');
  });

  it('hides the coding-agent pills when Lucidos Agent is selected', async () => {
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="lucidos" fading={false} />, host);
    });

    expect(host.querySelector('.compose-coding-agent-pills')).toBeNull();
  });

  it('shows a disabled Pi unavailable pill when Pi is selected but not installed', async () => {
    codingAgentUpdates.value = { status: 'loaded', data: [] };
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.map(p => p.textContent?.trim())).toEqual(['Claude Code', 'Codex', 'Pi unavailable']);
    expect(pills[2].disabled).toBe(true);
    expect(pills[2].getAttribute('aria-pressed')).toBe('true');
  });

  it('keeps the Pi pill at its normal label while install status is still loading', async () => {
    codingAgentUpdates.value = { status: 'loading' };
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.map(p => p.textContent?.trim())).toEqual(['Claude Code', 'Codex', 'Pi']);
    expect(pills[2].disabled).toBe(false);
    expect(pills[2].getAttribute('aria-pressed')).toBe('true');
  });

  it('prefetches managed status while on Lucidos Agent', async () => {
    codingAgentUpdates.value = { status: 'not-loaded' };
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="lucidos" fading={false} />, host);
    });

    expect(getCodingAgentUpdates).toHaveBeenCalledOnce();
  });

  it('animates the coding-agent pills in on arrival and lingers with leaving on exit', async () => {
    vi.useFakeTimers();
    const rafCallbacks: FrameRequestCallback[] = [];
    const origRaf = window.requestAnimationFrame;
    const origCaf = window.cancelAnimationFrame;
    window.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      rafCallbacks.push(cb);
      return rafCallbacks.length;
    }) as typeof window.requestAnimationFrame;
    window.cancelAnimationFrame = (() => {}) as typeof window.cancelAnimationFrame;

    try {
      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="lucidos" fading={false} />, host);
      });
      expect(host.querySelector('.compose-coding-agent-pills')).toBeNull();

      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
      });
      const arrived = host.querySelector('.compose-coding-agent-pills');
      expect(arrived).not.toBeNull();
      expect(arrived?.classList.contains('entering')).toBe(true);

      await act(() => {
        while (rafCallbacks.length) rafCallbacks.shift()!(0);
      });
      expect(host.querySelector('.compose-coding-agent-pills')?.classList.contains('entering')).toBe(false);

      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="lucidos" fading={false} />, host);
      });
      const leaving = host.querySelector('.compose-coding-agent-pills');
      expect(leaving).not.toBeNull();
      expect(leaving?.classList.contains('leaving')).toBe(true);
      expect(leaving?.getAttribute('aria-hidden')).toBe('true');
      expect(leaving?.hasAttribute('inert')).toBe(true);

      await act(() => {
        vi.advanceTimersByTime(300);
      });
      expect(host.querySelector('.compose-coding-agent-pills')).toBeNull();
    } finally {
      window.requestAnimationFrame = origRaf;
      window.cancelAnimationFrame = origCaf;
    }
  });

  it('rechecks both agents with one request when opening the destination picker', async () => {
    const pi = managedStatus('pi');
    const copilot = managedStatus('copilot');
    codingAgentUpdates.value = { status: 'loaded', data: [pi, { ...copilot, provider_missing: true }] };
    let settle!: (rows: CodingAgentUpdateStatus[]) => void;
    const refresh = new Promise<CodingAgentUpdateStatus[]>((resolve) => { settle = resolve; });
    vi.mocked(getCodingAgentUpdates).mockReturnValueOnce(refresh);
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });
    const trigger = host.querySelector<HTMLButtonElement>('.compose-destination-picker .dropdown-trigger');
    expect(trigger).not.toBeNull();
    await act(() => { trigger!.click(); });
    expect(getCodingAgentUpdates).toHaveBeenCalledOnce();

    const pills = () => [...host.querySelectorAll('.compose-coding-agent-pills button')].map((p) => p.textContent?.trim());
    expect(pills()).toContain('Pi');
    expect(pills()).not.toContain('Copilot');
    await act(async () => {
      settle([{ ...pi, provider_missing: true }, copilot]);
      await refresh;
    });
    expect(pills()).not.toContain('Pi');
    expect(pills()).toContain('Copilot');
  });

  it('cancels mousedown on coding-agent pills so the prompt focus ring does not blink on tap or click', async () => {
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.length).toBeGreaterThan(0);
    for (const pill of pills) {
      const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
      pill.dispatchEvent(down);
      expect(down.defaultPrevented).toBe(true);
    }
  });

  it('orders coding-agent pills before the destination picker in DOM and tab order when wrapped onto two rows, and restores order when wide', async () => {
    const callbacks = new Set<() => void>();
    const origRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      private cb: () => void;
      constructor(cb: ResizeObserverCallback) {
        this.cb = () => cb([], this as unknown as ResizeObserver);
      }
      observe() { callbacks.add(this.cb); }
      unobserve() {}
      disconnect() { callbacks.delete(this.cb); }
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    let availWidth = 320;
    Object.defineProperty(host, 'clientWidth', { configurable: true, get: () => availWidth });

    const origRect = HTMLElement.prototype.getBoundingClientRect;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      const row = this.closest('.compose-destination-row');
      const isStacked = row?.getAttribute('data-stacked') === 'true';
      if (this.classList.contains('compose-destination-picker')) {
        const top = isStacked || availWidth < 400 ? 40 : 10;
        return new DOMRect(0, top, 160, 26);
      }
      if (this.classList.contains('segmented-control')) {
        const top = isStacked || availWidth < 400 ? 10 : 10;
        return new DOMRect(isStacked || availWidth < 400 ? 0 : 166, top, 220, 24);
      }
      return origRect.call(this);
    });

    try {
      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
      });

      const destRow = host.querySelector('.compose-destination-row')!;
      const pillsWrap = destRow.querySelector('.compose-coding-agent-pills')!;
      const picker = destRow.querySelector('.compose-destination-picker')!;

      expect(destRow.getAttribute('data-stacked')).toBe('true');
      expect(pillsWrap.nextElementSibling).toBe(picker);

      const focusables = [...destRow.querySelectorAll<HTMLButtonElement>('button')];
      expect(focusables.map(b => b.classList.contains('coding-agent-pill'))).toEqual([true, true, true, false]);
      expect(focusables[focusables.length - 1].classList.contains('dropdown-trigger')).toBe(true);

      focusables[3].focus();
      expect(document.activeElement).toBe(focusables[3]);

      availWidth = 600;
      await act(() => {
        for (const cb of [...callbacks]) cb();
      });

      expect(destRow.getAttribute('data-stacked')).toBeNull();
      expect(picker.nextElementSibling).toBe(pillsWrap);
      expect(document.activeElement).toBe(focusables[3]);

      const wideFocusables = [...destRow.querySelectorAll<HTMLButtonElement>('button')];
      expect(wideFocusables[0].classList.contains('dropdown-trigger')).toBe(true);
      expect(wideFocusables.slice(1).every(b => b.classList.contains('coding-agent-pill'))).toBe(true);
    } finally {
      vi.restoreAllMocks();
      globalThis.ResizeObserver = origRO;
    }
  });

  it('does not oscillate at a fractional-pixel wrap boundary', async () => {
    const availWidth = 400;
    Object.defineProperty(host, 'clientWidth', { configurable: true, get: () => availWidth });

    let rectCalls = 0;
    const origRect = HTMLElement.prototype.getBoundingClientRect;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this.classList.contains('compose-destination-picker')) {
        rectCalls += 1;
        return new DOMRect(0, 40, 180.25, 26);
      }
      if (this.classList.contains('segmented-control')) {
        return new DOMRect(0, 10, 220, 24);
      }
      return origRect.call(this);
    });

    try {
      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
      });

      const destRow = host.querySelector('.compose-destination-row')!;
      expect(destRow.getAttribute('data-stacked')).toBe('true');
      expect(rectCalls).toBeLessThan(10);
    } finally {
      vi.restoreAllMocks();
    }
  });

  it('unstacks a stretched phone picker during 1px-step widening and when pills shrink at the same width', async () => {
    const callbacks = new Set<() => void>();
    const origRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      private cb: () => void;
      constructor(cb: ResizeObserverCallback) {
        this.cb = () => cb([], this as unknown as ResizeObserver);
      }
      observe() { callbacks.add(this.cb); }
      unobserve() {}
      disconnect() { callbacks.delete(this.cb); }
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    let availWidth = 396;
    let pillsWidth = 220;
    const naturalPickerWidth = 180;
    Object.defineProperty(host, 'clientWidth', { configurable: true, get: () => availWidth });

    const origRect = HTMLElement.prototype.getBoundingClientRect;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      const row = this.closest('.compose-destination-row');
      const isStacked = row?.getAttribute('data-stacked') === 'true';
      const wraps = naturalPickerWidth + pillsWidth > availWidth;
      if (this.classList.contains('compose-destination-picker')) {
        const width = isStacked ? availWidth : naturalPickerWidth;
        const top = isStacked || wraps ? 40 : 10;
        return new DOMRect(0, top, width, 26);
      }
      if (this.classList.contains('segmented-control')) {
        return new DOMRect(isStacked || wraps ? 0 : naturalPickerWidth, 10, pillsWidth, 24);
      }
      return origRect.call(this);
    });

    try {
      await act(() => {
        render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
      });

      const destRow = host.querySelector('.compose-destination-row')!;
      expect(destRow.getAttribute('data-stacked')).toBe('true');

      for (let w = 397; w <= 402; w += 1) {
        availWidth = w;
        await act(() => {
          for (const cb of [...callbacks]) cb();
        });
      }
      expect(destRow.getAttribute('data-stacked')).toBeNull();

      availWidth = 390;
      await act(() => {
        for (const cb of [...callbacks]) cb();
      });
      expect(destRow.getAttribute('data-stacked')).toBe('true');

      pillsWidth = 190;
      await act(() => {
        for (const cb of [...callbacks]) cb();
      });
      expect(destRow.getAttribute('data-stacked')).toBeNull();
    } finally {
      vi.restoreAllMocks();
      globalThis.ResizeObserver = origRO;
    }
  });
});
