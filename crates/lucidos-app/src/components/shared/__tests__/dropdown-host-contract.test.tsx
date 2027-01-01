// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { Dropdown } from '../Dropdown';

const root = document.createElement('div');
afterEach(() => {
  act(() => render(null, root));
  root.remove();
});

it('keeps a native button, focuses the filter, and commits its highlight on Tab', () => {
  document.body.append(root);
  const onChange = vi.fn();
  const options = [{ value: 'one', label: 'First' }, { value: 'two', label: 'Second' }];
  act(() => render(<Dropdown options={options} value="one" onChange={onChange} />, root));
  const button = root.querySelector('button')!;
  expect(button.getAttribute('role')).toBeNull();
  button.focus();
  const key = (target: HTMLElement, value: string) => {
    const event = new KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true });
    act(() => { target.dispatchEvent(event); });
    return event;
  };
  key(button, 'e');
  const filter = document.querySelector<HTMLInputElement>('.dropdown-filter')!;
  expect(document.activeElement).toBe(filter);
  expect(key(filter, 'Tab').defaultPrevented).toBe(true);
  expect(onChange).toHaveBeenCalledExactlyOnceWith('two');
  expect(document.activeElement).toBe(button);
});
