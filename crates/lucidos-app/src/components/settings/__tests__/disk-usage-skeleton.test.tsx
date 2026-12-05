// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render, type FunctionComponent } from 'preact';
import { act } from 'preact/test-utils';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../../../hooks/useDelayedLoading';

const answers = new Map<string, (body: unknown) => void>();
let host: HTMLDivElement;
let DiskUsagePage: FunctionComponent;

function answer(path: string, body: unknown) {
  return act(async () => {
    answers.get(path)!(body);
    for (let i = 0; i < 10; i++) await Promise.resolve();
  });
}

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  answers.clear();
  vi.stubGlobal('fetch', (url: string) => new Promise((resolve) => {
    answers.set(url.replace(/^.*\/disk-usage\//, ''), (body) => resolve({
      ok: true,
      status: 200,
      json: async () => body,
    }));
  }));
  vi.resetModules();
  ({ DiskUsagePage } = await import('../DiskUsagePage'));
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<DiskUsagePage />, host); });
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const bars = (sel: string) => host.querySelectorAll(`${sel} .loading-fade-skeleton .sk-bar`).length;
const shimmering = (el: Element | undefined) =>
  el!.querySelector('.loading-fade-skeleton:not(.loading-fade-out) .sk-bar') !== null;

it('draws its labels at once and no skeleton before the gate opens', () => {
  expect(host.querySelector('.settings-overview-card-title')?.textContent).toBe('Free up space');
  expect(host.querySelector('.settings-overview-key-label')?.textContent).toContain('Worktrees');
  expect(host.querySelector('.sk-bar')).toBeNull();
});

it('draws every owed skeleton together once the gate opens', () => {
  act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
  expect(bars('.disk-usage-figure')).toBe(5);
  expect(host.querySelector('.loading-fade-skeleton .settings-overview-bar .sk-bar')).not.toBeNull();
  expect(host.querySelectorAll('.loading-fade-skeleton .disk-usage-row')).toHaveLength(3);
  expect(host.querySelector('.loading-spinner, .mini-spinner')).toBeNull();
});

it('clears the worktree slots when the inventory lands, while the summary still shimmers', async () => {
  act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
  await answer('worktrees', { worktrees: [] });
  const [worktrees, data] = [...host.querySelectorAll('.settings-overview-key-value')];
  expect(shimmering(worktrees)).toBe(true);
  act(() => { vi.advanceTimersByTime(LOADER_MIN_VISIBLE_MS); });
  expect(shimmering(worktrees)).toBe(false);
  expect(shimmering(data)).toBe(true);
  expect(shimmering(host.querySelector('.settings-overview-headline-value')!)).toBe(true);
  expect(host.querySelector('.settings-overview-card-figure .loading-fade-content')?.textContent)
    .toBe('Nothing to free right now');
  expect(host.querySelector('.disk-usage-reclaim-btn')).toBeNull();
  expect(host.textContent).toContain('No worktrees on disk');
  expect(host.querySelector('.disk-usage-row')).toBeNull();
});

it('checks whether cleanup is still running when revisiting a cached inventory', async () => {
  const summary = {
    free_bytes: 1, total_bytes: 2, workspace_data_bytes: 0,
    soft_threshold_bytes: 0, hard_threshold_bytes: 0, recommended_cleanup_running: true,
  };
  await answer('worktrees', { worktrees: [] });
  await answer('summary', summary);
  expect(host.textContent).toContain('Cleanup in progress');

  act(() => render(null, host));
  answers.clear();
  act(() => render(<DiskUsagePage />, host));
  expect([...answers.keys()]).toEqual(['summary']);
  await answer('summary', { ...summary, recommended_cleanup_running: false });
  expect(host.textContent).not.toContain('Cleanup in progress');
});
