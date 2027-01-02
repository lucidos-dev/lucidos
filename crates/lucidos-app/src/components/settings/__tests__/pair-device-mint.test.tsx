// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { PairDeviceSection } from '../PairDeviceSection';
import { mintPairingCode, type PairingCode } from '../../../api/client/pairing';

vi.mock('../../../api/client/pairing', () => ({ mintPairingCode: vi.fn() }));

let host: HTMLDivElement;
const origin = 'https://gateway.example.test';
const pairUrl = `${origin}/pair?code=12345678`;
const svg = '<svg xmlns="http://www.w3.org/2000/svg"><rect/></svg>';
const reply = { code: '12345678', expires_in_secs: 300, pair_url: pairUrl, qr_svg: svg, unsigned: false };

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(0);
  vi.mocked(mintPairingCode).mockReset();
  vi.stubGlobal('navigator', { clipboard: undefined });
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function mintButton() {
  const button = Array.from(host.querySelectorAll('button'))
    .find(button => button.textContent === 'Create a pairing code');
  if (!button) throw new Error('No create-pairing-code button');
  return button;
}

it('waits for address resolution before minting the QR for that address', async () => {
  vi.mocked(mintPairingCode).mockResolvedValue(reply);
  act(() => render(<PairDeviceSection canMint target={{ kind: 'resolving' }} />, host));
  expect(mintButton().disabled).toBe(true);
  mintButton().click();
  expect(mintPairingCode).not.toHaveBeenCalled();

  act(() => render(<PairDeviceSection canMint target={{ kind: 'origin', url: origin }} />, host));
  expect(mintButton().disabled).toBe(false);
  await act(async () => mintButton().click());
  expect(mintPairingCode).toHaveBeenCalledExactlyOnceWith(origin, null);
  const qr = host.querySelector('.add-device-card-qr');
  expect(qr?.querySelector('img')?.src).toBe(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`);
  expect(qr?.querySelector('svg')).toBeNull();
  expect(host.textContent).toContain(pairUrl);
  expect(host.querySelector(`a[href="${pairUrl}"]`)).toBeNull();
  expect(host.textContent).toContain(reply.code);
  expect(host.querySelector('[aria-label^="Copy the pairing"]')).toBeNull();
});

it('starts the full countdown when the mint reply lands and catches up on tab return', async () => {
  let land!: (value: PairingCode) => void;
  vi.mocked(mintPairingCode).mockReturnValue(new Promise(resolve => { land = resolve; }));
  act(() => render(<PairDeviceSection canMint target={{ kind: 'origin', url: origin }} />, host));
  act(() => mintButton().click());
  vi.setSystemTime(4_000);
  await act(async () => land(reply));
  expect(host.textContent).toContain('Expires in 5:00');

  vi.setSystemTime(304_000);
  expect(host.textContent).toContain('Expires in 5:00');
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  try {
    act(() => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(host.textContent).toContain('This code has expired');
    expect(host.textContent).not.toContain(pairUrl);
  } finally {
    visibility.mockRestore();
  }
});
