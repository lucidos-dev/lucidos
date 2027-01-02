// @vitest-environment jsdom
import { h, render } from 'preact';
import { ApprovalOobModal } from '../components/shared/ApprovalOobModal';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { hmacSha256 } from '../utils/hmacSha256';
import { generateP256KeyPair, signP256 } from '../utils/p256Fallback';
import {
  HEADER_APPROVAL_KEY_ID,
  HEADER_APPROVAL_NONCE,
  HEADER_APPROVAL_SIGNATURE,
  HEADER_APPROVAL_THREAD_ID,
  HEADER_APPROVAL_TIMESTAMP,
  REASON_APPROVAL_ATTESTATION_REQUIRED,
  approvalOobPrompt,
  approvalPrompt,
  canonicalAnswerDecision,
  confirmApprovalOobCode,
  encodeCanonicalApprovalPayload,
  ensureAttestedApprovalKey,
  fetchWithOwnerApproval,
  getActiveApprovalKeyForTest,
  resetApprovalKeyForTest,
  signOwnerApprovalHeaders,
} from './approvalKey';
import { DEVICE_ID_KEY } from '../utils/deviceIdKey';
import { setRelayedDeviceId } from '../utils/deviceIdHeader';
import { endRun, startRun } from './workspaceRun';

function fromB64Url(s: string): Uint8Array<ArrayBuffer> {
  const padded = s.replace(/-/g, '+').replace(/_/g, '/');
  const pad = (4 - (padded.length % 4)) % 4;
  const bin = atob(padded + '='.repeat(pad));
  const buf = new ArrayBuffer(bin.length);
  const out = new Uint8Array(buf);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

describe('approvalKey', () => {
  const originalTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  const originalFetch = globalThis.fetch;

  function mockGatewaySession(session: { paired: boolean; device_id?: string; local?: boolean }) {
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input) === '/~/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ local: false, ...session }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('not found', { status: 404 });
    }) as typeof fetch;
  }

  beforeEach(() => {
    resetApprovalKeyForTest();
    setRelayedDeviceId(null);
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => {
    resetApprovalKeyForTest();
    setRelayedDeviceId(null);
    if (originalTauri === undefined) {
      delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    } else {
      (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = originalTauri;
    }
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('encodes canonical payload with UTF-8 byte lengths matching Rust', () => {
    const payload = encodeCanonicalApprovalPayload(
      {
        cardKind: 'command-permission',
        threadId: '11111111-1111-1111-1111-111111111111',
        cardOrRequestId: 'req-1',
        decision: 'allow',
        persistScope: 'narrow',
        alwaysDeny: false,
      },
      'nonce-aaaaaaaaaaaaaaaa',
      1_700_000_000,
    );
    const decoded = new TextDecoder().decode(payload);
    expect(decoded).toBe(
      [
        '25:lucidos/owner-approval/v1',
        '18:command-permission',
        '36:11111111-1111-1111-1111-111111111111',
        '5:req-1',
        '5:allow',
        '6:narrow',
        '5:false',
        '22:nonce-aaaaaaaaaaaaaaaa',
        '10:1700000000',
        '',
      ].join('\n'),
    );

    const utf8Payload = encodeCanonicalApprovalPayload(
      {
        cardKind: 'answer-question',
        threadId: 't1',
        cardOrRequestId: 'tu1',
        decision: canonicalAnswerDecision({ kind: 'FreeText', text: 'café', image_hashes: [] }),
      },
      'nonce-bbbbbbbbbbbbbbbb',
      1_700_000_001,
    );
    const utf8Text = new TextDecoder().decode(utf8Payload);
    expect(utf8Text).toContain('15:free-text:café\n');
  });

  it('formats canonical answer decisions for all AnswerKind variants', () => {
    expect(canonicalAnswerDecision({ kind: 'Selected', option_id: 'allow' })).toBe('selected:allow');
    expect(canonicalAnswerDecision({ kind: 'FreeText', text: 'yes', image_hashes: [] })).toBe('free-text:yes');
    expect(
      canonicalAnswerDecision({ kind: 'MultiSelected', option_ids: ['a', 'b'], text: 'note', image_hashes: [] }),
    ).toBe('multi-selected:a,b:note');
    expect(canonicalAnswerDecision({ kind: 'HookInput', value: 'v', create: true })).toBe('hook-input:true:v');
    expect(canonicalAnswerDecision({ kind: 'Canceled' })).toBe('canceled');
    expect(canonicalAnswerDecision({ kind: 'Superseded' })).toBe('superseded');
  });

  it('generates a non-extractable ECDSA P-256 key in memory with zero browser storage writes', async () => {
    mockGatewaySession({ paired: true, device_id: 'dev-tauri-1' });
    const localSetSpy = vi.spyOn(localStorage, 'setItem');
    const sessionSetSpy = vi.spyOn(sessionStorage, 'setItem');
    const generateSpy = vi.spyOn(crypto.subtle, 'generateKey');
    const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
      approval_key_id: String(args?.approvalKeyId ?? ''),
      expires_at: Math.floor(Date.now() / 1000) + 3600,
    }));
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: invokeMock,
    };

    const key = await ensureAttestedApprovalKey();
    expect(key.attested).toBe(true);
    expect(key.backend).toBe('webcrypto');
    if (key.backend !== 'webcrypto') throw new Error('expected webcrypto key');
    expect(key.keyPair.privateKey.extractable).toBe(false);
    expect(generateSpy).toHaveBeenCalledWith(
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['sign', 'verify'],
    );
    expect(localSetSpy).not.toHaveBeenCalled();
    expect(invokeMock).toHaveBeenCalledWith(
      'attest_approval_key',
      expect.objectContaining({
        deviceId: 'dev-tauri-1',
        approvalKeyId: key.id,
        publicKeySpki: key.publicKeySpki,
      }),
    );

    const binding = {
      cardKind: 'command-permission' as const,
      threadId: 'thread-abc',
      cardOrRequestId: 'req-42',
      decision: 'allow',
      persistScope: 'session',
      alwaysDeny: false,
    };
    const headers = await signOwnerApprovalHeaders(binding);
    expect(headers[HEADER_APPROVAL_KEY_ID]).toBe(key.id);
    expect(headers[HEADER_APPROVAL_NONCE].length).toBeGreaterThanOrEqual(16);
    expect(headers[HEADER_APPROVAL_THREAD_ID]).toBe('thread-abc');
    expect(localSetSpy).not.toHaveBeenCalled();
    expect(sessionSetSpy).not.toHaveBeenCalled();

    const importedPub = await crypto.subtle.importKey(
      'spki',
      fromB64Url(key.publicKeySpki),
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['verify'],
    );
    const payload = encodeCanonicalApprovalPayload(
      binding,
      headers[HEADER_APPROVAL_NONCE],
      Number(headers[HEADER_APPROVAL_TIMESTAMP]),
    );
    const valid = await crypto.subtle.verify(
      { name: 'ECDSA', hash: 'SHA-256' },
      importedPub,
      fromB64Url(headers[HEADER_APPROVAL_SIGNATURE]),
      payload as BufferSource,
    );
    expect(valid).toBe(true);
  });

  it('does not attest on ordinary 200 answer-question responses', async () => {
    const generateSpy = vi.spyOn(crypto.subtle, 'generateKey');
    const doFetch = vi.fn(async () => new Response(JSON.stringify({ ok: true }), { status: 200 }));

    const res = await fetchWithOwnerApproval(
      {
        cardKind: 'answer-question',
        threadId: 't-1',
        cardOrRequestId: 'tu-1',
        decision: 'selected:opt-a',
      },
      doFetch,
    );

    expect(res.status).toBe(200);
    expect(doFetch).toHaveBeenCalledTimes(1);
    expect(doFetch).toHaveBeenCalledWith({});
    expect(generateSpy).not.toHaveBeenCalled();
    expect(getActiveApprovalKeyForTest()).toBeNull();
  });

  it('lazily attests and retries once on 403 approval_attestation_required', async () => {
    mockGatewaySession({ paired: true, device_id: 'dev-tauri-2' });
    const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
      approval_key_id: String(args?.approvalKeyId ?? ''),
      expires_at: Math.floor(Date.now() / 1000) + 3600,
    }));
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: invokeMock,
    };

    const seenHeaders: Array<Record<string, string>> = [];
    const doFetch = vi.fn(async (headers: Record<string, string>) => {
      seenHeaders.push(headers);
      if (seenHeaders.length === 1) {
        return new Response(
          JSON.stringify({
            error: 'attestation required',
            reason: REASON_APPROVAL_ATTESTATION_REQUIRED,
          }),
          { status: 403, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200 });
    });

    const res = await fetchWithOwnerApproval(
      {
        cardKind: 'mcp-permission',
        threadId: 'thread-99',
        cardOrRequestId: 'req-99',
        decision: 'allow',
        persistScope: 'narrow',
      },
      doFetch,
    );

    expect(res.status).toBe(200);
    expect(doFetch).toHaveBeenCalledTimes(2);
    expect(seenHeaders[0][HEADER_APPROVAL_SIGNATURE]).toBeUndefined();
    expect(seenHeaders[0][HEADER_APPROVAL_THREAD_ID]).toBe('thread-99');
    expect(seenHeaders[1][HEADER_APPROVAL_KEY_ID]).toMatch(/^ak_/);
    expect(seenHeaders[1][HEADER_APPROVAL_SIGNATURE]).toBeTruthy();
    expect(seenHeaders[1][HEADER_APPROVAL_THREAD_ID]).toBe('thread-99');
  });

  it('falls back to OOB modal and resolves once confirmed when WebAuthn is unavailable', async () => {
    vi.useFakeTimers();
    try {
      let pollCount = 0;
      globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/oob/request')) {
          return new Response(
            JSON.stringify({
              confirmation_id: 'oob_123',
              code: '1234-5678',
              expires_in_secs: 300,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.includes('/oob/status/oob_123')) {
          pollCount++;
          return new Response(
            JSON.stringify(
              pollCount >= 2
                ? { status: 'confirmed', approval_key_id: 'ak_x', expires_at: Math.floor(Date.now() / 1000) + 3600 }
                : { status: 'pending' },
            ),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('1234-5678'));

      await vi.advanceTimersByTimeAsync(1500);
      expect(approvalOobPrompt.value).toMatchObject({ code: '1234-5678', purpose: 'session' });

      await vi.advanceTimersByTimeAsync(1500);
      const key = await attestPromise;
      expect(key.attested).toBe(true);
      expect(approvalOobPrompt.value).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('generates and signs ECDSA P-256 without crypto.subtle, never transmitting secrets', async () => {
    const toHex = (bytes: Uint8Array) =>
      Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
    const keyBytes = new TextEncoder().encode('Jefe');
    const msgBytes = new TextEncoder().encode('what do ya want for nothing?');
    expect(toHex(hmacSha256(keyBytes, msgBytes))).toBe(
      '5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843',
    );

    const directPair = generateP256KeyPair();
    const directMsg = new TextEncoder().encode('direct-p256-check');
    const directSig = signP256(directPair.privateKey, directMsg);
    const directImported = await crypto.subtle.importKey(
      'spki',
      directPair.publicKeySpki as BufferSource,
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['verify'],
    );
    expect(
      await crypto.subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        directImported,
        directSig as BufferSource,
        directMsg as BufferSource,
      ),
    ).toBe(true);

    vi.useFakeTimers();
    const origSubtle = crypto.subtle;
    Object.defineProperty(crypto, 'subtle', { value: undefined, configurable: true });
    try {
      let capturedBody: Record<string, unknown> | null = null;
      globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith('/oob/request')) {
          capturedBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          return new Response(
            JSON.stringify({
              confirmation_id: 'oob_lan',
              code: '8765-4321',
              expires_in_secs: 300,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.includes('/oob/status/oob_lan')) {
          return new Response(
            JSON.stringify({
              status: 'confirmed',
              approval_key_id: String(capturedBody?.approval_key_id ?? ''),
              expires_at: Math.floor(Date.now() / 1000) + 3600,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('8765-4321'));
      await vi.advanceTimersByTimeAsync(1500);
      const key = await attestPromise;
      expect(key.backend).toBe('p256-fallback');
      expect(key.attested).toBe(true);
      expect(capturedBody).toEqual({
        approval_key_id: key.id,
        public_key_spki: key.publicKeySpki,
        defer_listing: true,
      });

      const binding = {
        cardKind: 'command-permission' as const,
        threadId: 'thread-lan',
        cardOrRequestId: 'req-lan',
        decision: 'allow',
        persistScope: 'narrow',
      };
      const headers = await signOwnerApprovalHeaders(binding);
      expect(headers[HEADER_APPROVAL_KEY_ID]).toBe(key.id);
      expect(headers[HEADER_APPROVAL_SIGNATURE]).toBeTruthy();

      const payload = encodeCanonicalApprovalPayload(
        binding,
        headers[HEADER_APPROVAL_NONCE],
        Number(headers[HEADER_APPROVAL_TIMESTAMP]),
      );
      const subtleKey = await origSubtle.importKey(
        'spki',
        fromB64Url(key.publicKeySpki),
        { name: 'ECDSA', namedCurve: 'P-256' },
        false,
        ['verify'],
      );
      const verified = await origSubtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        subtleKey,
        fromB64Url(headers[HEADER_APPROVAL_SIGNATURE]),
        payload as BufferSource,
      );
      expect(verified).toBe(true);
    } finally {
      Object.defineProperty(crypto, 'subtle', { value: origSubtle, configurable: true });
      vi.useRealTimers();
    }
  });

  it.each([
    'displayed', 'already confirmed', 'enrollment in flight', 'fallback in flight',
    'confirmation observed', 'listing observed', 'confirm won the withdrawal race',
  ])('settles the request when %s', async (when) => {
    const origSecureContext = Object.getOwnPropertyDescriptor(window, 'isSecureContext');
    const origCredentials = Object.getOwnPropertyDescriptor(navigator, 'credentials');
    const origPublicKeyCredential = globalThis.PublicKeyCredential;
    Object.defineProperty(window, 'isSecureContext', { value: true, configurable: true });
    Object.defineProperty(navigator, 'credentials', {
      value: {
        create: vi.fn(async () => {
          if (when === 'fallback in flight') throw new DOMException('Unavailable', 'NotSupportedError');
          return {
            rawId: new Uint8Array([1, 2, 3, 4]).buffer,
            response: {
              clientDataJSON: new Uint8Array([5, 6]).buffer,
              attestationObject: new Uint8Array([7, 8]).buffer,
            },
          };
        }),
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, 'PublicKeyCredential', {
      value: function PublicKeyCredential() {},
      configurable: true,
    });
    const oobRequestCalls: string[] = [];
    const oobRequestMethods: (string | undefined)[] = [];
    const deferListing: unknown[] = [];
    const inFlight = when.endsWith('in flight');
    const raced = when === 'confirm won the withdrawal race';
    const lostResponse = when.endsWith('observed') || raced;
    let statusReads = 0;
    let markRequestStarted!: () => void;
    let releaseResponse!: () => void;
    const requestStarted = new Promise<void>((resolve) => { markRequestStarted = resolve; });
    const responseReleased = new Promise<void>((resolve) => { releaseResponse = resolve; });
    const holdResponse = async (signal?: AbortSignal | null) => {
      markRequestStarted();
      if (!inFlight) return;
      await responseReleased;
      signal?.throwIfAborted();
    };
    const fallback = when === 'fallback in flight';
    const id = fallback ? 'oob_extra' : 'oob_webauthn_1';
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith(`/oob/request/${id}`)) {
        oobRequestMethods.push(init?.method);
        if (init?.method === 'PUT') {
          if (lostResponse) throw new TypeError('Connection dropped');
          return new Response(null, { status: 204 });
        }
        return new Response(null, { status: when === 'already confirmed' || raced ? 409 : 404 });
      }
      if (url.endsWith(`/oob/status/${id}`) && lostResponse) {
        statusReads += 1;
        if (statusReads === 1 && (when === 'listing observed' || raced)) {
          return Response.json({ status: 'pending', listed: !raced });
        }
        return Response.json({ status: 'confirmed', expires_at: Math.floor(Date.now() / 1000) + 3600 });
      }
      if (url.endsWith('/status')) {
        return new Response(
          JSON.stringify({ enrolled: false, credential_ids: [], active_key_count: 0 }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/webauthn/enroll/options')) {
        return new Response(
          JSON.stringify({
            challenge_id: 'we_1',
            challenge: 'AQIDBA',
            rp_id: 'localhost',
            user_id: 'dXNlcg',
            user_name: 'owner',
            exclude_credentials: [],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/webauthn/enroll/finish')) {
        deferListing.push(JSON.parse(String(init?.body)).defer_listing);
        await holdResponse(init?.signal);
        return new Response(
          JSON.stringify({
            enrolled: false,
            credential_id: 'AQIDBA',
            pending_oob: {
              confirmation_id: 'oob_webauthn_1',
              code: '1111-2222',
              expires_in_secs: 300,
              listing_deferred: true,
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/oob/request')) {
        oobRequestCalls.push(url);
        deferListing.push(JSON.parse(String(init?.body)).defer_listing);
        await holdResponse(init?.signal);
        return new Response(
          JSON.stringify({ confirmation_id: 'oob_extra', code: '9999-8888', expires_in_secs: 300, listing_deferred: true }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('not found', { status: 404 });
    }) as typeof fetch;

    const host = document.createElement('div');
    try {
      render(h(ApprovalOobModal, { prompt: undefined }), host);
      const attestPromise = ensureAttestedApprovalKey(true);
      const button = (label: string) => [...host.querySelectorAll('button')].find(el => el.textContent === label);
      await vi.waitFor(() => expect(button('Use a code')?.disabled).toBe(false));
      button('Use a code')!.click();
      if (fallback) {
        await vi.waitFor(() => expect(button('Use a session code')?.disabled).toBe(false));
        button('Use a session code')!.click();
      }
      await requestStarted;
      if (lostResponse) {
        await expect(attestPromise).resolves.toMatchObject({ attested: true });
        expect(oobRequestMethods).toEqual(raced ? ['PUT', 'DELETE'] : ['PUT']);
        return;
      }
      if (!inFlight) {
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('1111-2222'));
        expect(approvalOobPrompt.value?.purpose).toBe('passkey-enrollment');
        await vi.waitFor(() => expect(host.textContent).toContain('Activate passkey (step 2 of 2)'));
        host.querySelector<HTMLButtonElement>('[data-role="approval-oob-cancel"]')!.click();
      } else {
        button('Close')!.click();
        releaseResponse();
      }
      await expect(attestPromise).rejects.toThrow(when === 'already confirmed' ? 'already confirmed' : 'cancelled');
      expect(oobRequestCalls).toHaveLength(fallback ? 1 : 0);
      expect(deferListing).toEqual([true]);
      expect(oobRequestMethods).toEqual(inFlight ? [] : ['PUT', 'DELETE']);
      expect(approvalOobPrompt.value).toBeNull();
    } finally {
      render(null, host);
      if (origSecureContext) Object.defineProperty(window, 'isSecureContext', origSecureContext);
      if (origCredentials) Object.defineProperty(navigator, 'credentials', origCredentials);
      Object.defineProperty(globalThis, 'PublicKeyCredential', {
        value: origPublicKeyCredential,
        configurable: true,
      });
    }
  });

  it('signs confirmApprovalOobCode with the active approval key', async () => {
    const win = window as unknown as Record<string, unknown>;
    win.__TAURI_INTERNALS__ = {
      invoke: vi.fn(async (_cmd: string, args: Record<string, unknown>) => ({
        approval_key_id: String(args?.approvalKeyId ?? ''),
        expires_at: Math.floor(Date.now() / 1000) + 3600,
      })),
    };
    localStorage.setItem(DEVICE_ID_KEY, 'dev-confirmer');

    let capturedHeaders: Record<string, string> = {};
    let capturedBody: Record<string, unknown> | null = null;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === '/~/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ paired: true, device_id: 'dev-confirmer', local: false }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/oob/confirm')) {
        capturedHeaders = (init?.headers ?? {}) as Record<string, string>;
        capturedBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        return new Response(JSON.stringify({ confirmed: true }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response('not found', { status: 404 });
    }) as typeof fetch;

    await confirmApprovalOobCode('1234-5678');
    const key = getActiveApprovalKeyForTest();
    expect(key?.attested).toBe(true);
    expect(capturedBody).toEqual({ code: '1234-5678' });
    expect(capturedHeaders[HEADER_APPROVAL_KEY_ID]).toBe(key?.id);
    expect(capturedHeaders[HEADER_APPROVAL_SIGNATURE]).toBeTruthy();

    const payload = new TextEncoder().encode(
      `lucidos-oob-confirm-v1\n12345678\n${capturedHeaders[HEADER_APPROVAL_NONCE]}\n${capturedHeaders[HEADER_APPROVAL_TIMESTAMP]}`,
    );
    const subtleKey = await crypto.subtle.importKey(
      'spki',
      fromB64Url(key!.publicKeySpki),
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['verify'],
    );
    expect(
      await crypto.subtle.verify(
        { name: 'ECDSA', hash: 'SHA-256' },
        subtleKey,
        fromB64Url(capturedHeaders[HEADER_APPROVAL_SIGNATURE]),
        payload as BufferSource,
      ),
    ).toBe(true);
  });

  it('attests via Tauri with the local gateway session device id when on a relayed workspace', async () => {
    setRelayedDeviceId('pairing-1:dev-local-1');
    mockGatewaySession({ paired: true, device_id: 'dev-local-1' });
    const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
      approval_key_id: String(args?.approvalKeyId ?? ''),
      expires_at: Math.floor(Date.now() / 1000) + 3600,
    }));
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: invokeMock,
    };

    const key = await ensureAttestedApprovalKey();
    expect(key.attested).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith(
      'attest_approval_key',
      expect.objectContaining({
        deviceId: 'dev-local-1',
        approvalKeyId: key.id,
        publicKeySpki: key.publicKeySpki,
      }),
    );
  });

  it('prefers the current gateway session device id over a stale cached localStorage id', async () => {
    localStorage.setItem(DEVICE_ID_KEY, 'stale-still-paired-id');
    setRelayedDeviceId('pairing-1:current-session-id');
    mockGatewaySession({ paired: true, device_id: 'current-session-id' });
    const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
      approval_key_id: String(args?.approvalKeyId ?? ''),
      expires_at: Math.floor(Date.now() / 1000) + 3600,
    }));
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: invokeMock,
    };

    const key = await ensureAttestedApprovalKey();
    expect(key.attested).toBe(true);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith(
      'attest_approval_key',
      expect.objectContaining({ deviceId: 'current-session-id' }),
    );
  });

  it.each(['the gateway session', 'the native attestation'])(
    'never retries an approval in the next workspace when the page left while waiting for %s',
    async (wait) => {
      let answer!: () => void;
      const held = new Promise<void>((resolve) => { answer = resolve; });
      const session = () => new Response(JSON.stringify({ paired: true, device_id: 'dev-1', local: false }), { status: 200 });
      const waited = vi.fn();
      globalThis.fetch = vi.fn(async () => {
        if (wait === 'the gateway session') { waited(); await held; }
        return session();
      }) as typeof fetch;
      (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
        invoke: async () => {
          if (wait === 'the native attestation') { waited(); await held; }
          return { approval_key_id: 'k', expires_at: Math.floor(Date.now() / 1000) + 3600 };
        },
      };
      const doFetch = vi.fn(async () => new Response(
        JSON.stringify({ reason: REASON_APPROVAL_ATTESTATION_REQUIRED }), { status: 403 },
      ));
      const after = vi.fn();
      void fetchWithOwnerApproval({
        cardKind: 'command-permission', threadId: '11111111-1111-1111-1111-111111111111', cardOrRequestId: 'req-1',
        decision: 'allow', persistScope: 'narrow', alwaysDeny: false,
      }, doFetch).then(after, after);
      await vi.waitFor(() => expect(waited).toHaveBeenCalled());
      endRun();
      startRun();
      resetApprovalKeyForTest();
      answer();
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(doFetch).toHaveBeenCalledOnce();
      expect(after).not.toHaveBeenCalled();
      expect(getActiveApprovalKeyForTest()).toBeNull();
    },
  );

  it('propagates gateway session errors and fails fast when unpaired', async () => {
    const invokeMock = vi.fn();
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: invokeMock,
    };

    globalThis.fetch = vi.fn(async () => new Response(
      JSON.stringify({ error: 'gateway unavailable' }),
      { status: 503, headers: { 'Content-Type': 'application/json' } },
    )) as typeof fetch;
    await expect(ensureAttestedApprovalKey()).rejects.toThrow('gateway unavailable');
    expect(invokeMock).not.toHaveBeenCalled();

    mockGatewaySession({ paired: false });
    await expect(ensureAttestedApprovalKey()).rejects.toThrow('not paired');
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it('times out a stalled gateway session lookup and allows subsequent attempts to retry', async () => {
    vi.useFakeTimers();
    try {
      let aborted = false;
      let attempt = 0;
      let markFetchStarted: (() => void) | undefined;
      const fetchStarted = new Promise<void>((resolve) => {
        markFetchStarted = resolve;
      });
      const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
        approval_key_id: String(args?.approvalKeyId ?? ''),
        expires_at: Math.floor(Date.now() / 1000) + 3600,
      }));
      (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
        invoke: invokeMock,
      };
      globalThis.fetch = vi.fn((_input: RequestInfo | URL, init?: RequestInit) => {
        attempt += 1;
        if (attempt === 1) {
          markFetchStarted?.();
          return new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => {
              aborted = true;
              reject(new DOMException('Aborted', 'AbortError'));
            });
          });
        }
        return Promise.resolve(
          new Response(
            JSON.stringify({ paired: true, device_id: 'recovered-local-id', local: false }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          ),
        );
      }) as typeof fetch;

      const first = ensureAttestedApprovalKey();
      const expectation = expect(first).rejects.toThrow('Timed out reading the local gateway session');
      await fetchStarted;
      await vi.advanceTimersByTimeAsync(5000);
      await expectation;
      expect(aborted).toBe(true);
      expect(invokeMock).not.toHaveBeenCalled();

      const second = await ensureAttestedApprovalKey();
      expect(second.attested).toBe(true);
      expect(invokeMock).toHaveBeenCalledWith(
        'attest_approval_key',
        expect.objectContaining({ deviceId: 'recovered-local-id' }),
      );
    } finally {
      vi.useRealTimers();
    }
  });

  describe('WebAuthn user-gesture recovery and OOB fallback', () => {
    let origSecureContext: PropertyDescriptor | undefined;
    let origCredentials: PropertyDescriptor | undefined;
    let origUserActivation: PropertyDescriptor | undefined;
    let origPublicKeyCredential: typeof PublicKeyCredential | undefined;

    function installWebAuthnEnv(opts: {
      create?: ReturnType<typeof vi.fn>;
      get?: ReturnType<typeof vi.fn>;
      userActivationActive?: boolean;
    }) {
      origSecureContext = Object.getOwnPropertyDescriptor(window, 'isSecureContext');
      origCredentials = Object.getOwnPropertyDescriptor(navigator, 'credentials');
      origUserActivation = Object.getOwnPropertyDescriptor(navigator, 'userActivation');
      origPublicKeyCredential = globalThis.PublicKeyCredential;

      Object.defineProperty(window, 'isSecureContext', { value: true, configurable: true });
      Object.defineProperty(navigator, 'credentials', {
        value: {
          create: opts.create ?? vi.fn(),
          get: opts.get ?? vi.fn(),
        },
        configurable: true,
      });
      if (opts.userActivationActive !== undefined) {
        Object.defineProperty(navigator, 'userActivation', {
          value: { isActive: opts.userActivationActive },
          configurable: true,
        });
      }
      Object.defineProperty(globalThis, 'PublicKeyCredential', {
        value: function PublicKeyCredential() {},
        configurable: true,
      });
    }

    function restoreWebAuthnEnv() {
      if (origSecureContext) Object.defineProperty(window, 'isSecureContext', origSecureContext);
      if (origCredentials) Object.defineProperty(navigator, 'credentials', origCredentials);
      if (origUserActivation) {
        Object.defineProperty(navigator, 'userActivation', origUserActivation);
      } else {
        delete (navigator as unknown as { userActivation?: unknown }).userActivation;
      }
      Object.defineProperty(globalThis, 'PublicKeyCredential', {
        value: origPublicKeyCredential,
        configurable: true,
      });
    }

    afterEach(() => {
      restoreWebAuthnEnv();
    });

    it('opens a fresh-gesture prompt when transient user activation expired and invokes credentials.get synchronously on click', async () => {
      const getMock = vi.fn(async () => ({
        rawId: new Uint8Array([1, 2, 3, 4]).buffer,
        response: {
          clientDataJSON: new Uint8Array([5, 6]).buffer,
          authenticatorData: new Uint8Array([7, 8]).buffer,
          signature: new Uint8Array([9, 10]).buffer,
        },
      }));
      installWebAuthnEnv({ get: getMock, userActivationActive: false });

      globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/status')) {
          return new Response(
            JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/assert/options')) {
          return new Response(
            JSON.stringify({
              challenge_id: 'wa_assert_1',
              challenge: 'AQIDBA',
              rp_id: 'example.test',
              allow_credentials: ['AQIDBA'],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/assert/finish')) {
          return new Response(
            JSON.stringify({
              approval_key_id: 'ak_ok',
              expires_at: Math.floor(Date.now() / 1000) + 3600,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
      expect(getMock).not.toHaveBeenCalled();

      const prompt = approvalPrompt.value;
      if (prompt?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
      expect(prompt.errorMessage).toBeNull();

      prompt.retryWebAuthn();
      expect(getMock).toHaveBeenCalledTimes(1);

      const key = await attestPromise;
      expect(key.attested).toBe(true);
      expect(approvalPrompt.value).toBeNull();
    });

    it('shows the confirmation modal before invoking credentials.create on first-time enrollment even with active user gesture', async () => {
      vi.useFakeTimers();
      try {
        const createMock = vi.fn(async () => ({
          rawId: new Uint8Array([1, 2, 3, 4]).buffer,
          response: {
            clientDataJSON: new Uint8Array([5, 6]).buffer,
            attestationObject: new Uint8Array([7, 8]).buffer,
          },
        }));
        installWebAuthnEnv({ create: createMock, userActivationActive: true });

        globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return new Response(
              JSON.stringify({ enrolled: false, credential_ids: [], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/enroll/options')) {
            return new Response(
              JSON.stringify({
                challenge_id: 'we_enroll_first',
                challenge: 'AQIDBA',
                rp_id: 'example.test',
                user_id: 'dXNlcg',
                user_name: 'Safari on iPhone',
                exclude_credentials: [],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/enroll/finish')) {
            return Response.json({ enrolled: false, pending_oob: {
              confirmation_id: 'oob_direct_1', code: '3333-4444', expires_in_secs: 300,
            } });
          }
          if (url.includes('/oob/status/oob_direct_1')) {
            return new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_oob',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          return new Response('not found', { status: 404 });
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('pair-again'));
        expect(createMock).not.toHaveBeenCalled();

        const prompt = approvalPrompt.value;
        if (prompt?.kind !== 'pair-again') throw new Error('expected re-pair prompt');
        expect(prompt.errorMessage).toBeNull();
        expect(prompt.useSessionCode).toBeUndefined();

        prompt.useCode();
        expect(createMock).toHaveBeenCalledOnce();
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('3333-4444'));
        expect(approvalOobPrompt.value?.purpose).toBe('passkey-enrollment');

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
        expect(approvalPrompt.value).toBeNull();
      } finally {
        vi.useRealTimers();
      }
    });

    it('offers OOB confirmation code fallback when WebAuthn fails with NotAllowedError', async () => {
      vi.useFakeTimers();
      try {
        const createMock = vi.fn(async () => {
          throw new DOMException(
            'The request is not allowed by the user agent or the platform in the current context, possibly because the user denied permission.',
            'NotAllowedError',
          );
        });
        installWebAuthnEnv({ create: createMock, userActivationActive: true });

        globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return new Response(
              JSON.stringify({ enrolled: false, credential_ids: [], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/enroll/options')) {
            return new Response(
              JSON.stringify({
                challenge_id: 'we_enroll_1',
                challenge: 'AQIDBA',
                rp_id: 'example.test',
                user_id: 'dXNlcg',
                user_name: 'Safari on iPhone',
                exclude_credentials: [],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/oob/request')) {
            return new Response(
              JSON.stringify({
                confirmation_id: 'oob_fallback_1',
                code: '4242-8484',
                expires_in_secs: 300,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.includes('/oob/status/oob_fallback_1')) {
            return new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_oob',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          return new Response('not found', { status: 404 });
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('pair-again'));
        expect(createMock).not.toHaveBeenCalled();

        const initialPrompt = approvalPrompt.value;
        if (initialPrompt?.kind !== 'pair-again') throw new Error('expected re-pair prompt');
        initialPrompt.useCode();

        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('pair-again');
          if (approvalPrompt.value?.kind === 'pair-again') {
            expect(approvalPrompt.value.busy).toBe(false);
            expect(approvalPrompt.value.errorMessage).toContain('Passkey setup did not complete');
          }
        });
        expect(createMock).toHaveBeenCalledTimes(1);

        const prompt = approvalPrompt.value;
        if (prompt?.kind !== 'pair-again' || !prompt.useSessionCode) throw new Error('expected session code fallback');
        prompt.useSessionCode();
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('4242-8484'));

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
        expect(approvalPrompt.value).toBeNull();
      } finally {
        vi.useRealTimers();
      }
    });

    it('cancels cleanly from the WebAuthn recovery prompt', async () => {
      installWebAuthnEnv({
        create: vi.fn(async () => {
          throw new DOMException('cancelled', 'NotAllowedError');
        }),
        userActivationActive: true,
      });

      globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/status')) {
          return new Response(
            JSON.stringify({ enrolled: false, credential_ids: [], active_key_count: 0 }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/enroll/options')) {
          return new Response(
            JSON.stringify({
              challenge_id: 'we_cancel_1',
              challenge: 'AQIDBA',
              rp_id: 'example.test',
              user_id: 'dXNlcg',
              user_name: 'Browser',
              exclude_credentials: [],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('pair-again'));
      approvalPrompt.value?.cancel();

      await expect(attestPromise).rejects.toThrow('Approval session confirmation was cancelled');
      expect(approvalPrompt.value).toBeNull();
    });

    it('refreshes an expired challenge before invoking WebAuthn and refreshes after a failed finish', async () => {
      vi.useFakeTimers();
      try {
        let optionsCounter = 0;
        let finishAttempts = 0;
        const finishChallengeIds: string[] = [];
        const getMock = vi.fn(async () => ({
          rawId: new Uint8Array([1, 2, 3, 4]).buffer,
          response: {
            clientDataJSON: new Uint8Array([5, 6]).buffer,
            authenticatorData: new Uint8Array([7, 8]).buffer,
            signature: new Uint8Array([9, 10]).buffer,
          },
        }));
        installWebAuthnEnv({ get: getMock, userActivationActive: false });

        globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/assert/options')) {
            optionsCounter += 1;
            return new Response(
              JSON.stringify({
                challenge_id: `wa_chal_${optionsCounter}`,
                challenge: 'AQIDBA',
                rp_id: 'example.test',
                allow_credentials: ['AQIDBA'],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/assert/finish')) {
            finishAttempts += 1;
            const parsed = JSON.parse(String(init?.body ?? '{}')) as { challenge_id?: string };
            finishChallengeIds.push(parsed.challenge_id ?? '');
            if (finishAttempts === 1) {
              return new Response(
                JSON.stringify({ error: 'signature rejected' }),
                { status: 403, headers: { 'Content-Type': 'application/json' } },
              );
            }
            return new Response(
              JSON.stringify({
                approval_key_id: 'ak_refreshed',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          return new Response('not found', { status: 404 });
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));

        await vi.advanceTimersByTimeAsync(150_000);
        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        approvalPrompt.value.retryWebAuthn();
        expect(getMock).not.toHaveBeenCalled();

        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('webauthn');
          if (approvalPrompt.value?.kind === 'webauthn') {
            expect(approvalPrompt.value.busy).toBe(false);
            expect(approvalPrompt.value.errorMessage).toContain('refreshed');
          }
        });

        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        approvalPrompt.value.retryWebAuthn();
        expect(getMock).toHaveBeenCalledTimes(1);

        await vi.waitFor(() => {
          expect(optionsCounter).toBe(3);
          expect(approvalPrompt.value?.kind).toBe('webauthn');
          if (approvalPrompt.value?.kind === 'webauthn') {
            expect(approvalPrompt.value.busy).toBe(false);
            expect(approvalPrompt.value.errorMessage).toContain('signature rejected');
          }
        });
        await Promise.resolve();
        await Promise.resolve();

        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        approvalPrompt.value.retryWebAuthn();
        const key = await attestPromise;
        expect(key.attested).toBe(true);
        expect(finishChallengeIds).toEqual(['wa_chal_2', 'wa_chal_3']);
      } finally {
        vi.useRealTimers();
      }
    });

    it('aborts an in-flight WebAuthn ceremony when cancelled while busy', async () => {
      let capturedSignal: AbortSignal | undefined;
      const getMock = vi.fn((options?: CredentialRequestOptions) => {
        capturedSignal = options?.signal;
        return new Promise((_resolve, reject) => {
          options?.signal?.addEventListener('abort', () => {
            reject(new DOMException('Aborted', 'AbortError'));
          });
        });
      });
      installWebAuthnEnv({ get: getMock, userActivationActive: false });

      globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/status')) {
          return new Response(
            JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/assert/options')) {
          return new Response(
            JSON.stringify({
              challenge_id: 'wa_abort_1',
              challenge: 'AQIDBA',
              rp_id: 'example.test',
              allow_credentials: ['AQIDBA'],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
      if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');

      approvalPrompt.value.retryWebAuthn();
      expect(getMock).toHaveBeenCalledTimes(1);
      expect(capturedSignal).toBeDefined();
      expect(capturedSignal?.aborted).toBe(false);
      expect(approvalPrompt.value.busy).toBe(true);

      approvalPrompt.value.cancel();
      expect(capturedSignal?.aborted).toBe(true);
      await expect(attestPromise).rejects.toThrow('Approval session confirmation was cancelled');
      expect(approvalPrompt.value).toBeNull();
    });

    it('keeps OOB confirmation fallback available immediately when finish fails and options refresh stalls', async () => {
      vi.useFakeTimers();
      try {
        let optionsCalls = 0;
        let stalledRefreshAborted = false;
        const getMock = vi.fn(async () => ({
          rawId: new Uint8Array([1, 2, 3, 4]).buffer,
          response: {
            clientDataJSON: new Uint8Array([5, 6]).buffer,
            authenticatorData: new Uint8Array([7, 8]).buffer,
            signature: new Uint8Array([9, 10]).buffer,
          },
        }));
        installWebAuthnEnv({ get: getMock, userActivationActive: true });

        globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return Promise.resolve(new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/webauthn/assert/options')) {
            optionsCalls += 1;
            if (optionsCalls === 1) {
              return Promise.resolve(new Response(
                JSON.stringify({
                  challenge_id: 'wa_initial_1',
                  challenge: 'AQIDBA',
                  rp_id: 'example.test',
                  allow_credentials: ['AQIDBA'],
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
              ));
            }
            return new Promise<Response>((_resolve, reject) => {
              init?.signal?.addEventListener('abort', () => {
                stalledRefreshAborted = true;
                reject(new DOMException('Aborted', 'AbortError'));
              });
            });
          }
          if (url.endsWith('/webauthn/assert/finish')) {
            return Promise.resolve(new Response(
              JSON.stringify({ error: 'signature rejected' }),
              { status: 403, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/oob/request')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                confirmation_id: 'oob_unblocked_1',
                code: '9911-2233',
                expires_in_secs: 300,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.includes('/oob/status/oob_unblocked_1')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_oob_unblocked',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          return Promise.resolve(new Response('not found', { status: 404 }));
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        expect(approvalPrompt.value.busy).toBe(false);
        expect(approvalPrompt.value.errorMessage).toContain('signature rejected');

        approvalPrompt.value.useOobCode();
        expect(stalledRefreshAborted).toBe(true);
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('9911-2233'));

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
      } finally {
        vi.useRealTimers();
      }
    });

    it('times out a stalled challenge refresh instead of leaving the prompt stuck busy', async () => {
      vi.useFakeTimers();
      try {
        let optionsCalls = 0;
        let refreshAborted = false;
        installWebAuthnEnv({ get: vi.fn(), userActivationActive: false });

        globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return Promise.resolve(new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/webauthn/assert/options')) {
            optionsCalls += 1;
            if (optionsCalls === 1) {
              return Promise.resolve(new Response(
                JSON.stringify({
                  challenge_id: 'wa_timeout_1',
                  challenge: 'AQIDBA',
                  rp_id: 'example.test',
                  allow_credentials: ['AQIDBA'],
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
              ));
            }
            return new Promise<Response>((_resolve, reject) => {
              init?.signal?.addEventListener('abort', () => {
                refreshAborted = true;
                reject(new DOMException('Aborted', 'AbortError'));
              });
            });
          }
          return Promise.resolve(new Response('not found', { status: 404 }));
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));

        await vi.advanceTimersByTimeAsync(150_000);
        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        approvalPrompt.value.retryWebAuthn();
        expect(approvalPrompt.value.busy).toBe(true);

        await vi.advanceTimersByTimeAsync(10_000);
        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('webauthn');
          if (approvalPrompt.value?.kind === 'webauthn') {
            expect(approvalPrompt.value.busy).toBe(false);
            expect(approvalPrompt.value.errorMessage).toContain('Timed out preparing passkey verification');
          }
        });
        expect(refreshAborted).toBe(true);

        approvalPrompt.value.cancel();
        await expect(attestPromise).rejects.toThrow('Approval session confirmation was cancelled');
      } finally {
        vi.useRealTimers();
      }
    });

    it('opens the recovery prompt when the initial options request times out so OOB fallback stays reachable', async () => {
      vi.useFakeTimers();
      try {
        let optionsStarted = false;
        installWebAuthnEnv({ get: vi.fn(), userActivationActive: true });

        globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return Promise.resolve(new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/webauthn/assert/options')) {
            optionsStarted = true;
            return new Promise<Response>((_resolve, reject) => {
              init?.signal?.addEventListener('abort', () => {
                reject(new DOMException('Aborted', 'AbortError'));
              });
            });
          }
          if (url.endsWith('/oob/request')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                confirmation_id: 'oob_after_options_timeout',
                code: '4455-6677',
                expires_in_secs: 300,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.includes('/oob/status/oob_after_options_timeout')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_oob_options_timeout',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          return Promise.resolve(new Response('not found', { status: 404 }));
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(optionsStarted).toBe(true));
        await vi.advanceTimersByTimeAsync(10_000);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        expect(approvalPrompt.value.busy).toBe(false);
        expect(approvalPrompt.value.errorMessage).toContain('Timed out preparing passkey verification');

        approvalPrompt.value.useOobCode();
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('4455-6677'));

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
      } finally {
        vi.useRealTimers();
      }
    });

    it('times out a stalled finish request and re-enables both retry and confirmation code', async () => {
      vi.useFakeTimers();
      try {
        let finishStarted = false;
        let finishAborted = false;
        installWebAuthnEnv({
          get: vi.fn(async () => ({
            rawId: new Uint8Array([1, 2, 3, 4]).buffer,
            response: {
              clientDataJSON: new Uint8Array([5, 6]).buffer,
              authenticatorData: new Uint8Array([7, 8]).buffer,
              signature: new Uint8Array([9, 10]).buffer,
            },
          })),
          userActivationActive: false,
        });

        globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return Promise.resolve(new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/webauthn/assert/options')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                challenge_id: 'wa_stalled_finish',
                challenge: 'AQIDBA',
                rp_id: 'example.test',
                allow_credentials: ['AQIDBA'],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.endsWith('/webauthn/assert/finish')) {
            finishStarted = true;
            return new Promise<Response>((_resolve, reject) => {
              init?.signal?.addEventListener('abort', () => {
                finishAborted = true;
                reject(new DOMException('Aborted', 'AbortError'));
              });
            });
          }
          if (url.endsWith('/oob/request')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                confirmation_id: 'oob_after_finish_timeout',
                code: '7788-9900',
                expires_in_secs: 300,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          if (url.includes('/oob/status/oob_after_finish_timeout')) {
            return Promise.resolve(new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_oob_finish_timeout',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ));
          }
          return Promise.resolve(new Response('not found', { status: 404 }));
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');

        approvalPrompt.value.retryWebAuthn();
        expect(approvalPrompt.value.busy).toBe(true);
        await vi.waitFor(() => expect(finishStarted).toBe(true));

        await vi.advanceTimersByTimeAsync(10_000);
        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('webauthn');
          if (approvalPrompt.value?.kind === 'webauthn') {
            expect(approvalPrompt.value.busy).toBe(false);
            expect(approvalPrompt.value.errorMessage).toContain('Timed out completing passkey verification');
          }
        });
        expect(finishAborted).toBe(true);

        if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        approvalPrompt.value.useOobCode();
        await vi.waitFor(() => expect(approvalOobPrompt.value?.code).toBe('7788-9900'));

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
      } finally {
        vi.useRealTimers();
      }
    });

    it('switches from assert recovery to replacement enrollment and invokes credentials.create synchronously', async () => {
      vi.useFakeTimers();
      try {
        const enrollRequestBodies: unknown[] = [];
        const createMock = vi.fn(async (_opts?: CredentialCreationOptions) => ({
          rawId: new Uint8Array([11, 12, 13, 14]).buffer,
          response: {
            clientDataJSON: new Uint8Array([15, 16]).buffer,
            attestationObject: new Uint8Array([17, 18]).buffer,
          },
        }));
        const getMock = vi.fn(async () => {
          throw new DOMException('No passkeys found', 'NotAllowedError');
        });
        installWebAuthnEnv({ create: createMock, get: getMock, userActivationActive: true });

        globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.endsWith('/status')) {
            return new Response(
              JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/assert/options')) {
            return new Response(
              JSON.stringify({
                challenge_id: 'wa_assert_missing',
                challenge: 'AQIDBA',
                rp_id: 'example.test',
                allow_credentials: ['AQIDBA'],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/enroll/options')) {
            enrollRequestBodies.push(JSON.parse(String(init?.body ?? '{}')));
            return new Response(
              JSON.stringify({
                challenge_id: 'wa_enroll_replace_1',
                challenge: 'BQYHCA',
                rp_id: 'example.test',
                user_id: 'AQIDBA',
                user_name: 'iPhone',
                exclude_credentials: [],
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.endsWith('/webauthn/enroll/finish')) {
            return new Response(
              JSON.stringify({
                enrolled: false,
                pending_oob: {
                  confirmation_id: 'oob_replace_1',
                  code: '4455-6677',
                  expires_in_secs: 300,
                },
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (url.includes('/oob/status/oob_replace_1')) {
            return new Response(
              JSON.stringify({
                status: 'confirmed',
                approval_key_id: 'ak_replaced',
                expires_at: Math.floor(Date.now() / 1000) + 3600,
              }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
          }
          return new Response('not found', { status: 404 });
        }) as typeof fetch;

        const attestPromise = ensureAttestedApprovalKey(true);
        await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
        const assertPrompt = approvalPrompt.value;
        if (assertPrompt?.kind !== 'webauthn') throw new Error('expected webauthn prompt');
        expect(assertPrompt.errorMessage).toContain('Passkey verification did not complete');
        expect(assertPrompt.reEnrollPasskey).toBeTypeOf('function');

        assertPrompt.reEnrollPasskey?.();
        expect(createMock).not.toHaveBeenCalled();

        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('pair-again');
          if (approvalPrompt.value?.kind === 'pair-again') expect(approvalPrompt.value.busy).toBe(false);
        });

        expect(enrollRequestBodies).toEqual([{ replace: true }]);
        const enrollPrompt = approvalPrompt.value;
        if (enrollPrompt?.kind !== 'pair-again') throw new Error('expected re-pair prompt');
        expect(enrollPrompt.errorMessage).toBeNull();
        expect(enrollPrompt.useSessionCode).toBeUndefined();

        enrollPrompt.useCode();
        expect(createMock).toHaveBeenCalledTimes(1);
        const createArg = createMock.mock.calls[0]?.[0];
        expect(createArg?.publicKey?.authenticatorSelection).toEqual({
          residentKey: 'preferred',
          userVerification: 'required',
        });
        expect(createArg?.publicKey?.excludeCredentials).toEqual([]);

        await vi.waitFor(() => {
          expect(approvalPrompt.value?.kind).toBe('oob');
          if (approvalPrompt.value?.kind === 'oob') {
            expect(approvalPrompt.value.purpose).toBe('passkey-enrollment');
            expect(approvalPrompt.value.code).toBe('4455-6677');
          }
        });

        await vi.advanceTimersByTimeAsync(1500);
        const key = await attestPromise;
        expect(key.attested).toBe(true);
        expect(approvalPrompt.value).toBeNull();
      } finally {
        vi.useRealTimers();
      }
    });

    it('keeps the re-pair dialog interactive when replacement enrollment options fail to load', async () => {
      installWebAuthnEnv({ userActivationActive: false });

      globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/status')) {
          return new Response(
            JSON.stringify({ enrolled: true, credential_ids: ['AQIDBA'], active_key_count: 0 }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/assert/options')) {
          return new Response(
            JSON.stringify({
              challenge_id: 'wa_assert_ok',
              challenge: 'AQIDBA',
              rp_id: 'example.test',
              allow_credentials: ['AQIDBA'],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.endsWith('/webauthn/enroll/options')) {
          return new Response(JSON.stringify({ error: 'gateway unavailable' }), {
            status: 503,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch;

      const attestPromise = ensureAttestedApprovalKey(true);
      await vi.waitFor(() => expect(approvalPrompt.value?.kind).toBe('webauthn'));
      if (approvalPrompt.value?.kind !== 'webauthn') throw new Error('expected webauthn prompt');

      approvalPrompt.value.reEnrollPasskey?.();
      await vi.waitFor(() => {
        const prompt = approvalPrompt.peek();
        if (prompt?.kind !== 'pair-again') throw new Error('expected re-pair prompt');
        expect(prompt.busy).toBe(false);
        expect(prompt.errorMessage).toContain('gateway unavailable');
        expect(prompt.useSessionCode).toBeTypeOf('function');
      });

      approvalPrompt.peek()?.cancel();
      await expect(attestPromise).rejects.toThrow();
    });
  });
});
