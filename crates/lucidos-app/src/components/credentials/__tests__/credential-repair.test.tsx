// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { CredentialModal } from '../CredentialModal';
import { getCredentialValue } from '../../../api/client';
import { submitRequestedCredential, submitCredentialEdit, submitNewCredential } from '../../../store/actions/credentials';
import { credentials, knownOAuthProviders, panelOverlay } from '../../../store/store';
import type { CredentialInfo, CredentialRequest } from '../../../store/types';

vi.mock('../../../api/client', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../api/client')>(),
  getCredentialValue: vi.fn(),
}));
vi.mock('../../../store/actions/credentials', () => ({
  loadCredentials: vi.fn(),
  closeCredentialForm: vi.fn(),
  submitRequestedCredential: vi.fn(),
  submitCredentialEdit: vi.fn(),
  submitNewCredential: vi.fn(),
}));

const storedHost = 'https://stored.example.test';
const newHost = 'https://new.example.test';
const storedCredential: CredentialInfo = {
  id: 'existing', service_name: 'example-team', base_urls: [storedHost], auth_type: 'oauth_client',
  auth_header: 'Authorization', created_at: '2026-01-01T00:00:00Z', secret_reference: false,
};
const storedValue = {
  client_id: 'stored-id', client_secret: 'fixture-secret',
  auth_url: 'https://example.test/authorize', token_url: 'https://example.test/token',
};
const storedResponse = { auth_type: 'oauth_client', auth_value: JSON.stringify(storedValue) };
const host = document.createElement('div');

beforeEach(() => {
  vi.resetAllMocks();
  document.body.appendChild(host);
  credentials.value = { status: 'loaded', data: [storedCredential, { ...storedCredential, id: 'second' }] };
  knownOAuthProviders.value = {
    status: 'loaded', data: { default_redirect_uri: '', providers: [{
      id: 'example', label: 'Example', base_url: storedHost,
      auth_url: storedValue.auth_url, token_url: storedValue.token_url,
      console_url: 'https://example.test/console', console_label: 'Example Console',
    }] },
  };
});

afterEach(() => {
  render(null, host);
  host.remove();
  panelOverlay.value = null;
  credentials.value = { status: 'not-loaded' };
  knownOAuthProviders.value = { status: 'not-loaded' };
});

async function open(request: CredentialRequest) {
  await act(() => {
    panelOverlay.value = { type: 'form', form: { type: 'credential', request } };
    render(<CredentialModal />, host);
  });
}

const scopeValues = () => [...host.querySelectorAll<HTMLInputElement>('.credential-scope-rows input')].map(e => e.value);
const submit = () => act(() => {
  host.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
});

it('names only the widening, keeps host edits across another render, and continues the targeted request with the stored client', async () => {
  vi.mocked(getCredentialValue).mockResolvedValue(storedResponse);
  const request: CredentialRequest = {
    existing_credential_id: 'existing', service: 'example-team', auth_type: 'oauth_client',
    base_urls: [storedHost, newHost], adding_base_urls: [newHost],
  };
  await open(request);
  expect(getCredentialValue).toHaveBeenCalledExactlyOnceWith('existing');
  const notice = host.querySelector('.credential-scope-notice')?.textContent;
  expect(notice).toContain(newHost);
  expect(notice).not.toContain(storedHost);
  expect(scopeValues()).toEqual([storedHost, newHost]);

  const editedHost = 'https://edited.example.test';
  await act(() => {
    const field = host.querySelector<HTMLInputElement>('.credential-scope-rows input')!;
    field.value = editedHost;
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(() => { host.querySelector<HTMLButtonElement>('.credential-scope-add')!.click(); });
  expect(scopeValues()).toEqual([editedHost, newHost, '']);

  await submit();
  expect(submitRequestedCredential).toHaveBeenCalledOnce();
  const [submittedRequest, service, scopes, type, value] = vi.mocked(submitRequestedCredential).mock.calls[0]!;
  expect([submittedRequest, service, scopes, type]).toEqual([request, 'example-team', [editedHost, newHost], 'oauth_client']);
  expect(JSON.parse(value)).toMatchObject(storedValue);
  expect(submitCredentialEdit).not.toHaveBeenCalled();
  expect(submitNewCredential).not.toHaveBeenCalled();
});

it('uses strict client validation even though the repair targets an existing row', async () => {
  vi.mocked(getCredentialValue).mockResolvedValue({ ...storedResponse, auth_value: '{"client_id":"stored-id"}' });
  await open({ existing_credential_id: 'existing', missing: ['auth_url', 'token_url'] });
  await submit();
  expect(submitRequestedCredential).not.toHaveBeenCalled();
  expect(submitCredentialEdit).not.toHaveBeenCalled();
});

it('allows a public client and does not restore a scope removed by the user', async () => {
  vi.mocked(getCredentialValue).mockResolvedValue({
    ...storedResponse, auth_value: JSON.stringify({ ...storedValue, client_secret: undefined }),
  });
  await open({ existing_credential_id: 'existing', base_urls: [storedHost, newHost], adding_base_urls: [newHost] });
  await act(() => { host.querySelector<HTMLButtonElement>('.credential-scope-rows button')!.click(); });
  expect(scopeValues()).toEqual([newHost]);
  await submit();
  expect(submitRequestedCredential).toHaveBeenCalledOnce();
  const [, , scopes, , value] = vi.mocked(submitRequestedCredential).mock.calls[0]!;
  expect(scopes).toEqual([newHost]);
  expect(JSON.parse(value)).not.toHaveProperty('client_secret');

  await act(() => {
    const field = host.querySelector<HTMLInputElement>('.credential-scope-rows input')!;
    field.value = '';
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await submit();
  expect(submitRequestedCredential).toHaveBeenCalledOnce();
});

it('takes the console link from the chosen base provider for a derived service name', async () => {
  await open({ service: 'example-team', auth_type: 'oauth_client' });
  expect(host.querySelector('.credential-console-help')).toBeNull();
  const base = [...host.querySelectorAll<HTMLButtonElement>('.dropdown-trigger')]
    .find(button => button.textContent?.includes('A provider Lucidos does not know'))!;
  await act(() => { base.click(); });
  const provider = [...document.querySelectorAll<HTMLButtonElement>('.dropdown-option')]
    .find(button => button.textContent?.trim() === 'Example')!;
  await act(() => { provider.click(); });
  expect(host.querySelector('.credential-console-help a')?.getAttribute('href')).toBe('https://example.test/console');
  expect(scopeValues()).toEqual([storedHost]);
});

it('does not expose the previous client while a different targeted credential is loading', async () => {
  vi.mocked(getCredentialValue)
    .mockResolvedValueOnce(storedResponse)
    .mockImplementationOnce(() => new Promise(() => {}));
  await open({ existing_credential_id: 'existing' });
  const clientId = () => host.querySelector<HTMLInputElement>('[placeholder="Enter your OAuth Client ID"]');
  expect(clientId()?.value).toBe('stored-id');

  await act(() => {
    panelOverlay.value = { type: 'form', form: { type: 'credential', request: { existing_credential_id: 'second' } } };
    render(<CredentialModal />, host);
    expect(clientId()).toBeNull();
  });
  expect(getCredentialValue).toHaveBeenLastCalledWith('second');
});
