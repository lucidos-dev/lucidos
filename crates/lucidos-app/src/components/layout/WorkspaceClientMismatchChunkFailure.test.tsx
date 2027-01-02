// @vitest-environment jsdom
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { toasts } from '../../store/store';
import { remotePeerWorkspaces } from '../../store/actions/app-badge';
import { useWorkspaceOpening } from '../../hooks/useWorkspaceOpening';

const recovery = vi.hoisted(() => ({
  reload: vi.fn(() => true),
  log: vi.fn(),
}));

vi.mock('../../hooks/sw-update', () => ({ reloadForStaleChunk: () => recovery.reload() }));
vi.mock('../../utils/clientLog', () => ({ postClientLog: (...args: unknown[]) => recovery.log(...args) }));
vi.mock('../shared/WorkspaceClientMismatchDialog', () => {
  throw new TypeError('Importing a module script failed.');
});
vi.mock('../../utils/platform', async () => ({
  ...await vi.importActual('../../utils/platform'),
  isTauri: () => false,
  isStandalone: () => false,
}));
vi.mock('../../utils/basePath', async () => ({
  ...await vi.importActual('../../utils/basePath'),
  WORKSPACE_ID: 'local', HOME_WORKSPACE_ID: 'local',
  gatewayPickerHref: () => '/~/?pick',
}));
vi.mock('../../api/client/control', async () => ({
  ...await vi.importActual('../../api/client/control'),
  listWorkspacesWithOrder: vi.fn().mockResolvedValue({
    workspaces: [{ id: 'local', name: 'Local workspace', health: 'healthy', port: 5000, autostart: false }],
    order: [],
  }),
  listRemoteWorkspaces: vi.fn().mockResolvedValue([
    { gateway: 'cloud', state: 'reachable', workspaces: [{ id: 'dev', name: 'dev', health: 'healthy' }] },
  ]),
}));
vi.mock('../shared/Disclosure', () => import('../shared/__tests__/disclosureStub'));

const { WorkspacesMenuRow } = await import('./WorkspaceSwitcher');
const { NotificationsMenuGroup } = await import('./NotificationsMenuRows');
const { rememberWorkspaceSwitcherExpanded } = await import('../../utils/lastWorkspace');

const container = document.createElement('div');
const mismatchBody = JSON.stringify({
  error: 'workspace_client_mismatch',
  incompatible: 'dev@cloud',
  behind: 'remote-gateway',
  ours: 2,
  theirs: '3-3',
});

function Workspaces({ onClose }: { onClose: () => void }) {
  return <WorkspacesMenuRow onClose={onClose} opening={useWorkspaceOpening()} />;
}

function Notifications({ onClose }: { onClose: () => void }) {
  return <NotificationsMenuGroup onClose={onClose} opening={useWorkspaceOpening()} />;
}

function stubMismatchAndProbeFetch() {
  return vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes('/api/v1/health')) {
      return new Response(mismatchBody, { status: 426 });
    }
    return new Response('/* chunk */', { status: 200, headers: { 'content-type': 'application/javascript' } });
  });
}

afterEach(async () => {
  act(() => render(null, container));
  await vi.dynamicImportSettled();
  vi.unstubAllGlobals();
  toasts.value = [];
  remotePeerWorkspaces.value = [];
  sessionStorage.clear();
  recovery.reload.mockReset().mockReturnValue(true);
  recovery.log.mockReset();
});

describe('WorkspaceClientMismatchDialog chunk-failure recovery', () => {
  it.each([
    { source: 'workspace', reloadSucceeds: true },
    { source: 'workspace', reloadSucceeds: false },
    { source: 'notification', reloadSucceeds: true },
    { source: 'notification', reloadSucceeds: false },
  ] as const)('routes $source mismatch chunk failure through lazyModule (reload=$reloadSucceeds)', async ({ source, reloadSucceeds }) => {
    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      recovery.reload.mockReturnValue(reloadSucceeds);
      vi.stubGlobal('fetch', stubMismatchAndProbeFetch());
      const onClose = vi.fn();

      let row: HTMLElement | null = null;
      if (source === 'workspace') {
        rememberWorkspaceSwitcherExpanded(true);
        await act(async () => { render(<Workspaces onClose={onClose} />, container); });
        await vi.waitFor(() => {
          row = container.querySelector<HTMLElement>('a.brand-menu-ws-row[href="/dev@cloud/"]');
          expect(row).not.toBeNull();
        });
      } else {
        remotePeerWorkspaces.value = [{
          gateway: 'cloud',
          unreachable: null,
          workspaces: [{ id: 'dev', name: 'Dev', health: 'healthy', unread_count: 1 }],
        }];
        await act(async () => { render(<Notifications onClose={onClose} />, container); });
        row = container.querySelector<HTMLElement>('[aria-label="1 unread notification in Dev @cloud"]')!;
      }

      await act(async () => { row!.click(); });

      await vi.waitFor(() => expect(recovery.reload).toHaveBeenCalledOnce());
      expect(recovery.log).toHaveBeenCalledWith('chunk', 'load_failed', expect.objectContaining({
        message: expect.any(String),
      }));
      expect(onClose).not.toHaveBeenCalled();
      expect(row!.getAttribute('aria-busy')).toBeNull();
      expect(row!.getAttribute('aria-disabled')).toBeNull();

      if (reloadSucceeds) {
        expect(toasts.value).toHaveLength(0);
      } else {
        expect(toasts.value).toHaveLength(1);
        expect(toasts.value[0]?.message).toBe('Failed to load. Refresh the page to try again.');
        expect(toasts.value[0]?.message).not.toContain('Could not open');
      }
    } finally {
      errSpy.mockRestore();
    }
  });

  it('statically imports remoteWorkspaceOpen and routes WorkspaceClientMismatchDialog through lazyModule', () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const switcher = readFileSync(resolve(here, 'WorkspaceSwitcher.tsx'), 'utf8');
    const notifications = readFileSync(resolve(here, 'NotificationsMenuRows.tsx'), 'utf8');

    expect(switcher).toMatch(/from\s+['"]\.\.\/\.\.\/utils\/remoteWorkspaceOpen['"]/);
    expect(notifications).toMatch(/from\s+['"]\.\.\/\.\.\/utils\/remoteWorkspaceOpen['"]/);
    expect(switcher).not.toMatch(/import\(\s*['"]\.\.\/\.\.\/utils\/remoteWorkspaceOpen['"]\s*\)/);
    expect(notifications).not.toMatch(/import\(\s*['"]\.\.\/\.\.\/utils\/remoteWorkspaceOpen['"]\s*\)/);
    expect(switcher).toMatch(/lazyModule\(\s*\(\)\s*=>\s*import\(\s*['"]\.\.\/shared\/WorkspaceClientMismatchDialog['"]\s*\)/);
    expect(notifications).not.toMatch(/\bimport\(/);
  });
});
