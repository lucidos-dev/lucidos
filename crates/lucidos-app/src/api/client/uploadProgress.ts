import { ApiError, isTransportError, requestGenerationGuard } from './_core';
import { restoreAdmissionReady, waitForRestoreAdmission } from '../../utils/restoreAdmission';
import { deviceIdHeader } from '../../utils/deviceIdHeader';
import { registrationToAwait } from '../../utils/deviceRegistration';
import { bodyInRun, closeWithRun, inRun, runSignal, runTimeout, whileRun } from '../../store/workspaceRun';

export const UPLOAD_STALL_MS = 20_000;
export const UPLOAD_RESPONSE_MS = 30_000;

export const UPLOAD_STALLED_MESSAGE = 'The upload stopped making progress';
export const UPLOAD_UNANSWERED_MESSAGE = 'Lucidos did not answer the upload in time';

export const UPLOAD_TOO_LARGE_MESSAGE = 'The file is larger than this connection to Lucidos accepts (HTTP 413)';
export const UPLOAD_UNREACHABLE_MESSAGE = 'Lucidos could not be reached';
export const UPLOAD_INTERRUPTED_MESSAGE = 'The upload was interrupted';

const PROXY_GAVE_UP = new Set([502, 504]);

export function uploadErrorMessage(err: unknown): string {
  const httpCode = httpCodeOf(err);
  if (httpCode !== null && !hasLucidosSentence(err)) {
    if (httpCode === 413) return UPLOAD_TOO_LARGE_MESSAGE;
    if (PROXY_GAVE_UP.has(httpCode)) return `A proxy between you and Lucidos gave up on the upload (HTTP ${httpCode})`;
  }
  if (err instanceof ApiError) return err.reason;
  if (isTransportError(err)) return UPLOAD_UNREACHABLE_MESSAGE;
  if (err instanceof DOMException && err.name === 'TimeoutError') {
    const ours = err.message === UPLOAD_STALLED_MESSAGE || err.message === UPLOAD_UNANSWERED_MESSAGE;
    return ours ? err.message : 'Lucidos took too long to answer';
  }
  if (err instanceof DOMException && err.name === 'AbortError') return UPLOAD_INTERRUPTED_MESSAGE;
  if (err instanceof Error) return err.message;
  return String(err);
}

function httpCodeOf(err: unknown): number | null {
  const code = (err as { httpCode?: unknown } | null)?.httpCode;
  return typeof code === 'number' ? code : null;
}

function hasLucidosSentence(err: unknown): boolean {
  const body = err instanceof ApiError ? err.body as { error?: unknown } | undefined : undefined;
  return typeof body?.error === 'string' && body.error !== '';
}

export interface UploadProgress {
  sentBytes: number;
  totalBytes: number;
}

export interface UploadObserver {
  onProgress?: (progress: UploadProgress) => void;
  onBodySent?: () => void;
  signal?: AbortSignal;
}

export interface UploadRequest {
  method: 'POST' | 'PATCH';
  url: string;
  headers?: Record<string, string>;
  body: XMLHttpRequestBodyInit;
}

export async function postWithUploadProgress(
  url: string,
  body: FormData,
  observer: UploadObserver = {},
): Promise<Response> {
  const checkGeneration = requestGenerationGuard(url);
  if (!restoreAdmissionReady()) await waitForRestoreAdmission();
  const registration = registrationToAwait(url, 'POST');
  if (registration) await registration;
  if (!restoreAdmissionReady()) await waitForRestoreAdmission();
  checkGeneration();
  const response = await sendWithUploadProgress(
    { method: 'POST', url, body, headers: { ...deviceIdHeader(), ...checkGeneration.headers } },
    observer,
  );
  if (!restoreAdmissionReady()) await waitForRestoreAdmission();
  checkGeneration();
  return response;
}

export async function sendWithUploadProgress(request: UploadRequest, observer: UploadObserver = {}): Promise<Response> {
  observer.signal?.throwIfAborted();
  const signal = runSignal();
  if (signal.aborted) return new Promise<Response>(() => {});
  return inRun(new Promise<Response>((resolve, reject) => {
    const xhr = closeWithRun(new XMLHttpRequest());
    let deadline: ReturnType<typeof setTimeout> | undefined;
    let settled = false;

    const settle = (finish: () => void) => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      observer.signal?.removeEventListener('abort', onCallerAbort);
      finish();
    };
    const arm = (ms: number, message: string) => {
      if (settled) return;
      clearTimeout(deadline);
      deadline = runTimeout(() => {
        settle(() => reject(new DOMException(message, 'TimeoutError')));
        xhr.abort();
      }, ms);
    };
    const armStall = () => arm(UPLOAD_STALL_MS, UPLOAD_STALLED_MESSAGE);
    function onCallerAbort() {
      settle(() => reject(new DOMException('Upload cancelled', 'AbortError')));
      xhr.abort();
    }

    xhr.open(request.method, request.url);
    for (const [name, value] of Object.entries(request.headers ?? {})) xhr.setRequestHeader(name, value);
    xhr.upload.onprogress = whileRun((e: ProgressEvent) => {
      armStall();
      if (e.lengthComputable) observer.onProgress?.({ sentBytes: e.loaded, totalBytes: e.total });
    });
    xhr.upload.onload = whileRun(() => {
      arm(UPLOAD_RESPONSE_MS, UPLOAD_UNANSWERED_MESSAGE);
      observer.onBodySent?.();
    });
    xhr.onload = () => settle(() => {
      if (xhr.status === 0) reject(new TypeError('Failed to fetch'));
      else resolve(bodyInRun(responseFromXhr(xhr)));
    });
    xhr.onerror = () => settle(() => reject(new TypeError('Failed to fetch')));
    xhr.onabort = () => settle(() => reject(new DOMException('Upload cancelled', 'AbortError')));
    observer.signal?.addEventListener('abort', onCallerAbort, { once: true });

    armStall();
    try {
      xhr.send(request.body);
    } catch (error) {
      settle(() => reject(error));
    }
  }));
}

const NULL_BODY_STATUSES = new Set([204, 205, 304]);

function responseFromXhr(xhr: XMLHttpRequest): Response {
  const headers = new Headers();
  for (const line of xhr.getAllResponseHeaders().split(/\r?\n/)) {
    const colon = line.indexOf(':');
    if (colon <= 0) continue;
    headers.append(line.slice(0, colon).trim(), line.slice(colon + 1).trim());
  }
  const text = NULL_BODY_STATUSES.has(xhr.status) ? null : xhr.responseText;
  return new Response(text, { status: xhr.status, statusText: xhr.statusText, headers });
}
