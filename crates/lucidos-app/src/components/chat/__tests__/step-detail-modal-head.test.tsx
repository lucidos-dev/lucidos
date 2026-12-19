// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it } from 'vitest';
import { render } from 'preact';
import { StepDetailModal } from '../StepDetailModal';
import { stepDetailModal } from '../../../store/store';
import type { StepOutcome } from '../../../store/types';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  stepDetailModal.value = null;
  document.querySelector('.split-layout')?.remove();
});

function openStep(
  full: string | null = 'cd /home/user/project && make test 2>&1 | tail -4',
  outcome: StepOutcome = 'success',
  detail?: string,
): HTMLElement {
  stepDetailModal.value = {
    type: 'step',
    description: 'Running: cd /home/user/project && make test',
    outcome,
    detail,
    full: full ?? undefined,
    result: 'all tests passed',
  };
  render(<StepDetailModal />, host);
  return document.querySelector<HTMLElement>('[data-role="step-detail-modal"]')!;
}

it('titles the head with the outcome, led by its mark', () => {
  const modal = openStep();
  expect(modal.querySelector('.surface-title')?.textContent).toBe('Completed');
  expect(modal.querySelector('[data-role="step-detail-icon"]')?.classList.contains('success')).toBe(true);
});

it.each([
  ['empty', 'No results', 'No matching articles'],
  ['partial', 'Partial result', 'Only cached data was available'],
  ['error', 'Failed', 'Rate-limited (HTTP 429)'],
] as const)('shows the %s mark and the full summary', (outcome, title, summary) => {
  const modal = openStep(null, outcome, summary);
  expect(modal.querySelector('.surface-title')?.textContent).toBe(title);
  expect(modal.querySelector(`[data-role="step-detail-icon"] .step-outcome-icon-${outcome}`)).not.toBeNull();
  expect(modal.querySelector('.step-detail-detail')?.textContent).toBe(summary);
});

it('opens the body on the full command rather than repeating the description', () => {
  const body = openStep().querySelector('.surface-body')!;
  expect(body.textContent).not.toContain('Running:');
  expect(body.firstElementChild?.textContent).toBe('cd /home/user/project && make test 2>&1 | tail -4');
});

it('opens the body on the description when there is no full command', () => {
  const body = openStep(null).querySelector('.surface-body')!;
  expect(body.querySelector('.step-detail-full')).toBeNull();
  expect(body.firstElementChild?.textContent).toBe('Running: cd /home/user/project && make test');
});

it('centres over the Conversation pane when there is one', () => {
  const layout = document.createElement('div');
  layout.className = 'split-layout';
  const pane = document.createElement('div');
  pane.className = 'pane pane-thread';
  pane.getBoundingClientRect = () => ({ left: 400, width: 600 }) as DOMRect;
  layout.appendChild(pane);
  document.body.appendChild(layout);
  expect(openStep().style.getPropertyValue('--pane-centre-x')).toBe('700px');
});

it('leaves the panel centred on the window with no Conversation pane', () => {
  expect(openStep().style.getPropertyValue('--pane-centre-x')).toBe('');
});
