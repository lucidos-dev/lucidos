// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { threadSearchResults } from '../store/store';
import { openThreadSearch, closeThreadSearch } from '../store/threadSearch';
import { useThreadSearch } from './useThreadSearch';

const pending: Array<(v: unknown[]) => void> = [];
vi.mock('../api/threads', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../api/threads')>()),
  searchThreads: () => new Promise((resolve) => pending.push(resolve)),
}));

let typeQuery: (q: string) => void = () => {};

function Probe() {
  const { searchOpen, onSearchInput, openSearchHandlers, searchInputRef } = useThreadSearch();
  typeQuery = (q) => onSearchInput({ target: { value: q } } as unknown as Event);
  return <div class="threads-header">
    <button {...openSearchHandlers}>Search</button>
    <div class="thread-search-bar" inert={!searchOpen}><input ref={searchInputRef} /></div>
  </div>;
}

let host: HTMLDivElement;

beforeEach(() => {
  vi.useFakeTimers();
  pending.length = 0;
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => render(<Probe />, host));
  act(() => openThreadSearch());
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  closeThreadSearch();
  vi.useRealTimers();
});

describe('useThreadSearch', () => {
  it('expands the existing search field before focusing it within the gesture', () => {
    act(() => closeThreadSearch());
    const input = host.querySelector('input')!;
    expect(input.closest('[inert]')).not.toBeNull();
    const expandedAtFocus: boolean[] = [];
    vi.spyOn(input, 'focus').mockImplementation(() => {
      expandedAtFocus.push(!!input.closest('.search-active') && !input.closest('[inert]'));
    });
    host.querySelector('button')!.click();
    expect(expandedAtFocus).toEqual([true]);
  });

  it('drops a response for a search closed and reopened before it landed', async () => {
    typeQuery('deploy');
    vi.advanceTimersByTime(300);
    expect(pending).toHaveLength(1);
    closeThreadSearch();
    openThreadSearch();
    pending[0]([{ thread_id: 'stale' }]);
    await Promise.resolve();
    expect(threadSearchResults.value.status).toBe('not-loaded');
  });

  it('writes a response for a search still open', async () => {
    typeQuery('deploy');
    vi.advanceTimersByTime(300);
    pending[0]([]);
    await Promise.resolve();
    expect(threadSearchResults.value.status).toBe('loaded');
  });
});
