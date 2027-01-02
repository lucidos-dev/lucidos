import { ApiError, fetchWithDeadline, throwIfNotOk } from '../api/client/_core';
import type { WorkspaceOpening } from '../hooks/useWorkspaceOpening';
import { REMOTE_PREFLIGHT_QUERY, workspaceRouteSegment, workspaceRouteUrlSegment } from './basePath';
import { deviceIdHeader } from './deviceIdHeader';
import { replaceDocument } from './documentNavigation';
import { remoteWorkspaceOpenable, remoteWorkspaceRoute, type RemoteGatewayView } from './remoteWorkspaces';
import { registerRemoteWarmAborter } from './remoteWarmAbort';
import { readWorkspaceClientMismatch, type WorkspaceClientMismatch } from './workspaceClientMismatch';
import { landingHash, type WorkspaceLanding } from './workspaceLanding';
import { markSplashQuiet } from './workspaceStorage';
import { pageOwned, pageSetup } from '../store/workspaceState';
import { pageWait } from '../store/workspaceRun';

const PREFLIGHT_LIMIT = 6;
const WARM_CONCURRENCY = 2;
const PREFLIGHT_TIMEOUT_MS = 25_000;
const WARM_TTL_MS = 15_000;
const queued = pageOwned(new Set<string>());
const warming = pageOwned(new Map<string, { controller: AbortController; result: Promise<void> }>());
const warmed = pageOwned(new Map<string, number>());

async function preflight(route: string, signal: AbortSignal): Promise<void> {
  const response = await fetchWithDeadline(`/${workspaceRouteUrlSegment(route)}/api/v1/health`, {
    cache: 'no-store',
    redirect: 'error',
    headers: { ...deviceIdHeader(), Accept: 'application/json' },
    signal,
  }, PREFLIGHT_TIMEOUT_MS);
  await throwIfNotOk(response, { routeMismatch: false });
  await pageWait(response.arrayBuffer());
}

function drainWarmers(): void {
  while (warming.size < WARM_CONCURRENCY) {
    const route = queued.values().next().value;
    if (route === undefined) return;
    queued.delete(route);
    const controller = new AbortController();
    const entry = { controller, result: preflight(route, controller.signal) };
    warming.set(route, entry);
    void entry.result.then(() => {
      if (warming.get(route) === entry) warmed.set(route, Date.now() + WARM_TTL_MS);
    }, () => {}).finally(() => {
      if (warming.get(route) !== entry) return;
      warming.delete(route);
      drainWarmers();
    });
  }
}

export function warmRemoteWorkspaces(views: readonly RemoteGatewayView[], currentId: string | null = null): void {
  const routes = new Set(views.flatMap((view) => view.workspaces.flatMap((workspace) =>
    remoteWorkspaceOpenable(view, workspace) ? [remoteWorkspaceRoute(view, workspace)] : [])));
  if (currentId !== null) routes.delete(currentId);
  const now = Date.now();
  for (const [route, expiresAt] of warmed) {
    if (expiresAt <= now) warmed.delete(route);
  }
  for (const route of [...routes].slice(0, PREFLIGHT_LIMIT)) {
    if (!warming.has(route) && !warmed.has(route)) queued.add(route);
  }
  drainWarmers();
}

export function abortWarmRemoteWorkspaces(): void {
  queued.clear();
  for (const { controller } of warming.values()) controller.abort();
  warming.clear();
  warmed.clear();
}

pageSetup(() => registerRemoteWarmAborter(abortWarmRemoteWorkspaces));

async function foregroundPreflight(route: string, signal: AbortSignal): Promise<void> {
  const expiresAt = warmed.get(route);
  const selected = warming.get(route);
  warming.delete(route);
  abortWarmRemoteWorkspaces();
  if (expiresAt !== undefined && expiresAt > Date.now()) return;
  if (!selected) return preflight(route, signal);
  const abort = () => selected.controller.abort();
  signal.addEventListener('abort', abort, { once: true });
  try {
    await selected.result;
  } finally {
    signal.removeEventListener('abort', abort);
  }
}

export async function openRemoteInPlace(
  route: string,
  attempt: WorkspaceOpening,
  landing?: WorkspaceLanding,
): Promise<WorkspaceClientMismatch | null> {
  if (attempt.signal.aborted) return null;
  try {
    await foregroundPreflight(route, attempt.signal);
  } catch (error) {
    if (attempt.signal.aborted) return null;
    const mismatch = error instanceof ApiError && error.httpCode === 426 ? readWorkspaceClientMismatch(error.body) : null;
    if (mismatch && workspaceRouteSegment(mismatch.route) === route) return mismatch;
    throw error;
  }
  await attempt.waitForVisibleFloor();
  if (!attempt.signal.aborted) {
    markSplashQuiet(route);
    replaceDocument(`/${workspaceRouteUrlSegment(route)}/?${REMOTE_PREFLIGHT_QUERY}${landingHash(landing)}`);
  }
  return null;
}
