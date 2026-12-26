// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { PairingGate } from './PairingGate';
import { canUseWebAuthn } from '../../store/approvalKey';
import { resetIosShellForTest } from '../../utils/iosShell';
import { resetPairingCodeSeedForTest } from '../../utils/pairingCodeSeed';
import { installFakeIosShell, type FakeIosShell } from '../../utils/__tests__/fakeIosShell';

vi.mock('../../hooks/useDelayedLoading', async (original) => ({
  ...await original<typeof import('../../hooks/useDelayedLoading')>(),
  useDelayedFlag: () => false,
}));

const SECRET = 'ldp_abcdefghijklmnopqrstuvwxyz';
const REFUSAL = 'That pairing secret is invalid, expired or already used.';

let shell: FakeIosShell;
let host: HTMLElement;
const fetchMock = vi.fn();
const reload = vi.fn();

function storedText(): string {
  return [localStorage, sessionStorage]
    .flatMap((storage) => Object.keys(storage).map((key) => `${key}=${storage.getItem(key)}`))
    .join('\n');
}

function redemptions(): unknown[] {
  return fetchMock.mock.calls
    .filter(([url]) => url === '/~/api/v1/auth/pair')
    .map(([, init]) => JSON.parse(String(init.body)).code);
}

async function openGate(secret: string | null, answer: () => Response) {
  shell = installFakeIosShell(() => ({ type: 'pairing-secret', secret }));
  fetchMock.mockImplementation(async (url: string) =>
    url === '/~/api/v1/auth/session' ? Response.json({ paired: false }) : answer());
  await act(async () => render(<PairingGate reload={reload}><span>Workspace picker</span></PairingGate>, host));
}

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  resetIosShellForTest();
  resetPairingCodeSeedForTest();
  vi.stubGlobal('fetch', fetchMock);
  vi.stubGlobal('isSecureContext', true);
  vi.stubGlobal('PublicKeyCredential', class {});
  vi.stubGlobal('navigator', { ...navigator, standalone: true, credentials: {} });
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  shell.remove();
  vi.unstubAllGlobals();
  fetchMock.mockReset();
  reload.mockReset();
});

it('pairs with the secret the shell scanned, sets up no passkey and stores nothing', async () => {
  await openGate(SECRET, () => Response.json({ paired: true, approval_setup: true }));
  await vi.waitFor(() => expect(reload).toHaveBeenCalledOnce());
  expect(redemptions()).toEqual([SECRET]);
  expect(shell.posted).toEqual([{ type: 'pairing-secret-requested' }]);
  expect(storedText()).not.toContain('ldp_');
  expect(location.href).not.toContain('ldp_');
});

it('shows the form with the refusal when the secret is refused, and stores nothing', async () => {
  await openGate(SECRET, () => Response.json({ error: REFUSAL }, { status: 400 }));
  await vi.waitFor(() => expect(host.querySelector('[role="alert"]')?.textContent).toBe(REFUSAL));
  expect(host.textContent).toContain('came in with this launch');
  expect(host.innerHTML).not.toContain('ldp_');
  expect(redemptions()).toEqual([SECRET]);
  expect(storedText()).not.toContain('ldp_');
});

it('shows the plain form after a typed address, when the shell holds no secret', async () => {
  await openGate(null, () => Response.json({}));
  await vi.waitFor(() => expect(host.querySelector('#pairing-code')).not.toBeNull());
  expect(host.textContent).toContain('Here is where to get a code.');
  expect(redemptions()).toEqual([]);
});

it('offers no passkey in the shell, and still does outside it', () => {
  shell = installFakeIosShell();
  expect(canUseWebAuthn()).toBe(false);
  shell.remove();
  expect(canUseWebAuthn()).toBe(true);
});
