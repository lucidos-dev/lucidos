// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { RungButtons } from '../RungButtons';
import { SPINNER_DELAY_MS } from '../../../utils/loadingTiming';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
});

const shown = { name: 'Opus 5.5', effort: 'medium', position: null, intelligence: null };

function draw(props: Partial<Parameters<typeof RungButtons>[0]> = {}) {
  const onOpen = vi.fn();
  act(() => {
    render(
      <RungButtons shown={shown} expanded={false} onOpen={onOpen} {...props} />,
      host,
    );
  });
  return { onOpen };
}

const steps = () => Array.from(host.querySelectorAll<HTMLButtonElement>('.rung-step'));

describe('the pill', () => {
  it('carries name and effort inside a centered pair and hidden sizers outside the label', () => {
    draw({ sizerNames: ['Opus 5.5', 'Gemini 4 Neon'] });
    const trigger = host.querySelector('.rung-pill .rung-trigger')!;
    const label = trigger.querySelector('.rung-label')!;
    const pair = label.querySelector('.rung-pair')!;
    const sizers = Array.from(trigger.querySelectorAll('.rung-sizer')).map((el) => el.textContent);
    expect(trigger.querySelector('svg.rung-menu-icon')).toBeNull();
    expect(sizers).toEqual(['Opus 5.5', 'Gemini 4 Neon']);
    expect(pair.querySelector('.rung-name')!.textContent).toBe('Opus 5.5');
    expect(pair.querySelector('.rung-effort')!.textContent).toBe('medium');
    expect(label.textContent).toBe('Opus 5.5medium');
  });

  it('marks the loading face until the current selection arrives', () => {
    draw({ shown: null });
    const pill = host.querySelector('.rung-pill')!;
    expect(pill.hasAttribute('data-pending')).toBe(true);
    draw({ shown });
    expect(pill.hasAttribute('data-pending')).toBe(false);
  });

  it('is never the send button', () => {
    draw();
    expect(host.querySelector('.send-cancel-morph')).toBeNull();
    expect(host.querySelector('[aria-label="Send message"]')).toBeNull();
  });

  it('opens the list on a press', () => {
    const { onOpen } = draw();
    act(() => { host.querySelector<HTMLButtonElement>('.rung-trigger')!.click(); });
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it('keeps its face and blocks clicks and arrow keys while disabled', () => {
    const prev = vi.fn();
    const next = vi.fn();
    const { onOpen } = draw({ disabledReason: 'Answer the question first', step: { prev, next } });
    for (const button of host.querySelectorAll<HTMLButtonElement>('button')) {
      expect(button.getAttribute('aria-disabled')).toBe('true');
      expect(button.getAttribute('data-tooltip')).toBe('Answer the question first');
      act(() => {
        button.click();
        button.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      });
    }
    expect(onOpen).not.toHaveBeenCalled();
    expect(prev).not.toHaveBeenCalled();
    expect(next).not.toHaveBeenCalled();
    expect(host.querySelector('.rung-name')!.textContent).toBe(shown.name);
  });

  it('names the pair for a screen reader', () => {
    draw();
    expect(host.querySelector('.rung-trigger')!.getAttribute('aria-label'))
      .toBe('Model and effort: Opus 5.5, medium. Choose another');
  });

  it('stays blank during the delay gate instead of flashing "Model and effort", then shows a skeleton', () => {
    vi.useFakeTimers();
    try {
      draw({ shown: null });
      const trigger = host.querySelector('.rung-trigger')!;
      expect(trigger.textContent).toBe('');
      expect(trigger.getAttribute('aria-label')).toBe('Choose model and effort');
      expect(host.querySelector('.sk-bar')).toBeNull();

      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS - 1); });
      expect(host.querySelector('.sk-bar')).toBeNull();

      act(() => { vi.advanceTimersByTime(1); });
      expect(host.querySelectorAll('.loading-fade-skeleton .sk-bar')).toHaveLength(2);
      expect(host.querySelector('.loading-fade-skeleton .rung-name .sk-bar')).not.toBeNull();
      expect(host.querySelector('.loading-fade-skeleton .rung-effort .sk-bar')).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('never mounts a skeleton when the selection arrives before the delay gate', () => {
    vi.useFakeTimers();
    try {
      draw({ shown: null });
      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS - 10); });
      draw({ shown });
      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
      expect(host.querySelector('.loading-fade-skeleton')).toBeNull();
      expect(host.querySelector('.rung-name')!.textContent).toBe('Opus 5.5');
    } finally {
      vi.useRealTimers();
    }
  });

  it('hides the loaded label while the shown skeleton finishes its minimum floor', () => {
    vi.useFakeTimers();
    try {
      draw({ shown: null });
      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
      expect(host.querySelector('.loading-fade-skeleton')).not.toBeNull();

      draw({ shown });
      expect(host.querySelector('.rung-label-fade')!.classList.contains('loading-fade-held')).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('stays blank without shimmering for the lazy chunk placeholder', () => {
    vi.useFakeTimers();
    try {
      draw({ shown: null, pendingState: 'blank' });
      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS * 2); });
      expect(host.querySelector('.loading-fade-skeleton')).toBeNull();
      expect(host.querySelector('.rung-trigger')!.textContent).toBe('');
    } finally {
      vi.useRealTimers();
    }
  });

  it('shows the readable fallback without shimmering when the read fails', () => {
    vi.useFakeTimers();
    try {
      draw({ shown: null, pendingState: 'failed' });
      act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS * 2); });
      expect(host.querySelector('.loading-fade-skeleton')).toBeNull();
      expect(host.querySelector('.rung-name')!.textContent).toBe('Model and effort');
    } finally {
      vi.useRealTimers();
    }
  });

  it('badges the rung with its intelligence band, and says its place to a screen reader', () => {
    draw({ shown: { ...shown, position: { at: 3, of: 7 }, intelligence: '1.12×' } });
    expect(host.querySelector('.rung-intelligence')!.textContent).toBe('1.12×');
    expect(host.querySelector('.rung-trigger')!.getAttribute('aria-label'))
      .toBe('Model and effort: Opus 5.5, medium, rung 3 of 7. Choose another');
  });

  it('draws no badge for a pair with no estimate', () => {
    draw({ shown: { ...shown, position: { at: 3, of: 7 } } });
    expect(host.querySelector('.rung-intelligence')).toBeNull();
  });

  it('names the pair in full in its tooltip, which the label may cut short', () => {
    draw();
    expect(host.querySelector('.rung-trigger')!.getAttribute('data-tooltip')).toMatch(/^Opus 5\.5 · medium/);
  });


  it('states whether the list is open', () => {
    draw({ expanded: true });
    expect(host.querySelector('.rung-trigger')!.getAttribute('aria-expanded')).toBe('true');
  });

  it('is a measured member of the row, which folds it only when told', () => {
    draw();
    const root = host.querySelector('.rung-control')!;
    expect(root.hasAttribute('data-row-item')).toBe(true);
    expect(root.hasAttribute('data-fold-key')).toBe(false);
  });
});

describe('the steps', () => {
  const stepper = () => {
    const prev = vi.fn();
    const next = vi.fn();
    return { prev, next, step: { prev, next } };
  };

  it('sit at the ends of the pill, ‹ before the trigger and › after it', () => {
    draw();
    const [prev, next] = steps();
    const trigger = host.querySelector('.rung-trigger')!;
    expect(prev.nextElementSibling).toBe(trigger);
    expect(trigger.nextElementSibling).toBe(next);
    expect(prev.getAttribute('aria-label')).toBe('Previous model and effort');
    expect(next.getAttribute('aria-label')).toBe('Next model and effort');
  });

  it('step back from ‹ and on from ›, and open no list', () => {
    const { prev, next, step } = stepper();
    const { onOpen } = draw({ step });
    act(() => { steps()[0].click(); });
    expect(prev).toHaveBeenCalledTimes(1);
    expect(next).not.toHaveBeenCalled();
    act(() => { steps()[1].click(); });
    expect(next).toHaveBeenCalledTimes(1);
    expect(onOpen).not.toHaveBeenCalled();
  });

  it('dim a step the list has no row for, keep it focusable, and do nothing on it', () => {
    const next = vi.fn();
    draw({ step: { prev: null, next } });
    const [first, second] = steps();
    expect(first.getAttribute('aria-disabled')).toBe('true');
    expect(first.disabled).toBe(false);
    expect(second.getAttribute('aria-disabled')).toBe('false');
    act(() => { first.click(); });
    expect(next).not.toHaveBeenCalled();
  });

  it('are dimmed until the commands have loaded', () => {
    draw({ step: undefined });
    expect(steps().map((b) => b.getAttribute('aria-disabled'))).toEqual(['true', 'true']);
  });

  it.each([
    ['the trigger', () => host.querySelector<HTMLButtonElement>('.rung-trigger')!],
    ['‹', () => steps()[0]],
    ['›', () => steps()[1]],
  ])('step on ArrowLeft and ArrowRight from %s', (_name, target) => {
    const { prev, next, step } = stepper();
    draw({ step });
    const press = (key: string) => {
      const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
      act(() => { target().dispatchEvent(event); });
      return event;
    };
    expect(press('ArrowLeft').defaultPrevented).toBe(true);
    expect(prev).toHaveBeenCalledTimes(1);
    expect(press('ArrowRight').defaultPrevented).toBe(true);
    expect(next).toHaveBeenCalledTimes(1);
    expect(press('a').defaultPrevented).toBe(false);
  });
});
