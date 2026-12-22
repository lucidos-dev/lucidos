// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../store/actions/threads', () => ({
  focusThreadOrBootstrap: vi.fn(),
  focusThread: vi.fn(),
}));
vi.mock('../../../store/actions/repositories', () => ({
  viewChangeDiff: vi.fn(),
  viewThreadCcDiff: vi.fn(),
}));

import { ChangesView } from '../ChangesView';
import { refreshChangesState } from '../../../store/actions/chat-changes';
import {
  changes,
  appliedChanges,
  setAsideChanges,
  changesHasMore,
  collapsedChangesSectionIds,
  toggleChangesSectionCollapsed,
} from '../../../store/store';
import type { Change } from '../../../api/client';
import * as changesApi from '../../../api/client';

function applied(id: string): Change {
  return {
    id,
    request_id: '00000000-0000-0000-0000-000000000000',
    thread_id: `thread-${id}`,
    thread_title: 'Thread',
    branch_name: 'b',
    repo_root: '/r',
    description: 'desc',
    file_count: 1,
    files: ['a.rs'],
    requires_restart: false,
    hardened: true,
    needs_hardening: false,
    apply_ready: true,
    status: 'applied',
    created_at: '2026-01-01T00:00:00Z',
    resolved_at: '2026-01-01T01:00:00Z',
    pre_merge_sha: null,
    post_merge_sha: null,
    commits: [],
    summary: null,
    incomplete: false,
  };
}

const observed: { target: Element; root: Element | Document | null | undefined }[] = [];

class RecordingObserver {
  constructor(_callback: IntersectionObserverCallback, private options?: IntersectionObserverInit) {}
  observe(target: Element) { observed.push({ target, root: this.options?.root }); }
  disconnect() {}
  unobserve() {}
  takeRecords() { return []; }
}

let host: HTMLDivElement;

beforeEach(() => {
  observed.length = 0;
  vi.stubGlobal('IntersectionObserver', RecordingObserver);
  localStorage.clear();
  changes.value = { status: 'loaded', data: [] };
  setAsideChanges.value = { status: 'loaded', data: [] };
  appliedChanges.value = { status: 'loaded', data: [applied('a'), applied('b')] };
  changesHasMore.value = true;
  collapsedChangesSectionIds.value = new Set(['applied']);
  host = document.createElement('div');
  host.className = 'content-pane-body';
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  changesHasMore.value = false;
});

describe('Recently applied loads older changes', () => {
  it('observes the sentinel when the first history read lands with has more already true', async () => {
    appliedChanges.value = { status: 'not-loaded' };
    collapsedChangesSectionIds.value = new Set();
    let land!: (value: Awaited<ReturnType<typeof changesApi.fetchChanges>>) => void;
    const fetchHistory = vi.spyOn(changesApi, 'fetchChanges').mockReturnValue(new Promise(resolve => { land = resolve; }));
    await act(() => { render(<ChangesView />, host); });
    expect(fetchHistory).toHaveBeenCalledOnce();
    expect(observed).toEqual([]);

    await act(async () => {
      const loaded = refreshChangesState();
      land({
        pending: [], applied: [applied('a')], total_pending: 0, restart_required: false,
        restart_groups: [], client_update_available: false, has_more_applied: true,
        apply_all_in_progress: false,
      });
      await loaded;
    });
    const sentinel = host.querySelector('.dropdown-panel-loading-more');
    expect(sentinel).not.toBeNull();
    expect(observed).toContainEqual({ target: sentinel, root: host });
  });

  it('observes the sentinel a collapsed section mounts when it opens', async () => {
    await act(() => { render(<ChangesView />, host); });
    expect(host.querySelector('.dropdown-panel-loading-more')).toBeNull();
    expect(observed).toEqual([]);

    await act(() => { toggleChangesSectionCollapsed('applied'); });
    const sentinel = host.querySelector('.dropdown-panel-loading-more');
    expect(sentinel).not.toBeNull();
    expect(observed).toContainEqual({ target: sentinel, root: host });
  });
});
