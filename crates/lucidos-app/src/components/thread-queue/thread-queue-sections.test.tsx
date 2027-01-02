// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../store/actions/threads', () => ({
  focusThreadOrBootstrap: vi.fn(),
}));
vi.mock('../../store/actions/threadQueue', () => ({
  dropQueueEntry: vi.fn(),
  loadThreadQueue: vi.fn(() => Promise.resolve()),
  runQueueEntryNow: vi.fn(),
  saveCapacityPolicy: vi.fn(),
}));

import { ThreadQueueView } from './ThreadQueueView';
import { saveCapacityPolicy } from '../../store/actions/threadQueue';
import { threadQueue, threadMap, collapsedThreadQueueSectionIds } from '../../store/store';
import { makeThreadState } from '../../store/actions/threads-test-helpers';
import type { CapacityPolicy, ThreadQueueEntry } from '../../store/types';

const POLICY: CapacityPolicy = {
  max_concurrent_total: 4,
  max_concurrent_event_trigger: 2,
  max_concurrent_cron: 2,
  max_concurrent_sub_thread: 2,
  max_concurrent_coding_agent: 2,
  max_concurrent_per_trigger: 1,
  max_queued_per_trigger: 10,
  reserved_background: 1,
  max_event_trigger_depth: 5,
  max_concurrent_children_per_thread: 10,
  overflow: 'drop-oldest',
};

let host: HTMLDivElement;
const queuedChat: ThreadQueueEntry = {
  id: 'q-chat', kind: 'user-chat', status: 'queued', thread_id: 't-chat',
  summary: 'Queued prompt', queued_at: '2026-01-01T00:00:00Z',
};
const header = (label: string) =>
  Array.from(host.querySelectorAll<HTMLElement>('.list-section-title'))
    .find(h => h.querySelector('.section-label')?.textContent === label)!;

beforeEach(() => {
  localStorage.clear();
  threadMap.value = new Map();
  collapsedThreadQueueSectionIds.value = new Set();
  threadQueue.value = {
    status: 'loaded',
    data: {
      entries: [{
        id: 'q1', kind: 'cron', summary: 'Morning digest', status: 'admitted',
        queued_at: '2026-01-01T00:00:00Z', admitted_at: '2026-01-01T00:00:01Z',
      }],
      policy: POLICY,
    },
  };
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
});

describe('Thread queue sections', () => {
  it('counts Running against the total cap and Queued on its own', async () => {
    await act(() => { render(<ThreadQueueView />, host); });
    expect(header('Running').querySelector('.section-count-open')?.textContent).toBe('1/4');
    expect(header('Queued').querySelector('.section-count-open')?.textContent).toBe('0');
  });

  it('collapses Queued from its header, remembered per device', async () => {
    await act(() => { render(<ThreadQueueView />, host); });
    expect(host.querySelector('[data-role="thread-queue-empty"]')).not.toBeNull();

    await act(() => { header('Queued').querySelector<HTMLButtonElement>('.list-section-toggle')!.click(); });
    expect(header('Queued').classList.contains('collapsed')).toBe(true);
    expect(JSON.parse(localStorage.getItem('lucidos-collapsed-thread-queue-sections')!)).toEqual(['queued']);
  });

  it('updates a queued title from the live thread without a queue refresh', async () => {
    threadQueue.value = { status: 'loaded', data: { policy: POLICY, entries: [queuedChat] } };
    await act(() => { render(<ThreadQueueView />, host); });
    const title = () => host.querySelector('[data-role="thread-queue-row"] .list-row-name')?.textContent;
    expect(title()).toBe('Queued prompt');

    await act(() => {
      threadMap.value = new Map([['t-chat', makeThreadState('t-chat', { meta: { title: 'Generated title' } })]]);
    });
    expect(title()).toBe('Generated title');
  });

  it('omits projection actions on queued user chat but offers them on queued background work', async () => {
    const scheduled: ThreadQueueEntry = { ...queuedChat, id: 'q-cron', kind: 'cron', summary: 'Scheduled work' };
    threadQueue.value = { status: 'loaded', data: { policy: POLICY, entries: [queuedChat, scheduled] } };
    await act(() => { render(<ThreadQueueView />, host); });
    const actions = (summary: string) => {
      const row = [...host.querySelectorAll('[data-role="thread-queue-row"]')]
        .find(el => el.querySelector('.list-row-name')?.textContent === summary)!;
      return [...row.querySelectorAll('button')].map(button => button.textContent?.trim());
    };
    expect(actions('Queued prompt')).toEqual([]);
    expect(actions('Scheduled work')).toEqual(['Drop', 'Run now']);
  });

  it('keeps the policy button beside the Running toggle', async () => {
    await act(() => { render(<ThreadQueueView />, host); });
    const running = header('Running');
    const button = running.querySelector('.list-section-actions [data-role="toggle-capacity-policy"]');
    expect(button).not.toBeNull();
    expect(running.querySelector('.list-section-toggle [data-role="toggle-capacity-policy"]')).toBeNull();
    expect(button?.getAttribute('aria-expanded')).toBe('false');
  });
});

describe('Concurrent workers per parent', () => {
  const LABEL = 'Max concurrent workers per parent thread';
  const field = (label: string) =>
    [...host.querySelectorAll<HTMLElement>('.thread-queue-policy-field')]
      .find(el => el.querySelector('span')?.textContent === label)!
      .querySelector('input')!;
  const saveButton = () =>
    [...host.querySelectorAll<HTMLButtonElement>('.thread-queue-policy-actions button')]
      .find(button => button.textContent?.trim() === 'Save policy')!;
  const showStored = (workers: number) => act(() => {
    threadQueue.value = {
      status: 'loaded',
      data: { entries: [], policy: { ...POLICY, max_concurrent_children_per_thread: workers } },
    };
  });
  const openPolicy = async () => {
    await act(() => { render(<ThreadQueueView />, host); });
    await act(() => { host.querySelector<HTMLButtonElement>('[data-role="toggle-capacity-policy"]')!.click(); });
  };
  const type = (value: string) => act(() => {
    const input = field(LABEL);
    input.value = value;
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });

  beforeEach(() => { vi.mocked(saveCapacityPolicy).mockReset(); });

  it('shows the stored limit apart from the total cap', async () => {
    await showStored(20);
    await openPolicy();
    expect(field(LABEL).value).toBe('20');
    expect(field('Max concurrent (total)').value).toBe(String(POLICY.max_concurrent_total));
  });

  it.each([[10, 20], [20, 10]])('saves a change from %i to %i and leaves every other cap alone', async (from, to) => {
    await showStored(from);
    await openPolicy();
    await type(String(to));
    await act(() => { saveButton().click(); });
    expect(saveCapacityPolicy).toHaveBeenCalledWith({ ...POLICY, max_concurrent_children_per_thread: to });

    await showStored(to);
    expect(field(LABEL).value).toBe(String(to));
    expect(saveButton().disabled).toBe(true);
  });

  it.each(['0', '-1', ''])('never offers to save the invalid limit "%s"', async (value) => {
    await openPolicy();
    await type(value);
    expect(saveButton().disabled).toBe(true);
  });
});
