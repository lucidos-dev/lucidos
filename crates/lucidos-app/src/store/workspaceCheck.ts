import { fetchWithDeadline } from '../api/client/_core';
import { pairingSession } from '../api/client/pairingSession';
import { combineAbortSignals } from '../utils/abortSignals';
import { parseWorkspaceRoute, workspaceRouteSegment, workspaceRouteUrlSegment } from '../utils/basePath';
import { clientSupportsEngine } from '../utils/workspaceClientContract';
import { mismatchPickerHref, readWorkspaceClientMismatch } from '../utils/workspaceClientMismatch';
import type { KnownDeviceIdentity } from './actions/devices';
import { pageWait } from './workspaceRun';

const CHECK_TIMEOUT_MS = 10_000;
const IDENTITY_TIMEOUT_MS = 4_000;

export type WorkspaceCheck =
  | { kind: 'in-place'; identity: KnownDeviceIdentity }
  | { kind: 'own-page'; href?: string }
  | { kind: 'not-answering' };

async function readIdentity(route: string, signal: AbortSignal): Promise<KnownDeviceIdentity> {
  const relayed = Boolean(parseWorkspaceRoute(route)?.gateway);
  const callerUrl = `/${workspaceRouteUrlSegment(route)}/api/v1/devices/caller`;
  const [session, caller] = await pageWait(Promise.all([
    pairingSession(combineAbortSignals(signal, AbortSignal.timeout(IDENTITY_TIMEOUT_MS))).catch(() => undefined),
    relayed
      ? fetchWithDeadline(callerUrl, { cache: 'no-store', signal }, IDENTITY_TIMEOUT_MS)
        .then((response) => response.ok ? response.json() as Promise<{ device_id: string | null }> : undefined)
        .catch(() => undefined)
      : undefined,
  ]));
  return { session, caller };
}

export async function checkWorkspace(route: string, signal: AbortSignal, timeoutMs = CHECK_TIMEOUT_MS): Promise<WorkspaceCheck> {
  const identity = readIdentity(route, signal);
  try {
    const response = await pageWait(fetchWithDeadline(`/${workspaceRouteUrlSegment(route)}/api/v1/health`, {
      cache: 'no-store',
      redirect: 'error',
      headers: { Accept: 'application/json' },
      signal,
    }, timeoutMs));
    const body = await pageWait(response.json()) as { workspace_client?: unknown } | null;
    if (response.ok && !clientSupportsEngine(body?.workspace_client)) return { kind: 'own-page' };
    if (response.ok) return { kind: 'in-place', identity: await pageWait(identity) };
    const mismatch = response.status === 426 ? readWorkspaceClientMismatch(body) : null;
    if (mismatch && workspaceRouteSegment(mismatch.route) === route) {
      return { kind: 'own-page', href: mismatchPickerHref(mismatch) };
    }
    return { kind: 'not-answering' };
  } catch {
    return { kind: 'not-answering' };
  }
}
