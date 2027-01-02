// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ThreadDrawer, moveHighlight, selectHighlighted, expandHighlighted, collapseHighlighted } from '../ThreadDrawer';
import { drawerHighlightNonce } from '../../../store/actions/pane';
import {
    setDrawerGrouping, setSelectedOngoingGroup, selectedOngoingGroup, ongoingFilterChoice, setOngoingFilterChoice, threadMap, threadsLoaded, focusedThreadId,
    threadSearchQuery, threadSearchResults, setThreadChannelFilter, ALL_CHANNELS, readerDevices,
    threadDrawerOpen, mobileView, focusedPane,
} from '../../../store/store';
import { holdRowIntent, abandonRowIntent, acknowledgeRowIntent, rowIntents } from '../../../store/rowIntents';
import { viewportIsMobile } from '../../../utils/viewport';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import { handleEventWithAgg } from '../../../store/__tests__/aggregate-test-helper';
import { _resetComposeDraftsForTesting, patchDraft } from '../../../store/composeDrafts';
import { archiveAllPhase, handleArchiveAll } from '../../../store/actions/archive-all';
import { ThreadGroupingButton } from '../../layout/ThreadsHeaderControls';
import { orderedVisibleThreadIds } from '../drawerOrder';
import { osReducesMotion } from '../../../utils/motion';

vi.mock('../../../store/actions/thread-loading', () => ({
    loadThreadEvents: vi.fn(),
    ensureThreadInMap: vi.fn(),
    refreshStaleThreadEvents: vi.fn(),
}));
vi.mock('../../../store/archivePaging', async (original) => ({
    ...await original<typeof import('../../../store/archivePaging')>(),
    loadOlderThreads: vi.fn(),
    filterChangedSinceLoad: () => false,
}));
vi.mock('../../../store/actions/archive-all', async () => {
    const { signal } = await import('@preact/signals');
    return { archiveAllPhase: signal('idle'), handleArchiveAll: vi.fn() };
});

let host: HTMLDivElement;
const tiles = () => Array.from(host.querySelectorAll<HTMLElement>('.drawer-ongoing-tiles .ongoing-tile'));
const labels = () => tiles().map(t => t.querySelector('.ongoing-tile-label')!.textContent);
const tile = (label: string) => tiles().find(t => t.querySelector('.ongoing-tile-label')!.textContent === label)!;
const count = (label: string) => tile(label).querySelector('.ongoing-tile-count')!.textContent;
const selectedLabels = () => tiles().filter(t => t.getAttribute('aria-current') === 'true').map(t => t.querySelector('.ongoing-tile-label')!.textContent);
const rowIds = () => Array.from(host.querySelectorAll('.ongoing-grouping [data-thread-nav]')).map(r => r.getAttribute('data-thread-nav'));
const emptyState = () => host.querySelector('.ongoing-grouping .empty-state')?.textContent;
const ALL = ['Blocked', 'Review', 'Kept', 'In flight'];

function mount(): void {
    act(() => { render(<ThreadDrawer forceVisible />, host); });
}

beforeEach(() => {
    vi.clearAllMocks();
    archiveAllPhase.value = 'idle';
    vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} });
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    _resetComposeDraftsForTesting();
    readerDevices.value = { status: 'not-loaded' };
    setThreadChannelFilter(new Set(ALL_CHANNELS));
    threadSearchQuery.value = '';
    threadSearchResults.value = { status: 'not-loaded' };
    setDrawerGrouping('ongoing');
    setSelectedOngoingGroup('blocked');
    focusedThreadId.value = null;
    threadMap.value = new Map([
        ['q', makeThreadState('q', { meta: { section: 'inbox', status: 'waiting_for_user_answer', title: 'Question', createdAt: '2026-01-04T00:00:00Z' } })],
        ['run', makeThreadState('run', { meta: { section: 'inbox', status: 'running', channel: 'trigger', title: 'Running trigger', createdAt: '2026-01-03T00:00:00Z' } })],
        ['quiet', makeThreadState('quiet', { meta: { section: 'inbox', title: 'Quiet one', createdAt: '2026-01-02T00:00:00Z' } })],
    ]);
    threadsLoaded.value = true;
    host = document.createElement('div');
    document.body.appendChild(host);
});

afterEach(() => {
    act(() => { render(null, host); });
    host.remove();
    setDrawerGrouping('folders');
    setSelectedOngoingGroup('blocked');
    vi.unstubAllGlobals();
});

describe('the Ongoing grouping', () => {
    it('draws all four tiles in the fixed order, each with a count, an icon and a name', () => {
        mount();
        expect(labels()).toEqual(ALL);
        expect(ALL.map(count)).toEqual(['1', '0', '0', '1']);
        for (const t of tiles()) expect(t.querySelector('.ongoing-tile-icon svg')).not.toBeNull();
        expect(tile('Kept').classList.contains('ongoing-tile-empty')).toBe(true);
        expect(tile('In flight').classList.contains('ongoing-tile-empty')).toBe(false);
    });

    it('lists only the selected group, below the tiles', () => {
        mount();
        expect(selectedLabels()).toEqual(['Blocked']);
        expect(rowIds()).toEqual(['q']);
        const row = host.querySelector('.ongoing-grouping [data-thread-nav="q"]')!;
        const grid = host.querySelector('.drawer-ongoing-tiles')!;
        expect(grid.compareDocumentPosition(row) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });

    it('selects a group on a press, and a press on the selected one keeps it', () => {
        mount();
        act(() => { tile('In flight').click(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(selectedLabels()).toEqual(['In flight']);
        expect(rowIds()).toEqual(['run']);
        act(() => { tile('Blocked').click(); });
        act(() => { tile('Blocked').click(); });
        expect(selectedOngoingGroup.value).toBe('blocked');
        expect(rowIds()).toEqual(['q']);
    });

    it('breaks Kept down into pinned threads and drafts, and resets its filter on tile change', () => {
        threadMap.value = new Map([
            ...threadMap.value,
            ['pinned', makeThreadState('pinned', { meta: { section: 'inbox', saved: true, title: 'Pinned' } })],
        ]);
        patchDraft('pinned', { text: 'also has a draft' });
        patchDraft('quiet', { text: 'only a draft' });
        mount();
        const kept = tile('Kept');
        act(() => { kept.click(); });
        expect(count('Kept')).toBe('2');
        expect(Array.from(kept.querySelectorAll('.ongoing-tile-breakdown-part'), part => part.textContent)).toEqual(['1 pinned', '1 draft']);
        expect(rowIds().sort()).toEqual(['pinned', 'quiet']);
        act(() => { kept.click(); });
        expect(rowIds()).toEqual(['pinned']);
        act(() => { kept.click(); });
        expect(rowIds()).toEqual(['quiet']);
        act(() => { tile('Blocked').click(); kept.click(); });
        expect(rowIds().sort()).toEqual(['pinned', 'quiet']);
    });

    describe('a press on the selected In flight tile', () => {
        beforeEach(() => {
            threadMap.value = new Map([
                ...threadMap.value,
                ['parked', makeThreadState('parked', { meta: { section: 'inbox', liveEventWaitCount: 1, title: 'Parked', createdAt: '2026-01-05T00:00:00Z' } })],
            ]);
        });
        const listed = () => Array.from(tile('In flight').querySelectorAll('.ongoing-tile-breakdown-part-listed')).map(p => p.textContent);

        it('lists only the running rows, then only the waiting ones, then all', () => {
            mount();
            act(() => { tile('In flight').click(); });
            expect(rowIds().sort()).toEqual(['parked', 'run']);
            expect(listed()).toEqual([]);
            act(() => { tile('In flight').click(); });
            expect(rowIds()).toEqual(['run']);
            expect(listed()).toEqual(['1 running']);
            expect(tile('In flight').getAttribute('aria-label')).toBe('In flight, 2, showing running');
            act(() => { tile('In flight').click(); });
            expect(rowIds()).toEqual(['parked']);
            expect(listed()).toEqual(['1 waiting']);
            act(() => { tile('In flight').click(); });
            expect(rowIds().sort()).toEqual(['parked', 'run']);
            expect(listed()).toEqual([]);
        });

        it('keeps the tile count at the whole group', () => {
            setSelectedOngoingGroup('in-flight');
            mount();
            act(() => { tile('In flight').click(); });
            expect(count('In flight')).toBe('2');
        });

        it('opens no thread as the filter steps', () => {
            focusedThreadId.value = 'quiet';
            setSelectedOngoingGroup('in-flight');
            mount();
            act(() => { tile('In flight').click(); });
            act(() => { tile('In flight').click(); });
            expect(focusedThreadId.value).toBe('quiet');
        });

        it('steps no filter while only one part has rows', () => {
            threadMap.value = new Map([...threadMap.value].filter(([id]) => id !== 'run'));
            setSelectedOngoingGroup('in-flight');
            mount();
            act(() => { tile('In flight').click(); });
            expect(rowIds()).toEqual(['parked']);
            expect(listed()).toEqual([]);
            expect(tile('In flight').getAttribute('aria-label')).toBe('In flight, 1');
            expect(tile('In flight').querySelector('.ongoing-tile-glint')).toBeNull();
            expect(tile('In flight').querySelector('.ongoing-tile-label-running')).toBeNull();
        });

        it('lists the whole group again once another group is selected', () => {
            setSelectedOngoingGroup('in-flight');
            mount();
            act(() => { tile('In flight').click(); });
            expect(rowIds()).toEqual(['run']);
            act(() => { tile('Blocked').click(); });
            act(() => { tile('In flight').click(); });
            expect(rowIds().sort()).toEqual(['parked', 'run']);
        });
    });

    describe('read rows in Review', () => {
        const unreadRow = () => host.querySelector<HTMLElement>('[data-thread-nav="review-me"]');
        const markSeen = (personal = false) => {
            act(() => {
                const map = threadMap.value;
                const created = map.get('review-me')!.meta.updatedAt;
                handleEventWithAgg(map, 'review-me', 1, { type: 'ThreadReplySeen', personal, seen_version: 1 }, created, undefined, {
                    readRequested: personal, replySeenDevices: personal ? ['my-device'] : [],
                });
                threadMap.value = new Map(map);
            });
        };
        const update = (meta: NonNullable<Parameters<typeof makeThreadState>[1]>['meta']) => {
            const previous = threadMap.value.get('review-me')!;
            act(() => { threadMap.value = new Map(threadMap.value).set('review-me', { ...previous, meta: { ...previous.meta, ...meta } }); });
        };

        const originalMotion = osReducesMotion.value;
        const originalDrawerOpen = threadDrawerOpen.value;
        const originalMobile = viewportIsMobile.value;
        const originalMobileView = mobileView.value;
        afterEach(() => {
            osReducesMotion.value = originalMotion;
            threadDrawerOpen.value = originalDrawerOpen;
            viewportIsMobile.value = originalMobile;
            mobileView.value = originalMobileView;
            rowIntents.value = new Map();
        });

        beforeEach(() => {
            osReducesMotion.value = true;
            viewportIsMobile.value = false;
            threadDrawerOpen.value = true;
            mobileView.value = 'thread';
            rowIntents.value = new Map();
            const unread = makeThreadState('review-me', { meta: { section: 'inbox', readRequested: true, title: 'Read me', updatedAt: '2026-01-05T00:00:00Z' } });
            threadMap.value = new Map(threadMap.value).set('review-me', unread);
            setSelectedOngoingGroup('review');
        });

        it('keeps the same row with a read label and pin but takes it out of the tile count', () => {
            mount();
            const row = unreadRow();
            expect(count('Review')).toBe('1');
            markSeen();
            expect(unreadRow()).toBe(row);
            expect(row?.classList.contains('thread-row-read')).toBe(true);
            expect(row?.querySelector('.thread-row-meta .label')?.textContent).toBe('READ');
            expect(row?.querySelector('.pin-btn')).not.toBeNull();
            expect(count('Review')).toBe('0');
            expect(tile('Review').querySelectorAll('.ongoing-tile-breakdown-part')).toHaveLength(0);
            expect(emptyState()).toBeUndefined();
        });

        it('also lingers when a personal seen event clears the request for this reader', () => {
            readerDevices.value = { status: 'loaded', data: { devices: ['my-device'] } };
            mount();
            markSeen(true);
            expect(unreadRow()?.classList.contains('thread-row-read')).toBe(true);
            expect(count('Review')).toBe('0');
        });

        it('does not linger when the request clears away from Review', () => {
            setSelectedOngoingGroup('blocked');
            mount();
            markSeen();
            act(() => { tile('Review').click(); });
            expect(unreadRow()).toBeNull();
        });

        it.each(['tile', 'grouping'] as const)('clears lingering rows when leaving Review by %s', (via) => {
            mount();
            markSeen();
            expect(unreadRow()).not.toBeNull();
            act(() => {
                if (via === 'tile') {
                    tile('Blocked').click();
                    tile('Review').click();
                } else {
                    setDrawerGrouping('folders');
                    setDrawerGrouping('ongoing');
                }
            });
            expect(unreadRow()).toBeNull();
        });

        it.each([{ section: 'archived' }, { status: 'running' }] as const)('does not restore a linger after %j', (meta) => {
            mount();
            markSeen();
            expect(unreadRow()).not.toBeNull();
            update(meta);
            expect(unreadRow()).toBeNull();
            update({ section: 'inbox', status: 'idle' });
            expect(unreadRow()).toBeNull();
        });

        it('restores a lingering row if an optimistic archive fails, and drops it once acknowledged', () => {
            readerDevices.value = { status: 'loaded', data: { devices: ['my-device'] } };
            mount();
            markSeen(true);
            expect(unreadRow()?.classList.contains('thread-row-read')).toBe(true);
            act(() => {
                const map = new Map(threadMap.value);
                const thread = map.get('review-me')!;
                holdRowIntent(thread.meta, 'archive', { section: 'archived' });
                threadMap.value = map;
            });
            expect(unreadRow()).toBeNull();
            act(() => {
                const map = new Map(threadMap.value);
                const thread = map.get('review-me')!;
                abandonRowIntent(thread.meta, 'archive');
                threadMap.value = map;
            });
            expect(unreadRow()?.classList.contains('thread-row-read')).toBe(true);
            act(() => {
                const map = new Map(threadMap.value);
                const thread = map.get('review-me')!;
                holdRowIntent(thread.meta, 'archive', { section: 'archived' });
                threadMap.value = map;
            });
            act(() => {
                const map = new Map(threadMap.value);
                const thread = map.get('review-me')!;
                acknowledgeRowIntent(thread.meta, 'archive', 99);
                threadMap.value = map;
            });
            expect(unreadRow()).toBeNull();
        });

        it('does not create a lingering row when Review was never shown before the clear', () => {
            setSelectedOngoingGroup('blocked');
            threadDrawerOpen.value = false;
            setSelectedOngoingGroup('review');
            mount();
            markSeen();
            act(() => { threadDrawerOpen.value = true; });
            expect(unreadRow()).toBeNull();
        });

        it('lingers on mobile only when the unread row was shown on the threads pane first', () => {
            viewportIsMobile.value = true;
            setSelectedOngoingGroup('blocked');
            mobileView.value = 'thread';
            setSelectedOngoingGroup('review');
            mount();
            markSeen();
            act(() => { mobileView.value = 'threads'; });
            expect(unreadRow()).toBeNull();

            update({ readRequested: true, replySeenDevices: [] });
            act(() => { mobileView.value = 'thread'; });
            markSeen();
            act(() => { mobileView.value = 'threads'; });
            expect(unreadRow()?.classList.contains('thread-row-read')).toBe(true);
        });

        it('drops a lingering row when a continuation revives the thread without changing messageCount', () => {
            mount();
            markSeen();
            expect(unreadRow()).not.toBeNull();
            update({ lastRevivedAt: '2026-01-06T00:00:00Z' });
            expect(unreadRow()).toBeNull();
        });
    });

    describe('a press on the selected Review tile', () => {
        beforeEach(() => {
            threadMap.value = new Map([
                ...threadMap.value,
                ['change', makeThreadState('change', { meta: { section: 'inbox', codingAgentChangeState: { kind: 'proposed', requires_restart: false }, title: 'Change', createdAt: '2026-01-07T00:00:00Z' } })],
                ['both', makeThreadState('both', { meta: { section: 'inbox', codingAgentChangeState: { kind: 'proposed', requires_restart: false }, readRequested: true, title: 'Both', createdAt: '2026-01-06T00:00:00Z' } })],
                ['unread', makeThreadState('unread', { meta: { section: 'inbox', readRequested: true, title: 'Unread', createdAt: '2026-01-05T00:00:00Z' } })],
            ]);
        });
        const parts = () => Array.from(tile('Review').querySelectorAll('.ongoing-tile-breakdown-part')).map(p => p.textContent);
        const listed = () => Array.from(tile('Review').querySelectorAll('.ongoing-tile-breakdown-part-listed')).map(p => p.textContent);

        it('names the split in words, a thread with both counted once as a change', () => {
            mount();
            expect(count('Review')).toBe('3');
            expect(parts()).toEqual(['2 changes', '1 unread']);
        });

        it('sets each count apart from its word, so the counts share one column', () => {
            mount();
            const counts = Array.from(tile('Review').querySelectorAll('.ongoing-tile-breakdown-count')).map(c => c.textContent);
            expect(counts).toEqual(['2', '1']);
        });

        it('lists only the changes, then only the unread ones, then all', () => {
            setSelectedOngoingGroup('review');
            mount();
            expect(rowIds().sort()).toEqual(['both', 'change', 'unread']);
            act(() => { tile('Review').click(); });
            expect(rowIds().sort()).toEqual(['both', 'change']);
            expect(listed()).toEqual(['2 changes']);
            expect(tile('Review').getAttribute('aria-label')).toBe('Review, 3, showing changes');
            act(() => { tile('Review').click(); });
            expect(rowIds()).toEqual(['unread']);
            expect(listed()).toEqual(['1 unread']);
            act(() => { tile('Review').click(); });
            expect(rowIds().sort()).toEqual(['both', 'change', 'unread']);
            expect(listed()).toEqual([]);
        });

        it('drops a part with no rows from the tile, and never lists it', () => {
            threadMap.value = new Map([...threadMap.value].filter(([id]) => id === 'unread'));
            setSelectedOngoingGroup('review');
            mount();
            expect(parts()).toEqual(['1 unread']);
            for (let press = 0; press < 3; press++) {
                act(() => { tile('Review').click(); });
                expect(rowIds()).toEqual(['unread']);
                expect(emptyState()).toBeUndefined();
            }
        });

        it('lists the whole group again once the listed part empties', () => {
            setSelectedOngoingGroup('review');
            mount();
            act(() => { tile('Review').click(); });
            expect(rowIds().sort()).toEqual(['both', 'change']);
            const before = threadMap.value;
            act(() => { threadMap.value = new Map([...before].filter(([id]) => id !== 'change' && id !== 'both')); });
            expect(rowIds()).toEqual(['unread']);
            expect(listed()).toEqual([]);
            expect(emptyState()).toBeUndefined();
            Element.prototype.animate = (() => ({ finished: new Promise(() => {}), startTime: null, pause() {}, play() {}, cancel() {} })) as unknown as typeof Element.prototype.animate;
            try {
                act(() => { threadMap.value = before; });
                expect(rowIds().sort()).toEqual(['both', 'change', 'unread']);
            } finally {
                delete (Element.prototype as Partial<Element>).animate;
            }
        });

        it('lists the whole group again once another group is selected', () => {
            setSelectedOngoingGroup('review');
            mount();
            act(() => { tile('Review').click(); tile('Review').click(); });
            expect(rowIds()).toEqual(['unread']);
            act(() => { tile('Blocked').click(); });
            act(() => { tile('Review').click(); });
            expect(rowIds().sort()).toEqual(['both', 'change', 'unread']);
        });
    });

    it('steps no filter on a press on the selected Blocked tile', () => {
        mount();
        act(() => { tile('Blocked').click(); tile('Blocked').click(); });
        expect(rowIds()).toEqual(['q']);
        expect(tile('Blocked').getAttribute('aria-label')).toBe('Blocked, 1');
        expect(tile('Blocked').querySelector('.ongoing-tile-breakdown')).toBeNull();
    });

    it('only selects on a press, leaving the open thread as it was', () => {
        focusedThreadId.value = 'quiet';
        mount();
        act(() => { tile('In flight').click(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(focusedThreadId.value).toBe('quiet');
        act(() => { tile('Blocked').click(); });
        expect(focusedThreadId.value).toBe('quiet');
    });

    it('opens no thread from a group of one, the Kept tile included', () => {
        threadMap.value = new Map([
            ...threadMap.value,
            ['draft', makeThreadState('draft', { meta: { section: 'inbox', state: 'composing', title: 'Draft', createdAt: '2026-01-05T00:00:00Z' } })],
        ]);
        patchDraft('draft', { text: 'half a thought' });
        mount();
        act(() => { tile('Kept').click(); });
        expect(rowIds()).toEqual(['draft']);
        expect(focusedThreadId.value).toBeNull();
    });

    it('opens no thread from a group of one on the phone', () => {
        vi.stubGlobal('innerWidth', 375);
        vi.stubGlobal('innerHeight', 812);
        mount();
        act(() => { tile('In flight').click(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(rowIds()).toEqual(['run']);
        expect(focusedThreadId.value).toBeNull();
    });

    it('only selects an empty group, leaving the open thread as it was', () => {
        focusedThreadId.value = 'quiet';
        mount();
        act(() => { tile('Review').click(); });
        expect(selectedOngoingGroup.value).toBe('review');
        expect(focusedThreadId.value).toBe('quiet');
    });

    it('keeps an empty group selected and says it is empty', () => {
        setSelectedOngoingGroup('review');
        mount();
        expect(selectedLabels()).toEqual(['Review']);
        expect(rowIds()).toEqual([]);
        expect(emptyState()).toBe('Nothing to review');
    });

    it('claims nothing before the threads load', () => {
        threadsLoaded.value = false;
        mount();
        expect(labels()).toEqual(ALL);
        expect(ALL.map(count)).toEqual(['', '', '', '']);
        expect(emptyState()).toBeUndefined();
    });

    it('gives empty groups distinct transition rows when switching tiles', () => {
        mount();
        act(() => { tile('Review').click(); });
        const review = host.querySelector<HTMLElement>('.ongoing-grouping .empty-state')!;
        const reviewId = review.dataset.flipId;
        expect(reviewId).toBeTruthy();
        expect(reviewId).not.toMatch(/^__section_/);
        act(() => { tile('Kept').click(); });
        const kept = host.querySelector<HTMLElement>('.ongoing-grouping .empty-state')!;
        expect(kept.dataset.flipId).toBeTruthy();
        expect(kept.dataset.flipId).not.toBe(reviewId);
        expect(emptyState()).toBe('Pin a thread to keep it here');
        act(() => { tile('Blocked').click(); });
        expect(emptyState()).toBeUndefined();
    });

    it('has no Idle group, and a thread matching no status shows in none', () => {
        setSelectedOngoingGroup('in-flight');
        mount();
        expect(labels()).not.toContain('Idle');
        expect(host.querySelector('.ongoing-grouping .drawer-archive-all')).toBeNull();
        expect(rowIds()).not.toContain('quiet');
    });

    it('walks the threads and 2x2 tiles with the keyboard, and clears the focus ring on selection', () => {
        focusedPane.value = 'drawer';
        mount();
        const highlightedTile = () => host.querySelector('.ongoing-tile-highlighted .ongoing-tile-label')?.textContent;
        const highlightedThread = () => host.querySelector('.thread-row-highlighted')?.getAttribute('data-thread-nav');
        act(() => { moveHighlight(1); });
        expect(highlightedThread()).toBe('q');
        act(() => { moveHighlight(-1); });
        expect(highlightedTile()).toBe('Blocked');
        act(() => { expandHighlighted(); });
        expect(highlightedTile()).toBe('Review');
        act(() => { moveHighlight(1); });
        expect(highlightedTile()).toBe('In flight');
        act(() => { selectHighlighted(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(focusedThreadId.value).toBeNull();
        expect(highlightedTile()).toBe('In flight');
        act(() => { moveHighlight(1); });
        expect(highlightedThread()).toBe('run');
        act(() => { selectHighlighted(); });
        expect(focusedThreadId.value).toBe('run');
        expect(highlightedThread()).toBeUndefined();
        act(() => { moveHighlight(1); });
        expect(highlightedThread()).toBe('run');
        act(() => { collapseHighlighted(); });
        expect(highlightedTile()).toBe('In flight');
    });

    it('cycles a split tile filter on repeated Enter without losing keyboard highlight', () => {
        const waiting = makeThreadState('wait', { meta: { section: 'inbox', liveEventWaitCount: 1, title: 'Waiting', createdAt: '2026-01-05T00:00:00Z' } });
        threadMap.value = new Map([...threadMap.value, ['wait', waiting]]);
        setOngoingFilterChoice('all');
        focusedPane.value = 'drawer';
        mount();
        const highlightedTile = () => host.querySelector('.ongoing-tile-highlighted .ongoing-tile-label')?.textContent;
        act(() => { moveHighlight(1); moveHighlight(-1); expandHighlighted(); moveHighlight(1); });
        expect(highlightedTile()).toBe('In flight');
        act(() => { selectHighlighted(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(ongoingFilterChoice.value).toBe('all');
        expect(highlightedTile()).toBe('In flight');
        act(() => { selectHighlighted(); });
        expect(ongoingFilterChoice.value).toBe('running');
        expect(highlightedTile()).toBe('In flight');
        act(() => { selectHighlighted(); });
        expect(ongoingFilterChoice.value).toBe('waiting');
        expect(highlightedTile()).toBe('In flight');
    });

    it('clears the tile focus ring when clicking the tile itself, another tile, a thread, or leaving the drawer', () => {
        focusedPane.value = 'drawer';
        mount();
        const highlightedTile = () => host.querySelector('.ongoing-tile-highlighted .ongoing-tile-label')?.textContent;
        const highlightBlocked = () => {
            act(() => { moveHighlight(1); moveHighlight(-1); });
            expect(highlightedTile()).toBe('Blocked');
        };

        highlightBlocked();
        act(() => { tile('Blocked').click(); });
        expect(highlightedTile()).toBeUndefined();

        highlightBlocked();
        act(() => { tile('In flight').click(); });
        expect(selectedOngoingGroup.value).toBe('in-flight');
        expect(highlightedTile()).toBeUndefined();

        act(() => { setSelectedOngoingGroup('blocked'); });
        highlightBlocked();
        act(() => { host.querySelector<HTMLElement>('[data-thread-nav="q"]')!.click(); });
        expect(highlightedTile()).toBeUndefined();

        highlightBlocked();
        act(() => { focusedPane.value = 'thread'; });
        expect(highlightedTile()).toBeUndefined();

        act(() => { focusedPane.value = 'drawer'; });
        highlightBlocked();
        const tree = host.querySelector<HTMLElement>('.thread-drawer-tree')!;
        const menu = document.createElement('div');
        menu.className = 'thread-overflow-menu';
        const menuItem = document.createElement('button');
        menu.appendChild(menuItem);
        document.body.appendChild(menu);
        try {
            act(() => { tree.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: menuItem })); });
            expect(highlightedTile()).toBe('Blocked');
        } finally {
            menu.remove();
        }

        const hasFocusSpy = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
        try {
            act(() => { tree.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: null })); });
            expect(highlightedTile()).toBe('Blocked');
            hasFocusSpy.mockReturnValue(true);
            act(() => { tree.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: null })); });
            expect(highlightedTile()).toBeUndefined();
        } finally {
            hasFocusSpy.mockRestore();
        }
    });

    it('clears highlight when mobileView leaves threads and guards deferred seedDrawerHighlight', () => {
        const originalMobile = viewportIsMobile.value;
        const originalReduced = osReducesMotion.value;
        const originalRaf = globalThis.requestAnimationFrame;
        const rafQueue: FrameRequestCallback[] = [];
        globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
            rafQueue.push(cb);
            return rafQueue.length;
        }) as typeof requestAnimationFrame;
        osReducesMotion.value = true;
        try {
            viewportIsMobile.value = true;
            mobileView.value = 'threads';
            mount();
            const highlightedThread = () => host.querySelector('.thread-row-highlighted')?.getAttribute('data-thread-nav');
            act(() => { moveHighlight(1); });
            expect(highlightedThread()).toBe('q');
            act(() => { mobileView.value = 'thread'; });
            expect(highlightedThread()).toBeUndefined();

            viewportIsMobile.value = false;
            focusedPane.value = 'drawer';
            act(() => { drawerHighlightNonce.value += 1; });
            act(() => { focusedPane.value = 'thread'; });
            act(() => { while (rafQueue.length > 0) rafQueue.shift()!(0); });
            expect(highlightedThread()).toBeUndefined();

            const row = host.querySelector<HTMLElement>('[data-thread-nav="q"]')!;
            const scrollSpy = vi.fn();
            row.scrollIntoView = scrollSpy;
            act(() => { focusedPane.value = 'drawer'; });
            act(() => { drawerHighlightNonce.value += 1; });
            act(() => { while (rafQueue.length > 0) rafQueue.shift()!(0); });
            expect(highlightedThread()).toBe('q');
            expect(scrollSpy).toHaveBeenCalledWith({ block: 'nearest' });

            const tree = host.querySelector<HTMLElement>('.thread-drawer-tree')!;
            expect(tree.getAttribute('aria-activedescendant')).toBeTruthy();
            act(() => {
                const next = new Map(threadMap.value);
                next.delete('q');
                threadMap.value = next;
            });
            expect(highlightedThread()).toBeUndefined();
            expect(tree.getAttribute('aria-activedescendant')).toBeNull();
            act(() => { selectHighlighted(); });
            expect(focusedThreadId.value).toBeNull();
        } finally {
            osReducesMotion.value = originalReduced;
            globalThis.requestAnimationFrame = originalRaf;
            viewportIsMobile.value = originalMobile;
        }
    });

    it('lists and can hand off focus to a thread the thread-type filter hides under Folders', () => {
        setThreadChannelFilter(new Set(['chat']));
        setSelectedOngoingGroup('in-flight');
        mount();
        expect(rowIds()).toEqual(['run']);
        expect(orderedVisibleThreadIds()).toEqual(rowIds());
    });

    it('names the In flight split in words on its tile, and sweeps only while a row runs', () => {
        mount();
        const inFlight = tile('In flight');
        expect(inFlight.querySelector('.ongoing-tile-breakdown')?.textContent).toBe('1 running');
        const inFlightLabel = inFlight.querySelector('.ongoing-tile-label')!;
        expect(inFlightLabel.classList.contains('ongoing-tile-label-running')).toBe(true);
        expect(inFlightLabel.classList.contains('running-shimmer')).toBe(false);
        const glint = inFlightLabel.querySelector('.ongoing-tile-glint');
        expect(glint?.getAttribute('data-label')).toBe(inFlightLabel.textContent);
        expect(glint?.getAttribute('aria-hidden')).toBe('true');
        expect(host.querySelectorAll('.ongoing-tile-glint')).toHaveLength(1);
        act(() => { inFlight.click(); });
        expect(tile('In flight').querySelector('.ongoing-tile-glint')).toBe(glint);
    });

    it('labels each tile with its name and count for assistive tech', () => {
        mount();
        expect(tile('Blocked').getAttribute('role')).toBe('treeitem');
        expect(tile('Blocked').getAttribute('aria-label')).toBe('Blocked, 1');
        expect(tile('Kept').getAttribute('aria-current')).toBeNull();
    });

    it('keeps Archive all on the Current header under Folders', () => {
        setDrawerGrouping('folders');
        mount();
        const current = Array.from(host.querySelectorAll<HTMLElement>('.list-section-title-collapsible'))
            .find(h => h.querySelector('.section-label')?.textContent === 'Current')!;
        act(() => { current.querySelector<HTMLButtonElement>('.drawer-archive-all')!.click(); });
        expect(handleArchiveAll).toHaveBeenCalledTimes(1);
        expect(current.getAttribute('aria-expanded')).toBe('true');
    });

    it('keeps archive progress visible across drawer remounts and prevents repeat clicks', () => {
        setDrawerGrouping('folders');
        act(() => { archiveAllPhase.value = 'checking'; });
        mount();
        const button = host.querySelector<HTMLButtonElement>('.drawer-archive-all')!;
        expect(button.disabled).toBe(true);
        expect(button.textContent).toContain('Checking…');
        expect(button.getAttribute('aria-busy')).toBe('true');
        act(() => { button.click(); });
        expect(handleArchiveAll).not.toHaveBeenCalled();
        act(() => { archiveAllPhase.value = 'confirming'; });
        expect(button.textContent).toContain('Awaiting confirmation…');
        expect(button.getAttribute('aria-busy')).toBe('false');
        act(() => { archiveAllPhase.value = 'archiving'; });
        expect(button.textContent).toContain('Archiving…');
        expect(button.getAttribute('aria-busy')).toBe('true');
        act(() => { archiveAllPhase.value = 'idle'; });
        expect(button.disabled).toBe(false);
        expect(button.textContent).toContain('Archive all');
    });

    it('gives way to search, which shows its own results', () => {
        threadSearchQuery.value = 'question';
        threadSearchResults.value = { status: 'loaded', data: [] };
        mount();
        expect(host.querySelector('.ongoing-grouping')).toBeNull();
        expect(host.querySelector('.thread-drawer-list')!.textContent).toContain('No threads found');
    });
});

describe("the grouping button's Blocked count", () => {
    const badge = () => host.querySelector('.grouping-btn .badge');

    it('rides the button under Folders, where it offers Ongoing', () => {
        setDrawerGrouping('folders');
        act(() => { render(<ThreadGroupingButton />, host); });
        expect(badge()?.textContent).toBe('1');
        expect(host.querySelector('.grouping-btn')!.getAttribute('aria-label')).toBe('Show Ongoing (1 blocked)');
        act(() => { setDrawerGrouping('ongoing'); });
        expect(badge()).toBeNull();
    });

    it('is absent at 0', () => {
        setDrawerGrouping('folders');
        threadMap.value = new Map([['quiet', makeThreadState('quiet', { meta: { section: 'inbox' } })]]);
        act(() => { render(<ThreadGroupingButton />, host); });
        expect(badge()).toBeNull();
    });
});
