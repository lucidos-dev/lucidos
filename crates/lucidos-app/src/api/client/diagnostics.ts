import { API, fetchWithDeadline, json, throwIfNotOk } from './_core';
import { fetchWithOwnerApproval } from '../../store/approvalKey';
import { WORKSPACE_ID, parseWorkspaceRoute } from '../../utils/basePath';
import { sha256Bytes } from '../../utils/hmacSha256';

const GATEWAY = '/~/api/v1/diagnostic-bundles';
const REMOTE_GATEWAYS = '/~/api/v1/remote-gateways';
const HEADER_REMOTE_PAIRING_ID = 'x-lucidos-remote-pairing-id';
const LOCAL_OPTIONS_TIMEOUT_MS = 12_000;
const REMOTE_OPTIONS_TIMEOUT_MS = 25_000;
const LOCAL_SUBMIT_TIMEOUT_MS = 120_000;
const REMOTE_SUBMIT_TIMEOUT_MS = 140_000;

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
          headers: { 'Content-Type': 'application/json', ...approvalHeaders },
          body,
        },
        timeoutMs,
      ),
  );
  await throwIfNotOk(response, { routeMismatch: false });
  return response;
}

export async function sendDiagnostics(
  draft: DiagnosticDraft,
  sourcePairingId?: string,
): Promise<DiagnosticSent> {
  return (await submit('send', draft, sourcePairingId)).json();
}

export async function downloadDiagnostics(
  draft: DiagnosticDraft,
  sourcePairingId?: string,
): Promise<Blob> {
  return (await submit('download', draft, sourcePairingId)).blob();
}
