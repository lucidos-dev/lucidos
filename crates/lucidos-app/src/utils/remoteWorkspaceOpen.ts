import { ApiError, fetchWithDeadline, throwIfNotOk } from '../api/client/_core';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../hooks/useDelayedLoading';
import { REMOTE_PREFLIGHT_QUERY, workspaceRouteSegment, workspaceRouteUrlSegment } from './basePath';
import { deviceIdHeader } from './deviceIdHeader';
import { replaceDocument } from './documentNavigation';
import { remoteWorkspaceOpenable, remoteWorkspaceRoute, type RemoteGatewayView } from './remoteWorkspaces';
import { readWorkspaceClientMismatch, type WorkspaceClientMismatch } from './workspaceClientMismatch';

const PREFLIGHT_LIMIT = 6;
const PREFLIGHT_TIMEOUT_MS = 25_000;
const pending = new Map<string, Promise<void>>();

function preflight(route: string): Promise<void> {
  const existing = pending.get(route);
  if (existing) return existing;
  const result = fetchWithDeadline(`/${workspaceRouteUrlSegment(route)}/api/v1/health`, {
    cache: 'no-store',
    redirect: 'error',
    headers: { ...deviceIdHeader(), Accept: 'application/json' },
  }, PREFLIGHT_TIMEOUT_MS)
    .then((response) => throwIfNotOk(response, { routeMismatch: false }))
    .finally(() => { pending.delete(route); });
  pending.set(route, result);
  return result;
}

export function warmRemoteWorkspaces(views: readonly RemoteGatewayView[], currentId: string | null = null): void {
  const routes = views.flatMap((view) => view.workspaces.flatMap((workspace) =>
    remoteWorkspaceOpenable(view, workspace) ? [remoteWorkspaceRoute(view, workspace)] : []));
  for (const route of routes.filter((route) => route !== currentId).slice(0, PREFLIGHT_LIMIT)) {
    void preflight(route).catch(() => {});
  }
}

export async function openRemoteInPlace(
  route: string,
  active: () => boolean,
  onReveal?: () => void,
): Promise<WorkspaceClientMismatch | null> {
  let shownAt: number | null = null;
  let revealTimer: ReturnType<typeof setTimeout> | undefined;
  if (onReveal) {
    revealTimer = setTimeout(() => {
      revealTimer = undefined;
      if (!active()) return;
      shownAt = Date.now();
      onReveal();
    }, SPINNER_DELAY_MS);
  }
  try {
    await preflight(route);
  } catch (error) {
    const mismatch = error instanceof ApiError && error.httpCode === 426 ? readWorkspaceClientMismatch(error.body) : null;
    if (mismatch && workspaceRouteSegment(mismatch.route) === route) return mismatch;
    throw error;
  } finally {
    clearTimeout(revealTimer);
  }
  if (!active()) return null;
  if (shownAt !== null) {
    const remaining = LOADER_MIN_VISIBLE_MS - Math.max(0, Date.now() - shownAt);
    if (remaining > 0) {
      await new Promise<void>((resolve) => { setTimeout(resolve, remaining); });
    }
    if (!active()) return null;
  }
  replaceDocument(`/${workspaceRouteUrlSegment(route)}/?${REMOTE_PREFLIGHT_QUERY}`);
  return null;
}
