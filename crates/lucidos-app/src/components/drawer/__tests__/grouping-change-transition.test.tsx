// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ThreadDrawer } from '../ThreadDrawer';
import { drawerSwapKey } from '../ThreadFilterCover';
import { drawLeavingList } from '../LeavingViewDrawing';
import { ThreadFilterButton, ThreadGroupingButton } from '../../layout/ThreadsHeaderControls';
import { drawerGrouping, setDrawerGrouping, threadsLoaded } from '../../../store/store';
import { openThreadFilterPanel, closeThreadFilterPanel, threadFilterPanelOpen } from '../../../store/threadFilterPanel';
import '../../../store/effects';

vi.mock('../../../store/actions/thread-loading', () => ({
  loadThreadEvents: vi.fn(),
  ensureThreadInMap: vi.fn(),
}));
vi.mock('../../../store/archivePaging', async (original) => ({
  ...await original<typeof import('../../../store/archivePaging')>(),
  loadOlderThreads: vi.fn(),
  filterChangedSinceLoad: () => false,
}));

describe('drawerSwapKey', () => {
  it('names the panel while it is open, whatever the grouping', () => {
    expect(drawerSwapKey(true, 'folders')).toBe('filters');
    expect(drawerSwapKey(true, 'ongoing')).toBe('filters');
  });

  it('names the grouping while the panel is shut, so each change is a new key', () => {
    expect(drawerSwapKey(false, 'folders')).toBe('threads:folders');
    expect(drawerSwapKey(false, 'ongoing')).not.toBe(drawerSwapKey(false, 'folders'));
  });
});

describe('a grouping change', () => {
  let host: HTMLElement;
  const q = (s: string) => host.querySelector<HTMLElement>(s);
  const navCovers = () => host.querySelectorAll('.thread-drawer-body > .nav-cover');
  const groupingButton = () => q('.grouping-btn') as HTMLButtonElement;
  const shownGlyph = () => groupingButton().querySelector<HTMLElement>('.crossfade-layer[data-current]')!.dataset.layer;
  const settle = () => act(() => { vi.advanceTimersByTime(5_000); });

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} });
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    closeThreadFilterPanel();
    setDrawerGrouping('folders');
    threadsLoaded.value = true;
    host = document.createElement('div');
    document.body.appendChild(host);
    act(() => {
      render(<><ThreadFilterButton /><ThreadGroupingButton /><ThreadDrawer forceVisible /></>, host);
    });
  });

  afterEach(() => {
    act(() => { render(null, host); });
    host.remove();
    closeThreadFilterPanel();
    setDrawerGrouping('folders');
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('starts on Folders, with the button offering Ongoing and no cover', () => {
    expect(groupingButton().getAttribute('aria-label')).toBe('Show Ongoing');
    expect(shownGlyph()).toBe('ongoing');
    expect(navCovers()).toHaveLength(0);
  });

  it('swaps the grouping on each press, and the glyph shows where the next goes', () => {
    act(() => { groupingButton().click(); });
    expect(drawerGrouping.value).toBe('ongoing');
    expect(groupingButton().getAttribute('aria-label')).toBe('Show Folders');
    expect(shownGlyph()).toBe('folders');
    settle();
    act(() => { groupingButton().click(); });
    expect(drawerGrouping.value).toBe('folders');
    expect(shownGlyph()).toBe('ongoing');
  });

  it('plays one fresh dip from the button and from the store alike', () => {
    act(() => { groupingButton().click(); });
    const byButton = { grouping: drawerGrouping.value, dips: navCovers().length === 1 };
    settle();
    act(() => { setDrawerGrouping('folders'); });
    settle();
    act(() => { setDrawerGrouping('ongoing'); });
    const byStore = { grouping: drawerGrouping.value, dips: navCovers().length === 1 };
    expect(byButton).toEqual({ grouping: 'ongoing', dips: true });
    expect(byStore).toEqual(byButton);
  });

  it('holds a drawing of the leaving list over the list, inert and with no identity', () => {
    act(() => { groupingButton().click(); });
    const drawing = q('.thread-drawer-body > .thread-view-drawing');
    expect(drawing).not.toBeNull();
    expect(drawing!.getAttribute('aria-hidden')).toBe('true');
    const drawn = drawing!.firstElementChild as HTMLElement;
    expect(drawn.className).toBe('thread-view-drawing-list');
    expect(drawn.inert).toBe(true);
    expect(drawn.querySelector('.ongoing-grouping')).toBeNull();
    expect(q('.thread-drawer-body > .thread-drawer-list .ongoing-grouping')).not.toBeNull();
    expect(drawing!.nextElementSibling!.classList.contains('thread-filter-cover')).toBe(true);
  });

  it('starts a new cover on reversal while carrying the drawing already on screen', () => {
    act(() => { groupingButton().click(); });
    const first = q('.thread-view-drawing')!;
    const content = first.firstElementChild!;
    expect(host.querySelector('.thread-drawer-list .ongoing-grouping')).not.toBeNull();
    act(() => { groupingButton().click(); });
    const next = q('.thread-view-drawing')!;
    expect(next).not.toBe(first);
    expect(next.firstElementChild).toBe(content);
    expect(next.querySelector('.ongoing-grouping')).toBeNull();
  });

  it('drops the drawing on the cover fuse', () => {
    act(() => { groupingButton().click(); });
    expect(q('.thread-view-drawing')).not.toBeNull();
    settle();
    expect(q('.thread-view-drawing')).toBeNull();
    expect(navCovers()).toHaveLength(0);
  });

  it('closes the filter panel and hides the Filter button under Ongoing', () => {
    act(() => { openThreadFilterPanel(); });
    expect(threadFilterPanelOpen.value).toBe(true);
    act(() => { setDrawerGrouping('ongoing'); });
    expect(threadFilterPanelOpen.value).toBe(false);
    const slot = q('.filter-slot')!;
    expect(slot.hasAttribute('data-shown')).toBe(false);
    expect(slot.hasAttribute('inert')).toBe(true);
    act(() => { openThreadFilterPanel(); });
    expect(threadFilterPanelOpen.value).toBe(false);
    act(() => { setDrawerGrouping('folders'); });
    expect(q('.filter-slot')!.hasAttribute('data-shown')).toBe(true);
  });

  it('draws no grouping band in the drawer: the header owns the pick', () => {
    expect(q('.thread-drawer [role="radiogroup"]')).toBeNull();
    expect(q('.thread-drawer > :not(.thread-drawer-body)')).toBeNull();
  });
});

describe('drawLeavingList', () => {
  it('draws nothing when the list is not on screen, as under the open panel', () => {
    const pane = document.createElement('div');
    const list = document.createElement('div');
    list.style.visibility = 'hidden';
    list.appendChild(document.createElement('div'));
    pane.appendChild(list);
    document.body.appendChild(pane);
    expect(drawLeavingList(list)).toBeNull();
    pane.remove();
  });

  it('copies visible rows but not a departure layer whose animation cannot be cloned', () => {
    const list = document.createElement('div');
    list.style.visibility = 'visible';
    list.innerHTML = '<div>Visible row</div><div class="flip-departure-layer">Leaving row</div>';
    const drawing = drawLeavingList(list);
    expect(drawing?.node.textContent).toBe('Visible row');
    expect(list.querySelector('.flip-departure-layer')).not.toBeNull();
  });

  it('strips lookup identities from the drawing without changing the live list', () => {
    const list = document.createElement('div');
    list.style.visibility = 'visible';
    list.id = 'live-list';
    list.innerHTML = '<div id="live-row" data-thread-nav="thread" data-flip-id="row">Row</div>';
    const drawing = drawLeavingList(list);
    expect(drawing?.node.hasAttribute('id')).toBe(false);
    expect(drawing?.node.querySelector('[id], [data-thread-nav], [data-flip-id]')).toBeNull();
    expect(list.querySelector('#live-row[data-thread-nav][data-flip-id]')).not.toBeNull();
  });

  it('draws nothing for an empty list, as on a collapsed drawer', () => {
    expect(drawLeavingList(document.createElement('div'))).toBeNull();
  });
});
