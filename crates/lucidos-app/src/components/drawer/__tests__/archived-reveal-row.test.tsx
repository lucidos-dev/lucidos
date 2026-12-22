// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { ThreadRow, setArchivedRevealed } from '../ThreadDrawer';
import { focusThread } from '../../../store/actions/threads';
import { threadMap } from '../../../store/store';
import type { ThreadState, ThreadMeta } from '../../../store/thread-events';

vi.mock('../../../store/actions/threads', () => ({
  focusThread: vi.fn(),
  handleSaveThread: vi.fn(),
  handleUnsaveThread: vi.fn(),
}));
vi.mock('../../../store/actions/thread-loading', () => ({
  loadThreadEvents: vi.fn(),
  ensureThreadInMap: vi.fn(),
}));
vi.mock('../../../store/archivePaging', async (original) => ({
  ...await original<typeof import('../../../store/archivePaging')>(),
  loadOlderThreads: vi.fn(),
  filterChangedSinceLoad: () => false,
}));

const THREAD_ID = 'row-1';

function makeThread(totalChildrenCount: number): ThreadState {
  const meta: ThreadMeta = {
    id: THREAD_ID,
    title: 'A thread',
    channel: 'chat',
    initiator: 'user',
    saved: false,
    createdAt: '2026-05-01T00:00:00Z',
    updatedAt: '2026-05-01T00:00:00Z',
    status: 'idle',
    summaryVersion: 0,
    messageCount: 1,
    section: 'inbox',
    activeChildrenCount: 0,
    totalChildrenCount,
    blockingDescendantCount: 0,
    attentionDescendantCount: 0,
    archivableSubThreadCount: 0,
    codingAgentChangeState: { kind: 'none' },
    codingAgentIsExternalRepo: false,
    lastRevivedAt: '',
    state: 'active',
    latestTodoList: null,
    liveEventWaitCount: 0,
    liveEventWaits: [],
  };
  return {
    meta,
    events: new Map(),
    streamingBuffer: '',
    eventsLoaded: false,
    eventsLoadFailed: false,
    lastDbSeq: 0,
    pendingUserMessages: [],
  };
}

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
});

describe('the archived-reveal toggle', () => {
  it('renders nothing when there are no hidden archived children', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(2)]]);
    render(<ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={0} />, host);

    expect(host.querySelector('.archived-reveal-toggle')).toBeNull();
  });

  it('shows the toggle, unchecked, labelled with the count, when hidden archived children exist', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(3)]]);
    render(
      <ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={2} isArchivedRevealed={false} />,
      host,
    );

    const toggle = host.querySelector('.archived-reveal-toggle input') as HTMLInputElement | null;
    expect(toggle).not.toBeNull();
    expect(toggle!.checked).toBe(false);
    expect(toggle!.getAttribute('aria-label')).toBe('Show 2 archived sub-threads');
    expect(host.querySelector('.archived-reveal-label')?.textContent).toBe('2 archived');
  });

  it('shows the toggle as checked and relabels it when revealed', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(1)]]);
    render(
      <ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={1} isArchivedRevealed={true} />,
      host,
    );

    const toggle = host.querySelector('.archived-reveal-toggle input') as HTMLInputElement | null;
    expect(toggle!.checked).toBe(true);
    expect(toggle!.getAttribute('aria-label')).toBe('Hide 1 archived sub-thread');
  });

  it('flips once, and opens no thread, on a click on its "N archived" text', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(3)]]);
    render(
      <ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={2} isArchivedRevealed={false} />,
      host,
    );
    const input = host.querySelector('.archived-reveal-toggle input') as HTMLInputElement;
    let changes = 0;
    input.addEventListener('change', () => { changes += 1; });

    (host.querySelector('.archived-reveal-label') as HTMLElement).click();

    expect(changes).toBe(1);
    expect(focusThread).not.toHaveBeenCalled();
    setArchivedRevealed(THREAD_ID, false);
  });

  it('renders both controls on one line, with no separator, when live and archived children coexist', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(3)]]);
    render(
      <ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={1} isArchivedRevealed={false} />,
      host,
    );

    const controls = host.querySelector('.thread-row-family-line');
    expect(controls?.querySelector('.family-disclosure')?.textContent).toContain('2 sub-threads');
    expect(controls?.textContent).not.toContain('·');
    expect(controls?.querySelector('.archived-reveal > .archived-reveal-toggle + .archived-reveal-label')).not.toBeNull();
  });

  it('shows only the toggle, with no sub-thread chevron, when every child is hidden archived', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(2)]]);
    render(
      <ThreadRow threadId={THREAD_ID} status="idle" enableFamilyToggle hiddenArchivedCount={2} isArchivedRevealed={false} />,
      host,
    );

    const controls = host.querySelector('.thread-row-family-line');
    expect(controls?.querySelector('.family-disclosure')).toBeNull();
    expect(controls?.querySelector('.archived-reveal-toggle')).not.toBeNull();
  });

  it('uses visibleChildrenCount over totalChildrenCount minus hiddenArchivedCount when provided', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(11)]]);
    render(
      <ThreadRow
        threadId={THREAD_ID}
        status="running"
        enableFamilyToggle
        visibleChildrenCount={1}
        hiddenArchivedCount={9}
        isArchivedRevealed={false}
      />,
      host,
    );

    const controls = host.querySelector('.thread-row-family-line');
    expect(controls?.querySelector('.family-disclosure')?.textContent).toContain('Hide 1 sub-thread');
    expect(controls?.querySelector('.archived-reveal-label')?.textContent).toBe('9 archived');
  });

  it('is absent from a non-collapsible context even with hidden archived children', () => {
    threadMap.value = new Map([[THREAD_ID, makeThread(2)]]);
    render(<ThreadRow threadId={THREAD_ID} status="idle" hiddenArchivedCount={2} isArchivedRevealed={false} />, host);

    expect(host.querySelector('.archived-reveal-toggle')).toBeNull();
  });
});
