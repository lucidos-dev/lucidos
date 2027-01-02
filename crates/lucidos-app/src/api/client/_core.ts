import { isTransportError, retryTransportRead, transportRetryExhausted } from '../../../../../packages/lucidos-sdk/src/_transport';
export { isTransportError, retryTransportRead } from '../../../../../packages/lucidos-sdk/src/_transport';
import { bindSourceGeneration, sourceGeneration } from '../../utils/restoreSourceGeneration';
import { effect } from '@preact/signals';
import { engineRestarting } from '../../store/store';
import { REMOTE_GATEWAY, WORKSPACE_ID, homeWorkspaceIsBound, workspaceRouteSegment } from '../../utils/basePath';
import { replaceDocument } from '../../utils/documentNavigation';
import { mismatchPickerHref, readWorkspaceClientMismatch } from '../../utils/workspaceClientMismatch';
import { deviceIdHeader } from '../../utils/deviceIdHeader';
import { registrationToAwait } from '../../utils/deviceRegistration';
import { clampText } from '../../utils/clampText';
import { namesLeftThread } from '../../store/leftThreads';
import { bodyInRun, inRun, pageFetch, pageWait, runSignal } from '../../store/workspaceRun';
import { workspaceState } from '../../store/workspaceState';
import { refuseWorkspace, workspaceRefused } from '../../store/workspaceRefusal';
import { combineAbortSignals } from '../../utils/abortSignals';
import { trackRequest } from './requestsInFlight';
import { isProvisionalRead, isRestoreBootstrapRequest, noteProvisionalRead, restoreAdmissionProvisional, restoreAdmissionReady, waitForRestoreAdmission } from '../../utils/restoreAdmission';

export { API } from '../../utils/basePath';

export class ApiError extends Error {
  constructor(
    public readonly httpCode: number,
    public readonly reason: string,
    public readonly body?: unknown,
    public readonly bootSplash: boolean = false,
    public readonly workspaceStopped: boolean = false,
    public readonly restartTransient: boolean = false,
  ) {
    super(`${httpCode} ${reason}`);
    this.name = 'ApiError';
  }
}

function awaitEngineReady(signal?: AbortSignal | null): Promise<void> {
  if (!engineRestarting.value || signal?.aborted) return Promise.resolve();
  return new Promise<void>((resolve) => {
    const finish = () => {
      dispose();
      signal?.removeEventListener('abort', finish);
      resolve();
    };
    const dispose = effect(() => {
      if (!engineRestarting.value) finish();
    });
    signal?.addEventListener('abort', finish, { once: true });
  });
}

function isHealthProbe(url: string): boolean {
  return url.endsWith('/health');
}

const RESTORE_GENERATION_HEADER = 'x-lucidos-restore-generation';

export interface RequestGenerationGuard {
  (): void;
  readonly headers: Readonly<Record<string, string>>;
  readonly gated: boolean;
}

export function requestGenerationGuard(url = '', provisional = false): RequestGenerationGuard {
  const generation = bindSourceGeneration();
  const gated = !provisional && !isRestoreBootstrapRequest(url);
  const run = runSignal();
  const check = () => {
    run.throwIfAborted();
    if (gated && sourceGeneration() !== generation()) {
      throw new ApiError(409, 'Workspace restored; review retained work before trying again');
    }
  };
  return Object.defineProperties(check, {
    headers: { get: () => Object.freeze({ [RESTORE_GENERATION_HEADER]: generation() ?? 'none' }) },
    gated: { value: gated },
  }) as RequestGenerationGuard;
}

function refuseLeftThread(url: string, init: RequestInit | undefined): void {
  if (requestMethod(init) === 'GET' || !namesLeftThread(url, init?.body)) return;
  throw new ApiError(409, 'This thread is in another workspace. Open it again to change it');
}

function refuseUnfitWorkspace(): void {
  if (workspaceRefused.peek()) throw new ApiError(426, 'This workspace needs an update');
}

function requestMethod(init: RequestInit | undefined): string {
  return (init?.method ?? 'GET').toUpperCase();
}

function readGenerationGuard(url: string, init: RequestInit | undefined): RequestGenerationGuard {
  const provisional = isProvisionalRead(url, requestMethod(init));
  if (provisional) noteProvisionalRead();
  return requestGenerationGuard(url, provisional);
}

function admissionPending(checkGeneration: RequestGenerationGuard): boolean {
  return checkGeneration.gated && !restoreAdmissionReady();
}

export async function mutatingFetch(url: string, init?: MutationInit, recoveringInto?: string): Promise<Response> {
  return inRun(fetchMutation(url, init, recoveringInto, requestGenerationGuard(url)));
}

export interface MutationInit extends RequestInit {
  timeoutMs?: number;
}

async function fetchMutation(url: string, init: MutationInit | undefined, recoveringInto: string | undefined, checkGeneration: RequestGenerationGuard): Promise<Response> {
  const { timeoutMs, ...request } = init ?? {};
  checkGeneration();
  refuseUnfitWorkspace();
  refuseLeftThread(url, { method: 'POST', ...request });
  if (recoveringInto === undefined && admissionPending(checkGeneration)) await waitForRestoreAdmission();
  const registration = registrationToAwait(url, request.method);
  if (registration) await registration;
  if (recoveringInto === undefined && admissionPending(checkGeneration)) await waitForRestoreAdmission();
  checkGeneration();
  const done = trackRequest(url);
  try {
    const headers = { ...deviceIdHeader(), ...Object.fromEntries(new Headers(request.headers).entries()), ...checkGeneration.headers,
      ...(recoveringInto !== undefined && { [RESTORE_GENERATION_HEADER]: recoveringInto }) };
    const response = bodyInRun(await fetchWithDeadline(url, { ...request, headers }, timeoutMs));
    if (recoveringInto === undefined && admissionPending(checkGeneration)) await waitForRestoreAdmission();
    checkGeneration();
    return response;
  } finally {
    done();
  }
}

export function isTransientFetchError(err: unknown): boolean {
  if (err instanceof ApiError) return err.bootSplash;
  if (err instanceof DOMException) {
    return err.name === 'AbortError' || err.name === 'TimeoutError';
  }
  return isTransportError(err);
}

export async function retryTransient<T>(request: () => Promise<T>): Promise<T> {
  const checkGeneration = requestGenerationGuard('', restoreAdmissionProvisional());
  try {
    const result = await inRun(request());
    checkGeneration();
    return result;
  } catch (err) {
    if (!isTransientFetchError(err) || transportRetryExhausted(err)) throw err;
    checkGeneration();
    const result = await inRun(request());
    checkGeneration();
    return result;
  }
}

export async function mutatingFetchIdempotent(url: string, init?: MutationInit): Promise<Response> {
  const checkGeneration = requestGenerationGuard(url);
  return inRun(fetchMutation(url, init, undefined, checkGeneration).catch((err: unknown) => {
    if (isTransportError(err)) return fetchMutation(url, init, undefined, checkGeneration);
    throw err;
  }));
}

const MAX_TEXT_REASON_CHARS = 200;

const RESTARTING_REASON = 'Lucidos is restarting';

function looksLikeMarkup(res: Response, text: string): boolean {
  if (/html|xml/i.test(res.headers.get('content-type') ?? '')) return true;
  return text.trimStart().startsWith('<');
}

const WORKSPACE_STATE_HEADER = 'x-lucidos-workspace-state';
const WORKSPACE_STOPPED = 'stopped';

function isWorkspaceStoppedHeader(res: Response): boolean {
  return res.headers.get(WORKSPACE_STATE_HEADER) === WORKSPACE_STOPPED;
}

function isBootSplashHeaders(res: Response): boolean {
  if (res.headers.get('x-lucidos-boot-splash') === '1') return true;
  return res.status === 503 && /html|xml/i.test(res.headers.get('content-type') ?? '');
}

function isBootSplashResponse(res: Response, text: string): boolean {
  return isBootSplashHeaders(res) || (res.status === 503 && text.trimStart().startsWith('<'));
}

function isRestartingTransientResponse(res: Response): boolean {
  if (isBootSplashHeaders(res)) return true;
  return res.status === 503
    && !isWorkspaceStoppedHeader(res)
    && /^text\/plain\b/i.test(res.headers.get('content-type') ?? '');
}

function statusPhrase(res: Response): string {
  if (res.status === 503) return RESTARTING_REASON;
  return res.statusText || `HTTP ${res.status}`;
}

function errorReason(res: Response, text: string, json: unknown): string {
  const obj = json as Record<string, unknown> | null | undefined;
  if (typeof obj?.error === 'string' && obj.error) return obj.error;
  if (typeof obj?.reason === 'string' && obj.reason) return obj.reason;
  if (json === undefined && text && !looksLikeMarkup(res, text)) {
    const firstLine = text.split('\n', 1)[0].replace(/\s+/g, ' ').trim();
    if (firstLine) return clampText(firstLine, MAX_TEXT_REASON_CHARS);
  }
  return statusPhrase(res);
}

const routingToMismatch = workspaceState(() => false);

export async function throwIfNotOk(res: Response, { routeMismatch = true } = {}): Promise<void> {
  if (res.ok) return;
  const text = await pageWait(res.text()).catch(() => '');
  let json: unknown;
  if (text) {
    try {
      json = JSON.parse(text);
    } catch {  }
  }
  if (routeMismatch && res.status === 426 && REMOTE_GATEWAY && !routingToMismatch.current) {
    const mismatch = readWorkspaceClientMismatch(json);
    if (mismatch && !homeWorkspaceIsBound()) {
      refuseWorkspace();
    } else if (mismatch && workspaceRouteSegment(mismatch.route) === WORKSPACE_ID) {
      routingToMismatch.current = true;
      replaceDocument(mismatchPickerHref(mismatch));
    }
  }
  const bootSplash = isBootSplashResponse(res, text);
  throw new ApiError(
    res.status,
    errorReason(res, text, json),
    json,
    bootSplash,
    isWorkspaceStoppedHeader(res),
    bootSplash || isRestartingTransientResponse(res),
  );
}

export function throwIfRefused<T extends { success: boolean; error?: string }>(
  result: T,
  fallback: string,
): T {
  if (!result.success) throw new Error(result.error || fallback);
  return result;
}

function canWaitForRestartRead(url: string, init: RequestInit | undefined): boolean {
  return requestMethod(init) === 'GET' && !isHealthProbe(url);
}

function endsWithRun(init: RequestInit | undefined): { signal?: AbortSignal } {
  if (requestMethod(init) !== 'GET') return {};
  return { signal: init?.signal ? combineAbortSignals(init.signal, runSignal()) : runSignal() };
}

async function fetchWithDefaults(url: string, init: RequestInit | undefined, timeoutMs: number, checkGeneration: RequestGenerationGuard): Promise<Response> {
  refuseUnfitWorkspace();
  refuseLeftThread(url, init);
  if (admissionPending(checkGeneration)) await waitForRestoreAdmission();
  const method = requestMethod(init);
  const canWaitForRestart = canWaitForRestartRead(url, init);
  if (canWaitForRestart) {
    await awaitEngineReady(init?.signal);
    init?.signal?.throwIfAborted();
  }
  const registration = registrationToAwait(url, method);
  if (registration) await registration;
  if (admissionPending(checkGeneration)) await waitForRestoreAdmission();
  checkGeneration();
  const done = trackRequest(url);
  try {
    const request = () => {
      const headers = { ...deviceIdHeader(), ...Object.fromEntries(new Headers(init?.headers).entries()), ...checkGeneration.headers };
      return fetchWithDeadline(url, { ...init, ...endsWithRun(init), headers }, timeoutMs);
    };
    let response = isHealthProbe(url)
      ? await request()
      : await retryTransportRead(request, init, checkGeneration);
    if (canWaitForRestart && engineRestarting.value && !init?.signal?.aborted && isRestartingTransientResponse(response)) {
      void response.body?.cancel();
      await awaitEngineReady(init?.signal);
      init?.signal?.throwIfAborted();
      checkGeneration();
      response = await retryTransportRead(request, init, checkGeneration);
    }
    if (admissionPending(checkGeneration)) await waitForRestoreAdmission();
    checkGeneration();
    return response;
  } finally {
    done();
  }
}

async function runReadWithRestartRetry<T>(
  url: string,
  init: RequestInit | undefined,
  checkGeneration: RequestGenerationGuard,
  run: () => Promise<T>,
): Promise<T> {
  try {
    return await run();
  } catch (err) {
    if (
      canWaitForRestartRead(url, init)
      && engineRestarting.value
      && !init?.signal?.aborted
      && isTransientFetchError(err)
    ) {
      await awaitEngineReady(init?.signal);
      init?.signal?.throwIfAborted();
      checkGeneration();
      return run();
    }
    throw err;
  }
}

export async function fetchWithDeadline(url: string, init: RequestInit, timeoutMs: number | undefined): Promise<Response> {
  if (timeoutMs === undefined) return pageFetch(url, init);
  const timeoutSignal = AbortSignal.timeout(timeoutMs);
  const signal = init.signal ? combineAbortSignals(init.signal, timeoutSignal) : timeoutSignal;
  try {
    return await pageFetch(url, { ...init, signal });
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError'
      && timeoutSignal.aborted && !init.signal?.aborted) {
      throw new DOMException(`Request timed out after ${timeoutMs}ms`, 'TimeoutError');
    }
    throw err;
  }
}

export async function json<T>(url: string, init?: RequestInit, timeoutMs = 10000): Promise<T> {
  const checkGeneration = readGenerationGuard(url, init);
  return inRun(runReadWithRestartRetry(url, init, checkGeneration, async () => {
    const res = await fetchWithDefaults(url, init, timeoutMs, checkGeneration);
    await throwIfNotOk(res);
    return readJsonBody<T>(res, checkGeneration);
  }));
}

export type ConditionalRead<T> =
  | { modified: true; body: T; etag: string | null }
  | { modified: false };

export async function conditionalJson<T>(url: string, etag: string | null, timeoutMs = 10000): Promise<ConditionalRead<T>> {
  const init = etag === null ? undefined : { headers: { 'If-None-Match': etag } };
  const checkGeneration = readGenerationGuard(url, init);
  return inRun(runReadWithRestartRetry(url, init, checkGeneration, async () => {
    const res = await fetchWithDefaults(url, init, timeoutMs, checkGeneration);
    if (res.status === 304) return { modified: false };
    await throwIfNotOk(res);
    return { modified: true, body: await readJsonBody<T>(res, checkGeneration), etag: res.headers.get('etag') };
  }));
}

async function readJsonBody<T>(res: Response, checkGeneration: RequestGenerationGuard): Promise<T> {
  try {
    const body = await res.json() as T;
    if (admissionPending(checkGeneration)) await waitForRestoreAdmission();
    checkGeneration();
    return body;
  } catch (err) {
    if (!(err instanceof SyntaxError)) throw err;
    throw new SyntaxError('The server sent a reply Lucidos could not read');
  }
}

export async function text(url: string, init?: RequestInit, timeoutMs = 10000): Promise<string> {
  const checkGeneration = readGenerationGuard(url, init);
  return inRun(runReadWithRestartRetry(url, init, checkGeneration, async () => {
    const res = await fetchWithDefaults(url, init, timeoutMs, checkGeneration);
    await throwIfNotOk(res);
    const body = await pageWait(res.text());
    if (admissionPending(checkGeneration)) await waitForRestoreAdmission();
    checkGeneration();
    return body;
  }));
}
