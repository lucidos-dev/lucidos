// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { CodingAgentUpdateStatus } from '../../../api/client/settings';

const api = vi.hoisted(() => ({
  check: vi.fn<() => Promise<void>>(),
  get: vi.fn<() => Promise<CodingAgentUpdateStatus[]>>(),
  rows: [] as CodingAgentUpdateStatus[],
}));

vi.mock('../../../api/client/settings', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client/settings')>()),
  checkCodingAgentUpdates: () => api.check(),
  getCodingAgentUpdates: () => api.get(),
}));

import { codingAgentUpdates, handleCodingAgentInstallEvent, refreshCodingAgentUpdates } from '../../../store/codingAgentUpdates';
import { CodingAgentBinariesSection, OK_OUTCOME_HOLD_MS } from '../CodingAgentBinariesSection';

const row = (partial: Partial<CodingAgentUpdateStatus>): CodingAgentUpdateStatus => ({
  agent: 'claude-code',
  state: 'installed',
  source: 'managed',
  path: '/opt/claude',
  installed_version: '2.4.0',
  latest_version: '2.4.0',
  archive_size_bytes: null,
  source_host: 'example.com',
  update_pending: false,
  skipped: false,
  provider_missing: false,
  last_error: null,
  check_error: null,
  ...partial,
});

let host: HTMLDivElement;
const button = () => host.querySelector<HTMLButtonElement>('.managed-binary-check-btn')!;
const iconSlot = () => button().querySelector('.managed-binary-check-icon')!;
const outcome = () => host.querySelector('[data-role="check-outcome"]')!;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

beforeEach(() => {
  api.rows = [row({})];
  api.check.mockReset();
  api.get.mockReset();
  api.get.mockImplementation(() => Promise.resolve(api.rows));
  codingAgentUpdates.value = { status: 'loaded', data: api.rows };
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<CodingAgentBinariesSection />, host); });
});

afterEach(() => {
  vi.useRealTimers();
  render(null, host);
  host.remove();
});

it('keeps the label constant and swaps only the leading icon while checking', async () => {
  let finish!: () => void;
  api.check.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
  expect(button().textContent).toBe('Check for updates');
  expect(iconSlot().querySelector('svg')).not.toBeNull();
  expect(iconSlot().querySelector('.mini-spinner')).toBeNull();

  await act(async () => { button().click(); });
  expect(button().textContent).toBe('Check for updates');
  expect(button().getAttribute('aria-busy')).toBe('true');
  expect(iconSlot().querySelector('.mini-spinner')).not.toBeNull();
  expect(iconSlot().querySelector('svg')).toBeNull();
  expect(outcome().querySelector('.visually-hidden')?.textContent).toBe('Checking for updates…');

  await act(async () => { finish(); await settle(); });
  expect(button().textContent).toBe('Check for updates');
  expect(button().getAttribute('aria-busy')).toBe('false');
  expect(iconSlot().querySelector('svg')).not.toBeNull();
  expect(iconSlot().querySelector('.mini-spinner')).toBeNull();
  expect(outcome().querySelector('.visually-hidden')).toBeNull();
});

it('renders the button before the status outcome so wrapped layouts keep the button steady', () => {
  const rowEl = host.querySelector('.managed-binary-check')!;
  expect(rowEl.children[0]).toBe(button());
  expect(rowEl.children[1]).toBe(outcome());
});

it('waits for a superseding status fetch before announcing the check outcome', async () => {
  vi.useFakeTimers();
  api.check.mockResolvedValue();
  let finishFirst!: (rows: CodingAgentUpdateStatus[]) => void;
  let finishSecond!: (rows: CodingAgentUpdateStatus[]) => void;
  api.get
    .mockImplementationOnce(() => new Promise((resolve) => { finishFirst = resolve; }))
    .mockImplementationOnce(() => new Promise((resolve) => { finishSecond = resolve; }));

  await act(async () => {
    button().click();
    await Promise.resolve();
  });

  const superseding = refreshCodingAgentUpdates();
  await act(async () => {
    finishFirst([row({})]);
    await Promise.resolve();
    await Promise.resolve();
  });

  expect(button().getAttribute('aria-busy')).toBe('true');
  expect(outcome().textContent).toBe('Checking for updates…');

  await act(async () => {
    vi.advanceTimersByTime(OK_OUTCOME_HOLD_MS + 1000);
  });
  expect(button().getAttribute('aria-busy')).toBe('true');

  await act(async () => {
    finishSecond([row({ update_pending: true, latest_version: '2.5.0' })]);
    await superseding;
    await Promise.resolve();
  });
  expect(button().getAttribute('aria-busy')).toBe('false');
  expect(outcome().textContent).toBe('Claude Code v2.5.0 available');
});

it('unblocks as soon as the latest refresh settles even if a superseded refresh is still pending', async () => {
  vi.useFakeTimers();
  api.check.mockResolvedValue();
  let finishFirst!: (rows: CodingAgentUpdateStatus[]) => void;
  let finishThird!: (rows: CodingAgentUpdateStatus[]) => void;
  api.get
    .mockImplementationOnce(() => new Promise((resolve) => { finishFirst = resolve; }))
    .mockImplementationOnce(() => new Promise(() => {}))
    .mockImplementationOnce(() => new Promise((resolve) => { finishThird = resolve; }));

  await act(async () => {
    button().click();
    await Promise.resolve();
  });

  void refreshCodingAgentUpdates();
  await act(async () => {
    finishFirst([row({})]);
    await flush();
  });
  expect(button().getAttribute('aria-busy')).toBe('true');

  const third = refreshCodingAgentUpdates();
  await act(async () => {
    finishThird([row({ update_pending: true, latest_version: '2.6.0' })]);
    await third;
    await flush();
  });
  expect(button().getAttribute('aria-busy')).toBe('false');
  expect(outcome().textContent).toBe('Claude Code v2.6.0 available');
});

it('unblocks even when the button own status fetch stalls after a newer refresh settles', async () => {
  vi.useFakeTimers();
  api.check.mockResolvedValue();
  let finishSecond!: (rows: CodingAgentUpdateStatus[]) => void;
  api.get
    .mockImplementationOnce(() => new Promise(() => {}))
    .mockImplementationOnce(() => new Promise((resolve) => { finishSecond = resolve; }));

  await act(async () => {
    button().click();
    await Promise.resolve();
  });

  const second = refreshCodingAgentUpdates();
  await act(async () => {
    finishSecond([row({ update_pending: true, latest_version: '2.7.0' })]);
    await second;
    await flush();
  });
  expect(button().getAttribute('aria-busy')).toBe('false');
  expect(outcome().textContent).toBe('Claude Code v2.7.0 available');
});

it('does not resolve a check with stale rows when an install event patches another agent', async () => {
  vi.useFakeTimers();
  const initialRows = [
    row({ agent: 'claude-code', installed_version: '2.4.0', latest_version: '2.4.0', update_pending: false }),
    row({ agent: 'codex', installed_version: '0.1.0', latest_version: '0.2.0', update_pending: true }),
  ];
  codingAgentUpdates.value = { status: 'loaded', data: initialRows };
  api.check.mockResolvedValue();
  let finishReplacement!: (rows: CodingAgentUpdateStatus[]) => void;
  api.get
    .mockImplementationOnce(() => new Promise(() => {}))
    .mockImplementationOnce(() => new Promise((resolve) => { finishReplacement = resolve; }));

  await act(async () => {
    button().click();
    await Promise.resolve();
  });

  await act(async () => {
    handleCodingAgentInstallEvent('CodingAgentInstalled', { agent: 'codex', version: '0.2.0' });
    await flush();
  });
  expect(button().getAttribute('aria-busy')).toBe('true');

  await act(async () => {
    finishReplacement([
      row({ agent: 'claude-code', installed_version: '2.4.0', latest_version: '2.5.0', update_pending: true }),
      row({ agent: 'codex', installed_version: '0.2.0', latest_version: '0.2.0', update_pending: false }),
    ]);
    await flush();
  });
  expect(button().getAttribute('aria-busy')).toBe('false');
  expect(outcome().textContent).toBe('Claude Code v2.5.0 available');
});

it('fades out the All up to date confirmation after holding', async () => {
  vi.useFakeTimers();
  api.check.mockResolvedValue();
  await act(async () => {
    button().click();
    await flush();
  });
  expect(outcome().textContent).toBe('All up to date');
  expect(outcome().getAttribute('data-fading')).toBeNull();

  await act(async () => { vi.advanceTimersByTime(OK_OUTCOME_HOLD_MS - 1); });
  expect(outcome().textContent).toBe('All up to date');
  expect(outcome().getAttribute('data-fading')).toBeNull();

  await act(async () => { vi.advanceTimersByTime(1); });
  expect(outcome().getAttribute('data-fading')).toBe('true');
  expect(outcome().textContent).toBe('All up to date');

  await act(async () => { vi.advanceTimersByTime(300); });
  expect(outcome().textContent).toBe('');
  expect(outcome().getAttribute('data-fading')).toBeNull();
});

it('says what the check found and keeps actionable outcomes visible', async () => {
  vi.useFakeTimers();
  api.check.mockResolvedValue();
  expect(outcome().textContent).toBe('');
  api.rows = [row({ update_pending: true, latest_version: '2.5.0' })];
  await act(async () => {
    button().click();
    await flush();
  });
  expect(outcome().textContent).toBe('Claude Code v2.5.0 available');
  expect(outcome().getAttribute('role')).toBe('status');

  await act(async () => { vi.advanceTimersByTime(OK_OUTCOME_HOLD_MS + 1000); });
  expect(outcome().textContent).toBe('Claude Code v2.5.0 available');
  expect(outcome().getAttribute('data-fading')).toBeNull();
});

it('says when the check failed and keeps errors visible', async () => {
  vi.useFakeTimers();
  api.check.mockRejectedValue(new Error('verdict feed unreachable'));
  await act(async () => {
    button().click();
    await flush();
  });
  expect(outcome().textContent).toBe('Could not check: verdict feed unreachable');
  expect(outcome().classList).toContain('managed-binary-check-error');

  await act(async () => { vi.advanceTimersByTime(OK_OUTCOME_HOLD_MS + 1000); });
  expect(outcome().textContent).toBe('Could not check: verdict feed unreachable');
  expect(outcome().getAttribute('data-fading')).toBeNull();
});
