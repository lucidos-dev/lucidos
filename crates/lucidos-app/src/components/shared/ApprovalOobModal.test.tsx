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

    expect(host.textContent).toContain('Set up passkey (step 1 of 2)');
    expect(host.textContent).toContain('Create a passkey on this device.');
    expect(host.textContent).toContain(
      'Then confirm a one-time code on the host or another confirmed device.',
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

  it.each([
    ['session', 'Confirm approval session', 'Confirm this browser session once to approve permission requests.'],
    ['passkey-enrollment', 'Activate passkey (step 2 of 2)', 'You created a passkey on this device.'],
  ] as const)('renders the OOB confirmation prompt for %s', (purpose, title, copy) => {
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'oob',
      purpose,
      confirmationId: 'oob_1',
      code: '1234-5678',
      expiresInSecs: 300,
      cancel,
    };

    render(<ApprovalOobModal />, host);

    expect(host.textContent).toContain(title);
    expect(host.textContent).toContain(copy);
    expect(host.textContent).toContain('Settings → Devices');
    const activationCopy = 'Confirm this one-time code to activate your passkey and this browser session.';
    if (purpose === 'passkey-enrollment') {
      expect(host.textContent).toContain(activationCopy);
      expect(host.textContent).toContain('Future sessions only need your passkey.');
    } else {
      expect(host.textContent).not.toContain(activationCopy);
    }
    expect(host.textContent).toContain('lucidos approvals confirm 1234-5678');
    (host.querySelector('[data-role="approval-oob-cancel"]') as HTMLButtonElement).click();
    expect(cancel).toHaveBeenCalledTimes(1);
  });
});
