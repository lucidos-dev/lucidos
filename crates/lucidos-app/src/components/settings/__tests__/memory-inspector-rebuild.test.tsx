// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { handleGlobalEvent } from '../../../store/actions/thread-sync';
import { memoryRebuildProgress, toasts } from '../../../store/store';
import { MemoryInspector } from '../MemoryInspector';

const request = vi.hoisted(() => ({
  accept: () => {},
  refuse: (_: Error) => {},
}));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  getMemoryStats: () => new Promise(() => {}),
  getMemoryEntries: () => new Promise(() => {}),
  rebuildMemory: () => new Promise<void>((resolve, reject) => {
    request.accept = resolve;
    request.refuse = reject;
  }),
}));

let host: HTMLDivElement;

function button(label: string): HTMLButtonElement | undefined {
  return [...host.querySelectorAll('button')].find((b) => b.textContent === label);
}

function pressRebuild(): void {
  act(() => { button('Rebuild memory')!.click(); });
  expect(host.textContent).toContain('Starting...');
  expect(button('Rebuild memory')).toBeUndefined();
}

beforeEach(() => {
  memoryRebuildProgress.value = null;
  toasts.value = [];
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<MemoryInspector />, host); });
});

afterEach(() => {
  render(null, host);
  host.remove();
});

it('brings the button back when the run ends before the request answers', async () => {
  pressRebuild();
  act(() => {
    handleGlobalEvent('MemoryRebuildEnded', { outcome: 'completed', partly_stored: 0, not_stored: 0 });
  });
  await act(async () => { request.accept(); });
  expect(button('Rebuild memory')).toBeDefined();
});

it('brings the button back when the request is refused', async () => {
  pressRebuild();
  await act(async () => { request.refuse(new Error('no')); });
  expect(button('Rebuild memory')).toBeDefined();
  expect(toasts.value.map((t) => t.type)).toEqual(['error']);
});
