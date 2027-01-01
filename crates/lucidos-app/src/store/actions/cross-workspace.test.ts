import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import type { WorkspaceInfo } from '../../api/client/apps';

const mocks = vi.hoisted(() => ({
  fetchWorkspaces: vi.fn(),
  listWorkspaces: vi.fn(),
  listRemoteWorkspaces: vi.fn(),
  locateWorkspace: vi.fn(),
  openUrl: vi.fn(),
  showToast: vi.fn(),
  isTauri: vi.fn(() => false),
  isStandalone: vi.fn(() => false),
  replaceDocument: vi.fn(),
  windowOpen: vi.fn(),
  focusThreadOrBootstrap: vi.fn(),
  showWorkspaceInNativeWindow: vi.fn(() => Promise.resolve()),
  workspaceId: null as string | null,
  gatewayPort: 5251 as number | null,
}));

vi.mock('../../api/client', () => ({ fetchWorkspaces: mocks.fetchWorkspaces }));
vi.mock('../../api/client/control', () => ({
  listWorkspaces: mocks.listWorkspaces,
  listRemoteWorkspaces: mocks.listRemoteWorkspaces,
  locateWorkspace: mocks.locateWorkspace,
}));
vi.mock('../../utils/basePath', async () => {
  const actual = await vi.importActual<typeof import('../../utils/basePath')>('../../utils/basePath');
  return {
    parseWorkspaceRoute: actual.parseWorkspaceRoute,
    IS_PICKER: false,
    workspaceRouteSegment: actual.workspaceRouteSegment,
    workspaceRouteUrlSegment: actual.workspaceRouteUrlSegment,
    get WORKSPACE_ID() {
      return mocks.workspaceId;
    },
    get REMOTE_GATEWAY() {
      return mocks.workspaceId === null ? null : (actual.parseWorkspaceRoute(mocks.workspaceId)?.gateway ?? null);
    },
    get GATEWAY_PORT() {
      return mocks.gatewayPort;
    },
  };
});
vi.mock('../../utils/tauri', () => ({ showWorkspaceInNativeWindow: mocks.showWorkspaceInNativeWindow }));
vi.mock('./artifacts', () => ({ openUrl: mocks.openUrl }));
vi.mock('../../utils/platform', () => ({ isTauri: mocks.isTauri, isStandalone: mocks.isStandalone, isMac: false }));
vi.mock('../../utils/documentNavigation', () => ({ replaceDocument: mocks.replaceDocument }));
vi.mock('./threads', () => ({ focusThreadOrBootstrap: mocks.focusThreadOrBootstrap }));

vi.mock('../store', async () => {
  const actual = await vi.importActual<typeof import('../store')>('../store');
  return { ...actual, showToast: mocks.showToast };
});

const {
  openThreadInWorkspace,
  openThreadAcrossWorkspaces,
  ensureCrossWorkspaceThreadTitle,
  crossWorkspaceThreadTitle,
  parseWorkspaceThreadUrl,
  openWorkspaceThreadUrl,
  THREAD_HASH_RE,
} = await import('./cross-workspace');
const { landingHash, landingName } = await import('../../utils/workspaceLanding');
const { workspaceName } = await import('../store');

const TID = '1c2419a1-aaaa-bbbb-cccc-ddddeeeeffff';

const gwEntry = (
  overrides: Partial<{ id: string; name: string; port: number; health: 'booting' | 'healthy' | 'unhealthy' }>,
) => ({
  id: 'other-ws',
  name: 'other-ws',
  port: 5175,
  health: 'healthy' as 'booting' | 'healthy' | 'unhealthy',
  autostart: true,
  ...overrides,
});

const wsInfo = (overrides: Partial<WorkspaceInfo>): WorkspaceInfo => ({
  id: overrides.name ?? 'other-ws',
  name: 'other-ws',
  path: '/tmp/x',
  port: 5175,
  health: 'healthy',
  ...overrides,
});

const stubLocation = (origin: string) => {
  const u = new URL(origin);
  vi.stubGlobal('location', {
    origin: u.origin,
    protocol: u.protocol,
    hostname: u.hostname,
    port: u.port,
  });
};

beforeEach(() => {
  vi.clearAllMocks();
  mocks.isTauri.mockReturnValue(false);
  mocks.isStandalone.mockReturnValue(false);
  mocks.locateWorkspace.mockResolvedValue(null);
  mocks.listRemoteWorkspaces.mockResolvedValue([]);
  mocks.gatewayPort = 5251;
  mocks.windowOpen.mockReturnValue({ closed: false, opener: null });
  vi.stubGlobal('window', { ...window, open: mocks.windowOpen });
});

describe('openThreadInWorkspace — behind the gateway', () => {
  beforeEach(() => {
    mocks.workspaceId = 'myws';
    stubLocation('https://localhost:5251');
  });

  it('routes through the gateway by the target slug (not the engine port)', async () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev', port: 5173 })]);

    await openThreadInWorkspace('dev', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5251/dev/#thread=${TID}`, 'lucidos-ws-dev');
    expect(mocks.fetchWorkspaces).not.toHaveBeenCalled();
    expect(mocks.showToast).not.toHaveBeenCalled();
  });

  it('resolves the authoritative slug from the workspace name when they differ', async () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'my-space', name: 'My Space' })]);

    await openThreadInWorkspace('My Space', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5251/my-space/#thread=${TID}`, 'lucidos-ws-my-space');
  });

  it('falls back to slugifying the name when the control plane is unreachable', async () => {
    mocks.listWorkspaces.mockRejectedValue(new Error('no gateway control here'));

    await openThreadInWorkspace('Dev', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5251/dev/#thread=${TID}`, 'lucidos-ws-dev');
  });

  it('says so when the browser blocked the tab', async () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);
    mocks.windowOpen.mockReturnValue(null);

    await openThreadInWorkspace('dev', TID);

    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringMatching(/blocked/i),
      'error',
    );
  });

  it('preserves the current host (Tailscale) for the gateway origin', async () => {
    stubLocation('https://tail.host:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);

    await openThreadInWorkspace('dev', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://tail.host:5251/dev/#thread=${TID}`, 'lucidos-ws-dev');
  });

  it('opens a native window on the thread under Tauri', async () => {
    mocks.isTauri.mockReturnValue(true);
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);

    await openThreadInWorkspace('dev', TID);

    expect(mocks.showWorkspaceInNativeWindow).toHaveBeenCalledWith('dev', { thread: TID });
    expect(mocks.openUrl).not.toHaveBeenCalled();
    expect(mocks.windowOpen).not.toHaveBeenCalled();
  });

  it('says so when the native window could not be opened', async () => {
    mocks.isTauri.mockReturnValue(true);
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);
    mocks.showWorkspaceInNativeWindow.mockRejectedValueOnce('"dev" is not a workspace');

    await openThreadInWorkspace('dev', TID);

    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining("Failed to open thread in workspace 'dev'"),
      'error',
    );
  });

  it('replaces this page on an installed app, leaving nothing to go back to', async () => {
    mocks.isStandalone.mockReturnValue(true);
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);

    await openThreadInWorkspace('dev', TID);

    expect(mocks.replaceDocument).toHaveBeenCalledWith(`https://localhost:5251/dev/#thread=${TID}`);
    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).not.toHaveBeenCalled();
  });

  it('toasts when the workspace is not registered with the gateway', async () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'myws', name: 'myws' })]);

    await openThreadInWorkspace('ghost', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining("Workspace 'ghost' is not available"),
      'error',
    );
  });
});

describe('openThreadInWorkspace: a workspace on another install', () => {
  const PEER = {
    status: 'reachable' as const,
    install: 'Lucidos.app in /Applications',
    gateway_port: 5252,
    slug: 'peer-ws',
  };

  beforeEach(() => {
    mocks.workspaceId = 'dev';
    mocks.gatewayPort = 5251;
    stubLocation('https://localhost:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);
  });

  const openAnyway = () => {
    const opts = mocks.showToast.mock.lastCall?.[2] as { action?: { label: string; onClick: () => void } };
    expect(opts?.action?.label).toBe('Open anyway');
    opts.action!.onClick();
  };

  it('stays on the page and names the install, the port and the way in', async () => {
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.locateWorkspace).toHaveBeenCalledWith('peer-ws');
    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.replaceDocument).not.toHaveBeenCalled();
    expect(mocks.openUrl).not.toHaveBeenCalled();
    const [message, type] = mocks.showToast.mock.lastCall!;
    expect(type).toBe('error');
    expect(message).toContain("Workspace 'peer-ws' lives on Lucidos.app in /Applications, on port 5252.");
    expect(message).toContain('paired with that gateway');
    expect(message).toContain('Settings > Access > Remote gateways');
  });

  it("opens the peer gateway's own origin, on this page's scheme, after Open anyway", async () => {
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);
    openAnyway();

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5252/peer-ws/#thread=${TID}`,
      'lucidos-ws-5252-peer-ws',
    );
  });

  it('keeps openUrl under Tauri for a workspace on another install', async () => {
    mocks.isTauri.mockReturnValue(true);
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);
    openAnyway();

    expect(mocks.openUrl).toHaveBeenCalledWith(`https://localhost:5252/peer-ws/#thread=${TID}`);
    expect(mocks.showWorkspaceInNativeWindow).not.toHaveBeenCalled();
  });

  it('hands another origin to the browser on an installed app', async () => {
    mocks.isStandalone.mockReturnValue(true);
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);
    openAnyway();

    expect(mocks.replaceDocument).not.toHaveBeenCalled();
    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5252/peer-ws/#thread=${TID}`,
      'lucidos-ws-5252-peer-ws',
    );
  });

  it('names the tab off the peer port, not the slug alone', async () => {
    mocks.locateWorkspace.mockResolvedValue({ ...PEER, slug: 'dev', gateway_port: 5252 });

    await openThreadInWorkspace('their-dev', TID);
    openAnyway();

    expect(mocks.windowOpen).toHaveBeenCalledWith(expect.any(String), 'lucidos-ws-5252-dev');
  });

  it('keeps the current host, so a tailnet address stays one', async () => {
    stubLocation('https://tail.host:5251');
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);
    openAnyway();

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://tail.host:5252/peer-ws/#thread=${TID}`,
      'lucidos-ws-5252-peer-ws',
    );
  });

  it('opens through an outgoing pairing that carries the name, never asking other installs', async () => {
    mocks.listRemoteWorkspaces.mockResolvedValue([
      { gateway: 'dev-local', state: 'reachable', workspaces: [{ id: 'peer-ws', name: 'peer-ws', health: 'healthy' }] },
    ]);

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5251/peer-ws@dev-local/#thread=${TID}`,
      'lucidos-ws-peer-ws@dev-local',
    );
    expect(mocks.locateWorkspace).not.toHaveBeenCalled();
    expect(mocks.showToast).not.toHaveBeenCalled();
  });

  it('names the pairings when several carry the name, and opens none', async () => {
    const carrying = { state: 'reachable', workspaces: [{ id: 'peer-ws', name: 'peer-ws', health: 'healthy' }] };
    mocks.listRemoteWorkspaces.mockResolvedValue([
      { gateway: 'cloud', ...carrying },
      { gateway: 'dev-local', ...carrying },
    ]);

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.locateWorkspace).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('peer-ws@cloud, peer-ws@dev-local'),
      'error',
    );
  });

  it('falls back to other installs when the pairing list cannot be read', async () => {
    mocks.listRemoteWorkspaces.mockRejectedValue(new Error('down'));
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.locateWorkspace).toHaveBeenCalledWith('peer-ws');
    expect(mocks.windowOpen).not.toHaveBeenCalled();
  });

  it('names the unreadable pairing list when no install has the workspace', async () => {
    mocks.listRemoteWorkspaces.mockRejectedValue(new Error('down'));
    mocks.locateWorkspace.mockResolvedValue(null);

    await openThreadInWorkspace('ghost', TID);

    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('the remote gateway list could not be read: down'),
      'error',
    );
  });

  it('declines to swap the port when this page came through a proxy', async () => {
    stubLocation('https://tail.host');
    mocks.locateWorkspace.mockResolvedValue(PEER);

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('cannot reach it'),
      'error',
    );
  });

  it('names the install when its gateway is not running', async () => {
    mocks.locateWorkspace.mockResolvedValue({
      status: 'install-not-running',
      install: 'Lucidos.app in /Applications',
      gateway_port: 5252,
      slug: 'peer-ws',
    });

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('which is not running'),
      'error',
    );
  });

  it('refuses to guess when two installs carry the name', async () => {
    mocks.locateWorkspace.mockResolvedValue({
      status: 'ambiguous',
      installs: ['Lucidos.app in /Applications', 'install.sh instance "alt"'],
    });

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('Open it from the one you mean'),
      'error',
    );
  });

  it('never looks at other installs when our own gateway serves it', async () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'other-ws', name: 'other-ws' })]);

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.locateWorkspace).not.toHaveBeenCalled();
  });

  it('surfaces the cause when the lookup itself fails', async () => {
    mocks.locateWorkspace.mockRejectedValue(new Error('boom'));

    await openThreadInWorkspace('peer-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('Failed to open thread'),
      'error',
    );
  });
});

describe('openThreadInWorkspace — served directly on an engine port', () => {
  beforeEach(() => {
    mocks.workspaceId = null;
    stubLocation('https://localhost:5173');
  });

  it("opens the target engine's own port and never touches the gateway", async () => {
    mocks.fetchWorkspaces.mockResolvedValue({
      workspaces: [wsInfo({ name: 'other-ws', port: 5175 }), wsInfo({ name: 'myws', port: 5174 })],
    });

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5175/#thread=${TID}`, 'lucidos-ws-other-ws');
    expect(mocks.listWorkspaces).not.toHaveBeenCalled();
    expect(mocks.openUrl).not.toHaveBeenCalled();
    expect(mocks.showToast).not.toHaveBeenCalled();
  });

  it('keeps the current host (Tailscale) for the dedicated port', async () => {
    stubLocation('https://tail.host:5173');
    mocks.fetchWorkspaces.mockResolvedValue({ workspaces: [wsInfo({ name: 'other-ws', port: 5175 })] });

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://tail.host:5175/#thread=${TID}`, 'lucidos-ws-other-ws');
  });

  it('toasts when the workspace is not in the list', async () => {
    mocks.fetchWorkspaces.mockResolvedValue({ workspaces: [wsInfo({ name: 'myws' })] });

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining("Workspace 'other-ws' is not available"),
      'error',
    );
  });

  it('matches a renamed workspace on its slug', async () => {
    mocks.fetchWorkspaces.mockResolvedValue({
      workspaces: [wsInfo({ id: 'other-ws', name: 'Other Work', port: 5175 })],
    });

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5175/#thread=${TID}`, 'lucidos-ws-other-ws');
  });

  it('toasts when the workspace exists but the engine is not running', async () => {
    mocks.fetchWorkspaces.mockResolvedValue({ workspaces: [wsInfo({ name: 'other-ws', health: 'unhealthy' })] });

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining("Workspace 'other-ws' is not available"),
      'error',
    );
  });

  it('toasts the cause when the workspace-list request fails', async () => {
    mocks.fetchWorkspaces.mockRejectedValue(new Error('boom'));

    await openThreadInWorkspace('other-ws', TID);

    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.showToast).toHaveBeenCalledWith(
      expect.stringContaining('Failed to open thread'),
      'error',
    );
  });
});

describe('openThreadAcrossWorkspaces', () => {
  beforeEach(() => {
    workspaceName.value = 'dev';
    mocks.workspaceId = 'dev';
    stubLocation('https://localhost:5251');
  });
  afterEach(() => {
    workspaceName.value = '';
  });

  it('focuses in place for a same-workspace link', () => {
    openThreadAcrossWorkspaces('dev', TID);
    expect(mocks.focusThreadOrBootstrap).toHaveBeenCalledWith(TID);
    expect(mocks.listWorkspaces).not.toHaveBeenCalled();
    expect(mocks.fetchWorkspaces).not.toHaveBeenCalled();
  });

  it('focuses in place for an untagged link (no workspace tag)', () => {
    openThreadAcrossWorkspaces(undefined, TID);
    expect(mocks.focusThreadOrBootstrap).toHaveBeenCalledWith(TID);
    expect(mocks.listWorkspaces).not.toHaveBeenCalled();
  });

  it('hops to the source workspace for a cross-workspace link', () => {
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'other-ws', name: 'other-ws' })]);
    openThreadAcrossWorkspaces('other-ws', TID);
    expect(mocks.focusThreadOrBootstrap).not.toHaveBeenCalled();
    expect(mocks.listWorkspaces).toHaveBeenCalled();
  });
});

describe('thread links on and to a remote gateway', () => {
  const remoteList = (workspaces: { id: string; name: string; health: 'healthy' | 'unhealthy' }[]) => [
    { gateway: 'cloud', state: 'reachable', workspaces },
  ];

  beforeEach(() => {
    stubLocation('https://localhost:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);
    mocks.listRemoteWorkspaces.mockResolvedValue(remoteList([{ id: 'dev', name: 'dev', health: 'healthy' }]));
  });

  it("opens an unqualified link inside a remote workspace on that gateway, not this gateway's namesake", async () => {
    mocks.workspaceId = 'notes@cloud';
    workspaceName.value = 'notes';

    openThreadAcrossWorkspaces('dev', TID);
    await vi.waitFor(() => expect(mocks.windowOpen).toHaveBeenCalled());

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5251/dev@cloud/#thread=${TID}`,
      'lucidos-ws-dev@cloud',
    );
    expect(mocks.listWorkspaces).not.toHaveBeenCalled();
  });

  it('focuses in place when an unqualified link inside a remote workspace names it', () => {
    mocks.workspaceId = 'dev@cloud';
    workspaceName.value = 'dev';

    openThreadAcrossWorkspaces('dev', TID);

    expect(mocks.focusThreadOrBootstrap).toHaveBeenCalledWith(TID);
  });

  it('opens a qualified link from a local page through the relay', async () => {
    mocks.workspaceId = 'dev';
    workspaceName.value = 'dev';

    openThreadAcrossWorkspaces('dev@cloud', TID);
    await vi.waitFor(() => expect(mocks.windowOpen).toHaveBeenCalled());

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5251/dev@cloud/#thread=${TID}`,
      'lucidos-ws-dev@cloud',
    );
  });

  it('opens the remote workspace in a native window under Tauri', async () => {
    mocks.workspaceId = 'dev';
    mocks.isTauri.mockReturnValue(true);

    await openThreadInWorkspace('dev@cloud', TID);

    expect(mocks.showWorkspaceInNativeWindow).toHaveBeenCalledWith('dev@cloud', { thread: TID });
  });

  it('says so, naming the gateway, when the remote gateway lists no such workspace', async () => {
    mocks.workspaceId = 'dev';
    mocks.listRemoteWorkspaces.mockResolvedValue(remoteList([]));

    await openThreadInWorkspace('gone@cloud', TID);

    expect(mocks.showToast).toHaveBeenCalledWith(
      "Workspace 'gone' on remote gateway 'cloud' is not available. " +
        'Check that gateway in Settings > Access > Remote gateways.',
      'error',
    );
    expect(mocks.windowOpen).not.toHaveBeenCalled();
    expect(mocks.locateWorkspace).not.toHaveBeenCalled();
  });

  it('navigates to the slug of the name while the remote gateway is silent', async () => {
    mocks.workspaceId = 'dev';
    mocks.listRemoteWorkspaces.mockResolvedValue([{ gateway: 'cloud', state: 'unreachable', reason: 'down' }]);

    await openThreadInWorkspace('My Notes@cloud', TID);

    expect(mocks.windowOpen).toHaveBeenCalledWith(
      `https://localhost:5251/my-notes@cloud/#thread=${TID}`,
      'lucidos-ws-my-notes@cloud',
    );
  });

  it('reads no title from a remote workspace that is not running', async () => {
    mocks.workspaceId = 'dev';
    mocks.listRemoteWorkspaces.mockResolvedValue(remoteList([{ id: 'dev', name: 'dev', health: 'unhealthy' }]));
    const fetchSpy = vi.fn();
    vi.stubGlobal('fetch', fetchSpy);

    await ensureCrossWorkspaceThreadTitle('dev@cloud', TID);

    expect(fetchSpy).not.toHaveBeenCalled();
  });
});

describe('parseWorkspaceThreadUrl', () => {
  beforeEach(() => {
    stubLocation('https://localhost:5251');
  });

  it('reads the route and the thread out of a workspace thread URL', () => {
    expect(parseWorkspaceThreadUrl(`https://localhost:5251/demo/#thread=${TID}`)).toEqual({
      route: 'demo',
      threadId: TID,
    });
    expect(parseWorkspaceThreadUrl(`https://localhost:5251/my-ws/#thread=${TID}`)).toEqual({
      route: 'my-ws',
      threadId: TID,
    });
    expect(parseWorkspaceThreadUrl(`https://localhost:5251/demo#thread=${TID}`)).toEqual({
      route: 'demo',
      threadId: TID,
    });
    expect(parseWorkspaceThreadUrl(`https://localhost:5251/dev@cloud/#thread=${TID}`)).toEqual({
      route: 'dev@cloud',
      threadId: TID,
    });
  });

  it('leaves every other URL alone', () => {
    for (const href of [
      `https://elsewhere.example/demo/#thread=${TID}`,
      `http://localhost:5251/demo/#thread=${TID}`,
      `https://localhost:5252/demo/#thread=${TID}`,
      `https://localhost:5251/demo/apps/x/#thread=${TID}`,
      `https://localhost:5251/#thread=${TID}`,
      `https://localhost:5251/~/#thread=${TID}`,
      `https://localhost:5251/Demo/#thread=${TID}`,
      `https://localhost:5251/demo@/#thread=${TID}`,
      `https://localhost:5251/demo/?x=1#thread=${TID}`,
      'https://localhost:5251/demo/',
      `https://localhost:5251/demo/#notification=${TID}&thread=${TID}`,
      `https://localhost:5251/demo/#thread=${TID}&event=1`,
      'https://localhost:5251/demo/#thread=abc',
      'https://localhost:5251/demo/#thread=1c2419a1aaaa-bbbb-cccc-ddddeeeeffff',
      'not a url',
    ]) {
      expect(parseWorkspaceThreadUrl(href), href).toBeNull();
    }
  });
});

describe('openWorkspaceThreadUrl', () => {
  beforeEach(() => {
    mocks.workspaceId = 'demo';
    stubLocation('https://localhost:5251');
  });

  it('focuses the thread in place when the URL names this workspace', () => {
    mocks.isTauri.mockReturnValue(true);

    openWorkspaceThreadUrl({ route: 'demo', threadId: TID });

    expect(mocks.focusThreadOrBootstrap).toHaveBeenCalledWith(TID);
    expect(mocks.showWorkspaceInNativeWindow).not.toHaveBeenCalled();
    expect(mocks.openUrl).not.toHaveBeenCalled();
    expect(mocks.replaceDocument).not.toHaveBeenCalled();
    expect(mocks.windowOpen).not.toHaveBeenCalled();
  });

  it("opens another workspace's window on the thread under Tauri", async () => {
    mocks.isTauri.mockReturnValue(true);

    openWorkspaceThreadUrl({ route: 'dev', threadId: TID });
    await vi.waitFor(() =>
      expect(mocks.showWorkspaceInNativeWindow).toHaveBeenCalledWith('dev', { thread: TID }),
    );

    expect(mocks.focusThreadOrBootstrap).not.toHaveBeenCalled();
    expect(mocks.openUrl).not.toHaveBeenCalled();
  });

  it("opens another workspace's tab on the thread in a browser", () => {
    openWorkspaceThreadUrl({ route: 'dev', threadId: TID });

    expect(mocks.windowOpen).toHaveBeenCalledWith(`https://localhost:5251/dev/#thread=${TID}`, 'lucidos-ws-dev');
  });
});

describe('the thread landing', () => {
  it('writes the fragment the hash router reads', () => {
    expect(landingHash({ thread: TID })).toBe(`#thread=${TID}`);
    expect(THREAD_HASH_RE.exec(landingHash({ thread: TID }))?.[1]).toBe(TID);
  });

  it('names itself to the shell as thread:<uuid>', () => {
    expect(landingName({ thread: TID })).toBe(`thread:${TID}`);
    expect(landingName('notifications')).toBe('notifications');
  });
});

describe('ensureCrossWorkspaceThreadTitle', () => {
  it('fetches same-origin through the gateway when behind it', async () => {
    mocks.workspaceId = 'dev';
    stubLocation('https://localhost:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'myws', name: 'myws' })]);
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => ({ title: 'Gateway name' }) });
    vi.stubGlobal('fetch', fetchMock);

    await ensureCrossWorkspaceThreadTitle('myws', TID);

    expect(fetchMock).toHaveBeenCalledWith(`https://localhost:5251/myws/api/v1/threads/${TID}`);
    expect(crossWorkspaceThreadTitle('myws', TID)).toBe('Gateway name');
  });

  it('does NOT boot a stopped peer through the gateway just to read a title', async () => {
    const t = '4c2419a1-aaaa-bbbb-cccc-ddddeeeeffff';
    mocks.workspaceId = 'dev';
    stubLocation('https://localhost:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'asleep', name: 'asleep', health: 'booting' })]);
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);

    await ensureCrossWorkspaceThreadTitle('asleep', t);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(crossWorkspaceThreadTitle('asleep', t)).toBeUndefined();
  });

  it("fetches the target engine's port when served directly", async () => {
    const t = '2c2419a1-aaaa-bbbb-cccc-ddddeeeeffff';
    mocks.workspaceId = null;
    stubLocation('https://localhost:5173');
    mocks.fetchWorkspaces.mockResolvedValue({ workspaces: [wsInfo({ name: 'dev', port: 5180 })] });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => ({ title: 'Direct name' }) });
    vi.stubGlobal('fetch', fetchMock);

    await ensureCrossWorkspaceThreadTitle('dev', t);

    expect(fetchMock).toHaveBeenCalledWith(`https://localhost:5180/api/v1/threads/${t}`);
    expect(crossWorkspaceThreadTitle('dev', t)).toBe('Direct name');
  });

  it('never looks across installs for a title', async () => {
    const t = '5c2419a1-aaaa-bbbb-cccc-ddddeeeeffff';
    mocks.workspaceId = 'dev';
    stubLocation('https://localhost:5251');
    mocks.listWorkspaces.mockResolvedValue([gwEntry({ id: 'dev', name: 'dev' })]);
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);

    await ensureCrossWorkspaceThreadTitle('peer-ws', t);

    expect(mocks.locateWorkspace).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(crossWorkspaceThreadTitle('peer-ws', t)).toBeUndefined();
  });

  it('caches nothing (and never throws) when the source workspace is not running', async () => {
    const t = '3c2419a1-aaaa-bbbb-cccc-ddddeeeeffff';
    mocks.workspaceId = null;
    stubLocation('https://localhost:5173');
    mocks.fetchWorkspaces.mockResolvedValue({ workspaces: [wsInfo({ name: 'stopped', health: 'unhealthy' })] });
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);

    await ensureCrossWorkspaceThreadTitle('stopped', t);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(crossWorkspaceThreadTitle('stopped', t)).toBeUndefined();
  });
});
