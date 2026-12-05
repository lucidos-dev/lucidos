// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TerminalKeyRow } from './TerminalKeyRow';

let host: HTMLDivElement;
const press = vi.fn();
const key = () => host.querySelector<HTMLButtonElement>('[aria-label="Escape"]')!;

function pointer(type: string, screenX = 0): boolean {
  const event = new MouseEvent(type, { screenX, bubbles: true, cancelable: true });
  Object.assign(event, { pointerId: 1, isPrimary: true });
  return key().dispatchEvent(event);
}

beforeEach(() => {
  press.mockClear();
  host = document.createElement('div');
  render(<TerminalKeyRow ctrlArmed={false} onPress={press} />, host);
});

afterEach(() => { render(null, host); });

describe('terminal shortcut activation', () => {
  it('prevents the button from taking focus and sends exactly once on release', () => {
    expect(pointer('pointerdown')).toBe(false);
    expect(press).not.toHaveBeenCalled();
    pointer('pointerup');
    key().dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    expect(press).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ bytes: '\x1b' }));
  });

  it('does not send after a swipe, even if the pointer returns to the key', () => {
    pointer('pointerdown');
    pointer('pointermove', 60);
    pointer('pointerup');
    expect(press).not.toHaveBeenCalled();
  });

  it('ignores a canceled pointer and accepts a keyboard or assistive click', () => {
    pointer('pointerdown');
    pointer('pointercancel');
    pointer('pointerup');
    expect(press).not.toHaveBeenCalled();
    key().click();
    expect(press).toHaveBeenCalledTimes(1);
  });
});
