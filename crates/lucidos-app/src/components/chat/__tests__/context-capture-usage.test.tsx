// @vitest-environment jsdom
import { render } from 'preact';
import { expect, it } from 'vitest';
import { exchangeResponseEvents, groupIntoExchanges, type ThreadEvent } from '../../../store/thread-events';
import { ContextCapturePanel } from '../ContextCapturePanel';

type CaptureEvent = Extract<ThreadEvent, { type: 'ContextCaptured' }>;
const usage: NonNullable<CaptureEvent['usage']> = {
  input_tokens: 100,
  output_tokens: 7,
  cache_read_tokens: 70,
  cache_creation_tokens: 20,
};

it.each<{ name: string; accounting: Pick<CaptureEvent, 'usage' | 'cost_unknown'>; usageText: string; budget: string }>([
  { name: 'known usage', accounting: { usage }, usageText: 'input 100output 7cache: read 70 · write 20 · miss 10', budget: '100' },
  { name: 'legacy event without usage', accounting: {}, usageText: 'cost unknown', budget: '123' },
  { name: 'explicitly unknown cost with counts', accounting: { usage, cost_unknown: true }, usageText: 'cost unknown', budget: '100' },
])('renders the context usage row for $name', ({ accounting, usageText, budget }) => {
  const events = new Map<number, ThreadEvent>([
    [1, { type: 'MessageReceived', text: 'hi', created: '2026-05-12T10:00:00Z' } as ThreadEvent],
    [2, { type: 'ThoughtStreamed', text: 'Context: 123 tokens, 1 messages' } as ThreadEvent],
    [3, { type: 'ContextCaptured', producer: 'main_llm', model: 'test-model', context_window: 200_000, estimated_total_tokens: 123, ...accounting }],
    [4, { type: 'ToolCalled', name: 'read_file', args: {} } as ThreadEvent],
  ]);
  const [exchange] = groupIntoExchanges(events);
  const [step] = exchangeResponseEvents(exchange).filter(event => event.type === 'step');
  expect(step.contextCapture).toBeDefined();

  const host = document.createElement('div');
  try {
    render(<ContextCapturePanel snap={step.contextCapture!} />, host);
    expect(host.querySelector('[data-role="usage-row"]')?.textContent).toBe(usageText);
    expect(host.querySelector('[data-role="budget-bar"] strong')?.textContent).toBe(budget);
  } finally {
    render(null, host);
  }
});
