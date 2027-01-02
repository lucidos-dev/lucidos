import { HOME_WORKSPACE_ID, WORKSPACE_ID, homeWorkspaceIsBound, parseWorkspaceRoute, workspaceRouteUrlSegment, REMOTE_PREFLIGHT_QUERY } from '../utils/basePath';
import { postHomeClientLog } from '../utils/clientLog';
import { loadFreshDocument } from '../utils/documentNavigation';
import { errorDetail } from '../utils/errorDetail';
import { landingHash } from '../utils/workspaceLanding';
import { markSplashQuiet } from '../utils/workspaceStorage';
import type { KnownDeviceIdentity } from './actions/devices';
import { addressOpensSomething, landOnThread, takeAddress } from './actions/hash-deeplink-router';
import { revealThreadPane } from './actions/pane';
import { mountBoundViews, showBoundViews, unmountBoundViews } from './boundViews';
import { forgetBoundWorkspace, rememberedBoundWorkspace } from './boundWorkspaceMemory';
import { bindWorkspace, enterWorkspace, leaveWorkspace } from './enterWorkspace';
import { agreesToLeave } from './leaveWorkspaceCheck';
import { suppressPersistedPanelRestore } from './persistedPanelRestore';
import { showToast } from './store';
import { checkWorkspace, type WorkspaceCheck } from './workspaceCheck';
import { workspaceRefused } from './workspaceRefusal';
import { pageTimeout, pageWait } from './workspaceRun';
import { pageState } from './workspaceState';

export interface HomeLanding {
  act: () => void;
  hash: string;
  keepForFreshPage?: () => void;
}

export interface WorkspaceTarget {
  route: string;
  name?: string;
  threadId?: string;
  landing?: HomeLanding;
  ownPage?: boolean;
  reenter?: boolean;
}

const OPEN_FAILED_TOAST_KEY = 'open-in-workspace-failed';
const BOOT_CHECK_MS = 4_000;

const waiting = pageState<WorkspaceTarget | null>(null);
const attempt = pageState<AbortController | null>(null);
const running = pageState<Promise<void> | null>(null);

export function openInWorkspace(target: WorkspaceTarget): Promise<void> {
  waiting.current = target;
  attempt.current?.abort();
  running.current ??= runNewestTarget().finally(() => { running.current = null; });
  return running.current;
}

async function runNewestTarget(): Promise<void> {
  while (waiting.current !== null) {
    const target = waiting.current;
    waiting.current = null;
    const controller = new AbortController();
    attempt.current = controller;
    try {
      await open(target, controller.signal);
    } catch (error) {
      sayNotOpened(target, errorDetail(error));
    } finally {
      attempt.current = null;
    }
  }
}

function alreadyBound({ route, ownPage, reenter }: WorkspaceTarget): boolean {
  return route === WORKSPACE_ID && !ownPage && !reenter && !workspaceRefused.peek();
}

async function open(target: WorkspaceTarget, signal: AbortSignal): Promise<void> {
  if (alreadyBound(target)) {
    land(target);
    return;
  }
  const check = await checkWorkspace(target.route, signal);
  if (signal.aborted) return;
  if (check.kind === 'not-answering') {
    sayNotOpened(target);
    return;
  }
  if (!await agreesToLeave(signal)) return;
  if (check.kind === 'own-page' || target.ownPage) openOwnPage(target, check);
  else await switchTo(target, check.identity);
}

function land({ threadId, landing }: WorkspaceTarget): void {
  if (landing) {
    landing.act();
    return;
  }
  if (threadId === undefined) return;
  suppressPersistedPanelRestore('other');
  void landOnThread(threadId);
}

async function switchTo(target: WorkspaceTarget, identity: KnownDeviceIdentity): Promise<void> {
  leaveWorkspace();
  try {
    if (addressOpensSomething()) takeAddress();
    await pageWait(new Promise<void>((resolve) => { pageTimeout(resolve, 0); }));
    unmountBoundViews();
    bindWorkspace(target.route, target.threadId);
    if (target.threadId !== undefined) revealThreadPane();
    mountBoundViews();
    await enterWorkspace(identity, () => land(target));
    showBoundViews();
  } catch (error) {
    console.error('[workspace] the switch broke after leaving; loading the page again', error);
    postHomeClientLog('workspace-switch', 'failed after leaving', { error: errorDetail(error) });
    window.location.reload();
  }
}

function openOwnPage({ route, threadId, landing }: WorkspaceTarget, check: WorkspaceCheck): void {
  landing?.keepForFreshPage?.();
  if (route === HOME_WORKSPACE_ID) forgetBoundWorkspace();
  if (check.kind === 'own-page' && check.href !== undefined) {
    loadFreshDocument(check.href);
    return;
  }
  const remote = Boolean(parseWorkspaceRoute(route)?.gateway);
  if (remote) markSplashQuiet(route);
  const hash = landing?.hash ?? landingHash(threadId === undefined ? undefined : { thread: threadId });
  loadFreshDocument(`/${workspaceRouteUrlSegment(route)}/${remote ? `?${REMOTE_PREFLIGHT_QUERY}` : ''}${hash}`);
}

function sayNotOpened(target: WorkspaceTarget, reason?: string): void {
  const name = target.name ?? target.route;
  const what = target.threadId === undefined ? `Could not open ${name}.` : 'Could not open this thread.';
  const why = reason ?? (target.threadId === undefined ? 'It is not answering' : `${name} is not answering`);
  showToast(`${what} ${why}`, 'error', {
    key: OPEN_FAILED_TOAST_KEY,
    action: { label: 'Try again', onClick: () => openInWorkspace(target) },
  });
}

export function homeIsSettled(): boolean {
  return homeWorkspaceIsBound() && running.current === null;
}

export function inHomeWorkspace(landing: HomeLanding): void {
  if (homeIsSettled()) landing.act();
  else void openInWorkspace({ route: HOME_WORKSPACE_ID!, landing });
}

export async function bindRememberedWorkspace(): Promise<KnownDeviceIdentity | undefined> {
  const route = rememberedBoundWorkspace();
  if (route === null || route === HOME_WORKSPACE_ID) return undefined;
  const check = addressOpensSomething() ? null : await checkWorkspace(route, new AbortController().signal, BOOT_CHECK_MS);
  if (check?.kind !== 'in-place') {
    forgetBoundWorkspace();
    return undefined;
  }
  leaveWorkspace();
  bindWorkspace(route);
  return check.identity;
}
