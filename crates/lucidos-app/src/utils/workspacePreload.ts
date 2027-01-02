import type { HealthInfo } from '../api/client/chat';
import type { PairingSession } from '../api/client/pairingSession';
import { API } from './basePath';
import { inRun, onRunEnd, pageTimeout, runSignal, runTimeout } from '../store/workspaceRun';

export interface WorkspacePreloadSlot {
  promise: Promise<Response | null>;
  abort?: () => void;
}

export interface WorkspacePreloadHandle {
  api: string;
  health: WorkspacePreloadSlot | null;
  pairingSession: WorkspacePreloadSlot | null;
  callerDevice: WorkspacePreloadSlot | null;
  startedAt: number;
}

declare global {
  interface Window {
    __lucidosWorkspacePreload?: WorkspacePreloadHandle;
  }
}

export interface ConsumePreloadOptions {
  signal?: AbortSignal;
  timeoutMs?: number;
}

const DEFAULT_PRELOAD_TIMEOUT_MS = 1500;

function claimSlot(
  slotName: 'health' | 'pairingSession' | 'callerDevice',
  expectedApi?: string,
): WorkspacePreloadSlot | null {
  if (typeof window === 'undefined') return null;
  const handle = window.__lucidosWorkspacePreload;
  if (!handle) return null;
  if (expectedApi !== undefined && handle.api !== expectedApi) return null;
  const slot = handle[slotName];
  if (!slot) return null;
  handle[slotName] = null;
  if (!handle.health && !handle.pairingSession && !handle.callerDevice) {
    delete window.__lucidosWorkspacePreload;
  }
  return slot;
}

async function withPreloadedJson<T>(
  slot: WorkspacePreloadSlot | null,
  options: ConsumePreloadOptions,
  isValid: (body: Record<string, unknown>) => boolean,
  fallback: (signal?: AbortSignal) => Promise<T>,
  owner: 'workspace' | 'page',
): Promise<T> {
  const { signal, timeoutMs = DEFAULT_PRELOAD_TIMEOUT_MS } = options;
  if (!slot) {
    signal?.throwIfAborted();
    return fallback(signal);
  }
  if (signal?.aborted) {
    slot.abort?.();
    signal.throwIfAborted();
  }

  const preloadWork = (async (): Promise<T | null> => {
    const res = await slot.promise;
    if (signal?.aborted) return null;
    if (!res || !res.ok || res.redirected) return null;
    const contentType = res.headers?.get?.('content-type') ?? '';
    if (!contentType.toLowerCase().includes('application/json')) return null;
    const body = await res.json() as Record<string, unknown> | null;
    if (signal?.aborted) return null;
    if (!body || typeof body !== 'object' || !isValid(body)) return null;
    return body as T;
  })().catch(() => null);

  return new Promise<T>((resolve, reject) => {
    let settled = false;
    let fallbackStarted = false;
    let hedgeTimer: ReturnType<typeof setTimeout> | undefined;
    let fallbackController: AbortController | undefined;
    let stopOnRunEnd: (() => void) | undefined;

    const cleanup = () => {
      stopOnRunEnd?.();
      if (hedgeTimer !== undefined) {
        clearTimeout(hedgeTimer);
        hedgeTimer = undefined;
      }
      if (signal) {
        signal.removeEventListener('abort', onOuterAbort);
      }
    };

    const finishResolve = (value: T) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(value);
    };

    const finishReject = (err: unknown) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(err);
    };

    const startFallback = () => {
      if (settled || fallbackStarted) return;
      fallbackStarted = true;
      if (hedgeTimer !== undefined) {
        clearTimeout(hedgeTimer);
        hedgeTimer = undefined;
      }
      fallbackController = new AbortController();
      if (signal?.aborted) {
        fallbackController.abort(signal.reason);
      }
      let fallbackPromise: Promise<T>;
      try {
        fallbackPromise = fallback(fallbackController.signal);
      } catch (err) {
        slot.abort?.();
        finishReject(err);
        return;
      }
      fallbackPromise.then(
        (value) => {
          if (settled) return;
          slot.abort?.();
          finishResolve(value);
        },
        (err) => {
          if (settled) return;
          slot.abort?.();
          finishReject(err);
        },
      );
    };

    const stop = (reason: unknown) => {
      slot.abort?.();
      fallbackController?.abort(reason);
      finishReject(reason ?? new DOMException('Aborted', 'AbortError'));
    };
    const onOuterAbort = () => stop(signal?.reason);

    if (owner === 'workspace') {
      const workspace = runSignal();
      stopOnRunEnd = onRunEnd(() => stop(workspace.reason));
    }

    if (signal) {
      signal.addEventListener('abort', onOuterAbort, { once: true });
    }

    if (timeoutMs > 0 && Number.isFinite(timeoutMs)) {
      hedgeTimer = owner === 'workspace' ? runTimeout(startFallback, timeoutMs) : pageTimeout(startFallback, timeoutMs);
    }

    preloadWork.then((value) => {
      if (settled) return;
      if (value !== null) {
        fallbackController?.abort();
        finishResolve(value);
        return;
      }
      if (!fallbackStarted) {
        startFallback();
      }
    });
  });
}

export function withPreloadedHealth(
  fallback: (signal?: AbortSignal) => Promise<HealthInfo>,
  options: ConsumePreloadOptions = {},
): Promise<HealthInfo> {
  const slot = claimSlot('health', API);
  return inRun(withPreloadedJson<HealthInfo>(
    slot,
    options,
    (body) => typeof body.status === 'string' && typeof body.workspace === 'string',
    fallback,
    'workspace',
  ));
}

export function withPreloadedPairingSession(
  fallback: (signal?: AbortSignal) => Promise<PairingSession>,
  options: ConsumePreloadOptions = {},
): Promise<PairingSession> {
  const slot = claimSlot('pairingSession');
  return withPreloadedJson<PairingSession>(
    slot,
    options,
    (body) => typeof body.paired === 'boolean' && typeof body.local === 'boolean',
    fallback,
    'page',
  );
}

export function withPreloadedCallerDevice(
  fallback: (signal?: AbortSignal) => Promise<{ device_id: string | null }>,
  options: ConsumePreloadOptions = {},
): Promise<{ device_id: string | null }> {
  const slot = claimSlot('callerDevice', API);
  return inRun(withPreloadedJson<{ device_id: string | null }>(
    slot,
    options,
    (body) => 'device_id' in body && (body.device_id === null || typeof body.device_id === 'string'),
    fallback,
    'workspace',
  ));
}
