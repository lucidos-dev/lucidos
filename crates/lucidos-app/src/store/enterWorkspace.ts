import { batch } from '@preact/signals';
import { peerClient } from '../../../../packages/lucidos-sdk/src/_peerScope';
import { WORKSPACE_ID, bindBasePath, parseWorkspaceRoute } from '../utils/basePath';
import { isTauri } from '../utils/platform';
import { installWorkspaceStorage } from '../utils/workspaceStorage';
import { adoptRoutedDeviceId, reconcileDesktopDeviceId, type KnownDeviceIdentity } from './actions/devices';
import { rememberBoundWorkspace } from './boundWorkspaceMemory';
import { releaseDeviceConnections } from './deviceDatabase';
import { runWaitingHomeJobs } from './homeJobs';
import { rememberLeftThreads } from './leftThreads';
import { disarmRestoreGuard } from './restoreGuard';
import { startClient } from './startup';
import { setFocusedThread, threadMap } from './store';
import { startWorkspaceJobs, stopWorkspaceJobs } from './workspaceJobs';
import { endRun, startRun } from './workspaceRun';
import { createWorkspaceState, pageState, startWorkspaceEffects, stopWorkspaceEffects } from './workspaceState';

const stopClient = pageState<(() => void) | null>(null);

export async function adoptWorkspaceDeviceId(known?: KnownDeviceIdentity): Promise<void> {
  const workspace = WORKSPACE_ID;
  const relayed = workspace !== null && Boolean(parseWorkspaceRoute(workspace)?.gateway);
  const namedByGateway = await adoptRoutedDeviceId({ workspace, relayed, known });
  if (isTauri() && workspace && !namedByGateway) await reconcileDesktopDeviceId(workspace);
}

export function startWorkspace(land?: () => void): () => void {
  startWorkspaceEffects();
  stopClient.current = startClient(land);
  startWorkspaceJobs();
  runWaitingHomeJobs();
  return stopWorkspace;
}

function stopWorkspace(): void {
  stopWorkspaceJobs();
  stopClient.current?.();
  stopClient.current = null;
}

export async function enterWorkspace(known?: KnownDeviceIdentity, land?: () => void): Promise<void> {
  await adoptWorkspaceDeviceId(known);
  startWorkspace(land);
}

export function leaveWorkspace(): void {
  stopWorkspace();
  stopWorkspaceEffects();
  disarmRestoreGuard();
  rememberLeftThreads(WORKSPACE_ID, threadMap.peek().keys());
  endRun();
  releaseDeviceConnections();
}

export function bindWorkspace(route: string, threadId?: string): void {
  bindBasePath(route);
  installWorkspaceStorage(localStorage, route, peerClient());
  rememberBoundWorkspace(route);
  batch(() => {
    createWorkspaceState();
    startRun();
    if (threadId !== undefined) setFocusedThread(threadId);
  });
}
