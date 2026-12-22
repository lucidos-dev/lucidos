import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';

import { pairDesktopWindow, redeemPairingCode } from './pairing';
import { isTauri } from '../../utils/platform';
import { invoke, rememberDesktopPairing } from '../../utils/tauri';

vi.mock('../../utils/platform', () => ({ isTauri: vi.fn() }));
vi.mock('../../utils/tauri', () => ({ invoke: vi.fn(), rememberDesktopPairing: vi.fn() }));

const mockIsTauri = vi.mocked(isTauri);
const mockInvoke = vi.mocked(invoke);

function okFetch() {
  return vi.fn().mockResolvedValue(new Response(JSON.stringify({ paired: true }), { status: 200 }));
}

describe('redeemPairingCode', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('posts the code same-origin, so the HttpOnly cookie lands in this jar', async () => {
    const fetchMock = okFetch();
    vi.stubGlobal('fetch', fetchMock);
    await redeemPairingCode('12345678', 'My iPhone');
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('/~/api/v1/auth/pair');
    expect(init.credentials).toBe('same-origin');
    expect(JSON.parse(init.body)).toEqual({ code: '12345678', label: 'My iPhone' });
  });

  it('rejects with the gateway\'s own sentence, not its status text', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: 'that pairing code is not valid or has expired' }), {
          status: 400,
        }),
      ),
    );
    await expect(redeemPairingCode('00000000')).rejects.toThrow(/not valid or has expired/);
  });

  it('waits for a paired device\'s Allow, presenting the code again', async () => {
    vi.useFakeTimers();
    try {
      const waiting = () => new Response(JSON.stringify({ awaiting_owner: true }), { status: 202 });
      const fetchMock = vi.fn()
        .mockResolvedValueOnce(waiting())
        .mockResolvedValueOnce(new Response(JSON.stringify({ paired: true }), { status: 200 }));
      vi.stubGlobal('fetch', fetchMock);
      const onWaiting = vi.fn();
      const paired = redeemPairingCode('12345678', 'My iPhone', onWaiting);
      await vi.runAllTimersAsync();
      await paired;
      expect(onWaiting).toHaveBeenCalledTimes(1);
      expect(fetchMock).toHaveBeenCalledTimes(2);
      expect(JSON.parse(fetchMock.mock.calls[1][1].body).code).toBe('12345678');
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('pairDesktopWindow', () => {
  beforeEach(() => {
    mockIsTauri.mockReset();
    mockInvoke.mockReset();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('hands the gateway renewal back to the desktop after redeem', async () => {
    mockIsTauri.mockReturnValue(true);
    mockInvoke.mockResolvedValue({ code: '12345678' });
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({
      paired: true, device_id: 'desktop', renewal_token: 'fixture',
    })));
    await pairDesktopWindow();
    expect(rememberDesktopPairing).toHaveBeenCalledWith('desktop', 'fixture');
  });

  it('mints through the Rust side and redeems in the page', async () => {
    mockIsTauri.mockReturnValue(true);
    mockInvoke.mockResolvedValue({ code: '12345678', expires_in_secs: 300 });
    const fetchMock = okFetch();
    vi.stubGlobal('fetch', fetchMock);

    await pairDesktopWindow();

    expect(mockInvoke).toHaveBeenCalledWith('mint_pairing_code');
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('/~/api/v1/auth/pair');
    expect(JSON.parse(init.body)).toEqual({ code: '12345678', label: 'Lucidos desktop' });
  });

  it('rejects off Tauri without reaching for a bridge that is not there', async () => {
    mockIsTauri.mockReturnValue(false);
    const fetchMock = okFetch();
    vi.stubGlobal('fetch', fetchMock);
    await expect(pairDesktopWindow()).rejects.toThrow(/desktop app/);
    expect(mockInvoke).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('never posts an empty code when the mint came back without one', async () => {
    mockIsTauri.mockReturnValue(true);
    const fetchMock = okFetch();
    vi.stubGlobal('fetch', fetchMock);
    for (const minted of [{}, { code: '' }, { code: '   ' }, null]) {
      mockInvoke.mockResolvedValue(minted);
      await expect(pairDesktopWindow()).rejects.toThrow(/no pairing code/);
    }
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('surfaces a refused mint rather than falling silent', async () => {
    mockIsTauri.mockReturnValue(true);
    mockInvoke.mockRejectedValue(new Error('the gateway on port 5252 did not mint a pairing code'));
    vi.stubGlobal('fetch', okFetch());
    await expect(pairDesktopWindow()).rejects.toThrow(/did not mint/);
  });
});
