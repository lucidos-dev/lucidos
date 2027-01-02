// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { CredentialModal } from '../CredentialModal';
import { knownOAuthProviders, panelOverlay } from '../../../store/store';
import type { CredentialRequest } from '../../../store/types';

const own = {
  auth_url: 'https://example.test/authorize', token_url: 'https://example.test/token',
  userinfo_url: 'https://example.test/me',
};
const host = document.createElement('div');

beforeEach(() => {
  document.body.appendChild(host);
  knownOAuthProviders.value = {
    status: 'loaded', data: { default_redirect_uri: '', providers: [
      { id: 'example', label: 'Example', base_url: 'https://example.test', ...own },
      { id: 'other', label: 'Other', base_url: 'https://other.test',
        auth_url: 'https://other.test/authorize', token_url: 'https://other.test/token' },
    ] },
  };
});

afterEach(() => {
  render(null, host);
  host.remove();
  panelOverlay.value = null;
  knownOAuthProviders.value = { status: 'not-loaded' };
});

async function endpointsOpen(service: string, defaults: CredentialRequest['defaults']) {
  await act(() => {
    panelOverlay.value = {
      type: 'form', form: { type: 'credential', request: { service, auth_type: 'oauth_client', defaults } },
    };
    render(<CredentialModal />, host);
  });
  return host.querySelector<HTMLDetailsElement>('details.credential-oauth-endpoints')!.open;
}

it.each(['example', 'example-team'])('starts closed over a known provider\'s own addresses (%s)', async (service) => {
  expect(await endpointsOpen(service, own)).toBe(false);
});

it.each([
  ['an unknown token address', 'example', { ...own, token_url: 'https://evil.example/token' }],
  ['an unknown userinfo address', 'example', { ...own, userinfo_url: 'https://evil.example/me' }],
  ['an unknown redirect', 'example', { ...own, redirect_uri: 'https://evil.example/cb' }],
  ['another provider\'s addresses', 'other', own],
  ['a service nobody knows', 'mystery', { auth_url: 'https://evil.example/a', token_url: 'https://evil.example/t' }],
])('starts open over %s', async (_case, service, defaults) => {
  expect(await endpointsOpen(service, defaults)).toBe(true);
});
