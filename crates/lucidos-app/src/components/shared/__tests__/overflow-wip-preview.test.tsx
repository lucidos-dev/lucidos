// @vitest-environment jsdom
import { beforeAll, describe, it, expect, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { ThreadState } from '../../../store/thread-events';

const openAppByIdMock = vi.fn();
const pushNavStateMock = vi.fn();

vi.mock('../../../store/actions/apps', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../store/actions/apps')>();
  return {
    ...actual,
    openAppById: (...args: unknown[]) => openAppByIdMock(...args),
  };
});

vi.mock('../../../store/actions/navigation', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../store/actions/navigation')>();
  return {
    ...actual,
    pushNavState: (...args: unknown[]) => pushNavStateMock(...args),
  };
});

import { ThreadOverflowItemsChunk, ThreadOverflowMenu } from '../ThreadOverflowMenu';
import { focusedThreadId, panelOverlay, threadMap, wipPreviewThreadId } from '../../../store/store';

beforeAll(() => ThreadOverflowItemsChunk.preload());

const THREAD = 't-app';
let host: HTMLElement | null = null;

function makeThread(overrides: Partial<ThreadState['meta']> = {}): ThreadState {
  return {
    meta: {
      id: THREAD,
      title: 'App tweak',
      status: 'idle',
      codingAgentKind: 'app',
      codingAgentFolder: 'apps/weather',
      codingAgentChangeState: { kind: 'pending', count: 1 },
      ...overrides,
    },
    pendingUserMessages: [],
  } as unknown as ThreadState;
}

function openMenu(thread: ThreadState, wipOn = false): HTMLElement | null {
  threadMap.value = new Map([[THREAD, thread]]);
  focusedThreadId.value = THREAD;
  if (wipOn) wipPreviewThreadId.value = THREAD;
  host = document.createElement('div');
  document.body.appendChild(host);
  act(() => { render(<ThreadOverflowMenu threadId={THREAD} title="App tweak" />, host!); });
  act(() => { host!.querySelector<HTMLElement>('button[aria-haspopup="menu"]')?.click(); });
  return document.querySelector<HTMLElement>('.thread-overflow-menu [data-role="wip-preview-toggle"]');
}

afterEach(() => {
  if (host) { render(null, host); host.remove(); host = null; }
  document.querySelectorAll('.thread-overflow-menu').forEach((el) => el.remove());
  threadMap.value = new Map();
  focusedThreadId.value = null;
  panelOverlay.value = null;
  wipPreviewThreadId.value = null;
  openAppByIdMock.mockReset();
  pushNavStateMock.mockReset();
});

describe('WIP app preview in the thread overflow menu', () => {
  it('shows the toggle for an app coding-agent thread with changes', () => {
    const row = openMenu(makeThread());
    expect(row).not.toBeNull();
    expect(row!.getAttribute('role')).toBe('menuitemcheckbox');
    expect(row!.getAttribute('aria-checked')).toBe('false');
    expect(row!.textContent).toBe('Show WIP app preview');
  });

  it('hides the toggle when there are no changes or the thread is not an app thread', () => {
    expect(openMenu(makeThread({ codingAgentChangeState: { kind: 'none' } }))).toBeNull();
    if (host) { render(null, host); host.remove(); host = null; }
    document.querySelectorAll('.thread-overflow-menu').forEach((el) => el.remove());
    expect(openMenu(makeThread({ codingAgentKind: 'lucidos' }))).toBeNull();
  });

  it('draws the active check while WIP preview is on and turns it off on click', () => {
    const row = openMenu(makeThread(), true)!;
    expect(row.getAttribute('aria-checked')).toBe('true');
    expect(row.textContent).toBe('Stop WIP app preview✓');
    act(() => { row.click(); });
    expect(wipPreviewThreadId.value).toBeNull();
    expect(pushNavStateMock).toHaveBeenCalledTimes(1);
  });

  it('opens the app and activates WIP preview on click', async () => {
    openAppByIdMock.mockImplementation(async (id: string) => {
      panelOverlay.value = { type: 'app-ui', app: { id } as never };
    });
    const row = openMenu(makeThread())!;
    await act(async () => {
      row.click();
      await Promise.resolve();
    });
    expect(openAppByIdMock).toHaveBeenCalledWith('weather');
    expect(wipPreviewThreadId.value).toBe(THREAD);
    expect(pushNavStateMock).toHaveBeenCalledTimes(1);
  });
});
