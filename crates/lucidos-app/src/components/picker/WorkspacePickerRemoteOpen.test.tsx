// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { GwRestoreStatus, ListedWorkspace } from '../../api/client/control';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../../hooks/useDelayedLoading';
import { NAVIGATION_RELEASE_MS } from '../../hooks/useWorkspaceOpening';
import { recallLastWorkspaceCount, rememberLastWorkspace } from '../../utils/lastWorkspace';

const replaceDocument = vi.hoisted(() => vi.fn());
const fetchHealth = vi.hoisted(() => vi.fn<typeof fetch>());
const restartWorkspace = vi.hoisted(() => vi.fn(async () => {}));
const startRemoteWorkspace = vi.hoisted(() => vi.fn(async () => {}));
const createRemoteWorkspace = vi.hoisted(() => vi.fn<(gateway: string, name: string) => Promise<ListedWorkspace>>());
const localHealth = vi.hoisted(() => ({ value: 'healthy' }));
const localName = vi.hoisted(() => ({ value: 'Local' }));
const restoreStatus = vi.hoisted(() => ({ value: { status: 'idle' } as GwRestoreStatus }));
const clearRestoreStatus = vi.hoisted(() => vi.fn(async () => {}));
const firstRemote = vi.hoisted(() => ({ health: 'healthy' }));
const showWorkspaceClientMismatch = vi.hoisted(() => vi.fn(async (_mismatch: unknown) => {}));
vi.mock('../../utils/documentNavigation', async (original) => ({
  ...await original<typeof import('../../utils/documentNavigation')>(),
  replaceDocument,
}));
vi.mock('../shared/WorkspaceClientMismatchDialog', () => ({ showWorkspaceClientMismatch }));
vi.mock('../shared/Disclosure', () => import('../shared/__tests__/disclosureStub'));
vi.mock('../../api/client/control', async (original) => ({
  ...await original<typeof import('../../api/client/control')>(),
  restartWorkspace,
  startRemoteWorkspace,
  createRemoteWorkspace,
  listRemoteControlWorkspaces: async () => [],
  listWorkspacesWithOrder: async () => ({ workspaces: [{ id: 'local', name: localName.value, health: localHealth.value }], order: [] }),
  listRemoteWorkspaces: async () => [{
    gateway: 'cloud',
    state: 'reachable',
    workspaces: Array.from({ length: 10 }, (_, i) => ({
      id: `dev-${i}`, name: `Dev ${i}`, health: i === 0 ? firstRemote.health : 'healthy',
      last_error: i === 0 && firstRemote.health === 'stopped' ? 'not started' : undefined,
    })),
  }],
  getRestoreStatus: async () => ({ ...restoreStatus.value }),
  clearRestoreStatus,
  getGatewayStatus: async () => ({ update_available: false }),
  listTrash: async () => [],
}));

const { WorkspacePicker } = await import('./WorkspacePicker');

const container = document.createElement('div');

afterEach(() => {
  act(() => render(null, container));
  vi.unstubAllGlobals();
  vi.resetAllMocks();
  firstRemote.health = 'healthy';
  localHealth.value = 'healthy';
  localName.value = 'Local';
  restoreStatus.value = { status: 'idle' };
  vi.useRealTimers();
  localStorage.clear();
  sessionStorage.clear();
  history.replaceState(null, '', '/');
  document.querySelector('meta[name="lucidos-pairing"]')?.remove();
});

const mismatchBody = {
  error: 'workspace_client_mismatch',
  incompatible: 'dev-0@cloud',
  behind: 'remote-gateway',
  ours: 2,
  theirs: '1-1',
};
const remoteQuiet = `ws:${mismatchBody.incompatible}:lucidos-splash-quiet`;
const remoteQuietKeys = [remoteQuiet, `peer:cloud:${remoteQuiet}`, `${remoteQuiet}-at`];

async function mount(readyRemote = 'Dev 0') {
  vi.stubGlobal('fetch', fetchHealth);
  await act(async () => { render(<WorkspacePicker />, container); });
  await vi.waitFor(() => expect(fetchHealth).toHaveBeenCalledTimes(6));
  const row = container.querySelector<HTMLElement>(`[aria-label="Open ${readyRemote} on cloud"]`);
  expect(row).not.toBeNull();
  return row!;
}

it.each(['healthy', 'booting'] as const)('opens a newly created remote workspace with health %s', async (health) => {
  fetchHealth.mockImplementation(async () => new Response('ok'));
  createRemoteWorkspace.mockResolvedValue({ id: 'new-notes', name: 'New Notes', health });
  await mount();
  const gateway = [...container.querySelectorAll<HTMLButtonElement>('.gateway-switcher button')]
    .find((button) => button.textContent === 'cloud')!;
  await act(async () => { gateway.click(); });
  const newWorkspace = [...container.querySelectorAll<HTMLButtonElement>('.ws-picker-new')]
    .find((button) => button.textContent?.trim() === '+ New workspace on cloud')!;
  await act(async () => { newWorkspace.click(); });
  const input = container.querySelector<HTMLInputElement>('[placeholder="Workspace name"]')!;
  await act(async () => {
    input.value = 'New Notes';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const create = container.querySelector<HTMLButtonElement>('.ws-picker-create .ws-picker-btn-confirm')!;
  expect(create.disabled).toBe(false);
  await act(async () => { create.click(); });
  expect(createRemoteWorkspace).toHaveBeenCalledExactlyOnceWith('cloud', 'New Notes');
  const ready = health === 'healthy';
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith(
    ready ? '/new-notes@cloud/?preflight=1' : '/new-notes@cloud/',
  ));
  const probes = fetchHealth.mock.calls.filter(([url]) => url === '/new-notes@cloud/api/v1/health');
  expect(probes).toHaveLength(ready ? 1 : 0);
  expect(sessionStorage.getItem('ws:new-notes@cloud:lucidos-splash-quiet')).toBe(ready ? '1' : null);
});

it.each([
  ['success', 200, ''],
  ['mismatch', 426, JSON.stringify(mismatchBody)],
  ['failure', 503, 'remote workspace engine is stopped'],
])('keeps the row visible through a pending %s preflight', async (outcome, status, body) => {
  let finish: (response: Response) => void = () => {};
  fetchHealth.mockImplementation(async () => new Response('ok'));
  fetchHealth.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  const row = await mount();
  vi.useFakeTimers();
  act(() => row.click());
  expect(row.getAttribute('aria-disabled')).toBe('true');
  expect(row.getAttribute('aria-busy')).toBe('true');
  expect(row.textContent).not.toContain('Opening');
  expect(row.querySelector('.mini-spinner')).toBeNull();
  expect(replaceDocument).not.toHaveBeenCalled();
  expect(fetchHealth).toHaveBeenCalledTimes(6);

  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.textContent).toContain('Opening');
  expect(row.textContent).not.toContain('Opening…');
  expect(row.querySelector('.mini-spinner')).not.toBeNull();

  await act(async () => {
    finish(new Response(body, { status }));
    await vi.advanceTimersByTimeAsync(0);
  });
  if (outcome === 'success') {
    expect(replaceDocument).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS); });
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev-0@cloud/?preflight=1');
    expect(row.textContent).toContain('Opening');
  } else if (outcome === 'mismatch') {
    for (const key of remoteQuietKeys) expect(sessionStorage.getItem(key)).toBeNull();
    expect(showWorkspaceClientMismatch).toHaveBeenCalledOnce();
    expect(replaceDocument).not.toHaveBeenCalled();
    expect(row.textContent).not.toContain('Opening');
  } else {
    for (const key of remoteQuietKeys) expect(sessionStorage.getItem(key)).toBeNull();
    expect(container.querySelector('.ws-picker-error')?.textContent).toContain('Could not open Dev 0 on cloud');
    expect(replaceDocument).not.toHaveBeenCalled();
    expect(row.getAttribute('aria-disabled')).toBeNull();
  }
});

it('clears the destination quiet handoff before showing a redirected binding mismatch', async () => {
  history.replaceState(null, '', '/~/?pick&incompatible=dev-0%40cloud&behind=remote-gateway&ours=2&theirs=1-1&binding-changed=1');
  for (const key of remoteQuietKeys) sessionStorage.setItem(key, '1');
  const otherQuiet = 'ws:dev-1@cloud:lucidos-splash-quiet';
  sessionStorage.setItem(otherQuiet, '1');
  let quietAtDialog: (string | null)[] = [];
  showWorkspaceClientMismatch.mockImplementationOnce(async () => {
    quietAtDialog = remoteQuietKeys.map((key) => sessionStorage.getItem(key));
  });
  fetchHealth.mockImplementation(async () => new Response('ok'));

  await mount();
  expect(showWorkspaceClientMismatch).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    route: { slug: 'dev-0', gateway: 'cloud' }, bindingChanged: true,
  }), expect.any(Function));
  expect(quietAtDialog).toEqual([null, null, null]);
  expect(sessionStorage.getItem(otherQuiet)).toBe('1');
  expect(replaceDocument).not.toHaveBeenCalled();
});

it('does not navigate on Enter or Space from a local row action', async () => {
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  const action = container.querySelector<HTMLButtonElement>('[aria-label="More actions for Local"]')!;
  expect(action).not.toBeNull();
  for (const key of ['Enter', ' ']) {
    const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
    act(() => { action.dispatchEvent(event); });
    expect(event.defaultPrevented).toBe(false);
  }
  expect(replaceDocument).not.toHaveBeenCalled();
});

it('does not treat a middle press on a local row action as a request to open the workspace', async () => {
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  const action = container.querySelector<HTMLButtonElement>('[aria-label="More actions for Local"]')!;
  expect(action).not.toBeNull();
  const event = new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true });
  act(() => { action.dispatchEvent(event); });
  expect(event.defaultPrevented).toBe(false);
  expect(replaceDocument).not.toHaveBeenCalled();
});

it('does not restart an unhealthy local workspace on middle press', async () => {
  localHealth.value = 'unhealthy';
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  const row = container.querySelector<HTMLElement>('.ws-picker-open')!;
  expect(row.querySelector('.ws-picker-icon-play')?.getAttribute('aria-label')).toBe('Retry Local');
  act(() => { row.dispatchEvent(new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true })); });
  expect(restartWorkspace).not.toHaveBeenCalled();
  expect(replaceDocument).not.toHaveBeenCalled();
});

it('polls the local list and restore status even when no workspace is starting', async () => {
  vi.useFakeTimers();
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Local');
  localName.value = 'Renamed in another window';
  restoreStatus.value = { status: 'running', id: 'restored', name: 'Restored', phase: 'starting' };
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Renamed in another window');
  expect(container.querySelector('.ws-picker-restore-banner')?.textContent).toContain('Restored');
});

it('clears a completed restore after successive polls return fresh copies of the result', async () => {
  vi.useFakeTimers();
  restoreStatus.value = { status: 'completed', result_id: 'result', id: 'local', name: 'Local', warnings: [] };
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  expect(container.querySelector('.ws-picker-restore-banner')).not.toBeNull();
  for (let i = 0; i < 2; i++) {
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(clearRestoreStatus).not.toHaveBeenCalled();
  }
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(clearRestoreStatus).toHaveBeenCalledExactlyOnceWith('result', undefined);
});

it('keeps rejected workspace actions visible through a successful list poll', async () => {
  vi.useFakeTimers();
  localHealth.value = 'unhealthy';
  restartWorkspace.mockRejectedValueOnce(new Error('Could not restart workspace'));
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  const retry = container.querySelector<HTMLButtonElement>('.ws-picker-open .ws-picker-icon-play')!;
  await act(async () => { retry.click(); });
  const error = () => container.querySelector('.ws-picker-error')?.textContent ?? '';
  await vi.waitFor(() => expect(error()).toContain('Could not restart workspace'));
  expect(recallLastWorkspaceCount()).toBe(1);
  localName.value = 'Refreshed';
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Refreshed');
  expect(error()).toContain('Could not restart workspace');
});

it('resumes a remembered relay workspace even when absent from both listings', async () => {
  history.replaceState(null, '', '/~/');
  rememberLastWorkspace('missing@cloud');
  vi.stubGlobal('fetch', fetchHealth.mockResolvedValue(new Response('ok')));
  await act(async () => { render(<WorkspacePicker />, container); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/missing@cloud/'));
});

it.each(['/~/','/'])('resumes the last workspace from %s', async (path) => {
  history.replaceState(null, '', path);
  rememberLastWorkspace('local');
  vi.stubGlobal('fetch', fetchHealth.mockResolvedValue(new Response('ok')));
  await act(async () => { render(<WorkspacePicker />, container); });
  await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/local/'));
});

it.each(['explicit picker', 'unpaired shell'])('shows the list without resuming in the %s', async (mode) => {
  history.replaceState(null, '', mode === 'explicit picker' ? '/~/?pick' : '/~/');
  if (mode === 'unpaired shell') {
    const meta = document.createElement('meta');
    meta.name = 'lucidos-pairing';
    document.head.append(meta);
  }
  rememberLastWorkspace('local');
  fetchHealth.mockResolvedValue(new Response('ok'));
  await mount();
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Local');
  expect(replaceDocument).not.toHaveBeenCalled();
});

it('warms at most six rows and silently drops failed warm-ups', async () => {
  fetchHealth.mockImplementation(async () => new Response('unavailable', { status: 503 }));
  fetchHealth.mockResolvedValueOnce(new Response(JSON.stringify(mismatchBody), { status: 426 }));
  await mount();
  expect(container.querySelector('.ws-picker-error')).toBeNull();
  expect(container.querySelector('.mini-spinner')).toBeNull();
  expect(showWorkspaceClientMismatch).not.toHaveBeenCalled();
});

it.each(['local', 'booting'])('shows Opening for a slow %s document and clears it on page return', async (kind) => {
  if (kind === 'booting') firstRemote.health = 'booting';
  vi.useFakeTimers();
  fetchHealth.mockImplementation(async () => new Response('ok'));
  const remote = await mount();
  const row = kind === 'booting' ? remote : container.querySelector<HTMLElement>('.ws-picker-open')!;
  await act(async () => { row.click(); });
  expect(replaceDocument).toHaveBeenCalledExactlyOnceWith(kind === 'booting' ? '/dev-0@cloud/' : '/local/');
  expect(row.textContent).not.toContain('Opening');
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent).toContain('Opening');
  act(() => { row.click(); });
  expect(replaceDocument).toHaveBeenCalledOnce();
  localName.value = 'Changed during navigation';
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Local');
  act(() => { window.dispatchEvent(new Event('pagehide')); });
  act(() => { window.dispatchEvent(new Event('pageshow')); });
  expect(row.textContent).not.toContain('Opening');
  expect(row.getAttribute('aria-busy')).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Changed during navigation');
});

it.each(['remote', 'local', 'unmount'])('drops queued warmers on %s', async (action) => {
  const pending: Array<{ signal: AbortSignal; resolve: (response: Response) => void }> = [];
  fetchHealth.mockImplementation((_url, options) => new Promise((resolve) => {
    const signal = options!.signal!;
    pending.push({ signal, resolve });
    signal.addEventListener('abort', () => resolve(new Response(null, { status: 503 })), { once: true });
  }));
  vi.stubGlobal('fetch', fetchHealth);
  await act(async () => { render(<WorkspacePicker />, container); });
  await vi.waitFor(() => expect(fetchHealth.mock.calls.length).toBeGreaterThanOrEqual(2));
  expect(fetchHealth).toHaveBeenCalledTimes(2);
  await act(async () => {
    if (action === 'unmount') render(null, container);
    else container.querySelector<HTMLElement>(action === 'remote'
      ? '[aria-label="Open Dev 0 on cloud"]' : '[aria-label^="Open Local"]')!.click();
  });
  expect(pending[0].signal.aborted).toBe(action !== 'remote');
  expect(pending[1].signal.aborted).toBe(true);
  if (action === 'remote') {
    await act(async () => { pending[0].resolve(new Response('ok')); });
    await vi.waitFor(() => expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev-0@cloud/?preflight=1'));
  } else if (action === 'local') {
    expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/local/');
  } else {
    expect(replaceDocument).not.toHaveBeenCalled();
  }
  expect(fetchHealth).toHaveBeenCalledTimes(2);
});

it.each([false, true])('shows Opening while start-and-open is pending (page hidden: %s)', async (hide) => {
  firstRemote.health = 'stopped';
  let finish!: () => void;
  startRemoteWorkspace.mockImplementation(() => new Promise((resolve) => { finish = resolve; }));
  fetchHealth.mockImplementation(async () => new Response('ok'));
  await mount('Dev 1');
  const gateway = [...container.querySelectorAll<HTMLButtonElement>('.gateway-switcher button')]
    .find((button) => button.textContent === 'cloud')!;
  await act(async () => { gateway.click(); });
  const row = container.querySelector<HTMLElement>('[aria-label="Start and open Dev 0 on cloud"]')!;
  vi.useFakeTimers();
  act(() => row.click());
  expect(startRemoteWorkspace).toHaveBeenCalledExactlyOnceWith('cloud', 'dev-0');
  expect(replaceDocument).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Opening');
  if (hide) act(() => { window.dispatchEvent(new Event('pagehide')); });
  await act(async () => { finish(); });
  if (hide) expect(replaceDocument).not.toHaveBeenCalled();
  else expect(replaceDocument).toHaveBeenCalledExactlyOnceWith('/dev-0@cloud/');
});

it('suppresses Opening when a fast local switch unloads before the delay', async () => {
  fetchHealth.mockImplementation(async () => new Response('ok'));
  await mount();
  const row = container.querySelector<HTMLElement>('.ws-picker-open')!;
  vi.useFakeTimers();
  act(() => { row.click(); window.dispatchEvent(new Event('pagehide')); });
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.textContent).not.toContain('Opening');
  expect(row.getAttribute('aria-busy')).toBeNull();
});

it('releases Opening and resumes polling if a document navigation is cancelled without unloading', async () => {
  vi.useFakeTimers();
  fetchHealth.mockImplementation(async () => new Response('ok'));
  await mount();
  const row = container.querySelector<HTMLElement>('.ws-picker-open')!;
  act(() => { row.click(); });
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent).toContain('Opening');

  localName.value = 'Recovered after stop';
  await act(async () => { await vi.advanceTimersByTimeAsync(NAVIGATION_RELEASE_MS); });
  expect(row.textContent).not.toContain('Opening');
  expect(row.getAttribute('aria-busy')).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
  expect(container.querySelector('.ws-picker-name')?.textContent).toBe('Recovered after stop');
});

it('clears Opening immediately when Escape is pressed', async () => {
  fetchHealth.mockImplementation(async () => new Response('ok'));
  await mount();
  const row = container.querySelector<HTMLElement>('.ws-picker-open')!;
  vi.useFakeTimers();
  act(() => { row.click(); });
  await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
  expect(row.querySelector('[role="status"]')?.textContent).toContain('Opening');

  act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })); });
  expect(row.textContent).not.toContain('Opening');
  expect(row.getAttribute('aria-busy')).toBeNull();
});
