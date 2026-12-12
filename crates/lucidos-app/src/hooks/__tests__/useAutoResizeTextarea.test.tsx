// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { autoResizeTextarea } from '../../utils/dom';
import { useAutoResizeTextarea } from '../useAutoResizeTextarea';

vi.mock('../../utils/dom', () => ({ autoResizeTextarea: vi.fn() }));

const host = document.createElement('div');

function Probe({ value }: { value: string }) {
  return <textarea ref={useAutoResizeTextarea(value)} value={value} />;
}

afterEach(() => {
  act(() => render(null, host));
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it('remeasures for text and width changes, but not for its own height write', () => {
  let notify: () => void = () => { throw new Error('ResizeObserver was not armed'); };
  const observe = vi.fn();
  const disconnect = vi.fn();
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: () => void) { notify = callback; }
    observe = observe;
    disconnect = disconnect;
  });

  act(() => render(<Probe value="A draft" />, host));
  const field = host.querySelector('textarea')!;
  expect(observe).toHaveBeenCalledWith(field);
  expect(autoResizeTextarea).toHaveBeenCalledExactlyOnceWith(field);

  field.style.height = '24px';
  notify();
  expect(autoResizeTextarea).toHaveBeenCalledTimes(1);

  Object.defineProperty(field, 'offsetWidth', { value: 180 });
  notify();
  expect(autoResizeTextarea).toHaveBeenCalledTimes(2);

  act(() => render(<Probe value="A longer draft" />, host));
  expect(autoResizeTextarea).toHaveBeenCalledTimes(3);

  act(() => render(null, host));
  expect(disconnect).toHaveBeenCalledTimes(1);
});
