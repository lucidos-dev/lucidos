// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { HiddenFileInput } from '../HiddenFileInput';

const host = document.createElement('div');

afterEach(() => render(null, host));

it('opens a named file input on Enter without relying on the browser default', () => {
  render(<label><HiddenFileInput name="Choose a file" onChange={() => {}} /></label>, host);
  const input = host.querySelector('input')!;
  const clicked = vi.fn();
  input.addEventListener('click', clicked);
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  input.dispatchEvent(enter);
  expect(enter.defaultPrevented).toBe(true);
  expect(clicked).toHaveBeenCalledOnce();
});
