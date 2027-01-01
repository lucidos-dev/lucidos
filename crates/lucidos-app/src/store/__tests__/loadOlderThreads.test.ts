import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api/threads', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../api/threads')>(),
  fetchOlderThreads: vi.fn(),
  fetchArchivedCount: vi.fn(),
  fetchFilterFacets: vi.fn(),
  fetchThreads: vi.fn(),
  fetchThreadById: vi.fn(),
  fetchThreadEvents: vi.fn(),
}));
vi.mock('../../utils/liveness', () => ({ postClientLog: vi.fn() }));

import {
  ARCHIVE_PAGE_SIZE, fetchOlderThreads, fetchArchivedCount, fetchFilterFacets, fetchThreads, fetchThreadById, fetchThreadEvents,
  type ThreadSummary, type ThreadsResponse, type OlderThreadsResponse,
} from '../../api/threads';
import { computeDrawerCategorization, renderedFamilyRows } from '../../components/drawer/family-graph';
import { loadAllThreads, refreshArchivedCount, noteThreadDeleted, ensureThreadInMap } from '../actions/thread-loading';
import { makeThreadAggregate, makeThreadState } from '../actions/threads-test-helpers';
import { activeArchiveCursor, activeArchiveVisibility, filterChangedSinceLoad, loadOlderThreads, reloadAfterFilterChange, _resetArchivePagingForTest, archivePageLoad, threadHasMore, threadLoadingMore } from '../archivePaging';
import { appliedThreadFilter } from '../appliedThreadFilter';
import { threadMap, threadChannelFilter, selectedTriggerIds, selectedRepoIds, selectedAppIds, archiveThreadCount, ALL_CHANNELS, awaitedThreadId, focusedThreadId, codingAgentSessionVersion, CODING_AGENT_CHANNEL, toasts } from '../store';
import { closeThreadFilterPanel, openThreadFilterPanel } from '../threadFilterPanel';
import { handleEvent } from '../thread-events';

const fetchMock = vi.mocked(fetchOlderThreads);
const countMock = vi.mocked(fetchArchivedCount);
const listMock = vi.mocked(fetchThreads);
const AT = '2026-05-17T00:00:00.000001Z';
const EARLIER = '2026-05-17T00:00:00Z';
const LATER = '2026-05-19T00:00:00Z';
const DEEP = '2025-12-01T00:00:00Z';
const EMPTY_LIST: ThreadsResponse = { saved: [], archive: [], active: [], active_threads: [], composing: [], family_threads: [] };
const EMPTY_PAGE: OlderThreadsResponse = { threads: [], family_threads: [], has_more: false };

function summary(id: string, createdAt = AT, over: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id, created_at: createdAt, title: id, channel: 'chat', initiator: 'user', last_activity: createdAt,
    message_count: 1, has_response: true, section: 'archived', active_children_count: 0, total_children_count: 0,
    blocking_descendant_count: 0, attention_descendant_count: 0, archivable_sub_thread_count: 0,
    live_event_wait_count: 0, status: 'idle', summary_version: 0, coding_agent_change_state: { kind: 'none' },
    coding_agent_is_external_repo: false, last_revived_at: null, parent_thread_id: null, state: 'active',
    compose_text: '', compose_images: [], ...over,
  };
}

function fullWindow(at = AT): ThreadSummary[] {
  return Array.from({ length: 500 }, (_, i) => summary(`base-${String(i).padStart(3, '0')}`, at));
}

async function sync(over: Partial<ThreadsResponse> = {}): Promise<void> {
  listMock.mockResolvedValueOnce({ ...EMPTY_LIST, ...over });
  await loadAllThreads({ skipFilterFacets: true });
}

function deferPage() {
  let land!: (value: OlderThreadsResponse) => void;
  fetchMock.mockReturnValueOnce(new Promise(resolve => { land = resolve; }));
  return land;
}

function matchFacet(repo = 'example-repo') {
  threadChannelFilter.value = new Set([CODING_AGENT_CHANNEL]);
  selectedRepoIds.value = new Set([repo]);
}

function archiveRows() {
  const filter = appliedThreadFilter.value;
  const { categorized, familyGraph, decorations } = computeDrawerCategorization(
    [...threadMap.value.values()], filter.channels, filter.triggerIds, filter.repoIds, filter.appIds,
    activeArchiveVisibility.value,
  );
  return renderedFamilyRows(categorized.archive, new Set(), familyGraph, decorations).map(r => r.thread.meta.id);
}

beforeEach(() => {
  vi.resetAllMocks();
  fetchMock.mockResolvedValue(EMPTY_PAGE);
  listMock.mockResolvedValue(EMPTY_LIST);
  countMock.mockResolvedValue(0);
  vi.mocked(fetchFilterFacets).mockResolvedValue({ triggers: [], repos: [], apps: [] });
  vi.mocked(fetchThreadById).mockResolvedValue(null);
  vi.mocked(fetchThreadEvents).mockResolvedValue({ events: [], currentAggregate: null });
  archiveThreadCount.value = 0;
  threadMap.value = new Map();
  focusedThreadId.value = null;
  awaitedThreadId.value = null;
  closeThreadFilterPanel();
  threadChannelFilter.value = new Set(ALL_CHANNELS);
  selectedTriggerIds.value = new Set();
  selectedRepoIds.value = new Set();
  selectedAppIds.value = new Set();
  _resetArchivePagingForTest();
  toasts.value = [];
});

describe('Archive page boundaries', () => {
  it('surfaces failure without dropping visible rows or advancing the retry cursor', async () => {
    await sync({ archive: fullWindow() });
    const before = archiveRows();
    let rejectPage!: (error: Error) => void;
    fetchMock.mockReturnValueOnce(new Promise((_, reject) => { rejectPage = reject; }));
    const first = loadOlderThreads();
    const loading = archivePageLoad.value.status;
    const spinnerOwed = threadLoadingMore.value;
    rejectPage(new Error('Connection interrupted'));
    expect(await first).toBe(false);
    expect(loading).toBe('loading');
    expect(spinnerOwed).toBe(true);
    expect(archivePageLoad.value).toMatchObject({ status: 'failed', error: 'Connection interrupted' });
    expect(threadLoadingMore.value).toBe(false);
    expect(toasts.value).toContainEqual(expect.objectContaining({ message: expect.stringContaining('Connection interrupted') }));
    expect(archiveRows()).toEqual(before);

    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('retried', EARLIER)] });
    expect(await loadOlderThreads()).toBe(true);
    expect(fetchMock.mock.calls[1]).toEqual(fetchMock.mock.calls[0]);
    expect(archivePageLoad.value).toMatchObject({ status: 'loaded', data: { floor: { id: 'retried' } } });
    expect(archiveRows().slice(-1)).toEqual(['retried']);
  });

  it('uses the oldest Archive row and UUID tie-breaker, not focus, search, or family extensions', async () => {
    focusedThreadId.value = 'deep-focus';
    await sync({
      archive: [...fullWindow(), summary('unarchived', DEEP, { section: 'inbox' })],
      saved: [summary('saved', DEEP, { saved: true, section: 'inbox' })],
      focused_thread: summary('deep-focus', DEEP),
      family_threads: [summary('old-family', DEEP)],
    });
    await ensureThreadInMap(summary('old-search-hit', DEEP));
    expect(archiveRows()).not.toContain('deep-focus');
    await loadOlderThreads();
    expect(fetchMock).toHaveBeenCalledWith(AT, ARCHIVE_PAGE_SIZE, undefined, undefined, undefined, undefined, 'base-000');
  });

  it.each(['channel', 'repo'])('nests a nonmatching %s extension without letting it jump ahead of the previous page', async (scope) => {
    await sync({ archive: fullWindow() });
    const match: Partial<ThreadSummary> = scope === 'channel' ? {} : { channel: CODING_AGENT_CHANNEL, cc_repo_id: 'example-repo' };
    if (scope === 'channel') threadChannelFilter.value = new Set(['chat']);
    else matchFacet();
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('previous-page', EARLIER, match)], has_more: true });
    await loadOlderThreads();
    const child = summary('extension', LATER, {
      channel: CODING_AGENT_CHANNEL, cc_repo_id: 'other-repo', parent_thread_id: 'next-page',
    });
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('next-page', DEEP, match)], family_threads: [child] });
    await loadOlderThreads();
    expect(archiveRows().slice(-3)).toEqual(['previous-page', 'next-page', 'extension']);
  });

  it('keeps microseconds ahead of the UUID tie-breaker', async () => {
    const archive = fullWindow();
    archive[1] = summary('zz-older-by-a-microsecond', EARLIER);
    await sync({ archive });
    await loadOlderThreads();
    expect(fetchMock.mock.calls[0][0]).toBe(EARLIER);
    expect(fetchMock.mock.calls[0][6]).toBe('zz-older-by-a-microsecond');
  });

  it('continues below all-unarchived and all-cached pages', async () => {
    const one = summary('unarchived-a', EARLIER, { section: 'inbox' });
    const two = summary('unarchived-b', DEEP, { section: 'inbox' });
    await sync({ archive: [...fullWindow(), one, two] });
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [one, two], has_more: true });
    expect(await loadOlderThreads()).toBe(true);
    expect(threadHasMore.value).toBe(true);
    expect(await loadOlderThreads()).toBe(true);
    expect(fetchMock.mock.calls[1][0]).toBe(DEEP);
    expect(fetchMock.mock.calls[1][6]).toBe('unarchived-b');
    expect(threadHasMore.value).toBe(false);
  });

  it('does not page a short unfiltered window', async () => {
    await sync({ archive: [summary('archived')] });
    expect(archiveRows()).toEqual(['archived']);
    expect(threadHasMore.value).toBe(false);
    expect(await loadOlderThreads()).toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('keeps a legacy engine page visible and does not mistake its smaller window for exhaustion', async () => {
    await sync({ archive: [summary('legacy-start', AT, { has_response: undefined })] });
    expect(archiveRows()).toEqual(['legacy-start']);
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('legacy-older', DEEP, { has_response: undefined })] });
    expect(await loadOlderThreads()).toBe(true);
    expect(archiveRows()).toEqual(['legacy-start', 'legacy-older']);
    expect(threadHasMore.value).toBe(false);
  });

  it('merges newer cached summaries and does not overwrite newer SSE state or a draft created mid-fetch', async () => {
    await sync({ archive: fullWindow() });
    await ensureThreadInMap(summary('cached', DEEP));
    await ensureThreadInMap(summary('newer-live', DEEP, { summary_version: 3 }));
    const land = deferPage();
    const inFlight = loadOlderThreads();
    threadMap.value = new Map(threadMap.value).set('draft', makeThreadState('draft', { meta: { state: 'composing' } }));
    const mapBefore = threadMap.value;
    land({ ...EMPTY_PAGE, threads: [
      summary('cached', DEEP, { title: 'Updated', summary_version: 2, has_response: false }),
      summary('newer-live', DEEP, { title: 'Stale title', summary_version: 2, has_response: false, section: 'inbox' }),
    ] });
    await inFlight;
    expect(threadMap.value).not.toBe(mapBefore);
    expect(threadMap.value.get('cached')?.meta).toMatchObject({ title: 'Updated', hasResponse: false, summaryVersion: 2 });
    expect(threadMap.value.get('newer-live')?.meta).toMatchObject({ title: 'newer-live', section: 'archived', hasResponse: true, summaryVersion: 3 });
    expect(threadMap.value.has('draft')).toBe(true);
  });
});

describe('Archive filter coverage', () => {
  it.each([
    { name: 'trigger', apply: () => { threadChannelFilter.value = new Set(['trigger']); selectedTriggerIds.value = new Set(['nightly']); }, params: [['trigger'], ['nightly'], undefined, undefined] },
    { name: 'repo', apply: () => matchFacet(), params: [['coding-agent'], undefined, ['example-repo'], undefined] },
    { name: 'app', apply: () => { threadChannelFilter.value = new Set([CODING_AGENT_CHANNEL]); selectedAppIds.value = new Set(['example-app']); }, params: [['coding-agent'], undefined, undefined, ['example-app']] },
  ])('starts a fresh $name facet from now even with matching cached threads', async ({ apply, params }) => {
    await sync({ archive: fullWindow() });
    apply();
    await ensureThreadInMap(summary('cached-outlier', DEEP));
    await reloadAfterFilterChange();
    expect(fetchMock).toHaveBeenCalledWith(expect.any(String), ARCHIVE_PAGE_SIZE, ...params, undefined);
    expect(Date.parse(fetchMock.mock.calls[0][0])).toBeGreaterThan(Date.parse(AT));
  });

  it('pages the selection on screen while the filter panel edits another selection', async () => {
    await sync({ archive: fullWindow() });
    threadChannelFilter.value = new Set(['chat']);
    openThreadFilterPanel();
    matchFacet();
    await loadOlderThreads();
    expect(fetchMock).toHaveBeenCalledWith(AT, ARCHIVE_PAGE_SIZE, ['chat'], undefined, undefined, undefined, 'base-000');
    closeThreadFilterPanel();
    await loadOlderThreads();
    expect(fetchMock).toHaveBeenLastCalledWith(expect.any(String), ARCHIVE_PAGE_SIZE, ['coding-agent'], undefined, ['example-repo'], undefined, undefined);
  });

  it('keeps a sparse facet from moving the unfiltered cursor or leaking a no-response row into Archive', async () => {
    await sync({ archive: fullWindow() });
    matchFacet();
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [
      summary('no-reply-run', LATER, { channel: CODING_AGENT_CHANNEL, cc_repo_id: 'example-repo', has_response: false }),
      summary('remote-run', DEEP, { channel: CODING_AGENT_CHANNEL, cc_repo_id: 'example-repo' }),
    ] });
    await reloadAfterFilterChange();
    expect(archiveRows()).toEqual(['no-reply-run', 'remote-run']);
    selectedRepoIds.value = new Set();
    threadChannelFilter.value = new Set(ALL_CHANNELS);
    expect(archiveRows()).not.toContain('no-reply-run');
    expect(archiveRows()).not.toContain('remote-run');
    await loadOlderThreads();
    expect(fetchMock.mock.calls[1][6]).toBe('base-000');
  });

  it('discards a superseded page and retries only the latest selection', async () => {
    await sync({ archive: fullWindow() });
    const land = deferPage();
    const inFlight = loadOlderThreads();
    matchFacet('earlier-repo');
    const queued = reloadAfterFilterChange();
    matchFacet('latest-repo');
    const latest = reloadAfterFilterChange();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    land({ ...EMPTY_PAGE, threads: [summary('superseded', DEEP)] });
    expect(await inFlight).toBe(false);
    await Promise.all([queued, latest]);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock.mock.calls[1][4]).toEqual(['latest-repo']);
    expect(threadMap.value.has('superseded')).toBe(false);
    expect(filterChangedSinceLoad()).toBe(false);
  });

  it('resyncs a busy facet even though the selection has not changed', async () => {
    matchFacet();
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('first')], has_more: true });
    await reloadAfterFilterChange();
    const land = deferPage();
    const older = loadOlderThreads();
    await sync({ archive: fullWindow() });
    expect(filterChangedSinceLoad()).toBe(true);
    const retry = reloadAfterFilterChange();
    land({ ...EMPTY_PAGE, threads: [summary('stale', DEEP)] });
    await Promise.all([older, retry]);
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls[2][6]).toBeUndefined();
    expect(threadMap.value.has('stale')).toBe(false);
  });

  it('settles an empty channel selection without making an unfiltered fetch', async () => {
    threadChannelFilter.value = new Set();
    await reloadAfterFilterChange();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(threadHasMore.value).toBe(false);
    expect(filterChangedSinceLoad()).toBe(false);
  });
});

describe('Archive resync', () => {
  it.each([false, true])('preserves overlapping coverage (channel only: %s), but replays from the new window', async (channelOnly) => {
    const window = fullWindow();
    window[499] = summary('newest', LATER);
    await sync({ archive: window });
    if (channelOnly) threadChannelFilter.value = new Set(['chat']);
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('cached-tail', DEEP)], has_more: true });
    await loadOlderThreads();
    const newWindow = fullWindow(LATER);
    newWindow[0] = window[499];
    await sync({ archive: newWindow });
    expect(activeArchiveCursor.value.floor?.createdAt).toBe(LATER);
    expect(activeArchiveCursor.value.displayFloor?.id).toBe('cached-tail');
    expect(archiveRows()).toContain('cached-tail');
    await loadOlderThreads();
    expect(fetchMock.mock.calls[1][0]).toBe(LATER);
  });

  it('uses the newer window floor when the previous display floor is not as old', async () => {
    await sync({ archive: fullWindow(LATER) });
    await sync({ archive: fullWindow(EARLIER) });
    expect(activeArchiveCursor.value.displayFloor?.createdAt).toBe(EARLIER);
  });

  it('does not carry old coverage across a disjoint resync, but keeps the focused family revealed', async () => {
    await sync({ archive: fullWindow() });
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [summary('cached-tail', DEEP)], has_more: true });
    await loadOlderThreads();
    focusedThreadId.value = 'focused-child';
    await sync({
      archive: fullWindow(LATER),
      focused_thread: summary('focused-child', DEEP, { parent_thread_id: 'focused-root' }),
      family_threads: [summary('focused-root', DEEP)],
    });
    expect(activeArchiveCursor.value.displayFloor?.createdAt).toBe(LATER);
    expect(archiveRows().slice(-2)).toEqual(['focused-root', 'focused-child']);
    expect(archiveRows()).not.toContain('cached-tail');
  });

  it.each([false, true])('joins a cached facet tail only after the from-now page overlaps (overlap: %s)', async (overlap) => {
    matchFacet();
    const run = (id: string, at: string) => summary(id, at, { channel: CODING_AGENT_CHANNEL, cc_repo_id: 'example-repo', has_response: false });
    await sync({ archive: fullWindow(LATER) });
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: [run('prev-top', AT), run('prev-tail', DEEP)], has_more: true });
    await reloadAfterFilterChange();
    await sync({ archive: fullWindow(LATER) });
    expect(activeArchiveCursor.value.floor).toBeNull();
    expect(archiveRows()).toEqual(['prev-top', 'prev-tail']);
    fetchMock.mockRejectedValueOnce(new Error('network'));
    await reloadAfterFilterChange();
    expect(archiveRows()).toEqual(['prev-top', 'prev-tail']);
    const newRuns = Array.from({ length: ARCHIVE_PAGE_SIZE }, (_, i) => run(`new-${i}`, LATER));
    if (overlap) newRuns[newRuns.length - 1] = run('prev-top', AT);
    fetchMock.mockResolvedValueOnce({ ...EMPTY_PAGE, threads: newRuns, has_more: true });
    await reloadAfterFilterChange();
    expect(archiveRows().includes('prev-tail')).toBe(overlap);
    expect(activeArchiveCursor.value.floor?.createdAt).toBe(overlap ? AT : LATER);
  });

  it('refreshes a locally unarchived row archived offline outside the new window', async () => {
    await sync({ archive: [summary('offline', DEEP, { section: 'inbox' })] });
    vi.mocked(fetchThreadById).mockResolvedValueOnce(summary('offline', DEEP, { summary_version: 1 }));
    await sync({ archive: fullWindow() });
    expect(fetchThreadById).toHaveBeenCalledWith('offline');
    expect(threadMap.value.get('offline')?.meta.section).toBe('archived');
    expect(archiveRows()).not.toContain('offline');
  });

  it('shows a first live reply after the row is archived', async () => {
    await sync({ archive: [summary('first-reply', LATER, { section: 'inbox', has_response: false })] });
    const map = threadMap.value;
    const reply = handleEvent(map, 'first-reply', 1, { type: 'ResponseGenerated', text: 'Done' }, LATER, undefined,
      makeThreadAggregate('first-reply', { summaryVersion: 1, section: 'inbox', hasResponse: true }));
    expect(reply.metaChanged).toBe(true);
    handleEvent(map, 'first-reply', 2, { type: 'ThreadArchived' }, LATER, undefined,
      makeThreadAggregate('first-reply', { summaryVersion: 2, section: 'archived', hasResponse: true }));
    expect(archiveRows()).toEqual(['first-reply']);
  });
});

describe('Archive counts', () => {
  it('fetches the active filter count and stores it', async () => {
    matchFacet();
    countMock.mockResolvedValueOnce(518);
    await refreshArchivedCount();
    expect(countMock).toHaveBeenCalledWith(['coding-agent'], undefined, ['example-repo'], undefined);
    expect(archiveThreadCount.value).toBe(518);
  });

  it('keeps the previous count on failure', async () => {
    archiveThreadCount.value = 4761;
    countMock.mockRejectedValueOnce(new Error('network'));
    await refreshArchivedCount();
    expect(archiveThreadCount.value).toBe(4761);
  });

  it('does not fetch a count for an empty selection', async () => {
    threadChannelFilter.value = new Set();
    archiveThreadCount.value = 99;
    await refreshArchivedCount();
    expect(countMock).not.toHaveBeenCalled();
    expect(archiveThreadCount.value).toBe(0);
  });
});

describe('loadAllThreads', () => {
  it('stamps a cold unfiltered boot, but does not settle a pending facet', async () => {
    expect(filterChangedSinceLoad()).toBe(true);
    await sync();
    expect(filterChangedSinceLoad()).toBe(false);
    matchFacet();
    await sync();
    expect(filterChangedSinceLoad()).toBe(true);
  });

  it('skips facets when bootstrap owns the read but keeps a queued standalone refresh', async () => {
    await loadAllThreads({ skipFilterFacets: true });
    expect(fetchFilterFacets).not.toHaveBeenCalled();
    const bootstrapList = loadAllThreads({ skipFilterFacets: true });
    await loadAllThreads();
    await loadAllThreads({ skipFilterFacets: true });
    await bootstrapList;
    expect(fetchThreads).toHaveBeenCalledTimes(3);
    expect(fetchFilterFacets).toHaveBeenCalledOnce();
  });

  it('does not queue a second startup list when the health probe wins the race', async () => {
    const startup = loadAllThreads({ skipFilterFacets: true });
    await expect(loadAllThreads({ skipFilterFacets: true, ifIdle: true })).resolves.toBe(false);
    await startup;
    expect(fetchThreads).toHaveBeenCalledTimes(1);
    expect(fetchFilterFacets).not.toHaveBeenCalled();
  });

  it('does not resurrect a row if a list read that predates the delete lands', async () => {
    noteThreadDeleted('gone-1');
    await sync({ active_threads: [summary('gone-1', AT, { section: 'inbox' })] });
    expect(threadMap.value.has('gone-1')).toBe(false);
  });

  it('keeps focus on a queued spawn while the list has no row for it yet', async () => {
    awaitedThreadId.value = 'queued-1';
    focusedThreadId.value = 'queued-1';
    await sync();
    expect(focusedThreadId.value).toBe('queued-1');
    expect(awaitedThreadId.value).toBe('queued-1');
  });

  it('bumps the coding-agent session version, since the menu refetches on the bump', async () => {
    focusedThreadId.value = 'cc-1';
    const before = codingAgentSessionVersion.value;
    await sync({ active_threads: [summary('cc-1', AT, { section: 'inbox', channel: CODING_AGENT_CHANNEL })] });
    expect(codingAgentSessionVersion.value).toBe(before + 1);
  });

  it('keeps recorded coding agents if a summary omits them', async () => {
    const agents = ['claude-code', 'pi'] as const;
    const existing = makeThreadState('cc-2', { meta: { codingAgents: [...agents] } });
    threadMap.value = new Map([['cc-2', existing]]);
    await sync({ active_threads: [summary('cc-2', AT, { section: 'inbox' })] });
    expect(threadMap.value.get('cc-2')?.meta.codingAgents).toEqual(agents);
  });

  it('does not let a list read flip an unsent first message back to the compose view', async () => {
    const pending = makeThreadState('first-1', {
      pendingUserMessages: [{ text: 'hello', eventId: 'send-1', created: AT }],
    });
    threadMap.value = new Map([['first-1', pending]]);
    await sync({ active_threads: [summary('first-1', AT, { section: 'inbox', state: 'composing' })] });
    expect(threadMap.value.get('first-1')?.meta.state).toBe('active');
  });
});
