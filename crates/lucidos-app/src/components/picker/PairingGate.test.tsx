// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { PairingGate } from './PairingGate';
import { dismissBootSplash, handOverBootOwnership } from '../../utils/bootSplash';
import { resetPairingCodeSeedForTest } from '../../utils/pairingCodeSeed';

vi.mock('../../utils/bootSplash', async (original) => ({
  ...await original<typeof import('../../utils/bootSplash')>(),
  dismissBootSplash: vi.fn(),
  handOverBootOwnership: vi.fn(),
}));

const spinnerDelay = vi.hoisted(() => ({ held: false }));
vi.mock('../../hooks/useDelayedLoading', async (original) => {
  const actual = await original<typeof import('../../hooks/useDelayedLoading')>();
  return {
    ...actual,
    useDelayedFlag: (active: boolean, delayMs?: number) => actual.useDelayedFlag(active, delayMs) && !spinnerDelay.held,
  };
});

const secret = 'ldp_abcdefghijklmnopqrstuvwxyz';
const rejection = 'That pairing secret is invalid, expired or already used. Create a new pairing code and try again.';
const container = document.createElement('div');
const fetchMock = vi.fn();

beforeEach(async () => {
  document.body.append(container);
  vi.stubGlobal('fetch', fetchMock);
  fetchMock.mockResolvedValueOnce(Response.json({ paired: false }));
  await act(async () => render(<PairingGate><div /></PairingGate>, container));
});

afterEach(() => {
  act(() => render(null, container));
  container.remove();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  fetchMock.mockReset();
  resetPairingCodeSeedForTest();
  localStorage.clear();
  history.replaceState(null, '', '/');
  spinnerDelay.held = false;
});

it.each(['focusin', 'click'])('moves an interior caret to the last digit on %s', async (event) => {
  const code = container.querySelector<HTMLInputElement>('#pairing-code')!;
  await act(async () => {
    code.value = '1234';
    code.dispatchEvent(new Event('input', { bubbles: true }));
  });
  code.setSelectionRange(1, 1);
  code.dispatchEvent(new Event(event));
  expect(code.selectionStart).toBe(4);
  expect(code.selectionEnd).toBe(4);
});

it('renders the picker rather than an unusable form when the session probe fails', async () => {
  act(() => render(null, container));
  fetchMock.mockRejectedValueOnce(new Error('gateway unavailable'));
  await act(async () => render(<PairingGate><div>Workspace picker</div></PairingGate>, container));
  await vi.waitFor(() => expect(container.textContent).toBe('Workspace picker'));
  expect(container.querySelector('form')).toBeNull();
});

it('redeems a launch code once before showing the form, then shows the expiry refusal', async () => {
  act(() => render(null, container));
  vi.mocked(dismissBootSplash).mockClear();
  vi.mocked(handOverBootOwnership).mockClear();
  resetPairingCodeSeedForTest();
  spinnerDelay.held = true;
  history.replaceState(null, '', '/~/#pair=12345678');
  let rejectCode!: (response: Response) => void;
  fetchMock.mockResolvedValueOnce(Response.json({ paired: false }));
  fetchMock.mockImplementationOnce(() => new Promise<Response>(resolve => { rejectCode = resolve; }));
  await act(async () => render(<PairingGate><div /></PairingGate>, container));
  await vi.waitFor(() => expect(fetchMock).toHaveBeenLastCalledWith('/~/api/v1/auth/pair', expect.objectContaining({
    method: 'POST',
    body: expect.stringContaining('12345678'),
  })));
  expect(handOverBootOwnership).toHaveBeenCalledOnce();
  expect(dismissBootSplash).not.toHaveBeenCalled();
  expect(container.querySelector('form')).toBeNull();
  await act(async () => rejectCode(Response.json({ error: 'Code expired.' }, { status: 400 })));
  await vi.waitFor(() => {
    expect(container.querySelector('[role="alert"]')?.textContent).toBe('Code expired.');
    expect(dismissBootSplash).toHaveBeenCalledOnce();
  });
  expect(fetchMock).toHaveBeenCalledTimes(3);
});

async function submitSecret(text: string) {
  const input = container.querySelector<HTMLInputElement>('#pairing-secret')!;
  const label = container.querySelector<HTMLInputElement>('#pairing-label')!;
  const button = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  await act(async () => {
    input.value = text;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    label.value = 'Test browser';
    label.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(button.disabled).toBe(false);
  await act(async () => button.click());
}

it.each([
  ['bare secret', ` ${secret}\n`],
  ['fragment link', `https://example.test/~/#pair=${secret}`],
  ['query link', `https://example.test/~/?pair=${secret}`],
])('redeems a pasted %s against the current gateway', async (_kind, text) => {
  fetchMock.mockResolvedValueOnce(Response.json({ error: rejection }, { status: 400 }));
  await submitSecret(text);
  await vi.waitFor(() => expect(container.querySelector('[role="alert"]')?.textContent).toBe(rejection));
  expect(fetchMock).toHaveBeenCalledTimes(2);
  const [url, init] = fetchMock.mock.lastCall!;
  expect(url).toBe('/~/api/v1/auth/pair');
  expect(init.method).toBe('POST');
  expect(JSON.parse(init.body)).toEqual({
    code: secret,
    label: 'Test browser',
    approval_key: { approval_key_id: expect.stringMatching(/^ak_/), public_key_spki: expect.any(String) },
  });
});

it.each(['12345678', 'https://example.test/~/?pair=12345678'])(
  'leaves the short-code policy to the gateway for %s',
  async (text) => {
    const error = 'A typed code works only on the local network or tailnet.';
    fetchMock.mockResolvedValueOnce(Response.json({ error }, { status: 400 }));
    await submitSecret(text);
    await vi.waitFor(() => {
      expect(container.querySelector('[role="alert"]')?.textContent).toBe(error);
    });
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock).toHaveBeenLastCalledWith('/~/api/v1/auth/pair', expect.objectContaining({
      method: 'POST',
      body: JSON.stringify({ code: '12345678', label: 'Test browser' }),
    }));
  },
);

it('shows an error without making a redemption request for a malformed secret', async () => {
  await submitSecret('ldp_invalid');
  expect(fetchMock).toHaveBeenCalledTimes(1);
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Paste a valid pairing secret or pairing link.',
  );
});

it('uses the short code when it is entered after an invalid paste', async () => {
  await submitSecret('ldp_invalid');
  const code = container.querySelector<HTMLInputElement>('#pairing-code')!;
  const button = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  fetchMock.mockResolvedValueOnce(Response.json({ error: 'Code expired.' }, { status: 400 }));
  await act(async () => {
    code.value = '12345678';
    code.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => button.click());
  await vi.waitFor(() => expect(fetchMock).toHaveBeenLastCalledWith('/~/api/v1/auth/pair', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ code: '12345678', label: 'Test browser' }),
  })));
});
