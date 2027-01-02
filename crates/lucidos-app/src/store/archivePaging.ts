import { workspaceSignal, workspaceState } from './workspaceState';
import { batch, computed } from '@preact/signals';
import { ARCHIVE_PAGE_SIZE, fetchOlderThreads, type ThreadSummary } from '../api/threads';
import { ALL_CHANNELS, engineRestarting, showToast, threadMap } from './store';
import { toFailed, type Loadable } from './types';
import { appliedThreadFilter, type ThreadFilterSelection } from './appliedThreadFilter';
import { INITIAL_ARCHIVE_SIZE, setArchiveReveal, revealedArchiveIds } from './archiveSignals';
import { compareArchiveKeys, type ArchiveKey } from './thread-events/thread-meta';
import { applyDraftBatch, type ComposeDraft } from './composeDrafts';
import { currentThreadFilterParams, refreshArchivedCount, upsertOlderThread } from './actions/thread-loading';

export { setArchiveReveal, revealedArchiveIds } from './archiveSignals';

const UNFILTERED = '';

type ArchiveCursor = {
  top: ArchiveKey | null;
  floor: ArchiveKey | null;
  displayFloor: ArchiveKey | null;
  exhausted: boolean;
  pending?: ArchiveCursor;
};

export type ArchiveVisibility = Pick<ArchiveCursor, 'displayFloor' | 'exhausted'> & {
  revealedIds: ReadonlySet<string>;
};

const UNPAGED: ArchiveCursor = { top: null, floor: null, displayFloor: null, exhausted: false };
const EMPTY: ArchiveCursor = { ...UNPAGED, exhausted: true };
const archiveCursorByFilter = workspaceSignal<ReadonlyMap<string, ArchiveCursor>>(() => new Map());
export const archiveGeneration = workspaceSignal(() => 0);

function hasArchiveFacets(filter: ThreadFilterSelection): boolean {
  return !!(filter.triggerIds.size || filter.repoIds.size || filter.appIds.size);
}

function filterKey(filter: ThreadFilterSelection): string {
  if (filter.channels.size === ALL_CHANNELS.length && !hasArchiveFacets(filter)) return UNFILTERED;
  return JSON.stringify([filter.channels, filter.triggerIds, filter.repoIds, filter.appIds].map(ids => [...ids].sort()));
}

function cursorFor(filter: ThreadFilterSelection): ArchiveCursor {
  if (filter.channels.size === 0) return EMPTY;
  const cursors = archiveCursorByFilter.value;
  return cursors.get(filterKey(filter)) ?? (!hasArchiveFacets(filter) ? cursors.get(UNFILTERED) : undefined) ?? UNPAGED;
}

export const activeArchiveCursor = computed(() => cursorFor(appliedThreadFilter.value));
export const threadHasMore = computed(() => !activeArchiveCursor.value.exhausted);
export const archivePageLoad = workspaceSignal<Loadable<ArchiveBounds>>(() => ({ status: 'not-loaded' }));
export const threadLoadingMore = computed(() => archivePageLoad.value.status === 'loading');

function older(a: ArchiveKey | null, b: ArchiveKey | null): ArchiveKey | null {
  if (!a) return b;
  if (!b) return a;
  return compareArchiveKeys(a, b) <= 0 ? a : b;
}

type ArchiveBounds = Pick<ArchiveCursor, 'top' | 'floor'>;

function archiveBounds(rows: readonly ThreadSummary[]): ArchiveBounds {
  let top: ArchiveKey | null = null;
  let floor: ArchiveKey | null = null;
  for (const row of rows) {
    const key: ArchiveKey = { id: row.thread_id, createdAt: row.created_at };
    if (!top || compareArchiveKeys(key, top) > 0) top = key;
    floor = older(floor, key);
  }
  return { top, floor };
}

function overlaps(next: ArchiveCursor, previous: ArchiveCursor): boolean {
  return next.exhausted || (!!next.floor && !!previous.top && compareArchiveKeys(next.floor, previous.top) <= 0);
}

function joinDisplayFloor(next: ArchiveCursor, previous: ArchiveCursor): ArchiveCursor {
  return { ...next, displayFloor: older(next.displayFloor, previous.displayFloor) };
}

export const activeArchiveVisibility = computed<ArchiveVisibility>(() => {
  const cursor = activeArchiveCursor.value;
  return { ...cursor.pending ?? cursor, revealedIds: revealedArchiveIds.value };
});

export function resetArchiveWindow(rows: readonly ThreadSummary[], focusedArchiveId?: string): void {
  const filter = appliedThreadFilter.peek();
  const key = filterKey(filter);
  const previous = archiveCursorByFilter.peek();
  const archived = rows.filter(row => row.section === 'archived' && !row.saved);
  const { top, floor } = archiveBounds(archived);
  // INVARIANT: An older engine can serve a smaller window without has_response. Let its next page prove exhaustion.
  const exhausted = archived.length < INITIAL_ARCHIVE_SIZE && archived.every(row => row.has_response !== undefined);
  let next = { top, floor, displayFloor: floor, exhausted };
  const previousUnfiltered = previous.get(UNFILTERED);
  const disjoint = previousUnfiltered && !overlaps(next, previousUnfiltered);
  if (previousUnfiltered && !disjoint) next = joinDisplayFloor(next, previousUnfiltered);
  const cursors = new Map<string, ArchiveCursor>([[UNFILTERED, next]]);
  const previousActive = previous.get(key);
  if (hasArchiveFacets(filter)) {
    const pending = previousActive?.pending ?? previousActive;
    if (pending?.top) cursors.set(key, { ...UNPAGED, pending });
  } else if (key !== UNFILTERED && previousActive && overlaps(next, previousActive)) {
    cursors.set(key, joinDisplayFloor(next, previousActive));
  }
  batch(() => {
    archiveCursorByFilter.value = cursors;
    archiveGeneration.value++;
    if (!loadedFilter.current && !hasArchiveFacets(filter)) loadedFilter.current = { selection: filter, generation: archiveGeneration.peek() };
    if (previousUnfiltered?.top && disjoint && focusedArchiveId) setArchiveReveal(focusedArchiveId, true);
  });
}

export function recordArchivePage(
  filter: ThreadFilterSelection,
  bounds: Pick<ArchiveCursor, 'top' | 'floor'>,
  exhausted: boolean,
): void {
  const key = filterKey(filter);
  const prev = cursorFor(filter);
  const floor = bounds.floor ?? prev.floor;
  let next = { top: prev.top ?? bounds.top, floor, displayFloor: older(prev.displayFloor, floor), exhausted };
  if (prev.pending && overlaps(next, prev.pending)) next = joinDisplayFloor(next, prev.pending);
  archiveCursorByFilter.value = new Map(archiveCursorByFilter.peek()).set(key, next);
}

type ArchiveSelection = { selection: ThreadFilterSelection; generation: number };
const loadedFilter = workspaceState<ArchiveSelection | undefined>(() => undefined);
const olderPageInFlight = workspaceState<(ArchiveSelection & { page: Promise<boolean> }) | undefined>(() => undefined);

function isCurrent({ selection, generation }: ArchiveSelection): boolean {
  return selection === appliedThreadFilter.peek() && generation === archiveGeneration.peek();
}

export function filterChangedSinceLoad(): boolean {
  const filter = appliedThreadFilter.peek();
  return loadedFilter.current?.selection !== filter
    || (hasArchiveFacets(filter) && loadedFilter.current.generation !== archiveGeneration.peek());
}

export async function reloadAfterFilterChange(): Promise<void> {
  void refreshArchivedCount();
  if (!olderPageInFlight.current) {
    await loadOlderThreads();
    return;
  }
  while (olderPageInFlight.current) {
    const request = olderPageInFlight.current;
    await request.page;
    if (isCurrent(request)) return;
  }
  if (filterChangedSinceLoad()) await loadOlderThreads();
}

export async function loadOlderThreads(): Promise<boolean> {
  if (olderPageInFlight.current) return isCurrent(olderPageInFlight.current) ? olderPageInFlight.current.page : false;
  if (threadLoadingMore.peek() || engineRestarting.peek()) return false;
  const request = { selection: appliedThreadFilter.peek(), generation: archiveGeneration.peek() };
  if (!threadHasMore.peek()) {
    loadedFilter.current = request;
    return false;
  }
  archivePageLoad.value = { status: 'loading' };
  const page = settleArchivePage(request);
  olderPageInFlight.current = { ...request, page };
  return page;
}

async function settleArchivePage(request: ArchiveSelection): Promise<boolean> {
  let result: Loadable<ArchiveBounds> = { status: 'not-loaded' };
  try {
    const bounds = await fetchArchivePage(request);
    if (!bounds) return false;
    result = { status: 'loaded', data: bounds };
    return true;
  } catch (err) {
    result = toFailed(err);
    return false;
  } finally {
    olderPageInFlight.current = undefined;
    const current = isCurrent(request);
    archivePageLoad.value = current ? result : { status: 'not-loaded' };
    if (current && result.status === 'failed') showToast(`Failed to load more threads: ${result.error}`, 'error');
  }
}

async function fetchArchivePage(request: ArchiveSelection): Promise<ArchiveBounds | undefined> {
  const { selection } = request;
  const { sources, triggerIds, repoIds, appIds } = currentThreadFilterParams(selection);
  const before = activeArchiveCursor.peek().floor;
  const response = await fetchOlderThreads(
    before?.createdAt ?? new Date().toISOString(), ARCHIVE_PAGE_SIZE, sources, triggerIds, repoIds, appIds, before?.id,
  );
  if (!isCurrent(request)) return;
  const bounds = archiveBounds(response.threads);
  if (bounds.floor && before && compareArchiveKeys(bounds.floor, before) >= 0) {
    throw new Error('The Archive page did not advance its cursor.');
  }
  const map = threadMap.peek();
  const drafts = new Map<string, ComposeDraft | null>();
  let updated = false;
  for (const row of [...response.threads, ...response.family_threads ?? []]) {
    updated = upsertOlderThread(map, row, drafts) || updated;
  }
  loadedFilter.current = request;
  batch(() => {
    applyDraftBatch(drafts);
    if (updated) threadMap.value = new Map(map);
    recordArchivePage(selection, bounds, !bounds.floor || !response.has_more);
  });
  return bounds;
}

export function _resetArchivePagingForTest(): void {
  loadedFilter.current = undefined;
  batch(() => {
    archiveCursorByFilter.value = new Map();
    revealedArchiveIds.value = new Set();
    archiveGeneration.value = 0;
    archivePageLoad.value = { status: 'not-loaded' };
  });
}
