// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { approvalPrompt, resetApprovalKeyForTest } from '../../store/approvalKey';
import { ApprovalOobModal } from './ApprovalOobModal';

describe('ApprovalOobModal', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    resetApprovalKeyForTest();
    host = document.createElement('div');
    document.body.appendChild(host);
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    resetApprovalKeyForTest();
  });

  it('renders passkey recovery options with primary action last and wires callbacks', () => {
    const retryWebAuthn = vi.fn();
    const useOobCode = vi.fn();
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'webauthn',
      mode: 'enroll',
      errorMessage: 'Passkey setup did not complete.',
      busy: false,
      retryWebAuthn,
      useOobCode,
      cancel,
    };

    render(<ApprovalOobModal />, host);

    expect(host.textContent).toContain(
      'Setting up a passkey also requires that code once, then lets future sessions verify with your passkey.',
    );
    const errorEl = host.querySelector('[data-role="approval-webauthn-error"]');
    expect(errorEl?.textContent).toBe('Passkey setup did not complete.');

    const buttons = Array.from(host.querySelectorAll('.surface-foot button'));
    expect(buttons.map((b) => b.textContent?.trim())).toEqual([
      'Cancel',
      'Use confirmation code',
      'Set up passkey',
    ]);

    (host.querySelector('[data-role="approval-webauthn-continue"]') as HTMLButtonElement).click();
    (host.querySelector('[data-role="approval-webauthn-oob"]') as HTMLButtonElement).click();
    (host.querySelector('[data-role="approval-webauthn-cancel"]') as HTMLButtonElement).click();

    expect(retryWebAuthn).toHaveBeenCalledTimes(1);
    expect(useOobCode).toHaveBeenCalledTimes(1);
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it('keeps cancel clickable while busy and renders assert label', () => {
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'webauthn',
      mode: 'assert',
      errorMessage: null,
      busy: true,
      retryWebAuthn: vi.fn(),
      useOobCode: vi.fn(),
      cancel,
    };

    render(<ApprovalOobModal />, host);

    const continueBtn = host.querySelector('[data-role="approval-webauthn-continue"]') as HTMLButtonElement;
    const oobBtn = host.querySelector('[data-role="approval-webauthn-oob"]') as HTMLButtonElement;
    const cancelBtn = host.querySelector('[data-role="approval-webauthn-cancel"]') as HTMLButtonElement;

    expect(continueBtn.disabled).toBe(true);
    expect(continueBtn.textContent?.trim()).toBe('Waiting…');
    expect(oobBtn.disabled).toBe(true);
    expect(cancelBtn.disabled).toBe(false);
    cancelBtn.click();
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it('renders the 8-digit OOB confirmation prompt', () => {
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'oob',
      confirmationId: 'oob_1',
      code: '1234-5678',
      expiresInSecs: 300,
      cancel,
    };

    render(<ApprovalOobModal />, host);

    expect(host.textContent).toContain('lucidos approvals confirm 1234-5678');
    (host.querySelector('[data-role="approval-oob-cancel"]') as HTMLButtonElement).click();
    expect(cancel).toHaveBeenCalledTimes(1);
  });
});
