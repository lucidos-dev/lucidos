// @vitest-environment jsdom
// @ts-expect-error: Node APIs are available at runtime under Vitest.
import { webcrypto } from 'node:crypto';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { PairingGate } from './PairingGate';
import { ApprovalOobModal } from '../shared/ApprovalOobModal';
import { PairDeviceSection } from '../settings/PairDeviceSection';
import { mintPairingCode, redeemPairingCode } from '../../api/client/pairing';
import { approvalPrompt, ensureAttestedApprovalKey, fetchWithOwnerApproval, resetApprovalKeyForTest } from '../../store/approvalKey';
import { resetPairingCodeSeedForTest } from '../../utils/pairingCodeSeed';
import { showToast } from '../../store/store';

vi.mock('../../store/store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../store/store')>()),
  showToast: vi.fn(),
}));

const auth = '/~/api/v1/auth';
const keys = `${auth}/approval-keys`;
const secret = 'ldp_abcdefghijklmnopqrstuvwxyz';
const origin = 'https://gateway.example.test';
const challenge = 'AP8';
const credentialId = '-_8';
const oob = { confirmation_id: 'oob-1', code: '1234-5678', expires_in_secs: 300, listing_deferred: true };
const expiry = () => Math.floor(Date.now() / 1000) + 600;
const credential = {
  rawId: Uint8Array.of(251, 255).buffer,
  response: {
    clientDataJSON: Uint8Array.of(1).buffer,
    attestationObject: Uint8Array.of(2).buffer,
    authenticatorData: Uint8Array.of(3).buffer,
    signature: Uint8Array.of(4).buffer,
  },
};
const rePairTitle = "This device can't approve yet";
const setupTitle = 'Set up approvals on this device';
const timeoutCopy = 'Setup timed out. You can set up approvals from the workspace.';
const unsignedCopy = "This QR pairs the device, but it can't set up approvals. Pair from the Lucidos app, or verify this browser first.";
const create = vi.fn();
const get = vi.fn();
const reload = vi.fn();
const routes = vi.fn<(url: string, init: RequestInit) => Promise<Response>>();
let host: HTMLDivElement;
let enrolled: boolean;
let setupGrant: boolean;
let finishWithOob: boolean;
let signedMint: boolean;
let rejectMints: number;
let activeKey: KeyFields | null;
let redeemedKey: KeyFields | null;

type KeyFields = { approval_key_id: string; public_key_spki: string };

function fromBase64Url(value: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(value.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
}

function canonical(fields: string[]) {
  return new TextEncoder().encode(fields.map(field => `${new TextEncoder().encode(field).length}:${field}\n`).join(''));
}

async function verifies(key: KeyFields, signature: string, payload: Uint8Array<ArrayBuffer>) {
  const algo = { name: 'ECDSA', namedCurve: 'P-256', hash: 'SHA-256' };
  const publicKey = await webcrypto.subtle.importKey('spki', fromBase64Url(key.public_key_spki), algo, false, ['verify']);
  return webcrypto.subtle.verify(algo, publicKey, fromBase64Url(signature), payload);
}

function calls(path: string, method?: string) {
  return routes.mock.calls.filter(([url, init]) => url.split('?')[0] === `${auth}${path}` && (!method || init.method === method));
}

async function handle(url: string, init: RequestInit): Promise<Response> {
  const body = init.body ? JSON.parse(String(init.body)) : {};
  if (url === `${auth}/session`) return Response.json({ paired: false });
  if (url.startsWith(`${auth}/pairing-code`)) {
    const headers = new Headers(init.headers);
    if (headers.has('x-lucidos-approval-key-id')) {
      if (rejectMints > 0) {
        rejectMints--;
        return Response.json({ reason: 'approval_attestation_required', error: 'Stale key' }, { status: 403 });
      }
      const query = url.split('?')[1] ?? '';
      const digest = await webcrypto.subtle.digest('SHA-256', new TextEncoder().encode(query));
      const hex = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
      expect(activeKey).not.toBeNull();
      expect(headers.get('x-lucidos-approval-key-id')).toBe(activeKey!.approval_key_id);
      expect(headers.has('x-lucidos-approval-thread-id')).toBe(false);
      expect(await verifies(activeKey!, headers.get('x-lucidos-approval-signature')!, canonical([
        'lucidos/owner-approval/v1', 'pairing-mint', '', hex, 'mint', '', 'false',
        headers.get('x-lucidos-approval-nonce')!, headers.get('x-lucidos-approval-timestamp')!,
      ]))).toBe(true);
      signedMint = true;
    } else {
      signedMint = false;
    }
    return Response.json({ code: '12345678', expires_in_secs: 300, pair_url: `${origin}/~/#pair=${secret}`, qr_svg: '<svg/>' });
  }
  if (url === `${auth}/pair`) {
    redeemedKey = body.approval_key ?? null;
    return Response.json({ paired: true, approval_setup: setupGrant || (signedMint && !!redeemedKey) });
  }
  if (url === `${keys}/status`) return Response.json({ enrolled, credential_ids: enrolled ? [credentialId] : [] });
  if (url === `${keys}/webauthn/assert/options`) {
    activeKey = body;
    return Response.json({ challenge_id: 'assert', challenge, rp_id: 'gateway.example.test', allow_credentials: [credentialId] });
  }
  if (url === `${keys}/webauthn/assert/finish`) return Response.json({ approval_key_id: activeKey!.approval_key_id, expires_at: expiry() });
  if (url === `${keys}/webauthn/enroll/options`) {
    return Response.json({ challenge_id: 'enroll', challenge, rp_id: 'gateway.example.test', user_id: 'YQ', user_name: 'test', exclude_credentials: [] });
  }
  if (url === `${keys}/webauthn/enroll/finish`) {
    if (!body.pairing_grant_signature || finishWithOob) return Response.json({ enrolled: false, pending_oob: oob });
    expect(redeemedKey).not.toBeNull();
    expect(body.approval_key_id).toBe(redeemedKey!.approval_key_id);
    expect(body.approval_public_key_spki).toBe(redeemedKey!.public_key_spki);
    expect(body.credential_id).toBe(credentialId);
    expect(await verifies(redeemedKey!, body.pairing_grant_signature, canonical([
      'lucidos/pairing-setup/v1', challenge, credentialId,
    ]))).toBe(true);
    return Response.json({ enrolled: true, approval_key: { approval_key_id: body.approval_key_id, expires_at: expiry() }, pending_oob: null });
  }
  if (url === `${keys}/oob/request` && init.method === 'POST') {
    activeKey = body;
    return Response.json(oob);
  }
  if (url === `${keys}/oob/request/${oob.confirmation_id}`) return new Response(null, { status: 204 });
  if (url === `${keys}/oob/status/${oob.confirmation_id}`) return Response.json({ status: 'confirmed', expires_at: expiry() });
  throw new Error(`Unexpected request: ${url}`);
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  enrolled = setupGrant = finishWithOob = signedMint = false;
  rejectMints = 0;
  activeKey = redeemedKey = null;
  routes.mockReset().mockImplementation(handle);
  create.mockReset().mockResolvedValue(credential);
  get.mockReset().mockResolvedValue(credential);
  reload.mockReset();
  vi.mocked(showToast).mockClear();
  vi.stubGlobal('fetch', routes);
  vi.stubGlobal('crypto', webcrypto);
  vi.stubGlobal('isSecureContext', true);
  vi.stubGlobal('PublicKeyCredential', class {});
  vi.stubGlobal('navigator', { ...navigator, credentials: { create, get }, userActivation: { isActive: false } });
});

afterEach(async () => {
  await act(async () => { approvalPrompt.value?.cancel(); render(null, host); });
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  resetApprovalKeyForTest();
  resetPairingCodeSeedForTest();
  localStorage.clear();
  sessionStorage.clear();
  history.replaceState(null, '', '/');
});

function button(label: string) {
  return [...host.querySelectorAll('button')].find(el => !el.closest('[inert]') && el.textContent?.trim() === label);
}

async function click(label: string) {
  await vi.waitFor(() => {
    expect(button(label), label).toBeDefined();
    expect(button(label)?.disabled, label).toBe(false);
  });
  await act(async () => button(label)!.click());
}

function text(copy: string) {
  return vi.waitFor(() => expect(host.textContent).toContain(copy));
}

async function renderMint() {
  await act(async () => render(<><PairDeviceSection canMint target={{ kind: 'origin', url: origin }} /><ApprovalOobModal /></>, host));
  await click('Create a pairing code');
}

async function renderPairing() {
  history.replaceState(null, '', `/~/#pair=${secret}`);
  await act(async () => render(<PairingGate reload={reload}><span>Workspace picker</span></PairingGate>, host));
}

function startApproval() {
  const attempt = ensureAttestedApprovalKey();
  void attempt.catch(() => {});
  act(() => render(<ApprovalOobModal />, host));
  return attempt;
}

it('attests a cold browser before minting a signed QR whose secret grants setup', async () => {
  enrolled = true;
  await renderMint();
  await text('Confirm approval session');
  expect(calls('/pairing-code')).toHaveLength(0);
  await click('Verify with passkey');
  await vi.waitFor(() => expect(host.querySelector('.add-device-card-qr')).not.toBeNull());
  expect(calls('/pairing-code')).toHaveLength(1);
  expect(host.textContent).not.toContain(unsignedCopy);
  await expect(redeemPairingCode(secret)).resolves.toMatchObject({ kind: 'approval-setup' });
});

it('attests via desktop IPC and signs an empty query without opening a prompt', async () => {
  const attest = vi.fn((args: Record<string, string>) => {
    expect(args.deviceId).toBe('test-desktop');
    activeKey = { approval_key_id: args.approvalKeyId, public_key_spki: args.publicKeySpki };
    return { approval_key_id: args.approvalKeyId, expires_at: expiry() };
  });
  const invoke = async (command: string, args: Record<string, string>) => command === 'attest_approval_key' ? attest(args) : null;
  vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
  routes.mockImplementation((url, init) => url === `${auth}/session`
    ? Promise.resolve(Response.json({ paired: true, device_id: 'test-desktop', local: true }))
    : handle(url, init));
  await expect(mintPairingCode(null)).resolves.toMatchObject({ unsigned: false });
  expect(attest).toHaveBeenCalledOnce();
  expect(calls('/pairing-code')[0][0]).toBe(`${auth}/pairing-code`);
  expect(calls('/approval-keys/status')).toHaveLength(0);
  expect(approvalPrompt.value).toBeNull();
});

it('mints unsigned after a cold browser cancels deliberately, and explains what the QR cannot do', async () => {
  enrolled = true;
  await renderMint();
  await click('Cancel');
  await text(unsignedCopy);
  expect(calls('/pairing-code')).toHaveLength(1);
  expect(new Headers(calls('/pairing-code')[0][1].headers).has('x-lucidos-approval-signature')).toBe(false);
  expect(host.querySelector('.add-device-card-qr')).not.toBeNull();
  expect(showToast).not.toHaveBeenCalled();
});

it('toasts a failed attestation and never mints unsigned as a recovery', async () => {
  routes.mockImplementation((url, init) => url === `${keys}/status`
    ? Promise.resolve(Response.json({ error: 'Gateway unavailable' }, { status: 500 }))
    : handle(url, init));
  await renderMint();
  await vi.waitFor(() => expect(showToast).toHaveBeenCalledWith(expect.stringContaining('Gateway unavailable'), 'error'));
  expect(calls('/pairing-code')).toHaveLength(0);
});

it.each([0, 1])('renews a stale warm mint once and does not fall back to unsigned (extra refusals: %d)', async (extraRefusals) => {
  enrolled = true;
  const initial = startApproval();
  await click('Verify with passkey');
  const oldKey = await initial;
  rejectMints = 1 + extraRefusals;
  await renderMint();
  await click('Verify with passkey');
  if (extraRefusals) await text('Stale key');
  else await vi.waitFor(() => expect(host.querySelector('.add-device-card-qr')).not.toBeNull());
  const mintHeaders = calls('/pairing-code').map(([, init]) => new Headers(init.headers));
  expect(mintHeaders).toHaveLength(2);
  expect(mintHeaders[0].get('x-lucidos-approval-key-id')).toBe(oldKey.id);
  expect(mintHeaders[1].get('x-lucidos-approval-key-id')).toBe(activeKey!.approval_key_id);
  expect(activeKey!.approval_key_id).not.toBe(oldKey.id);
  expect(mintHeaders.every(headers => headers.has('x-lucidos-approval-signature'))).toBe(true);
});

it('does not mint unsigned when a stale signed mint is cancelled during renewal', async () => {
  enrolled = true;
  const initial = startApproval();
  await click('Verify with passkey');
  await initial;
  rejectMints = 1;
  await renderMint();
  await click('Cancel');
  await vi.waitFor(() => expect(button('Create a pairing code')?.disabled).toBe(false));
  expect(calls('/pairing-code')).toHaveLength(1);
  expect(host.querySelector('.add-device-card-qr')).toBeNull();
  expect(showToast).not.toHaveBeenCalled();
});

it('offers re-pairing first in a secure shell with no passkey, and Close never requests a code', async () => {
  const attempt = startApproval();
  await text(rePairTitle);
  await text('Then reopen Lucidos here, and pair it again from Settings → Access → Pair a device.');
  expect(calls('/approval-keys/oob/request')).toHaveLength(0);
  expect(create).not.toHaveBeenCalled();
  await click('Close');
  await expect(attempt).rejects.toThrow('cancelled');
  await vi.waitFor(() => expect(host.querySelector('[role="dialog"]')).toBeNull());
});

it.each([false, true])('Use a code activates a passkey even when grant expired = %s', async expired => {
  if (expired) {
    setupGrant = finishWithOob = true;
    await renderPairing();
    await click('Create passkey');
    await text(timeoutCopy);
    await click('Continue');
    create.mockClear();
    resetApprovalKeyForTest();
  }
  startApproval();
  await click('Use a code');
  await text('Activate passkey (step 2 of 2)');
  await text(`lucidos approvals confirm ${oob.code}`);
  expect(create).toHaveBeenCalledOnce();
});

it.each([false, true].flatMap(replace => ['not-allowed', 'sync-not-supported', 'async-not-supported'].map(failure => ({ replace, failure }))))(
  'offers a session code only after $failure during create (replacement: $replace)', async ({ replace, failure }) => {
    enrolled = replace;
    const error = new DOMException('Unavailable', failure === 'not-allowed' ? 'NotAllowedError' : 'NotSupportedError');
    if (failure === 'sync-not-supported') create.mockImplementation(() => { throw error; });
    else create.mockRejectedValue(error);
    startApproval();
    if (replace) await click('Passkey missing? Set up a new passkey');
    await text(rePairTitle);
    expect(button('Use a session code')).toBeUndefined();
    await click('Use a code');
    await vi.waitFor(() => expect(button('Use a session code')?.disabled).toBe(false));
    expect(calls('/approval-keys/oob/request', 'POST')).toHaveLength(0);
    await click('Use a session code');
    await text(`lucidos approvals confirm ${oob.code}`);
    expect(create).toHaveBeenCalledOnce();
    expect(calls('/approval-keys/oob/request', 'POST')).toHaveLength(1);
    expect(calls('/approval-keys/webauthn/enroll/options').map(([, init]) => JSON.parse(String(init.body))))
      .toContainEqual(replace ? { replace: true } : {});
  },
);

it('keeps a session code out of the reloading pairing shell, and a workspace code can then sign the first approval', async () => {
  setupGrant = true;
  create.mockRejectedValue(new DOMException('Unavailable', 'NotSupportedError'));
  await renderPairing();
  await click('Create passkey');
  await text('The passkey was not created. Try again, or tap Later to use a code from the workspace.');
  expect(button('Use a session code')).toBeUndefined();
  expect(calls('/approval-keys/oob/request')).toHaveLength(0);
  await click('Later');
  expect(reload).toHaveBeenCalledOnce();
  resetApprovalKeyForTest();

  await act(async () => render(<ApprovalOobModal />, host));
  const send = vi.fn().mockImplementationOnce(async () => Response.json({ reason: 'approval_attestation_required' }, { status: 403 }))
    .mockResolvedValueOnce(Response.json({ ok: true }));
  const firstApproval = fetchWithOwnerApproval({ cardKind: 'answer-question', threadId: 'test', cardOrRequestId: 'card', decision: 'selected:allow' }, send);
  await text(rePairTitle);
  await click('Use a code');
  await click('Use a session code');
  await expect(firstApproval).resolves.toMatchObject({ ok: true });
  expect(calls('/approval-keys/oob/request', 'POST')).toHaveLength(1);
  expect(send).toHaveBeenCalledTimes(2);
  expect(send.mock.lastCall?.[0]).toHaveProperty('x-lucidos-approval-signature');
});

it.each([[true, false], [false, true]])('reloads without an unasked approval prompt (grant: %s, WebAuthn: %s)', async (grant, secure) => {
  setupGrant = grant;
  vi.stubGlobal('isSecureContext', secure);
  await renderPairing();
  await vi.waitFor(() => expect(reload).toHaveBeenCalledOnce());
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  expect(calls('/approval-keys/oob/request')).toHaveLength(0);
  if (!secure) {
    startApproval();
    await text('Confirm approval session');
    await text(`lucidos approvals confirm ${oob.code}`);
    expect(create).not.toHaveBeenCalled();
  }
});

it('keeps the redeeming private key in memory and signs grant-backed enrollment before reload', async () => {
  setupGrant = true;
  const storage = vi.spyOn(Storage.prototype, 'setItem');
  const generate = vi.spyOn(webcrypto.subtle, 'generateKey');
  await renderPairing();
  await text(setupTitle);
  expect(reload).not.toHaveBeenCalled();
  await click('Create passkey');
  await text('This device can now answer permission requests');
  expect(calls('/approval-keys/webauthn/enroll/finish')).toHaveLength(1);
  expect(generate).toHaveBeenCalledOnce();
  expect(generate.mock.calls[0][1]).toBe(false);
  expect(storage.mock.calls.flat().filter(value => !value.includes(secret))).toEqual([]);
  expect(reload).not.toHaveBeenCalled();
  await click('Continue');
  expect(reload).toHaveBeenCalledOnce();
});

it.each(['Continue', 'Later'])('shows setup instead of the auto-pair busy screen until %s', async finish => {
  setupGrant = true;
  await renderPairing();
  await text(setupTitle);
  await text('Create a passkey so this device can answer permission requests. Next time, Face ID or your fingerprint is enough.');
  expect(host.textContent).not.toContain('Pairing this device…');
  expect(host.textContent).not.toContain('Workspace picker');
  expect(reload).not.toHaveBeenCalled();
  if (finish === 'Continue') await click('Create passkey');
  await click(finish);
  expect(reload).toHaveBeenCalledOnce();
});

it('keeps setup open after an outside press or Escape, so only Later skips it', async () => {
  setupGrant = true;
  await renderPairing();
  await text(setupTitle);
  await act(async () => {
    document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
    document.body.click();
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
  expect(reload).not.toHaveBeenCalled();
  await click('Create passkey');
  await text('This device can now answer permission requests');
});

it('keeps setup open without an error after an explicit passkey dismissal', async () => {
  setupGrant = true;
  create.mockRejectedValue(new DOMException('Cancelled', 'AbortError'));
  await renderPairing();
  await click('Create passkey');
  await vi.waitFor(() => expect(button('Create passkey')?.disabled).toBe(false));
  expect(host.querySelector('[role="alert"]')).toBeNull();
  expect(showToast).not.toHaveBeenCalled();
  expect(calls('/approval-keys/webauthn/enroll/finish')).toHaveLength(0);
  expect(reload).not.toHaveBeenCalled();
});

it('withdraws a staged OOB response before showing the timeout and never lists or polls it', async () => {
  setupGrant = finishWithOob = true;
  await renderPairing();
  await click('Create passkey');
  await text(timeoutCopy);
  expect(calls(`/approval-keys/oob/request/${oob.confirmation_id}`, 'DELETE')).toHaveLength(1);
  expect(calls(`/approval-keys/oob/request/${oob.confirmation_id}`, 'PUT')).toHaveLength(0);
  expect(calls(`/approval-keys/oob/status/${oob.confirmation_id}`)).toHaveLength(0);
  expect(host.textContent).not.toContain(oob.code);
  expect(reload).not.toHaveBeenCalled();
  expect([...host.querySelectorAll('[role="dialog"] button')].map(el => el.textContent)).toEqual(['Continue']);
  await click('Continue');
  expect(reload).toHaveBeenCalledOnce();
});
