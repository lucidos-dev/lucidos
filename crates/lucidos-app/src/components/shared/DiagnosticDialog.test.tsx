// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { diagnosticOptions, downloadDiagnostics, sendDiagnostics, type DiagnosticOptions } from '../../api/client/diagnostics';
import { ApprovalAttestationCancelled, ApprovalAttestationError } from '../../store/approvalPrompt';
import { diagnosticDialog } from '../../store/diagnostics';
import { showToast } from '../../store/store';
import { downloadBlob } from '../../utils/downloadBlob';
import { DiagnosticDialog } from './DiagnosticDialog';

vi.mock('../../store/store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../store/store')>()),
  showToast: vi.fn(),
}));
vi.mock('../../utils/basePath', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/basePath')>()),
  WORKSPACE_ID: 'notes',
}));
vi.mock('../../store/approvalKey', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../store/approvalKey')>()),
  fetchWithOwnerApproval: (_binding: unknown, fetchApproved: (headers: HeadersInit) => Promise<Response>) => fetchApproved({}),
}));
vi.mock('../../utils/downloadBlob', () => ({ downloadBlob: vi.fn() }));
vi.mock('../../api/client/diagnostics', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/client/diagnostics')>();
  return {
    ...actual,
    diagnosticOptions: vi.fn(),
    sendDiagnostics: vi.fn(actual.sendDiagnostics),
    downloadDiagnostics: vi.fn(),
  };
});

const workspaceOption = {
  destination: { kind: 'workspace', workspace: 'notes' },
  label: 'notes', consent: 'Plaintext diagnostic bundle to notes', unavailable: null,
} satisfies DiagnosticOptions['destinations'][number];
const maintainerOption = {
  destination: { kind: 'maintainer' },
  label: 'Lucidos maintainer', consent: 'Encrypted diagnostic bundle', unavailable: null,
} satisfies DiagnosticOptions['destinations'][number];
const defaultOptions: DiagnosticOptions = {
  destinations: [workspaceOption], unreachable_gateways: [], note_max_chars: 1000,
  note_consent: 'Your note is included.',
};
const result = { destination: 'notes', report_code: null, recording: 'recorded' };
const noteText = 'The reply stopped early.';
const noteLabel = 'What went wrong? (optional)';

describe('DiagnosticDialog', () => {
  let host: HTMLDivElement;
  const button = (text: string) => Array.from(host.querySelectorAll<HTMLButtonElement>('button'))
    .find(b => b.textContent?.trim() === text);
  const textarea = () => host.querySelector('textarea');
  const activeStage = () => host.querySelector('[aria-current="step"]')?.textContent;
  const fetchResponse = (response: Response | Promise<Response>) => vi.stubGlobal('fetch', vi.fn(async () => response));

  async function openDialog(request: NonNullable<typeof diagnosticDialog.value> = { anchor: null, context: null }) {
    diagnosticDialog.value = request;
    render(<DiagnosticDialog />, host);
    await vi.waitFor(() => expect(button('Send')?.disabled).toBe(false));
  }

  function startStream() {
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    const body = new ReadableStream<Uint8Array>({ start: controller => { stream = controller; } });
    fetchResponse(new Response(body, { headers: { 'Content-Type': 'application/x-ndjson' } }));
    button('Send')!.click();
    return {
      frame: (frame: object) => stream.enqueue(new TextEncoder().encode(`${JSON.stringify(frame)}\n`)),
      close: () => stream.close(),
    };
  }

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    diagnosticDialog.value = null;
    vi.mocked(diagnosticOptions).mockReset().mockResolvedValue(defaultOptions);
    vi.mocked(sendDiagnostics).mockReset();
    vi.mocked(downloadDiagnostics).mockReset();
    vi.mocked(downloadBlob).mockClear();
    vi.mocked(showToast).mockClear();
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    diagnosticDialog.value = null;
    vi.unstubAllGlobals();
  });

  it('shows a separate About card and associates a sibling label with the note', async () => {
    await openDialog({ anchor: null, context: { thread_id: 't1' }, about: 'The reply stopped.' });
    expect(host.querySelector('.diagnostic-about-card')?.textContent).toMatch(/About.*The reply stopped\./s);
    const label = Array.from(host.querySelectorAll('label')).find(el => el.textContent?.trim() === noteLabel);
    expect(label?.control).toBe(textarea());
    expect(label?.nextElementSibling).toBe(textarea());
  });

  it('default-selects the first available destination when maintainer is unavailable', async () => {
    vi.mocked(diagnosticOptions).mockResolvedValue({
      ...defaultOptions,
      destinations: [{ ...maintainerOption, unavailable: 'Reporting is not configured' }, workspaceOption],
    });
    await openDialog();
    expect(host.querySelector('button[aria-label="Send to"]')?.textContent).toContain('notes');
    expect(button('Save to file')?.disabled).toBe(false);
  });

  it.each([true, false])('keeps Send retryable after attestation (cancelled: %s)', async cancelled => {
    const error = cancelled ? new ApprovalAttestationCancelled() : new ApprovalAttestationError('Gateway unavailable');
    vi.mocked(sendDiagnostics).mockRejectedValue(error);
    await openDialog();
    button('Send')!.click();

    await vi.waitFor(() => expect(button('Send')?.disabled).toBe(false));
    expect(sendDiagnostics).toHaveBeenCalledOnce();
    expect(host.querySelector('[role="alert"]')).toBeNull();
    if (cancelled) expect(showToast).not.toHaveBeenCalled();
    else expect(showToast).toHaveBeenCalledWith(expect.stringContaining(error.message), 'error');
  });

  it('forwards the source pairing id when submitting', async () => {
    vi.mocked(diagnosticOptions).mockResolvedValue({ ...defaultOptions, source_pairing_id: 'pairing-remote-9' });
    await openDialog();
    fetchResponse(Response.json(result));
    button('Send')!.click();
    await vi.waitFor(() => expect(button('Done')).toBeDefined());
    expect(sendDiagnostics).toHaveBeenCalledWith(
      { destination: workspaceOption.destination, context: null, note: null }, 'pairing-remote-9', expect.any(Function),
    );
  });

  it('shows streamed stages and elapsed time before the send finishes and cannot dismiss it', async () => {
    vi.mocked(diagnosticOptions).mockResolvedValue({ ...defaultOptions, destinations: [maintainerOption] });
    await openDialog();
    const stream = startStream();
    stream.frame({ type: 'stage', stage: 'collecting' });
    await vi.waitFor(() => expect(activeStage()).toBe('Collecting snapshot and logs'));
    expect(host.querySelector('.surface-title')?.textContent).toBe('Sending diagnostics');
    expect(button('Cancel')).toBeUndefined();
    document.body.click();
    expect(diagnosticDialog.value).not.toBeNull();
    stream.frame({ type: 'stage', stage: 'encrypting' });
    await vi.waitFor(() => expect(activeStage()).toBe('Encrypting bundle'));
    stream.frame({ type: 'stage', stage: 'uploading' });
    await vi.waitFor(() => expect(activeStage()).toContain('Uploading to Lucidos maintainer'));
    expect(host.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).not.toBeNull();
    await vi.waitFor(() => expect(host.querySelector('.surface-meta')?.textContent).toMatch(/^[1-9]\d*s$/), { timeout: 2500 });
    expect(button('Done')).toBeUndefined();
    stream.frame({ type: 'stage', stage: 'recording' });
    await vi.waitFor(() => expect(activeStage()).toBe('Recording receipt'));
    stream.frame({ type: 'done', result });
    await vi.waitFor(() => expect(button('Done')).toBeDefined());
  });

  it('shows the stage checklist before any frame arrives, even for a legacy JSON response', async () => {
    await openDialog();
    let respond!: (response: Response) => void;
    fetchResponse(new Promise(resolve => { respond = resolve; }));
    button('Send')!.click();
    await vi.waitFor(() => expect(host.querySelector('.surface-title')?.textContent).toBe('Sending diagnostics'));
    expect(activeStage()).toBe('Collecting snapshot and logs');
    expect(Array.from(host.querySelectorAll('.diagnostic-stage-item'), item => item.lastChild?.textContent)).toEqual([
      'Collecting snapshot and logs', 'Uploading to notes…', 'Recording receipt',
    ]);
    expect(host.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBeNull();
    respond(Response.json(result));
    await vi.waitFor(() => expect(button('Done')).toBeDefined());
  });

  it('shows indeterminate progress while preparing the diagnostic file', async () => {
    await openDialog();
    let finish!: (blob: Blob) => void;
    vi.mocked(downloadDiagnostics).mockReturnValue(new Promise(resolve => { finish = resolve; }));
    button('Save to file')!.click();
    await vi.waitFor(() => expect(host.querySelector('.surface-title')?.textContent).toBe('Preparing diagnostic file'));
    expect(host.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBeNull();
    const blob = new Blob();
    finish(blob);
    await vi.waitFor(() => expect(host.textContent).toContain('Diagnostic file downloaded. Nothing was sent.'));
    expect(downloadBlob).toHaveBeenCalledWith(blob, 'diagnostics.json.zst');
  });

  const failureReason = 'The upload did not finish.';
  it.each([
    { stream: true, status: 503, changed: false, retry: true },
    { stream: true, status: 400, changed: true, retry: false },
    { stream: true, status: 400, changed: undefined, retry: false },
    { stream: true, status: 503, changed: undefined, retry: false },
    { stream: false, status: 400, changed: undefined, retry: true },
    { stream: false, status: 400, changed: true, retry: false },
    { stream: false, status: 503, changed: false, retry: true },
    { stream: true, status: undefined, changed: undefined, retry: false },
  ])('keeps the draft and guards retries after $status (stream: $stream, changed: $changed)', async failure => {
    await openDialog();
    textarea()!.value = noteText;
    textarea()!.dispatchEvent(new Event('input', { bubbles: true }));
    if (failure.stream) {
      const stream = startStream();
      stream.frame({ type: 'stage', stage: 'uploading' });
      await vi.waitFor(() => expect(activeStage()).toContain('Uploading to notes'));
      expect(host.textContent).not.toContain('Encrypting bundle');
      if (failure.status !== undefined) {
        stream.frame({ type: 'error', status: failure.status, error: failureReason, changed: failure.changed });
      }
      stream.close();
    } else {
      fetchResponse(Response.json({ error: failureReason, changed: failure.changed }, { status: failure.status }));
      button('Send')!.click();
    }
    await vi.waitFor(() => expect(host.querySelector('[role="alert"]')).not.toBeNull());
    const message = host.querySelector('[role="alert"]')?.textContent;
    expect(message).not.toMatch(/^(400|503)\b/);
    if (failure.status !== undefined) expect(message).toContain(failureReason);
    if (!failure.retry) expect(message).toContain('Check the recipient before sending again.');
    expect(button('Send')?.disabled).toBe(!failure.retry);
    expect(button('Save to file')?.disabled).toBe(false);
    expect(textarea()?.value).toBe(noteText);
    expect(host.querySelector('button[aria-label="Send to"]')?.textContent).toContain('notes');
  });
});
