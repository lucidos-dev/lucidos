// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { keepFocusOnBarePress } from '../promptFocus';

function press(target: Element): MouseEvent {
  const event = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
  target.dispatchEvent(event);
  return event;
}

function focusPrompt(): void {
  document.querySelector<HTMLTextAreaElement>('[data-role="prompt-input"]')!.focus();
}

beforeEach(() => {
  document.body.innerHTML = `
    <textarea class="xterm-helper-textarea"></textarea>
    <div class="prompt-area">
      <div class="prompt-input-container">
        <div class="image-preview-strip">
          <div class="image-preview-item"><img class="image-preview-thumb" src="data:image/png;base64,AA==" /></div>
        </div>
        <div class="prompt-box">
          <div class="prompt-row"><textarea data-role="prompt-input"></textarea></div>
          <div class="prompt-actions-row">
            <div class="prompt-actions-right">
              <button aria-label="Send message"><svg><path /></svg></button>
            </div>
          </div>
        </div>
        <div class="upload-send-notice"><span>Send after image upload</span></div>
      </div>
    </div>`;
  document.querySelector('.prompt-area')!.addEventListener('mousedown', (e) => keepFocusOnBarePress(e as MouseEvent));
});

describe('a press on bare composer chrome keeps the prompt focused', () => {
  it.each(['.prompt-area', '.prompt-input-container', '.prompt-box', '.prompt-actions-row', '.prompt-actions-right', '.image-preview-strip'])(
    'cancels the focus move of a press on %s',
    (selector) => {
      focusPrompt();
      expect(press(document.querySelector(selector)!).defaultPrevented).toBe(true);
    },
  );

  it('leaves the textarea its own press, so the caret still moves', () => {
    focusPrompt();
    expect(press(document.querySelector('textarea[data-role="prompt-input"]')!).defaultPrevented).toBe(false);
  });

  it('leaves a control its own press, including one landing on its icon', () => {
    focusPrompt();
    expect(press(document.querySelector('button')!).defaultPrevented).toBe(false);
    expect(press(document.querySelector('button path')!).defaultPrevented).toBe(false);
  });

  it('leaves a press on text alone, so a mouse can still select it', () => {
    focusPrompt();
    expect(press(document.querySelector('.upload-send-notice span')!).defaultPrevented).toBe(false);
  });

  it('leaves an attachment thumbnail its press, so the image viewer takes focus from the prompt', () => {
    focusPrompt();
    expect(press(document.querySelector('.image-preview-thumb')!).defaultPrevented).toBe(false);
  });

  it('moves focus as usual while another field holds it, such as a terminal', () => {
    document.querySelector<HTMLTextAreaElement>('.xterm-helper-textarea')!.focus();
    expect(press(document.querySelector('.prompt-actions-row')!).defaultPrevented).toBe(false);
  });

  it('moves focus as usual while nothing holds it', () => {
    expect(press(document.querySelector('.prompt-actions-row')!).defaultPrevented).toBe(false);
  });
});
