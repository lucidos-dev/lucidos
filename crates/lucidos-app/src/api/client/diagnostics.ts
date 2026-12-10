import { API, fetchWithDeadline, json, throwIfNotOk } from './_core';
import { WORKSPACE_ID, REMOTE_GATEWAY } from '../../utils/basePath';

const GATEWAY = '/~/api/v1/diagnostic-bundles';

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
}

export interface DiagnosticSent {
  destination: string;
  report_code: string | null;
  recording: 'recorded' | 'pending' | 'unavailable';
}

export function diagnosticFaultCount(): Promise<{ count: number }> {
  return json(`${API}/diagnostic-bundles/fault-count`);
}

function source(): string {
  if (!WORKSPACE_ID || REMOTE_GATEWAY) {
    throw new Error('Open this workspace directly on its own gateway to send diagnostics.');
  }
  return WORKSPACE_ID;
}

export async function diagnosticOptions(contextual: boolean): Promise<DiagnosticOptions> {
  const query = new URLSearchParams({ source: source(), contextual: String(contextual) });
  const response = await fetchWithDeadline(`${GATEWAY}/options?${query}`, {}, 12_000);
  await throwIfNotOk(response, { routeMismatch: false });
  return response.json();
}

export interface DiagnosticDraft {
  destination: DiagnosticDestination;
  context: DiagnosticContext | null;
  note: string | null;
}

async function submit(path: 'send' | 'download', draft: DiagnosticDraft): Promise<Response> {
  const response = await fetchWithDeadline(`${GATEWAY}/${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ ...draft, source: source() }),
  }, 120_000);
  await throwIfNotOk(response, { routeMismatch: false });
  return response;
}

export async function sendDiagnostics(draft: DiagnosticDraft): Promise<DiagnosticSent> {
  return (await submit('send', draft)).json();
}

export async function downloadDiagnostics(draft: DiagnosticDraft): Promise<Blob> {
  return (await submit('download', draft)).blob();
}
