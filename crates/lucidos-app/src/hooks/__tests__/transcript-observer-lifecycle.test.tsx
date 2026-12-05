// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { setActiveScrollElement } from '../../components/chat/scrollState';
import { useOnScreenInTranscript } from '../useOnScreenInTranscript';

const host = document.createElement('div');

function box(top: number, height: number): HTMLElement {
  const el = document.createElement('div');
  el.getBoundingClientRect = () => new DOMRect(0, top, 200, height);
  return el;
}

function Probe({ row, revision }: { row: HTMLElement | null; revision?: number }) {
  return <output data-revision={revision}>{useOnScreenInTranscript(row) ? 'visible' : 'outside'}</output>;
}

afterEach(() => {
  act(() => render(null, host));
  setActiveScrollElement(null);
  vi.unstubAllGlobals();
});

it('rebinds the same row when a new transcript scroller owns it', () => {
  const observe = vi.fn();
  const disconnect = vi.fn();
  const observer = vi.fn(function () { return { observe, disconnect }; });
  vi.stubGlobal('IntersectionObserver', observer);
  const row = box(300, 20);
  const short = box(0, 200);
  const tall = box(0, 400);
  short.append(row);
  setActiveScrollElement(short);
  act(() => render(<Probe row={row} />, host));
  expect(host.textContent).toBe('outside');

  expect(observer).toHaveBeenLastCalledWith(expect.any(Function), { root: short });

  tall.append(row);
  setActiveScrollElement(tall);
  act(() => render(<Probe row={row} revision={1} />, host));

  expect(disconnect).toHaveBeenCalledTimes(1);
  expect(observer).toHaveBeenLastCalledWith(expect.any(Function), { root: tall });
  expect(host.textContent).toBe('visible');
});

it('keeps the previous verdict while the observed row is unmounted', () => {
  const transcript = box(0, 200);
  const row = box(300, 20);
  transcript.append(row);
  setActiveScrollElement(transcript);
  act(() => render(<Probe row={null} />, host));
  expect(host.textContent).toBe('visible');

  act(() => render(<Probe row={row} />, host));
  expect(host.textContent).toBe('outside');

  act(() => render(<Probe row={null} />, host));

  expect(host.textContent).toBe('outside');
});
