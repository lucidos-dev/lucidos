// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '../../api/client/_core';
import type { DiagnosticOptions } from '../../api/client/diagnostics';
import { ApprovalAttestationError } from '../../store/approvalKey';
import { diagnosticDialog } from '../../store/diagnostics';

const clientMocks = vi.hoisted(() => ({
  diagnosticOptions: vi.fn<() => Promise<DiagnosticOptions>>(),
  sendDiagnostics: vi.fn(),
  downloadDiagnostics: vi.fn(),
}));

vi.mock('../../api/client/diagnostics', () => ({
  diagnosticOptions: clientMocks.diagnosticOptions,
  sendDiagnostics: clientMocks.sendDiagnostics,
  downloadDiagnostics: clientMocks.downloadDiagnostics,
}));

import { DiagnosticDialog } from './DiagnosticDialog';

describe('DiagnosticDialog', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    diagnosticDialog.value = null;
    clientMocks.diagnosticOptions.mockReset();
    clientMocks.sendDiagnostics.mockReset();
    clientMocks.downloadDiagnostics.mockReset();
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    diagnosticDialog.value = null;
  });

  it('default-selects the first available destination when maintainer is unavailable', async () => {
    clientMocks.diagnosticOptions.mockResolvedValue({
      destinations: [
        {
          destination: { kind: 'maintainer' },
          label: 'Lucidos maintainer',
          consent: 'Encrypted diagnostic bundle',
          unavailable: 'Maintainer reporting is not configured in this build',
        },
        {
          destination: { kind: 'workspace', workspace: 'dev' },
          label: 'dev',
          consent: 'Plaintext diagnostic bundle to dev',
          unavailable: null,
        },
      ],
      unreachable_gateways: [],
      note_max_chars: 1000,
      note_consent: 'Your note is included.',
    });
    diagnosticDialog.value = { anchor: null, context: null };

    render(<DiagnosticDialog />, host);
    await vi.waitFor(() => {
      const trigger = host.querySelector('button[aria-label="Send to"]') as HTMLButtonElement | null;
      expect(trigger?.textContent).toContain('dev');
    });

    const buttons = Array.from(host.querySelectorAll('.surface-foot button')) as HTMLButtonElement[];
    const saveBtn = buttons.find((b) => b.textContent?.trim() === 'Save to file');
    const sendBtn = buttons.find((b) => b.textContent?.trim() === 'Send');
    expect(saveBtn?.disabled).toBe(false);
    expect(sendBtn?.disabled).toBe(false);
  });

  it('keeps Send retryable when approval attestation is cancelled', async () => {
    clientMocks.diagnosticOptions.mockResolvedValue({
      destinations: [
        {
          destination: { kind: 'workspace', workspace: 'dev' },
          label: 'dev',
          consent: 'Plaintext diagnostic bundle to dev',
          unavailable: null,
        },
      ],
      unreachable_gateways: [],
      note_max_chars: 1000,
      note_consent: 'Your note is included.',
    });
    clientMocks.sendDiagnostics.mockRejectedValue(
      new ApprovalAttestationError('Approval session confirmation was cancelled'),
    );
    diagnosticDialog.value = { anchor: null, context: null };

    render(<DiagnosticDialog />, host);
    let sendBtn!: HTMLButtonElement;
    await vi.waitFor(() => {
      const btn = Array.from(host.querySelectorAll('.surface-foot button')).find(
        (b) => b.textContent?.trim() === 'Send',
      ) as HTMLButtonElement | undefined;
      expect(btn).toBeTruthy();
      expect(btn?.disabled).toBe(false);
      sendBtn = btn!;
    });
    sendBtn.click();

    await vi.waitFor(() => {
      expect(host.querySelector('[role="alert"]')?.textContent).toContain(
        'Approval session confirmation was cancelled',
      );
    });
    expect(sendBtn.disabled).toBe(false);
  });

  it('forwards source_pairing_id from options when submitting remote diagnostics', async () => {
    clientMocks.diagnosticOptions.mockResolvedValue({
      destinations: [
        {
          destination: { kind: 'workspace', workspace: 'dev' },
          label: 'dev',
          consent: 'Plaintext diagnostic bundle to dev',
          unavailable: null,
        },
      ],
      unreachable_gateways: [],
      note_max_chars: 1000,
      note_consent: 'Your note is included.',
      source_pairing_id: 'pairing-remote-9',
    });
    clientMocks.sendDiagnostics.mockResolvedValue({
      destination: 'dev',
      report_code: null,
      recording: 'recorded',
    });
    diagnosticDialog.value = { anchor: null, context: null };

    render(<DiagnosticDialog />, host);
    let sendBtn!: HTMLButtonElement;
    await vi.waitFor(() => {
      const btn = Array.from(host.querySelectorAll('.surface-foot button')).find(
        (b) => b.textContent?.trim() === 'Send',
      ) as HTMLButtonElement | undefined;
      expect(btn?.disabled).toBe(false);
      sendBtn = btn!;
    });
    sendBtn.click();

    await vi.waitFor(() => {
      expect(clientMocks.sendDiagnostics).toHaveBeenCalledWith(
        {
          destination: { kind: 'workspace', workspace: 'dev' },
          context: null,
          note: null,
        },
        'pairing-remote-9',
      );
    });
  });

  it('shows the server failure reason without a raw status code prefix and stays retryable when unchanged', async () => {
    clientMocks.diagnosticOptions.mockResolvedValue({
      destinations: [
        {
          destination: { kind: 'workspace', workspace: 'dev' },
          label: 'dev',
          consent: 'Plaintext diagnostic bundle to dev',
          unavailable: null,
        },
      ],
      unreachable_gateways: [],
      note_max_chars: 1000,
      note_consent: 'Your note is included.',
    });
    const reason = 'Could not prepare the diagnostic bundle: the workspace engine timed out while collecting the diagnostic snapshot.';
    clientMocks.sendDiagnostics.mockRejectedValue(
      new ApiError(503, reason, { error: reason, changed: false }),
    );
    diagnosticDialog.value = { anchor: null, context: null };

    render(<DiagnosticDialog />, host);
    let sendBtn!: HTMLButtonElement;
    await vi.waitFor(() => {
      const btn = Array.from(host.querySelectorAll('.surface-foot button')).find(
        (b) => b.textContent?.trim() === 'Send',
      ) as HTMLButtonElement | undefined;
      expect(btn?.disabled).toBe(false);
      sendBtn = btn!;
    });
    sendBtn.click();

    await vi.waitFor(() => {
      const alertText = host.querySelector('[role="alert"]')?.textContent ?? '';
      expect(alertText).toBe(reason);
      expect(alertText).not.toMatch(/^503\b/);
    });
    expect(sendBtn.disabled).toBe(false);
  });
});
