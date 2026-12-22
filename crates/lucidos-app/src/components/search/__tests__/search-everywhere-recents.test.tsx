// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { SearchResultItem } from '../../../api/client';

const engine = vi.hoisted(() => ({ hasThread: true, listArtifacts: vi.fn() }));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  listArtifacts: engine.listArtifacts,
}));

vi.mock('../../../store/actions/thread-loading', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/actions/thread-loading')>()),
  ensureThreadByIdInMap: async () => engine.hasThread,
}));
vi.mock('../../../store/actions/threadQueue', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/actions/threadQueue')>()),
  threadQueueHolds: async () => false,
}));

import { SearchEverywhere } from '../SearchEverywhere';
import { artifacts, searchEverywhereOpen, threadMap, threadsLoaded } from '../../../store/store';
import { RECENTS_KEY } from '../../../store/actions/entityReferences';
import { dropDeletedThreads } from '../../../store/actions/threads-drop';

const THREAD_RECENT: SearchResultItem = {
  id: 'thread-outside-the-window',
  title: 'Quarterly report',
  subtitle: '',
  category: 'threads',
  score: 1,
};

let host: HTMLDivElement;

function openPalette() {
  act(() => { searchEverywhereOpen.value = true; });
}

function savedRecents(): SearchResultItem[] {
  return JSON.parse(localStorage.getItem(RECENTS_KEY) ?? '[]');
}

function shownTitles(): string[] {
  return [...document.querySelectorAll('[data-role="search-result"] .search-everywhere-result-title')]
    .map(el => el.textContent ?? '');
}

beforeEach(() => {
  localStorage.setItem(RECENTS_KEY, JSON.stringify([THREAD_RECENT]));
  threadMap.value = new Map();
  artifacts.value = { status: 'not-loaded' };
  engine.listArtifacts.mockReset();
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<SearchEverywhere />, host); });
});

afterEach(() => {
  render(null, host);
  host.remove();
  searchEverywhereOpen.value = false;
  threadsLoaded.value = false;
  engine.hasThread = true;
  localStorage.removeItem(RECENTS_KEY);
});

it.each(['settings', 'menu'])('hides a retired %s id instead of showing a dead-end recent', category => {
  const retired = { ...THREAD_RECENT, category, id: 'retired-entry-with-no-alias', title: 'Retired entry' };
  localStorage.setItem(RECENTS_KEY, JSON.stringify([retired, THREAD_RECENT]));
  openPalette();
  expect(shownTitles()).toEqual([THREAD_RECENT.title]);
});

it('loads the file listing on demand and prunes deleted file recents', async () => {
  const recent = (id: string): SearchResultItem => ({ id, category: 'files', title: id, subtitle: '', score: 1 });
  const kept = recent('artifacts/kept.md');
  const deleted = recent('artifacts/deleted.md');
  localStorage.setItem(RECENTS_KEY, JSON.stringify([kept, deleted]));
  engine.listArtifacts.mockResolvedValue({ artifacts: [kept.id] });
  expect(engine.listArtifacts).not.toHaveBeenCalled();
  openPalette();
  await vi.waitFor(() => expect(shownTitles()).toEqual([kept.title]));
  expect(engine.listArtifacts).toHaveBeenCalledOnce();
  expect(savedRecents()).toEqual([kept]);
});

describe('thread recents', () => {
  it('keeps a thread recent when the palette opens before the thread list loads', () => {
    threadsLoaded.value = false;
    openPalette();
    expect(shownTitles()).toEqual([THREAD_RECENT.title]);
    expect(savedRecents()).toEqual([THREAD_RECENT]);
  });

  it('keeps a thread recent that is outside the loaded window', () => {
    threadsLoaded.value = true;
    openPalette();
    expect(shownTitles()).toEqual([THREAD_RECENT.title]);
    expect(savedRecents()).toEqual([THREAD_RECENT]);
  });

  it('drops the recent of a thread that was deleted', () => {
    dropDeletedThreads([THREAD_RECENT.id]);
    openPalette();
    expect(shownTitles()).toEqual([]);
    expect(savedRecents()).toEqual([]);
  });

  it('drops the recent when a tap finds the engine no longer has the thread', async () => {
    engine.hasThread = false;
    openPalette();
    const row = document.querySelector<HTMLElement>('[data-role="search-result"]')!;
    await act(async () => {
      row.click();
      await vi.waitFor(() => expect(savedRecents()).toEqual([]));
    });
  });
});
