// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TerminalKeyRow, TerminalPasteBar } from './TerminalKeyRow';
import { PASTE_KEY_ID } from '../../terminal/keyRow';

let host: HTMLDivElement;
const press = vi.fn();
const key = (label = 'Escape') => host.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;

function pointer(type: string, screenX = 0, target = key()): boolean {
  const event = new MouseEvent(type, { screenX, bubbles: true, cancelable: true });
  Object.assign(event, { pointerId: 1, isPrimary: true });
  return target.dispatchEvent(event);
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

  it('activates Paste on click without suppressing pointerdown, so iOS clipboard.readText keeps user activation', () => {
    const pasteKey = key('Paste');
    expect(pointer('pointerdown', 0, pasteKey)).toBe(true);
    pointer('pointerup', 0, pasteKey);
    expect(press).not.toHaveBeenCalled();
    pasteKey.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    expect(press).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: PASTE_KEY_ID }));
  });

  it('ignores a swipe or canceled pointer on Paste and still accepts a keyboard click', () => {
    const pasteKey = key('Paste');
    pointer('pointerdown', 0, pasteKey);
    pointer('pointermove', 60, pasteKey);
    pointer('pointerup', 60, pasteKey);
    pasteKey.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    expect(press).not.toHaveBeenCalled();

    pointer('pointerdown', 0, pasteKey);
    pointer('pointercancel', 0, pasteKey);
    pasteKey.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    expect(press).not.toHaveBeenCalled();

    pasteKey.click();
    expect(press).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: PASTE_KEY_ID }));
  });
});

describe('fallback paste bar', () => {
  const onPaste = vi.fn();
  const onCancel = vi.fn();

  beforeEach(() => {
    onPaste.mockClear();
    onCancel.mockClear();
    render(<TerminalPasteBar onPaste={onPaste} onCancel={onCancel} />, host);
  });

  it('sends pasted clipboard text immediately and cancels the default textarea paste', () => {
    const input = host.querySelector('textarea')!;
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.assign(event, { clipboardData: { getData: (type: string) => (type === 'text/plain' ? 'oauth-code-123' : '') } });
    expect(input.dispatchEvent(event)).toBe(false);
    expect(onPaste).toHaveBeenCalledExactlyOnceWith('oauth-code-123');
  });

  it('sends typed text via Send or Enter and dismisses on Cancel or Escape', async () => {
    const input = host.querySelector('textarea')!;
    const buttons = Array.from(host.querySelectorAll('button'));
    const cancelBtn = buttons.find((b) => b.textContent === 'Cancel')!;
    const sendBtn = buttons.find((b) => b.textContent === 'Send')!;
    expect(sendBtn.disabled).toBe(true);

    input.value = 'typed-code';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 0));
    expect(sendBtn.disabled).toBe(false);

    sendBtn.click();
    expect(onPaste).toHaveBeenCalledExactlyOnceWith('typed-code');

    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    expect(onPaste).toHaveBeenCalledTimes(2);

    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    cancelBtn.click();
    expect(onCancel).toHaveBeenCalledTimes(2);
  });

  it('ignores Enter and Escape while an IME is composing', async () => {
    const input = host.querySelector('textarea')!;
    input.value = 'nihongo';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 0));

    const composingEnter = new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true });
    expect(input.dispatchEvent(composingEnter)).toBe(true);
    const keyCode229Enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    Object.defineProperty(keyCode229Enter, 'keyCode', { value: 229 });
    expect(input.dispatchEvent(keyCode229Enter)).toBe(true);
    const composingEscape = new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true });
    expect(input.dispatchEvent(composingEscape)).toBe(true);

    expect(onPaste).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('keeps the draft and disables Send while the terminal cannot accept input', async () => {
    render(<TerminalPasteBar canSend={false} onPaste={onPaste} onCancel={onCancel} />, host);
    const input = host.querySelector('textarea')!;
    const sendBtn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent === 'Send')!;

    const pasteEvent = new Event('paste', { bubbles: true, cancelable: true });
    Object.assign(pasteEvent, { clipboardData: { getData: (type: string) => (type === 'text/plain' ? 'code-during-reconnect' : '') } });
    expect(input.dispatchEvent(pasteEvent)).toBe(true);
    expect(onPaste).not.toHaveBeenCalled();

    input.value = 'code-during-reconnect';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 0));
    expect(sendBtn.disabled).toBe(true);

    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    sendBtn.click();
    expect(onPaste).not.toHaveBeenCalled();
  });
});
