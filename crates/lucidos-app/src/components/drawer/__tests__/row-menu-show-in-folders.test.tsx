// @vitest-environment jsdom
import { beforeAll, describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ThreadDrawer } from '../ThreadDrawer';
import {
    drawerGrouping, setDrawerGrouping, setSelectedOngoingGroup, threadMap, threadsLoaded, focusedThreadId,
    threadSearchQuery, threadSearchResults, setThreadChannelFilter, ALL_CHANNELS,
} from '../../../store/store';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import { _resetComposeDraftsForTesting } from '../../../store/composeDrafts';
import type { ThreadSearchResult } from '../../../api/threads';
import { ThreadOverflowItemsChunk } from '../../shared/ThreadOverflowMenu';
import { clearNavFocus } from '../../shared/focusMarker';

beforeAll(() => ThreadOverflowItemsChunk.preload());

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

let host: HTMLDivElement;

function mount(): void {
    act(() => { render(<ThreadDrawer forceVisible />, host); });
}

function openRowMenu(id: string): HTMLElement[] {
    const row = host.querySelector<HTMLElement>(`[data-thread-nav="${id}"]`);
    const trigger = row?.querySelector<HTMLElement>('button[aria-haspopup="menu"]');
    expect(trigger).toBeTruthy();
    act(() => { trigger!.click(); });
    return [...document.querySelectorAll<HTMLElement>('.thread-overflow-menu [role="menuitem"]')];
}

const labels = (items: HTMLElement[]) => items.map(el => el.textContent);

function searchHit(id: string): ThreadSearchResult {
    return {
        thread_id: id, title: 'Question', channel: 'chat', status: 'idle', section: 'inbox',
        created_at: '2026-01-01T00:00:00Z', score: 1,
    } as ThreadSearchResult;
}

beforeEach(() => {
    vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} });
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    localStorage.clear();
    _resetComposeDraftsForTesting();
    setThreadChannelFilter(new Set(ALL_CHANNELS));
    threadSearchQuery.value = '';
    threadSearchResults.value = { status: 'not-loaded' };
    setSelectedOngoingGroup('blocked');
    focusedThreadId.value = null;
    threadMap.value = new Map([
        ['q', makeThreadState('q', { meta: { section: 'inbox', status: 'waiting_for_user_answer', title: 'Question' } })],
    ]);
    threadsLoaded.value = true;
    host = document.createElement('div');
    document.body.appendChild(host);
});

afterEach(() => {
    act(() => { render(null, host); });
    host.remove();
    document.querySelectorAll('.thread-overflow-menu').forEach(el => el.remove());
    setDrawerGrouping('folders');
    clearNavFocus();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    delete (HTMLElement.prototype as Partial<HTMLElement>).scrollTo;
});

describe('Show in Folders on a drawer row', () => {
    it('leads the menu under Ongoing and lands the thread in Folders', () => {
        setDrawerGrouping('ongoing');
        mount();
        const items = openRowMenu('q');
        expect(items[0]?.textContent).toBe('Show in Folders');

        act(() => { items[0].click(); });

        expect(drawerGrouping.value).toBe('folders');
    });

    it('marks the row it lands on with the navigation focus marker', () => {
        vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(800);
        HTMLElement.prototype.scrollTo = () => {};
        setDrawerGrouping('ongoing');
        mount();
        const items = openRowMenu('q');

        act(() => { items[0].click(); });

        const row = host.querySelector('.thread-drawer-tree [data-thread-nav="q"]');
        expect(row?.classList.contains('nav-focus-stuck')).toBe(true);
    });

    it('leads the menu on a search hit under Folders and lands the thread in Folders', () => {
        vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(800);
        HTMLElement.prototype.scrollTo = () => {};
        setDrawerGrouping('folders');
        threadSearchQuery.value = 'Question';
        threadSearchResults.value = { status: 'loaded', data: [searchHit('q')] };
        mount();
        const items = openRowMenu('q');
        expect(items[0]?.textContent).toBe('Show in Folders');

        act(() => { items[0].click(); });

        expect(threadSearchQuery.value).toBe('');
        expect(drawerGrouping.value).toBe('folders');
        const row = host.querySelector('.thread-drawer-tree [data-thread-nav="q"]');
        expect(row?.classList.contains('nav-focus-stuck')).toBe(true);
    });

    it('leads the menu on a search hit under Ongoing and switches to Folders', () => {
        setDrawerGrouping('ongoing');
        threadSearchQuery.value = 'Question';
        threadSearchResults.value = { status: 'loaded', data: [searchHit('q')] };
        mount();
        const items = openRowMenu('q');
        expect(items[0]?.textContent).toBe('Show in Folders');

        act(() => { items[0].click(); });

        expect(threadSearchQuery.value).toBe('');
        expect(drawerGrouping.value).toBe('folders');
    });

    it('ensures an unloaded search hit is in threadMap before revealing it in Folders', async () => {
        const { ensureThreadInMap } = await import('../../../store/actions/thread-loading');
        const hit = searchHit('older');
        vi.mocked(ensureThreadInMap).mockImplementationOnce(async (info) => {
            const next = new Map(threadMap.value);
            next.set(info.thread_id, makeThreadState(info.thread_id, { meta: { section: 'archived', title: info.title } }));
            threadMap.value = next;
        });
        setDrawerGrouping('folders');
        threadSearchQuery.value = 'Question';
        threadSearchResults.value = { status: 'loaded', data: [hit] };
        mount();
        const items = openRowMenu('older');
        expect(items[0]?.textContent).toBe('Show in Folders');

        act(() => { items[0].click(); });

        expect(ensureThreadInMap).toHaveBeenCalledWith(hit);
        expect(threadSearchQuery.value).toBe('');
        expect(drawerGrouping.value).toBe('folders');
    });

    it('is absent on a Home search hit', () => {
        threadSearchQuery.value = 'Home';
        threadSearchResults.value = { status: 'loaded', data: [{ ...searchHit('home-1'), home: true }] };
        mount();
        expect(labels(openRowMenu('home-1'))).not.toContain('Show in Folders');
    });

    it('is absent on an unloaded composing-draft search hit', () => {
        threadSearchQuery.value = 'Draft';
        threadSearchResults.value = { status: 'loaded', data: [{ ...searchHit('draft-1'), state: 'composing' }] };
        mount();
        expect(labels(openRowMenu('draft-1'))).not.toContain('Show in Folders');
    });

    it('waits for missing ancestors before revealing an unloaded sub-thread search hit', async () => {
        const { ensureThreadInMap } = await import('../../../store/actions/thread-loading');
        const hit = { ...searchHit('child-1'), section: 'archived' as const, parent_thread_id: 'parent-1' };
        let resolveLoad!: () => void;
        vi.mocked(ensureThreadInMap).mockImplementationOnce(() => new Promise<void>((resolve) => {
            resolveLoad = () => {
                const next = new Map(threadMap.value);
                next.set('parent-1', makeThreadState('parent-1', { meta: { section: 'inbox', title: 'Parent' } }));
                next.set('child-1', makeThreadState('child-1', { meta: { section: 'archived', title: 'Child', parentThreadId: 'parent-1' } }));
                threadMap.value = next;
                resolve();
            };
        }));
        setDrawerGrouping('ongoing');
        threadSearchQuery.value = 'Child';
        threadSearchResults.value = { status: 'loaded', data: [hit] };
        mount();
        const items = openRowMenu('child-1');
        expect(items[0]?.textContent).toBe('Show in Folders');

        act(() => { items[0].click(); });
        expect(drawerGrouping.value).toBe('ongoing');

        await act(async () => {
            resolveLoad();
            await Promise.resolve();
        });

        expect(threadSearchQuery.value).toBe('');
        expect(drawerGrouping.value).toBe('folders');
        expect(host.querySelector('.thread-drawer-tree [data-thread-nav="parent-1"]')).toBeTruthy();
        expect(host.querySelector('.thread-drawer-tree [data-thread-nav="child-1"]')).toBeTruthy();
    });

    it('is absent under Folders, where the row is the thread place', () => {
        setDrawerGrouping('folders');
        mount();
        const items = openRowMenu('q');
        expect(labels(items)).not.toContain('Show in Folders');
        expect(items.length).toBeGreaterThan(0);
    });
});
