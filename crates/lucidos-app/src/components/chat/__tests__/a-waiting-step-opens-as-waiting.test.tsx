// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { InlineStep } from '../chat-exchange-parts';
import { stepDetailModal } from '../../../store/store';
import type { ResponseEvent } from '../../../store/types';

const placeholder: Extract<ResponseEvent, { type: 'step' }> = {
  type: 'step',
  description: 'Thinking',
  outcome: 'pending',
};

const host = document.createElement('div');

afterEach(() => {
  render(null, host);
  stepDetailModal.value = null;
});

it('opens an unread turn\'s placeholder under the label its row shows', () => {
  act(() => render(<InlineStep event={placeholder} awaitingRead />, host));
  const row = host.querySelector<HTMLButtonElement>('[data-role="step-main"]')!;
  expect(row.textContent).toContain('Waiting for the agent to read this');
  act(() => row.click());
  expect(stepDetailModal.value?.description).toBe('Waiting for the agent to read this');
});

it('opens a read turn\'s step as the step itself', () => {
  act(() => render(<InlineStep event={placeholder} />, host));
  act(() => host.querySelector<HTMLButtonElement>('[data-role="step-main"]')!.click());
  expect(stepDetailModal.value).toBe(placeholder);
});
