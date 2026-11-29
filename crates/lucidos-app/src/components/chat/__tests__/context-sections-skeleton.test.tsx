// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { ContextCapture } from '../../../store/types';

vi.mock('../../../api/threads', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/threads')>()),
  fetchContextCapture: vi.fn(),
}));

import { fetchContextCapture, type ContextCapturePayload } from '../../../api/threads';
import { ContextCapturePanel } from '../ContextCapturePanel';
import { SPINNER_DELAY_MS } from '../../../hooks/useDelayedLoading';

const snap: ContextCapture = {
  producer: 'main_llm',
  model: 'test-model',
  context_window: 200_000,
  sections: [],
  tools: [],
  estimated_total_tokens: 1_000,
  trimmed: false,
  sections_stripped: true,
  event_id: 'capture-1',
};

let host: HTMLDivElement;

beforeEach(() => {
  vi.mocked(fetchContextCapture).mockReset().mockImplementation(() => new Promise(() => {}));
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<ContextCapturePanel snap={snap} />, host); });
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.useRealTimers();
});

it.each([false, true])('draws the same token total for the budget and sections (measured: %s)', (measured) => {
  const capture: ContextCapture = {
    ...snap,
    sections_stripped: false,
    estimated_total_tokens: 123,
    sections: [{ name: 'Conversation', role: 'user', budget_delta_chars: 400 }],
    usage: measured ? { input_tokens: 321, output_tokens: 9, cache_read_tokens: 300, cache_creation_tokens: 0 } : undefined,
  };
  act(() => { render(<ContextCapturePanel snap={capture} />, host); });

  const total = measured ? '321' : '123';
  expect(host.querySelector('[data-role="budget-bar"] strong')?.textContent).toBe(total);
  expect(host.querySelector('.context-role-chars')?.textContent).toContain(`≈${total} tokens`);
});

function capturePayload(name: string): ContextCapturePayload {
  return { sections: [{ name, role: 'user', budget_delta_chars: 400 }], tools: [] };
}

it('weighs a fetched section using the hydrated capture and does not restart the fetch', async () => {
  vi.mocked(fetchContextCapture).mockResolvedValueOnce(capturePayload('Fetched section'));
  act(() => { render(<ContextCapturePanel snap={{ ...snap, event_id: 'capture-2', estimated_total_tokens: 321 }} />, host); });
  await act(async () => { await Promise.resolve(); });

  expect(host.querySelector('.context-role-chars')?.textContent).toContain('≈321 tokens');
  expect(vi.mocked(fetchContextCapture).mock.calls).toEqual([['capture-1'], ['capture-2']]);
});

it('does not replace a newer capture when the previous fetch resolves late', async () => {
  let resolveOld!: (payload: ContextCapturePayload) => void;
  vi.mocked(fetchContextCapture)
    .mockReturnValueOnce(new Promise((resolve) => { resolveOld = resolve; }))
    .mockResolvedValueOnce(capturePayload('Newer section'));
  act(() => { render(<ContextCapturePanel snap={{ ...snap, event_id: 'capture-old' }} />, host); });
  act(() => { render(<ContextCapturePanel snap={{ ...snap, event_id: 'capture-new' }} />, host); });
  await act(async () => { await Promise.resolve(); });
  expect(host.textContent).toContain('Newer section');
  await act(async () => { resolveOld(capturePayload('Older section')); });
  expect(host.textContent).toContain('Newer section');
  expect(host.textContent).not.toContain('Older section');
});

it('draws the budget bar at once and no skeleton before the gate opens', () => {
  expect(host.querySelector('[data-role="budget-bar"]')).not.toBeNull();
  expect(host.querySelector('.sk-bar')).toBeNull();
});

it('draws role headers as the skeleton once the gate opens', () => {
  act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
  expect(host.querySelectorAll('.loading-fade-skeleton .context-role-header')).toHaveLength(3);
  expect(host.querySelector('.loading-fade-skeleton .context-role-label .sk-bar')).not.toBeNull();
  expect(host.textContent).not.toContain('Loading');
});
