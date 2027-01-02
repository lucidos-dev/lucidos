import { inRun, runFetch } from '../workspaceRun';
import { workspaceSet, workspaceSignal } from '../workspaceState';
import { retryTransportRead } from '../../../../../packages/lucidos-sdk/src/_transport';
import { showToast, workspaceName } from '../store';
import { fetchWorkspaces } from '../../api/client';
import { listRemoteWorkspaces, listWorkspaces, locateWorkspace } from '../../api/client/control';
import {
  GATEWAY_PORT,
  REMOTE_GATEWAY,
  WORKSPACE_ID,
  parseWorkspaceRoute,
  workspaceRouteSegment,
  workspaceRouteUrlSegment,
} from '../../utils/basePath';
import { slugifyWorkspaceName } from '../../utils/slug';
import { isTauri } from '../../utils/platform';
import { showWorkspaceInNativeWindow } from '../../utils/tauri';
import { openUrl } from './artifacts';
import { focusThreadOrBootstrap } from './threads';
import { errorDetail } from '../../utils/errorDetail';
import { openNewTab } from '../../utils/newTab';
import { replaceDocument } from '../../utils/documentNavigation';
import { isCanonicalThreadId, landingHash } from '../../utils/workspaceLanding';
import { separateViewIsAvailable, workspaceTabName } from '../../utils/workspaceWindow';
import {
  isThisWorkspace,
  linkedWorkspaceRoute,
  resolveLinkedWorkspace,
  type LinkedWorkspace,
} from '../../utils/threadLinkWorkspace';

import { THREAD_HASH_RE } from './threadHash';
export { THREAD_HASH_RE } from './threadHash';


interface WorkspaceReach {
  base: string;
  tabKey: string;
  gatewayRoute: string | null;
}

function reachOnThisGateway(route: string): WorkspaceReach {
  return { base: `${location.origin}/${workspaceRouteUrlSegment(route)}`, tabKey: route, gatewayRoute: route };
}

async function reachRemoteWorkspace(
  linked: LinkedWorkspace,
  gateway: string,
  opts: { lazyStart: boolean },
): Promise<WorkspaceReach | null> {
  const guess = () => (opts.lazyStart ? reachOnThisGateway(linkedWorkspaceRoute(linked)) : null);
  let listings: Awaited<ReturnType<typeof listRemoteWorkspaces>>;
  try {
    listings = await listRemoteWorkspaces();
  } catch {
    return guess();
  }
  const listing = listings.find((l) => l.gateway === gateway);
  if (!listing) return null;
  if (listing.state === 'unreachable') return guess();
  const entry =
    listing.workspaces.find((w) => w.name === linked.name) ??
    listing.workspaces.find((w) => w.id === slugifyWorkspaceName(linked.name));
  if (!entry) return null;
  if (!opts.lazyStart && entry.health !== 'healthy') return null;
  return reachOnThisGateway(workspaceRouteSegment({ slug: entry.id, gateway }));
}

async function resolveWorkspaceBaseUrl(
  linked: LinkedWorkspace,
  opts: { lazyStart: boolean },
): Promise<WorkspaceReach | null> {
  const workspace = linked.name;
  if (linked.gateway !== null) {
    return WORKSPACE_ID === null ? null : reachRemoteWorkspace(linked, linked.gateway, opts);
  }
  if (WORKSPACE_ID !== null) {
    let list: Awaited<ReturnType<typeof listWorkspaces>>;
    try {
      list = await listWorkspaces();
    } catch {
      if (!opts.lazyStart) return null;
      return reachOnThisGateway(slugifyWorkspaceName(workspace));
    }
    const entry =
      list.find(w => w.name === workspace) ??
      list.find(w => w.id === slugifyWorkspaceName(workspace));
    if (!entry) return null;
    if (!opts.lazyStart && entry.health !== 'healthy') return null;
    return reachOnThisGateway(entry.id);
  }
  const { workspaces } = await fetchWorkspaces();
  const entry =
    workspaces.find(w => w.name === workspace) ??
    workspaces.find(w => w.id === slugifyWorkspaceName(workspace));
  if (!entry || entry.health !== 'healthy') return null;
  return {
    base: `${location.protocol}//${location.hostname}:${entry.port}`,
    tabKey: workspace,
    gatewayRoute: null,
  };
}

function currentPort(): string {
  if (location.port) return location.port;
  return location.protocol === 'https:' ? '443' : '80';
}

function reachedOwnGatewayPort(): boolean {
  return GATEWAY_PORT !== null && currentPort() === String(GATEWAY_PORT);
}

async function reachPeerInstall(
  workspace: string,
  threadId: string,
  pairingFailure: string | null,
): Promise<WorkspaceReach | null> {
  const unavailable = () =>
    showToast(
      pairingFailure === null
        ? `Workspace '${workspace}' is not available`
        : `Workspace '${workspace}' is not available here, and the remote gateway list could not be read: ${pairingFailure}`,
      'error',
    );
  if (WORKSPACE_ID === null) {
    unavailable();
    return null;
  }
  const found = await locateWorkspace(workspace);
  if (found === null) {
    unavailable();
    return null;
  }
  if (found.status === 'ambiguous') {
    showToast(
      `Workspace '${workspace}' exists on ${found.installs.join(' and ')}. ` +
        `Open it from the one you mean.`,
      'error',
    );
    return null;
  }
  if (found.status === 'install-not-running') {
    showToast(`Workspace '${workspace}' lives on ${found.install}, which is not running`, 'error');
    return null;
  }
  const where = `Workspace '${workspace}' lives on ${found.install}, on port ${found.gateway_port}.`;
  if (!reachedOwnGatewayPort()) {
    showToast(`${where} This address cannot reach it. ${PAIR_A_GATEWAY_HINT}`, 'error');
    return null;
  }
  const peer: WorkspaceReach = {
    base: `${location.protocol}//${location.hostname}:${found.gateway_port}/${encodeURIComponent(found.slug)}`,
    tabKey: `${found.gateway_port}-${found.slug}`,
    gatewayRoute: null,
  };
  showToast(
    `${where} It opens only on a device paired with that gateway. ${PAIR_A_GATEWAY_HINT}`,
    'error',
    { action: { label: 'Open anyway', onClick: () => openThreadAt(peer, threadId, workspace).catch((e) => toastOpenThreadFailed(workspace, e)) } },
  );
  return null;
}

const PAIR_A_GATEWAY_HINT =
  'To open it from here, add that gateway in Settings > Access > Remote gateways.';

type PairingReach = WorkspaceReach | null | 'told' | { unreadable: string };

async function reachThroughPairing(workspace: string): Promise<PairingReach> {
  let listings: Awaited<ReturnType<typeof listRemoteWorkspaces>>;
  try {
    listings = await listRemoteWorkspaces();
  } catch (e) {
    return { unreadable: errorDetail(e) };
  }
  const slug = slugifyWorkspaceName(workspace);
  const routes = listings.flatMap((listing) => {
    if (listing.state !== 'reachable') return [];
    const entry =
      listing.workspaces.find((w) => w.name === workspace) ?? listing.workspaces.find((w) => w.id === slug);
    return entry ? [workspaceRouteSegment({ slug: entry.id, gateway: listing.gateway })] : [];
  });
  if (routes.length === 1) return reachOnThisGateway(routes[0]);
  if (routes.length === 0) return null;
  showToast(
    `Workspace '${workspace}' exists on several remote gateways: ${routes.join(', ')}. ` +
      `Open it with a link that names one, such as thread:${routes[0]}/<id>.`,
    'error',
  );
  return 'told';
}

async function reachUnservedWorkspace(workspace: string, threadId: string): Promise<WorkspaceReach | null> {
  if (WORKSPACE_ID === null) return reachPeerInstall(workspace, threadId, null);
  const paired = await reachThroughPairing(workspace);
  if (paired === 'told') return null;
  if (paired === null) return reachPeerInstall(workspace, threadId, null);
  if ('unreadable' in paired) return reachPeerInstall(workspace, threadId, paired.unreadable);
  return paired;
}

export async function openThreadInWorkspace(workspace: string, threadId: string): Promise<void> {
  const linked = resolveLinkedWorkspace(workspace, REMOTE_GATEWAY);
  let reach: WorkspaceReach | null;
  try {
    reach =
      (await resolveWorkspaceBaseUrl(linked, { lazyStart: true })) ??
      (linked.gateway === null ? await reachUnservedWorkspace(workspace, threadId) : remoteUnavailable(linked));
  } catch (e) {
    toastOpenThreadFailed(workspace, e);
    return;
  }
  if (reach === null) return;
  await openThreadAt(reach, threadId, workspace);
}

function remoteUnavailable(linked: LinkedWorkspace): null {
  showToast(
    `Workspace '${linked.name}' on remote gateway '${linked.gateway}' is not available. ` +
      `Check that gateway in Settings > Access > Remote gateways.`,
    'error',
  );
  return null;
}

function toastOpenThreadFailed(workspace: string, err: unknown): void {
  showToast(`Failed to open thread in workspace '${workspace}': ${errorDetail(err)}`, 'error');
}

async function openThreadAt(reach: WorkspaceReach, threadId: string, workspace: string): Promise<void> {
  const landing = { thread: threadId };
  if (isTauri() && reach.gatewayRoute !== null) {
    try {
      await showWorkspaceInNativeWindow(reach.gatewayRoute, landing);
    } catch (e) {
      toastOpenThreadFailed(workspace, e);
    }
    return;
  }
  const url = `${reach.base}/${landingHash(landing)}`;
  if (isTauri()) {
    openUrl(url);
    return;
  }
  if (!separateViewIsAvailable() && new URL(url).origin === location.origin) {
    replaceDocument(url);
    return;
  }
  if (!openNewTab(url, workspaceTabName(reach.tabKey))) {
    showToast(`Your browser blocked the tab for '${workspace}'. Allow pop-ups for this site.`, 'error');
  }
}

export interface WorkspaceThreadUrl {
  route: string;
  threadId: string;
}

export function parseWorkspaceThreadUrl(href: string): WorkspaceThreadUrl | null {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return null;
  }
  if (url.origin !== location.origin || url.search !== '') return null;
  const route = /^\/([^/]+)\/?$/.exec(url.pathname)?.[1];
  const threadId = THREAD_HASH_RE.exec(url.hash)?.[1];
  if (!route || !threadId || !parseWorkspaceRoute(route) || !isCanonicalThreadId(threadId)) return null;
  return { route, threadId };
}

export function openWorkspaceThreadUrl({ route, threadId }: WorkspaceThreadUrl): void {
  if (route === WORKSPACE_ID) {
    focusThreadOrBootstrap(threadId);
    return;
  }
  openThreadAt(reachOnThisGateway(route), threadId, route).catch((e) => toastOpenThreadFailed(route, e));
}

export function openThreadAcrossWorkspaces(workspace: string | undefined, threadId: string): void {
  if (
    workspace &&
    workspaceName.value &&
    !isThisWorkspace(resolveLinkedWorkspace(workspace, REMOTE_GATEWAY), REMOTE_GATEWAY, workspaceName.value)
  ) {
    void openThreadInWorkspace(workspace, threadId);
    return;
  }
  focusThreadOrBootstrap(threadId);
}

const crossWsTitles = workspaceSignal<Map<string, string>>(() => new Map());
const crossWsInFlight = workspaceSet<string>();
const crossWsKey = (workspace: string, threadId: string) =>
  `${encodeURIComponent(workspace)}/${threadId}`;

export function crossWorkspaceThreadTitle(workspace: string, threadId: string): string | undefined {
  return crossWsTitles.value.get(crossWsKey(workspace, threadId));
}

export async function ensureCrossWorkspaceThreadTitle(
  workspace: string,
  threadId: string,
): Promise<void> {
  const key = crossWsKey(workspace, threadId);
  if (crossWsTitles.value.has(key) || crossWsInFlight.has(key)) return;
  crossWsInFlight.add(key);
  try {
    const reach = await inRun(resolveWorkspaceBaseUrl(resolveLinkedWorkspace(workspace, REMOTE_GATEWAY), {
      lazyStart: false,
    }));
    if (!reach) return;
    const res = await retryTransportRead(() => runFetch(`${reach.base}/api/v1/threads/${threadId}`));
    if (!res.ok) return;
    const summary = (await res.json()) as { title?: string };
    const title = summary.title?.trim();
    if (title) {
      const next = new Map(crossWsTitles.value);
      next.set(key, title);
      crossWsTitles.value = next;
    }
  } catch (e) {
    console.warn(`cross-workspace title fetch failed for ${workspace}/${threadId}:`, errorDetail(e));
  } finally {
    crossWsInFlight.delete(key);
  }
}
