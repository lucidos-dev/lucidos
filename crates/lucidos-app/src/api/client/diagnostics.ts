import { API, ApiError, fetchWithDeadline, json, throwIfNotOk } from './_core';
import { fetchWithOwnerApproval } from '../../store/approvalKey';
import { WORKSPACE_ID, parseWorkspaceRoute } from '../../utils/basePath';
import { sha256Bytes } from '../../utils/hmacSha256';
import { inRun } from '../../store/workspaceRun';

const GATEWAY = '/~/api/v1/diagnostic-bundles';
const REMOTE_GATEWAYS = '/~/api/v1/remote-gateways';
const HEADER_REMOTE_PAIRING_ID = 'x-lucidos-remote-pairing-id';
const LOCAL_OPTIONS_TIMEOUT_MS = 12_000;
const REMOTE_OPTIONS_TIMEOUT_MS = 25_000;
const LOCAL_SUBMIT_TIMEOUT_MS = 120_000;
const REMOTE_SUBMIT_TIMEOUT_MS = 140_000;
const SEND_PROGRESS_MEDIA = 'application/x-ndjson';

export const DIAGNOSTIC_SEND_STAGES = ['collecting', 'encrypting', 'uploading', 'recording'] as const;
export type DiagnosticSendStage = typeof DIAGNOSTIC_SEND_STAGES[number];
type OnStage = (stage: DiagnosticSendStage) => void;

export type DiagnosticDestination =
  | { kind: 'maintainer' }
  | { kind: 'workspace'; workspace: string }
  | { kind: 'paired-workspace'; pairing: string; pairing_id: string; workspace: string };

export interface DiagnosticContext {
  thread_id: string;
  failed_event_id?: string;
}

export interface DiagnosticOption {
  destination: DiagnosticDestination;
  label: string;
  consent: string;
  unavailable: string | null;
}

export interface DiagnosticOptions {
  destinations: DiagnosticOption[];
  unreachable_gateways: string[];
  note_max_chars: number;
  note_consent: string;
  source_pairing_id?: string;
}

export interface DiagnosticSent {
  destination: string;
  report_code: string | null;
  recording: 'recorded' | 'pending' | 'unavailable';
}

export function diagnosticFaultCount(): Promise<{ count: number }> {
  return json(`${API}/diagnostic-bundles/fault-count`);
}

function diagnosticTarget(): { base: string; source: string; remote: boolean } {
  const route = WORKSPACE_ID === null ? null : parseWorkspaceRoute(WORKSPACE_ID);
  if (route === null) {
    throw new Error('Open a workspace to send diagnostics.');
  }
  const remote = route.gateway !== null;
  const base =
    route.gateway === null
      ? GATEWAY
      : `${REMOTE_GATEWAYS}/${encodeURIComponent(route.gateway)}/admin/diagnostic-bundles`;
  return { base, source: route.slug, remote };
}

export async function diagnosticOptions(contextual: boolean): Promise<DiagnosticOptions> {
  const { base, source, remote } = diagnosticTarget();
  const query = new URLSearchParams({ source, contextual: String(contextual) });
  const timeoutMs = remote ? REMOTE_OPTIONS_TIMEOUT_MS : LOCAL_OPTIONS_TIMEOUT_MS;
  const response = await fetchWithDeadline(`${base}/options?${query}`, {}, timeoutMs);
  await throwIfNotOk(response, { routeMismatch: false });
  const data = (await response.json()) as DiagnosticOptions;
  if (remote) {
    const pairingId = response.headers.get(HEADER_REMOTE_PAIRING_ID)?.trim();
    if (!pairingId) {
      throw new Error('The remote gateway pairing identity is unavailable. Reopen diagnostics and try again.');
    }
    return { ...data, source_pairing_id: pairingId };
  }
  return data;
}

export interface DiagnosticDraft {
  destination: DiagnosticDestination;
  context: DiagnosticContext | null;
  note: string | null;
}

function sha256Hex(text: string): string {
  const digest = sha256Bytes(new TextEncoder().encode(text));
  let hex = '';
  for (let i = 0; i < digest.length; i++) {
    hex += digest[i].toString(16).padStart(2, '0');
  }
  return hex;
}

async function submit(
  path: 'send' | 'download',
  draft: DiagnosticDraft,
  sourcePairingId?: string,
): Promise<Response> {
  const { base, source, remote } = diagnosticTarget();
  const pairingId = sourcePairingId?.trim();
  if (remote && !pairingId) {
    throw new Error('The remote gateway pairing identity is unavailable. Reopen diagnostics and try again.');
  }
  const approvalScope = remote ? `${source}@${pairingId}` : source;
  const timeoutMs = remote ? REMOTE_SUBMIT_TIMEOUT_MS : LOCAL_SUBMIT_TIMEOUT_MS;
  const body = JSON.stringify({ ...draft, source });
  const bodySha256 = sha256Hex(body);
  const response = await fetchWithOwnerApproval(
    {
      cardKind: path === 'send' ? 'diagnostic-send' : 'diagnostic-download',
      threadId: approvalScope,
      cardOrRequestId: bodySha256,
      decision: path,
    },
    (approvalHeaders) =>
      fetchWithDeadline(
        `${base}/${path}`,
        {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            ...(path === 'send' ? { Accept: SEND_PROGRESS_MEDIA } : {}),
            ...approvalHeaders,
          },
          body,
        },
        timeoutMs,
      ),
  );
  await throwIfNotOk(response, { routeMismatch: false });
  return response;
}

class DiagnosticStreamError extends ApiError {}

function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown> : undefined;
}

export function diagnosticSendCanRetry(error: unknown): boolean {
  if (!(error instanceof ApiError)) return false;
  const changed = record(error.body)?.changed;
  const refusedBeforeDelivery = !(error instanceof DiagnosticStreamError) && error.httpCode < 500;
  return changed === false || (changed !== true && refusedBeforeDelivery);
}

function isDiagnosticSent(value: unknown): value is DiagnosticSent {
  const result = record(value);
  return !!result && typeof result.destination === 'string'
    && (result.report_code === null || typeof result.report_code === 'string')
    && (result.recording === 'recorded' || result.recording === 'pending' || result.recording === 'unavailable');
}

function parseFrame(line: string): Record<string, unknown> | undefined {
  try {
    return record(JSON.parse(line));
  } catch {
    return undefined;
  }
}

async function readSendProgress(body: ReadableStream<Uint8Array> | null, onStage?: OnStage): Promise<DiagnosticSent> {
  if (!body) throw new Error('The diagnostic send progress response was empty.');
  const reader = body.getReader();
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let pending = '';
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) throw new Error('The diagnostic send progress stream ended before the outcome arrived.');
      pending += decoder.decode(value, { stream: true });
      let end: number;
      while ((end = pending.indexOf('\n')) !== -1) {
        const frame = parseFrame(pending.slice(0, end));
        pending = pending.slice(end + 1);
        if (frame?.type === 'stage') {
          const stage = DIAGNOSTIC_SEND_STAGES.find(stage => stage === frame.stage);
          if (stage) {
            onStage?.(stage);
            continue;
          }
        }
        if (frame?.type === 'done' && isDiagnosticSent(frame.result)) return frame.result;
        if (frame?.type === 'error') {
          const { status, error, changed } = frame;
          if (typeof status === 'number' && Number.isInteger(status) && status >= 400 && status < 600
            && typeof error === 'string' && (changed === undefined || typeof changed === 'boolean')) {
            throw new DiagnosticStreamError(status, error.trim(), frame);
          }
        }
        throw new Error('The diagnostic send progress response contained an invalid frame.');
      }
    }
  } finally {
    void reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function sendDiagnostics(
  draft: DiagnosticDraft,
  sourcePairingId?: string,
  onStage?: OnStage,
): Promise<DiagnosticSent> {
  const response = await submit('send', draft, sourcePairingId);
  const media = response.headers.get('Content-Type')?.split(';', 1)[0].trim().toLowerCase();
  if (media === SEND_PROGRESS_MEDIA) return readSendProgress(response.body, onStage);
  const result: unknown = await response.json();
  if (!isDiagnosticSent(result)) throw new Error('The diagnostic send response did not include a valid outcome.');
  return result;
}

export async function downloadDiagnostics(
  draft: DiagnosticDraft,
  sourcePairingId?: string,
): Promise<Blob> {
  return inRun((await submit('download', draft, sourcePairingId)).blob());
}
