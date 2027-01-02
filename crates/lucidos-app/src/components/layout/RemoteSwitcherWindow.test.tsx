// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { toasts } from '../../store/store';
import { remotePeerWorkspaces } from '../../store/actions/app-badge';
import { listRemoteWorkspaces } from '../../api/client/control';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../../hooks/useDelayedLoading';
import { useWorkspaceOpening } from '../../hooks/useWorkspaceOpening';

const replaceDocument = vi.hoisted(() => vi.fn());
const showWorkspaceClientMismatch = vi.hoisted(() => vi.fn(async (_mismatch: unknown) => {}));
vi.mock('../../utils/documentNavigation', async (original) => ({
  ...await original<typeof import('../../utils/documentNavigation')>(),
  replaceDocument,
}));
vi.mock('../shared/WorkspaceClientMismatchDialog', () => ({ showWorkspaceClientMismatch }));

const platform = vi.hoisted(() => ({ isTauri: true, isStandalone: false }));
vi.mock('../../utils/platform', async () => ({
  ...await vi.importActual('../../utils/platform'),
  isTauri: () => platform.isTauri,
  isStandalone: () => platform.isStandalone,
}));
const showWorkspaceInNativeWindow = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock('../../utils/tauri', async () => ({
  ...await vi.importActual('../../utils/tauri'),
  showWorkspaceInNativeWindow,
  setTitlebarColor: vi.fn().mockResolvedValue(undefined),
  windowReadyToShow: vi.fn(),
}));
const openWorkspace = vi.hoisted(() => vi.fn());
const openNewTab = vi.hoisted(() => vi.fn(() => true));
vi.mock('../../utils/newTab', () => ({ openNewTab }));
vi.mock('../../utils/basePath', async () => ({
  ...await vi.importActual('../../utils/basePath'), WORKSPACE_ID: 'local', HOME_WORKSPACE_ID: 'local', gatewayPickerHref: () => '/~/?pick',
}));
vi.mock('../../api/client/control', async () => ({
  ...await vi.importActual('../../api/client/control'),
  openWorkspace,
  listWorkspacesWithOrder: vi.fn().mockResolvedValue({ workspaces: [
    { id: 'local', name: 'Local workspace', health: 'healthy', port: 5000, autostart: false },
    { id: 'other', name: 'Other workspace', health: 'healthy', port: 5001, autostart: false },
  ], order: [] }),
  listRemoteWorkspaces: vi.fn().mockResolvedValue([
    { gateway: 'cloud', state: 'reachable', workspaces: [{ id: 'dev', name: 'dev', health: 'healthy' }] },
  ]),
}));
vi.mock('../shared/Disclosure', () => import('../shared/__tests__/disclosureStub'));

const { WorkspacesMenuRow } = await import('./WorkspaceSwitcher');
const { NotificationsMenuGroup } = await import('./NotificationsMenuRows');
const { BrandMenuRows } = await import('./BrandMenuRows');
const { rememberWorkspaceSwitcherExpanded } = await import('../../utils/lastWorkspace');

const container = document.createElement('div');

function Notifications({ onClose }: { onClose: () => void }) {
  return <NotificationsMenuGroup onClose={onClose} opening={useWorkspaceOpening()} />;
}

function Workspaces({ onClose }: { onClose: () => void }) {
  return <WorkspacesMenuRow onClose={onClose} opening={useWorkspaceOpening()} />;
}

afterEach(async () => {
  act(() => render(null, container));
  await vi.dynamicImportSettled();
  vi.useRealTimers();
  platform.isStandalone = false;
  vi.unstubAllGlobals();
  toasts.value = [];
  remotePeerWorkspaces.value = [];
  sessionStorage.clear();
  vi.clearAllMocks();
});

async function clickRemoteNotification(health: 'healthy' | 'booting', onClose = vi.fn()) {
  remotePeerWorkspaces.value = [{ gateway: 'cloud', unreachable: null, workspaces: [
    { id: 'dev', name: 'Dev', health, unread_count: 1 },
  ] }];
  await act(async () => { render(<Notifications onClose={onClose} />, container); });
  const row = container.querySelector<HTMLButtonElement>('[aria-label="1 unread notification in Dev @cloud"]')!;
  await act(async () => { row.click(); });
  return row;
}

it.each([200, 426, 503])('preflights an in-place remote notification switch that returns %i', async (status) => {
  platform.isTauri = false;
  const mismatch = { error: 'workspace_client_mismatch', incompatible: 'dev@cloud', behind: 'remote-gateway', ours: 2 };
  let finish!: (response: Response) => void;
  const fetchHealth = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  vi.stubGlobal('fetch', fetchHealth);
  const onClose = vi.fn();
  vi.useFakeTimers();
  const row = await clickRemoteNotification('healthy', onClose);
  await vi.dynamicImportSettled();
  expect(fetchHealth).toHaveBeenCalledExactlyOnceWith('/dev@cloud/api/v1/health', expect.anything());
  expect(openWorkspace).not.toHaveBeenCalled();
  expect(row.querySelector('[role="status"]')).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Opening');
  await act(async () => {
    finish(new Response(status === 426 ? JSON.stringify(mismatch) : 'ok', { status }));
    await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS);
  });
  await vi.dynamicImportSettled();
  const quiet = sessionStorage.getItem('ws:dev@cloud:lucidos-splash-quiet');
  if (status === 200) {
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1#notifications');
    expect(quiet).toBe('1');
  } else {
    expect(replaceDocument).not.toHaveBeenCalled();
    expect(quiet).toBeNull();
    if (status === 426) {
      expect(onClose).toHaveBeenCalledOnce();
      expect(showWorkspaceClientMismatch).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ route: { slug: 'dev', gateway: 'cloud' } }));
    } else {
      expect(row.querySelector('[role="status"]')).toBeNull();
      expect(toasts.value[0]?.message).toContain('Could not open Dev @cloud');
    }
  }
});

it.each(['workspace', 'notification'] as const)('lets a %s switch block the other menu section until it settles', async (first) => {
  platform.isTauri = false;
  const health: Array<(response: Response) => void> = [];
  vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { health.push(resolve); })));
  remotePeerWorkspaces.value = [{ gateway: 'cloud', unreachable: null, workspaces: [
    { id: 'ops', name: 'Ops', health: 'healthy', unread_count: 1 },
  ] }];
  rememberWorkspaceSwitcherExpanded(true);
  await act(async () => {
    render(<BrandMenuRows onClose={vi.fn()} actionsInRow={false} homeInRow={false} />, container);
  });
  let workspace: HTMLElement | null = null;
  await vi.waitFor(() => {
    workspace = container.querySelector<HTMLElement>('a.brand-menu-ws-row[href="/dev@cloud/"]');
    expect(workspace).not.toBeNull();
  });
  const notification = container.querySelector<HTMLElement>('[aria-label="1 unread notification in Ops @cloud"]')!;
  const [winner, loser] = first === 'workspace' ? [workspace!, notification] : [notification, workspace!];

  await act(async () => { winner.click(); });
  await vi.dynamicImportSettled();
  await act(async () => { loser.click(); });
  await vi.dynamicImportSettled();
  expect(winner.getAttribute('aria-busy')).toBe('true');
  expect(loser.getAttribute('aria-busy')).toBeNull();

  await act(async () => { for (const resolve of health) resolve(new Response('ok')); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledOnce());
  expect(replaceDocument).toHaveBeenCalledWith(first === 'workspace'
    ? '/dev@cloud/?preflight=1'
    : '/ops@cloud/?preflight=1#notifications');
});

it('keeps a pending notification switch when Workspaces collapses', async () => {
  platform.isTauri = false;
  const health: Array<{ url: string; signal: AbortSignal; resolve: (response: Response) => void }> = [];
  vi.stubGlobal('fetch', vi.fn((url: string, init: RequestInit) => new Promise<Response>((resolve) => {
    health.push({ url, signal: init.signal!, resolve });
  })));
  remotePeerWorkspaces.value = [{ gateway: 'cloud', unreachable: null, workspaces: [
    { id: 'ops', name: 'Ops', health: 'healthy', unread_count: 1 },
  ] }];
  rememberWorkspaceSwitcherExpanded(true);
  await act(async () => {
    render(<BrandMenuRows onClose={vi.fn()} actionsInRow={false} homeInRow={false} />, container);
  });
  await vi.waitFor(() => expect(container.querySelector('a.brand-menu-ws-row[href="/dev@cloud/"]')).not.toBeNull());
  const notification = container.querySelector<HTMLElement>('[aria-label="1 unread notification in Ops @cloud"]')!;
  await act(async () => { notification.click(); });
  await vi.dynamicImportSettled();
  const ops = health.find((request) => request.url.includes('ops@cloud'))!;
  expect(ops).toBeDefined();

  act(() => container.querySelector<HTMLButtonElement>('.brand-menu-ws-toggle')!.click());
  expect(ops.signal.aborted).toBe(false);
  expect(notification.getAttribute('aria-busy')).toBe('true');

  await act(async () => { ops.resolve(new Response('ok')); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/ops@cloud/?preflight=1#notifications'));
});

it.each(['booting', 'separate'] as const)('does not preflight a %s remote notification switch', async (mode) => {
  platform.isTauri = mode === 'separate';
  const fetchHealth = vi.fn();
  vi.stubGlobal('fetch', fetchHealth);
  await clickRemoteNotification(mode === 'booting' ? 'booting' : 'healthy');
  expect(fetchHealth).not.toHaveBeenCalled();
  expect(sessionStorage.getItem('ws:dev@cloud:lucidos-splash-quiet')).toBeNull();
  if (mode === 'booting') expect(openWorkspace).toHaveBeenCalledExactlyOnceWith('dev@cloud', 'notifications');
  else expect(showWorkspaceInNativeWindow).toHaveBeenCalledExactlyOnceWith('dev@cloud', 'notifications');
});

async function remoteRow(onClose = vi.fn()): Promise<HTMLElement> {
  rememberWorkspaceSwitcherExpanded(true);
  await act(async () => { render(<Workspaces onClose={onClose} />, container); });
  let row: HTMLElement | null = null;
  await vi.waitFor(() => {
    row = container.querySelector<HTMLElement>('a.brand-menu-ws-row[href="/dev@cloud/"]');
    expect(row).not.toBeNull();
  });
  return row!;
}

it('opens a remote workspace in a new window on the desktop client, never in this one', async () => {
  platform.isTauri = true;
  const row = await remoteRow();
  act(() => { row.click(); });
  expect(showWorkspaceInNativeWindow).toHaveBeenCalledWith('dev@cloud', undefined);
  expect(openWorkspace).not.toHaveBeenCalled();
});

it('answers a middle click in a browser with the named tab, not the anchor default', async () => {
  platform.isTauri = false;
  const row = await remoteRow();
  const press = new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true });
  act(() => { row.dispatchEvent(press); });
  expect(press.defaultPrevented).toBe(true);
  expect(openNewTab).toHaveBeenCalledWith('/dev@cloud/', 'lucidos-ws-dev@cloud');
  expect(openWorkspace).not.toHaveBeenCalled();
});

it('ignores a middle click in an installed PWA, which has nowhere to open a separate view', async () => {
  platform.isTauri = false;
  platform.isStandalone = true;
  const row = await remoteRow();
  const press = new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true });
  act(() => { row.dispatchEvent(press); });
  expect(openWorkspace).not.toHaveBeenCalled();
  expect(openNewTab).not.toHaveBeenCalled();
});

it('keeps the row of the remote workspace this window serves inert', async () => {
  const { workspaceSwitcherList } = await import('./WorkspaceSwitcher');
  const onOpenRemote = vi.fn();
  act(() => {
    render(workspaceSwitcherList({
      state: { status: 'loaded', data: [] },
      currentId: 'dev@cloud',
      manageHref: null,
      onActivate: () => {},
      onNavigate: () => {},
      contextId: null,
      onContext: () => {},
      onAlternate: () => {},
      remote: [{ gateway: 'cloud', workspaces: [{ id: 'dev', name: 'dev', health: 'healthy' }], unreachable: null }],
      remoteError: null,
      order: [],
      onOpenRemote,
    }), container);
  });
  const row = container.querySelector<HTMLElement>('[aria-current="page"]')!;
  expect(row.tagName).toBe('DIV');
  act(() => { row.click(); });
  expect(onOpenRemote).not.toHaveBeenCalled();
});

it('switches a browser tab in place after the remote answers', async () => {
  platform.isTauri = false;
  vi.stubGlobal('fetch', vi.fn(async () => new Response('ok')));
  const row = await remoteRow();
  act(() => { row.click(); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1'));
  expect(showWorkspaceInNativeWindow).not.toHaveBeenCalled();
});

it('keeps the menu open and reveals Opening while a local document is loading', async () => {
  platform.isTauri = false;
  vi.stubGlobal('fetch', vi.fn(async () => new Response('ok')));
  const onClose = vi.fn();
  await remoteRow(onClose);
  const row = container.querySelector<HTMLButtonElement>('[aria-label^="Switch to Other workspace"]')!;
  vi.useFakeTimers();
  await act(async () => { row.click(); });
  expect(openWorkspace).toHaveBeenCalledExactlyOnceWith('other', undefined);
  expect(onClose).not.toHaveBeenCalled();
  expect(row.querySelector('[role="status"]')).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent?.trim()).toBe('Opening');
  act(() => { row.click(); });
  expect(openWorkspace).toHaveBeenCalledOnce();
});

it('shows Opening on the startup navigation for a booting workspace', async () => {
  platform.isTauri = false;
  vi.mocked(listRemoteWorkspaces).mockResolvedValueOnce([
    { gateway: 'cloud', state: 'reachable', workspaces: [
      { id: 'dev', name: 'dev', health: 'booting' },
    ] },
  ]);
  vi.stubGlobal('fetch', vi.fn(async () => new Response('starting', { status: 503 })));
  const onClose = vi.fn();
  const row = await remoteRow(onClose);
  vi.useFakeTimers();
  act(() => row.click());
  expect(openWorkspace).toHaveBeenCalledExactlyOnceWith('dev@cloud', undefined);
  expect(replaceDocument).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent?.trim()).toBe('Opening');
});

it('aborts warmers on collapse without losing a later attempt for the same route', async () => {
  platform.isTauri = false;
  const health: Array<{ signal: AbortSignal; resolve: (response: Response) => void }> = [];
  vi.stubGlobal('fetch', vi.fn((_url, init: RequestInit) => new Promise<Response>((resolve) => {
    health.push({ signal: init.signal!, resolve });
  })));
  await remoteRow();
  expect(health).toHaveLength(1);
  const toggle = container.querySelector<HTMLButtonElement>('.brand-menu-ws-toggle')!;
  act(() => toggle.click());
  expect(health[0].signal.aborted).toBe(true);
  act(() => toggle.click());
  await vi.waitFor(() => expect(health).toHaveLength(2));

  await act(async () => { health[0].resolve(new Response('old')); });
  const row = container.querySelector<HTMLElement>('a.brand-menu-ws-row[href="/dev@cloud/"]')!;
  act(() => row.click());
  expect(health).toHaveLength(2);
  expect(health[1].signal.aborted).toBe(false);
  await act(async () => { health[1].resolve(new Response('ok')); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1'));
});

it('cancels an active foreground remote preflight when Workspaces collapses', async () => {
  platform.isTauri = false;
  const health: Array<{ signal: AbortSignal; resolve: (response: Response) => void }> = [];
  vi.stubGlobal('fetch', vi.fn((_url, init: RequestInit) => new Promise<Response>((resolve) => {
    health.push({ signal: init.signal!, resolve });
  })));
  const row = await remoteRow();
  await vi.dynamicImportSettled();
  expect(health).toHaveLength(1);

  act(() => row.click());
  await vi.dynamicImportSettled();
  expect(row.getAttribute('aria-busy')).toBe('true');

  const toggle = container.querySelector<HTMLButtonElement>('.brand-menu-ws-toggle')!;
  act(() => toggle.click());
  expect(health[0].signal.aborted).toBe(true);

  await act(async () => { health[0].resolve(new Response('ok')); });
  expect(replaceDocument).not.toHaveBeenCalled();

  act(() => toggle.click());
  await vi.waitFor(() => expect(health).toHaveLength(2));
  const reopened = container.querySelector<HTMLElement>('a.brand-menu-ws-row[href="/dev@cloud/"]')!;
  expect(reopened.getAttribute('aria-busy')).toBeNull();
  expect(reopened.getAttribute('aria-disabled')).toBeNull();
});

it.each([200, 426, 503])('keeps the menu open during a remote preflight that returns %i', async (status) => {
  platform.isTauri = false;
  let finish: (response: Response) => void = () => {};
  const fetchHealth = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  vi.stubGlobal('fetch', fetchHealth);
  const onClose = vi.fn();
  const row = await remoteRow(onClose);
  await vi.dynamicImportSettled();
  vi.useFakeTimers();
  act(() => row.click());
  await vi.dynamicImportSettled();
  expect(row.getAttribute('aria-disabled')).toBe('true');
  expect(row.getAttribute('aria-busy')).toBe('true');
  expect(row.querySelector('.brand-menu-ws-opening')).toBeNull();
  expect(fetchHealth).toHaveBeenCalledOnce();
  expect(replaceDocument).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();

  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  const openingLabel = row.querySelector('.brand-menu-ws-opening');
  expect(openingLabel?.textContent?.trim()).toBe('Opening');
  expect(openingLabel?.classList.contains('running-shimmer')).toBe(true);
  expect(row.querySelector('.mini-spinner')).toBeNull();

  const order: string[] = [];
  if (status === 426) {
    onClose.mockImplementation(() => { order.push('close'); });
    showWorkspaceClientMismatch.mockImplementationOnce(async () => { order.push('mismatch'); });
  }

  const body = status === 426 ? JSON.stringify({
    error: 'workspace_client_mismatch', incompatible: 'dev@cloud', behind: 'this-gateway', ours: 2, theirs: '3-3',
  }) : 'unavailable';
  await act(async () => {
    finish(new Response(body, { status }));
    await vi.advanceTimersByTimeAsync(0);
  });
  if (status === 200) {
    expect(replaceDocument).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS); });
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev@cloud/?preflight=1');
    expect(onClose).not.toHaveBeenCalled();
  } else if (status === 426) {
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(showWorkspaceClientMismatch).toHaveBeenCalledOnce();
    expect(onClose).toHaveBeenCalledOnce();
    expect(order).toEqual(['close', 'mismatch']);
    expect(row.textContent).not.toContain('Opening');
  } else {
    expect(row.getAttribute('aria-disabled')).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(toasts.value[0]?.message).toContain('Could not open dev@cloud');
    expect(row.textContent).not.toContain('Opening');
  }
});
