// @vitest-environment jsdom
import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { render } from 'preact';
import { Overlay } from '../Overlay';
import { MAX_DRAWN_ELEMENTS, MODAL_FADE_MS } from '../overlayExitDrawing';
import { MODAL_EXIT_DRAWING_CLASS } from '../overlayExitClass';
import { _resetOverlayStackForTesting, overlayStack } from '../../../store/overlayStack';
import { animationSpeed, motionPreference } from '../../../utils/motion';

const here: string = dirname(fileURLToPath(import.meta.url));

function Dialog({ open = true, keepMounted = false, backdrop = true }: {
  open?: boolean; keepMounted?: boolean; backdrop?: boolean;
}) {
  return (
    <Overlay
      open={open}
      onClose={() => {}}
      keepMounted={keepMounted}
      backdrop={backdrop}
      overlayClass="test-overlay"
      panelClass="test-dialog"
      panelRole="dialog"
      dataRole="test-dialog"
    >
      <input data-role="test-input" />
      <select aria-label="Frequency"><option>Daily</option><option>Weekly</option></select>
      <iframe src="about:blank" />
    </Overlay>
  );
}

const drawings = () => document.querySelectorAll<HTMLElement>(`.${MODAL_EXIT_DRAWING_CLASS}`);

describe('a backdrop modal fades out', () => {
  let host: HTMLDivElement;
  const motionBefore = motionPreference.value;

  beforeEach(() => {
    vi.useFakeTimers();
    host = document.createElement('div');
    document.body.appendChild(host);
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    vi.runAllTimers();
    vi.useRealTimers();
    _resetOverlayStackForTesting();
    animationSpeed.value = 0;
    motionPreference.value = motionBefore;
  });

  it('when its caller unmounts it, as ConfirmDialog does', () => {
    render(<Dialog />, host);
    render(null, host);
    const [drawing] = drawings();
    expect(drawing.className).toBe(`modal-overlay test-overlay ${MODAL_EXIT_DRAWING_CLASS}`);
    expect(drawing.querySelector('.test-dialog')).not.toBeNull();
  });

  it('when `open` goes false', () => {
    render(<Dialog />, host);
    render(<Dialog open={false} />, host);
    expect(drawings()).toHaveLength(1);
  });

  it('when `open` goes false on a modal kept mounted', () => {
    render(<Dialog keepMounted />, host);
    render(<Dialog keepMounted open={false} />, host);
    expect(drawings()).toHaveLength(1);
  });

  it('closes the live overlay at once, so the UI behind is live again', () => {
    render(<Dialog />, host);
    expect(overlayStack.value).toHaveLength(1);
    render(null, host);
    expect(overlayStack.value).toHaveLength(0);
    expect(document.documentElement.hasAttribute('data-overlay-open')).toBe(false);
  });

  it('draws a copy nothing can reach: inert, hidden, and unmatched by a lookup', () => {
    render(<Dialog />, host);
    const input = host.querySelector('input')!;
    input.id = 'live-input';
    input.setAttribute('autofocus', '');
    render(null, host);
    const [drawing] = drawings();
    expect(drawing.hasAttribute('inert')).toBe(true);
    expect(drawing.getAttribute('aria-hidden')).toBe('true');
    expect(drawing.querySelector('[id], [data-role], [data-overlay-panel], [autofocus]')).toBeNull();
  });

  it('puts a frozen drawing before the live container, so reopening paints over it', () => {
    render(<Dialog keepMounted />, host);
    const live = host.querySelector('.test-overlay')!;
    render(<Dialog keepMounted open={false} />, host);
    expect(drawings()[0].nextElementSibling).toBe(live);
    render(<Dialog keepMounted />, host);
    expect(drawings()[0].nextElementSibling).toBe(live);
  });

  it('captures the live text, selection and scroll offsets before unmount', () => {
    render(<Dialog />, host);
    host.querySelector('input')!.value = 'Weekly report';
    host.querySelector('select')!.value = 'Weekly';
    const panel = host.querySelector('.test-dialog')!;
    panel.scrollTop = 42;
    panel.scrollLeft = 13;
    render(null, host);
    const drawn = drawings()[0];
    expect(drawn.querySelector('input')!.value).toBe('Weekly report');
    expect(drawn.querySelector('select')!.value).toBe('Weekly');
    const frozenPanel = drawn.querySelector('.test-dialog')!;
    expect(frozenPanel.scrollTop).toBe(42);
    expect(frozenPanel.scrollLeft).toBe(13);
  });

  it('never copies an iframe, which would load its page again', () => {
    render(<Dialog />, host);
    render(null, host);
    expect(drawings()[0].querySelector('iframe')).toBeNull();
  });

  it('keeps its paint level', () => {
    render(<Dialog />, host);
    render(null, host);
    expect(drawings()[0].getAttribute('style')).toMatch(/z-index:\s*calc\(var\(--z-modal\)/);
  });

  it('is gone once the fade has run, at the scaled length', () => {
    animationSpeed.value = -10;
    render(<Dialog />, host);
    render(null, host);
    vi.advanceTimersByTime(MODAL_FADE_MS * 5);
    expect(drawings()).toHaveLength(1);
    vi.advanceTimersByTime(MODAL_FADE_MS * 6);
    expect(drawings()).toHaveLength(0);
  });

  it('closes at once under reduced motion', () => {
    motionPreference.value = 'reduce';
    render(<Dialog />, host);
    render(null, host);
    expect(drawings()).toHaveLength(0);
  });

  it('closes a very large modal at once, rather than stall copying it', () => {
    const rows = Array.from({ length: MAX_DRAWN_ELEMENTS + 1 }, (_, i) => <span key={i} />);
    const Big = ({ open }: { open: boolean }) => (
      <Overlay open={open} onClose={() => {}} panelClass="test-dialog">{rows}</Overlay>
    );
    render(<Big open />, host);
    render(<Big open={false} />, host);
    expect(drawings()).toHaveLength(0);
  });

  it('leaves an anchored popover alone', () => {
    render(<Dialog backdrop={false} />, host);
    render(null, host);
    expect(drawings()).toHaveLength(0);
  });

  it('mirrors the length of the entrance it reverses', () => {
    const base = readFileSync(resolve(here, '../../../styles/global/base.css'), 'utf-8');
    const seconds = Number(/--duration-fast:\s*calc\(([\d.]+)s/.exec(base)![1]);
    expect(MODAL_FADE_MS).toBe(seconds * 1000);
  });

  it('is styled click-through by the class it wears', () => {
    const css = readFileSync(resolve(here, '../../../styles/global/modal-overlay.css'), 'utf-8');
    const rule = new RegExp(`\\.modal-overlay\\.${MODAL_EXIT_DRAWING_CLASS}\\s*\\{([^}]*)\\}`).exec(css);
    expect(rule?.[1]).toMatch(/pointer-events:\s*none/);
  });
});
