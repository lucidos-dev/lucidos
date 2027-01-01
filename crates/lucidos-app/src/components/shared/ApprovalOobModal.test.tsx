// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { approvalPrompt, resetApprovalKeyForTest } from '../../store/approvalKey';
import { copyToClipboard } from '../../utils/clipboard';
import { ApprovalOobModal } from './ApprovalOobModal';

vi.mock('../../utils/clipboard', () => ({ copyToClipboard: vi.fn() }));

describe('ApprovalOobModal', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    resetApprovalKeyForTest();
    vi.mocked(copyToClipboard).mockClear();
    host = document.createElement('div');
    document.body.appendChild(host);
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    resetApprovalKeyForTest();
  });

  it('renders passkey recovery options with Close primary and wires callbacks', () => {
    const useCode = vi.fn();
    const useSessionCode = vi.fn();
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'pair-again',
      errorMessage: 'Passkey setup did not complete.',
      busy: false,
      useCode,
      useSessionCode,
      cancel,
    };

    render(<ApprovalOobModal />, host);

    expect(host.textContent).toContain("This device can't approve yet");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe('Passkey setup did not complete.');
    const buttons = [...host.querySelectorAll<HTMLButtonElement>('.surface-foot button')];
    expect(buttons.map(button => button.textContent)).toEqual(['Use a code', 'Use a session code', 'Close']);
    buttons.forEach(button => button.click());
    expect(useCode).toHaveBeenCalledOnce();
    expect(useSessionCode).toHaveBeenCalledOnce();
    expect(cancel).toHaveBeenCalledOnce();
  });

  it('renders the passkey re-enrollment link in assert mode inside the dialog body', () => {
    const reEnrollPasskey = vi.fn();
    approvalPrompt.value = {
      kind: 'webauthn',
      errorMessage: 'Passkey verification did not complete.',
      busy: false,
      retryWebAuthn: vi.fn(),
      useOobCode: vi.fn(),
      reEnrollPasskey,
      cancel: vi.fn(),
    };

    render(<ApprovalOobModal />, host);

    const footerButtons = Array.from(host.querySelectorAll('.surface-foot button'));
    expect(footerButtons.map((b) => b.textContent?.trim())).toEqual([
      'Cancel',
      'Use confirmation code',
      'Verify with passkey',
    ]);

    const reEnrollBtn = host.querySelector(
      '.surface-body [data-role="approval-webauthn-reenroll"]',
    ) as HTMLButtonElement | null;
    expect(reEnrollBtn).not.toBeNull();
    expect(reEnrollBtn?.textContent?.trim()).toBe('Passkey missing? Set up a new passkey');
    expect(reEnrollBtn?.disabled).toBe(false);
    reEnrollBtn?.click();
    expect(reEnrollPasskey).toHaveBeenCalledTimes(1);
  });

  it('keeps cancel clickable while busy and renders assert label', () => {
    const cancel = vi.fn();
    approvalPrompt.value = {
      kind: 'webauthn',
      errorMessage: null,
      busy: true,
      retryWebAuthn: vi.fn(),
      useOobCode: vi.fn(),
      reEnrollPasskey: vi.fn(),
      cancel,
    };

    render(<ApprovalOobModal />, host);

    const continueBtn = host.querySelector('[data-role="approval-webauthn-continue"]') as HTMLButtonElement;
    const oobBtn = host.querySelector('[data-role="approval-webauthn-oob"]') as HTMLButtonElement;
    const cancelBtn = host.querySelector('[data-role="approval-webauthn-cancel"]') as HTMLButtonElement;
    const reEnrollBtn = host.querySelector('[data-role="approval-webauthn-reenroll"]') as HTMLButtonElement;

    expect(continueBtn.disabled).toBe(true);
    expect(continueBtn.textContent?.trim()).toBe('Waiting…');
    expect(oobBtn.disabled).toBe(true);
    expect(reEnrollBtn.disabled).toBe(true);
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
    const rows = [...host.querySelectorAll('.dialog-body code')].map((el) => el.textContent);
    expect(rows).toEqual(['1234-5678', 'lucidos approvals confirm 1234-5678']);
    host.querySelector<HTMLButtonElement>('[aria-label="Copy confirmation code"]')!.click();
    host.querySelector<HTMLButtonElement>('[aria-label="Copy confirmation command"]')!.click();
    expect(vi.mocked(copyToClipboard).mock.calls).toEqual(rows.map((text) => [text]));
    (host.querySelector('[data-role="approval-oob-cancel"]') as HTMLButtonElement).click();
    expect(cancel).toHaveBeenCalledTimes(1);
  });
});
