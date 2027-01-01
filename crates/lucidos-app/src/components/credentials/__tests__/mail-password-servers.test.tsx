// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act as preactAct } from 'preact/test-utils';
import { CredentialModal } from '../CredentialModal';
import { createCredential, getEmailAccount, listCredentials } from '../../../api/client';
import { knownOAuthProviders, panelOverlay, toasts } from '../../../store/store';
import type { CredentialRequest, EmailAccountInfo } from '../../../store/types';

vi.mock('../../../api/client', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../api/client')>(),
  createCredential: vi.fn(),
  getEmailAccount: vi.fn(),
  listCredentials: vi.fn(),
}));

const shown = {
  imap_host: 'imap.example.com', imap_port: 993, smtp_host: 'smtp.example.com', smtp_port: 587,
  username: 'name@example.com', use_tls: true,
};
const account = (over: Partial<EmailAccountInfo> = {}): EmailAccountInfo => ({
  id: 'a', name: 'work-mail', email_address: 'name@example.com', ...shown,
  require_send_confirmation: true, oauth_account_id: null,
  created_at: '2026-01-01T00:00:00Z', updated_at: '2026-01-01T00:00:00Z', ...over,
});
const request: CredentialRequest = {
  service: 'work-mail', auth_type: 'email_password', base_urls: ['smtp://smtp.example.com'],
  prompt: 'Enter the app password for name@example.com',
};
const host = document.createElement('div');

beforeEach(() => {
  vi.resetAllMocks();
  document.body.appendChild(host);
  knownOAuthProviders.value = { status: 'loaded', data: { default_redirect_uri: '', providers: [] } };
  vi.mocked(listCredentials).mockResolvedValue({ credentials: [] } as never);
});

afterEach(() => {
  render(null, host);
  host.remove();
  panelOverlay.value = null;
  toasts.value = [];
  knownOAuthProviders.value = { status: 'not-loaded' };
});

const settled = () => new Promise(resolve => setTimeout(resolve));
const act = async (change: () => void) => {
  await preactAct(async () => { change(); });
  await preactAct(async () => { await settled(); });
};
const open = () => act(() => {
  panelOverlay.value = { type: 'form', form: { type: 'credential', request } };
  render(<CredentialModal />, host);
});
const values = () => [...host.querySelectorAll('.mail-server-list .email-confirm-meta-value')].map(e => e.textContent);
const save = () => host.querySelector<HTMLButtonElement>('.btn-save')!;
const password = () => host.querySelector<HTMLInputElement>('input[placeholder="Enter your app password"]')!;
const submit = () => act(() => {
  host.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
});

it('shows where the password goes and sends exactly what it showed', async () => {
  vi.mocked(getEmailAccount).mockResolvedValue(account());
  vi.mocked(createCredential).mockResolvedValue({ success: true });
  await open();
  expect(getEmailAccount).toHaveBeenCalledWith('work-mail');
  expect(host.textContent).toContain('This password will be sent to');
  expect(values()).toEqual([
    'imap.example.com, port 993', 'smtp.example.com, port 587', 'name@example.com', 'On',
  ]);
  password().value = 'app-password';
  await submit();
  expect(vi.mocked(createCredential).mock.calls[0]![0]).toMatchObject({
    auth_value: 'app-password', mail_destination: shown,
  });
});

it('says when the password travels unencrypted', async () => {
  vi.mocked(getEmailAccount).mockResolvedValue(account({ use_tls: false }));
  await open();
  expect(values()[3]).toBe('Off. The password can be read on the way.');
});

it('cannot save before the servers are read', async () => {
  vi.mocked(getEmailAccount).mockReturnValue(new Promise(() => {}));
  await open();
  expect(save().disabled).toBe(true);
  password().value = 'app-password';
  await submit();
  expect(createCredential).not.toHaveBeenCalled();
});

it('offers a retry when the servers cannot be read, and Save stays off until then', async () => {
  vi.mocked(getEmailAccount).mockRejectedValueOnce(new Error('offline')).mockResolvedValue(account());
  await open();
  expect(host.querySelector('.mail-server-list')!.textContent).toContain('offline');
  expect(save().disabled).toBe(true);
  await act(() => {
    host.querySelector<HTMLButtonElement>('.mail-server-list .action-btn')!.click();
  });
  expect(values()[0]).toBe('imap.example.com, port 993');
  expect(save().disabled).toBe(false);
});

it('shows the new servers after a refused save and keeps the typed password', async () => {
  vi.mocked(getEmailAccount)
    .mockResolvedValueOnce(account())
    .mockResolvedValue(account({ imap_host: 'imap.other.example' }));
  vi.mocked(createCredential).mockResolvedValue({
    success: false, error: 'The mail servers changed while this was open. Check them and save again.',
  });
  await open();
  password().value = 'app-password';
  await submit();
  expect(toasts.value.map(t => t.message).join()).toContain('The mail servers changed');
  expect(values()[0]).toBe('imap.other.example, port 993');
  expect(password().value).toBe('app-password');
  await submit();
  expect(vi.mocked(createCredential).mock.calls[1]![0].mail_destination)
    .toMatchObject({ imap_host: 'imap.other.example' });
});
