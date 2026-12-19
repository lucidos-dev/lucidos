// @vitest-environment jsdom
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { webcrypto } from 'node:crypto';
// @ts-expect-error: same
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { sha256Bytes } from '../../utils/hmacSha256';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../../..');
const SPLASH_HTML: string = readFileSync(
  resolve(REPO_ROOT, 'crates/lucidos-gateway/src/diagnostic_splash.html'),
  'utf8',
);
const SPLASH_JS: string = readFileSync(
  resolve(REPO_ROOT, 'crates/lucidos-gateway/src/diagnostic_splash.js'),
  'utf8',
);

const originalFetch = globalThis.fetch;
const originalCrypto = Object.getOwnPropertyDescriptor(globalThis, 'crypto');
const originalIsSecureContext = Object.getOwnPropertyDescriptor(window, 'isSecureContext');
const originalCredentials = Object.getOwnPropertyDescriptor(navigator, 'credentials');
const originalPublicKeyCredential = Object.getOwnPropertyDescriptor(
  globalThis,
  'PublicKeyCredential',
);
const originalTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;

function fromBase64Url(encoded: string): Uint8Array<ArrayBuffer> {
  const padded = encoded.replace(/-/g, '+').replace(/_/g, '/');
  const binary = atob(padded + '='.repeat((4 - (padded.length % 4)) % 4));
  const out = new Uint8Array(new ArrayBuffer(binary.length));
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

function encodeCanonicalPayload(
  cardKind: string,
  source: string,
  bodySha256: string,
  decision: string,
  nonce: string,
  timestamp: string,
): Uint8Array<ArrayBuffer> {
  const encoder = new TextEncoder();
  const fields = [
    'lucidos/owner-approval/v1',
    cardKind,
    source,
    bodySha256,
    decision,
    '',
    'false',
    nonce,
    timestamp,
  ];
  const chunks = fields.map((f) => {
    const data = encoder.encode(f);
    const prefix = encoder.encode(`${data.byteLength}:`);
    const out = new Uint8Array(prefix.byteLength + data.byteLength + 1);
    out.set(prefix, 0);
    out.set(data, prefix.byteLength);
    out[prefix.byteLength + data.byteLength] = 0x0a;
    return out;
  });
  const total = chunks.reduce((s, c) => s + c.byteLength, 0);
  const joined = new Uint8Array(new ArrayBuffer(total));
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return joined;
}

function mountSplash(): {
  link: HTMLAnchorElement;
  dialog: HTMLDialogElement;
  sendBtn: HTMLButtonElement;
  passkeyBtn: HTMLButtonElement;
  oobBtn: HTMLButtonElement;
  statusEl: HTMLElement;
} {
  document.body.innerHTML = `<a href="#" data-diagnostic-source="broken">Send diagnostics</a>${SPLASH_HTML}`;
  const dialog = document.querySelector('[data-diagnostic-dialog]') as HTMLDialogElement;
  dialog.showModal = () => {
    dialog.setAttribute('open', '');
  };
  dialog.close = () => {
    dialog.removeAttribute('open');
    dialog.dispatchEvent(new Event('close'));
  };
  new Function(SPLASH_JS)();
  return {
    link: document.querySelector('[data-diagnostic-source]') as HTMLAnchorElement,
    dialog,
    sendBtn: document.querySelector('[data-diagnostic-send]') as HTMLButtonElement,
    passkeyBtn: document.querySelector('[data-diagnostic-passkey]') as HTMLButtonElement,
    oobBtn: document.querySelector('[data-diagnostic-oob]') as HTMLButtonElement,
    statusEl: document.querySelector('[data-diagnostic-status]') as HTMLElement,
  };
}

const sampleOptions = {
  destinations: [
    {
      destination: { kind: 'workspace', workspace: 'inbox' },
      label: 'Inbox',
      consent: 'Plaintext diagnostic bundle to Inbox.',
      unavailable: null,
    },
  ],
  unreachable_gateways: [],
  note_max_chars: 1000,
  note_consent: 'Your note is included.',
};

beforeEach(() => {
  vi.useRealTimers();
});

afterEach(() => {
  document.body.innerHTML = '';
  globalThis.fetch = originalFetch;
  if (originalCrypto) Object.defineProperty(globalThis, 'crypto', originalCrypto);
  if (originalIsSecureContext) {
    Object.defineProperty(window, 'isSecureContext', originalIsSecureContext);
  }
  if (originalCredentials) {
    Object.defineProperty(navigator, 'credentials', originalCredentials);
  } else {
    delete (navigator as unknown as { credentials?: unknown }).credentials;
  }
  if (originalPublicKeyCredential) {
    Object.defineProperty(globalThis, 'PublicKeyCredential', originalPublicKeyCredential);
  } else {
    delete (globalThis as unknown as { PublicKeyCredential?: unknown }).PublicKeyCredential;
  }
  if (originalTauri === undefined) {
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  } else {
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = originalTauri;
  }
  vi.restoreAllMocks();
});

describe('diagnostic_splash.js', () => {
  it.each(['session', 'passkey enrollment', 'closed dialog', 'reopened dialog'] as const)('handles approval for %s without crypto.subtle', async (purpose) => {
    const enrolling = purpose === 'passkey enrollment';
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: {
        getRandomValues: (arr: Uint8Array) => webcrypto.getRandomValues(arr),
      },
    });
    Object.defineProperty(window, 'isSecureContext', {
      configurable: true,
      value: enrolling,
    });
    Object.defineProperty(globalThis, 'PublicKeyCredential', {
      configurable: true,
      value: enrolling ? function PublicKeyCredential() {} : undefined,
    });
    Object.defineProperty(navigator, 'userActivation', {
      configurable: true,
      value: { isActive: true },
    });
    Object.defineProperty(navigator, 'credentials', {
      configurable: true,
      value: {
        create: vi.fn(async () => ({
          rawId: new Uint8Array([1]).buffer,
          response: {
            clientDataJSON: new Uint8Array([2]).buffer,
            attestationObject: new Uint8Array([3]).buffer,
          },
        })),
      },
    });

    let registeredSpki = '';
    let signedHeaders: Record<string, string> = {};
    let signedBody = '';
    let sendAttempts = 0;
    let announced = false;
    const withdrawals: string[] = [];
    let finishWithdrawal!: () => void;
    const withdrawalFinished = new Promise<void>((resolve) => { finishWithdrawal = resolve; });
    let releaseStatus!: () => void;
    const statusReleased = new Promise<void>((resolve) => { releaseStatus = resolve; });

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) {
        return Response.json(sampleOptions);
      }
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        sendAttempts += 1;
        if (!new Headers(init?.headers).has('x-lucidos-approval-key-id')) {
          return Response.json(
            { error: 'Approval attestation is required', reason: 'approval_attestation_required', changed: false },
            { status: 403 },
          );
        }
        signedHeaders = (init?.headers ?? {}) as Record<string, string>;
        signedBody = String(init?.body ?? '');
        return Response.json({ destination: 'Inbox', report_code: null, recording: 'recorded' });
      }
      if (enrolling && url.endsWith('/approval-keys/status')) {
        return Response.json({ enrolled: false });
      }
      if (enrolling && url.endsWith('/webauthn/enroll/options')) {
        return Response.json({
          challenge_id: 'we_1', challenge: 'AQ', rp_id: 'localhost',
          user_id: 'AQ', user_name: 'owner', exclude_credentials: [],
        });
      }
      if (enrolling && url.endsWith('/webauthn/enroll/finish')) {
        const parsed = JSON.parse(String(init?.body ?? '{}')) as { approval_public_key_spki: string; defer_listing: boolean };
        expect(parsed.defer_listing).toBe(true);
        registeredSpki = parsed.approval_public_key_spki;
        return Response.json({ pending_oob: { confirmation_id: 'oob-1', code: '1234-5678', listing_deferred: true } });
      }
      if (!enrolling && url === '/~/api/v1/auth/approval-keys/oob/request') {
        const parsed = JSON.parse(String(init?.body ?? '{}')) as { public_key_spki: string; defer_listing: boolean };
        expect(parsed.defer_listing).toBe(true);
        registeredSpki = parsed.public_key_spki;
        return Response.json({ confirmation_id: `oob-${sendAttempts}`, code: sendAttempts === 1 ? '1234-5678' : '9876-5432', listing_deferred: true });
      }
      if (url.startsWith('/~/api/v1/auth/approval-keys/oob/request/oob-')) {
        if (init?.method === 'DELETE') {
          withdrawals.push(url.split('/').pop()!);
          if (purpose === 'reopened dialog' && withdrawals.length === 1) await withdrawalFinished;
          return new Response(null, { status: 204 });
        }
        expect(init?.method).toBe('PUT');
        announced = true;
        if (enrolling) throw new TypeError('Connection dropped');
        return new Response(null, { status: 204 });
      }
      if (url === '/~/api/v1/auth/approval-keys/oob/status/oob-1') {
        expect(announced).toBe(true);
        await statusReleased;
        return Response.json({ status: 'confirmed', expires_at: Math.floor(Date.now() / 1000) + 3600 });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    const { link, dialog, sendBtn, statusEl } = mountSplash();
    link.click();
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

    sendBtn.click();
    await vi.waitFor(() => {
      expect(statusEl.textContent).toContain('lucidos approvals confirm 1234-5678');
      if (enrolling) {
        expect(statusEl.textContent).toContain('You created a passkey on this device.');
        expect(statusEl.textContent).toContain('Confirm this one-time code to activate your passkey and this browser session.');
        expect(statusEl.textContent).toContain('Future sessions only need your passkey.');
      } else {
        expect(statusEl.textContent).toContain('Confirm this browser session to send the diagnostic bundle.');
        expect(statusEl.textContent).not.toContain('passkey');
      }
    });
    if (purpose === 'closed dialog' || purpose === 'reopened dialog') {
      dialog.close();
      await vi.waitFor(() => expect(withdrawals).toEqual(['oob-1']));
      expect(sendAttempts).toBe(1);
      if (purpose === 'reopened dialog') {
        link.click();
        await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));
        sendBtn.click();
        await vi.waitFor(() => expect(statusEl.textContent).toContain('9876-5432'));
        finishWithdrawal();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(statusEl.textContent).toContain('9876-5432');
        dialog.close();
        await vi.waitFor(() => expect(withdrawals).toEqual(['oob-1', 'oob-2']));
        expect(sendAttempts).toBe(2);
      }
      return;
    }
    releaseStatus();
    await vi.waitFor(
      () => expect(statusEl.textContent).toContain('Sent to Inbox.'),
      { timeout: 5000 },
    );

    expect(registeredSpki).not.toBe('');
    expect(signedHeaders['x-lucidos-approval-key-id']).toMatch(/^ak_/);
    const bodyHex = Array.from(
      sha256Bytes(new TextEncoder().encode(signedBody)),
      (b) => b.toString(16).padStart(2, '0'),
    ).join('');
    const payload = encodeCanonicalPayload(
      'diagnostic-send',
      'broken',
      bodyHex,
      'send',
      signedHeaders['x-lucidos-approval-nonce'],
      signedHeaders['x-lucidos-approval-timestamp'],
    );
    const pubKey = await webcrypto.subtle.importKey(
      'spki',
      fromBase64Url(registeredSpki),
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['verify'],
    );
    const valid = await webcrypto.subtle.verify(
      { name: 'ECDSA', hash: 'SHA-256' },
      pubKey,
      fromBase64Url(signedHeaders['x-lucidos-approval-signature']),
      payload,
    );
    expect(valid).toBe(true);
  });

  it('does not abort the new recipient load when the previous close event arrives late', async () => {
    globalThis.fetch = vi.fn(async (_input, init) => {
      await Promise.resolve();
      init?.signal?.throwIfAborted();
      return Response.json(sampleOptions);
    }) as typeof fetch;
    const { link, dialog, sendBtn } = mountSplash();
    link.click();
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));
    dialog.removeAttribute('open');
    link.click();
    dialog.dispatchEvent(new Event('close'));
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));
  });

  it.each(['retry', 'close during refresh'])('handles a fresh-gesture passkey %s', async (scenario) => {
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: webcrypto,
    });
    Object.defineProperty(window, 'isSecureContext', {
      configurable: true,
      value: true,
    });
    Object.defineProperty(globalThis, 'PublicKeyCredential', {
      configurable: true,
      value: function PublicKeyCredential() {},
    });

    let getCalls = 0;
    Object.defineProperty(navigator, 'credentials', {
      configurable: true,
      value: {
        get: vi.fn(async () => {
          getCalls += 1;
          if (getCalls === 1) {
            throw new DOMException('Transient user activation expired', 'NotAllowedError');
          }
          return {
            rawId: new Uint8Array([1, 2, 3]).buffer,
            response: {
              clientDataJSON: new Uint8Array([4, 5]).buffer,
              authenticatorData: new Uint8Array([6, 7]).buffer,
              signature: new Uint8Array([8, 9]).buffer,
            },
          };
        }),
      },
    });

    let sendAttempts = 0;
    let challengeReads = 0;
    let finishRefresh!: () => void;
    const refreshFinished = new Promise<void>((resolve) => { finishRefresh = resolve; });
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) return Response.json(sampleOptions);
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        sendAttempts += 1;
        if (sendAttempts === 1) {
          return Response.json(
            { error: 'Approval required', reason: 'approval_attestation_required', changed: false },
            { status: 403 },
          );
        }
        return Response.json({ destination: 'Inbox', report_code: null, recording: 'recorded' });
      }
      if (url === '/~/api/v1/auth/approval-keys/status') return Response.json({ enrolled: true });
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/options') {
        if (++challengeReads === 2) await refreshFinished;
        return Response.json({
          challenge_id: 'ch-1',
          challenge: 'AQID',
          rp_id: 'localhost',
          allow_credentials: ['AQID'],
        });
      }
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/finish') {
        if (scenario === 'close during refresh') return Response.json({ error: 'Verify again' }, { status: 400 });
        return Response.json({ expires_at: Math.floor(Date.now() / 1000) + 3600 });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    const { link, dialog, sendBtn, passkeyBtn, oobBtn, statusEl } = mountSplash();
    link.click();
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

    sendBtn.click();
    await vi.waitFor(() => expect(passkeyBtn.hidden).toBe(false));
    expect(oobBtn.hidden).toBe(false);

    passkeyBtn.click();
    if (scenario === 'close during refresh') {
      await vi.waitFor(() => expect(challengeReads).toBe(2));
      dialog.close();
      link.click();
      await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));
      finishRefresh();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(passkeyBtn.hidden).toBe(true);
      expect(oobBtn.hidden).toBe(true);
      expect(statusEl.textContent).not.toContain('Verify again');
      return;
    }
    await vi.waitFor(() => expect(statusEl.textContent).toContain('Sent to Inbox.'));
    expect(passkeyBtn.hidden).toBe(true);
    expect(getCalls).toBe(2);
  });

  it('keeps Send retryable and displays message when Tauri attestation rejects with a string', async () => {
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: webcrypto,
    });
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke: vi.fn(async () => {
        throw 'Keychain locked by user';
      }),
    };

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) return Response.json(sampleOptions);
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        return Response.json(
          { error: 'Approval required', reason: 'approval_attestation_required', changed: false },
          { status: 403 },
        );
      }
      if (url === '/~/api/v1/auth/session') {
        return Response.json({ paired: true, device_id: 'dev-1' });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    const { link, sendBtn, statusEl } = mountSplash();
    link.click();
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

    sendBtn.click();
    await vi.waitFor(() => expect(statusEl.textContent).toContain('Keychain locked by user'));
    expect(statusEl.textContent).not.toContain('Lucidos did not receive an answer');
    expect(sendBtn.disabled).toBe(false);
  });

  it('refreshes an expired WebAuthn challenge before starting passkey verification on retry', async () => {
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: webcrypto,
    });
    Object.defineProperty(window, 'isSecureContext', {
      configurable: true,
      value: true,
    });
    (globalThis as unknown as { PublicKeyCredential: unknown }).PublicKeyCredential = function PublicKeyCredential() {};

    let nowMs = 1_700_000_000_000;
    const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => nowMs);
    let getCalls = 0;
    Object.defineProperty(navigator, 'credentials', {
      configurable: true,
      value: {
        get: vi.fn(async () => {
          getCalls += 1;
          if (getCalls === 1) {
            throw new DOMException('Not allowed', 'NotAllowedError');
          }
          return {
            rawId: new Uint8Array([1, 2, 3]).buffer,
            response: {
              clientDataJSON: new Uint8Array([4, 5, 6]).buffer,
              authenticatorData: new Uint8Array([7, 8, 9]).buffer,
              signature: new Uint8Array([10, 11, 12]).buffer,
            },
          };
        }),
      },
    });

    let optionsCalls = 0;
    let finishChallengeId: string | null = null;
    let sendAttempts = 0;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) return Response.json(sampleOptions);
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        sendAttempts += 1;
        if (sendAttempts === 1) {
          return Response.json(
            { error: 'Approval required', reason: 'approval_attestation_required', changed: false },
            { status: 403 },
          );
        }
        return Response.json({ destination: 'Inbox', report_code: null, recording: 'recorded' });
      }
      if (url === '/~/api/v1/auth/approval-keys/status') return Response.json({ enrolled: true });
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/options') {
        optionsCalls += 1;
        return Response.json({
          challenge_id: `ch-${optionsCalls}`,
          challenge: 'AQID',
          rp_id: 'localhost',
          allow_credentials: ['AQID'],
        });
      }
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/finish') {
        const parsed = JSON.parse(String(init?.body ?? '{}'));
        finishChallengeId = parsed.challenge_id;
        return Response.json({ expires_at: Math.floor(nowMs / 1000) + 3600 });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    try {
      const { link, sendBtn, passkeyBtn, statusEl } = mountSplash();
      link.click();
      await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

      sendBtn.click();
      await vi.waitFor(() => expect(passkeyBtn.hidden).toBe(false));
      expect(optionsCalls).toBe(1);
      expect(getCalls).toBe(1);

      nowMs += 310_000;
      passkeyBtn.click();
      await vi.waitFor(() => expect(statusEl.textContent).toContain('Verification challenge refreshed.'));
      expect(optionsCalls).toBe(2);
      expect(getCalls).toBe(1);
      expect(passkeyBtn.disabled).toBe(false);

      passkeyBtn.click();
      await vi.waitFor(() => expect(statusEl.textContent).toContain('Sent to Inbox.'));
      expect(getCalls).toBe(2);
      expect(finishChallengeId).toBe('ch-2');
    } finally {
      nowSpy.mockRestore();
    }
  });

  it('keeps the confirmation-code fallback available when passkey challenge refresh fails', async () => {
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: webcrypto,
    });
    Object.defineProperty(window, 'isSecureContext', {
      configurable: true,
      value: true,
    });
    (globalThis as unknown as { PublicKeyCredential: unknown }).PublicKeyCredential = function PublicKeyCredential() {};

    let nowMs = 1_700_000_000_000;
    const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => nowMs);
    Object.defineProperty(navigator, 'credentials', {
      configurable: true,
      value: {
        get: vi.fn(async () => {
          throw new DOMException('Not allowed', 'NotAllowedError');
        }),
      },
    });

    let optionsCalls = 0;
    let sendAttempts = 0;
    let oobStarted = false;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) return Response.json(sampleOptions);
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        sendAttempts += 1;
        if (sendAttempts === 1) {
          return Response.json(
            { error: 'Approval required', reason: 'approval_attestation_required', changed: false },
            { status: 403 },
          );
        }
        return Response.json({ destination: 'Inbox', report_code: null, recording: 'recorded' });
      }
      if (url === '/~/api/v1/auth/approval-keys/status') return Response.json({ enrolled: true });
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/options') {
        optionsCalls += 1;
        if (optionsCalls === 1) {
          return Response.json({
            challenge_id: 'ch-1',
            challenge: 'AQID',
            rp_id: 'localhost',
            allow_credentials: ['AQID'],
          });
        }
        return Response.json({ error: 'Temporary options outage' }, { status: 503 });
      }
      if (url === '/~/api/v1/auth/approval-keys/oob/request') {
        oobStarted = true;
        return Response.json({
          confirmation_id: 'oob-1',
          code: 'ABCD-1234',
        });
      }
      if (url === '/~/api/v1/auth/approval-keys/oob/status/oob-1') {
        return Response.json({
          status: 'confirmed',
          expires_at: Math.floor(nowMs / 1000) + 3600,
        });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    try {
      const { link, sendBtn, passkeyBtn, oobBtn, statusEl } = mountSplash();
      link.click();
      await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

      sendBtn.click();
      await vi.waitFor(() => expect(passkeyBtn.hidden).toBe(false));
      expect(oobBtn.hidden).toBe(false);

      nowMs += 310_000;
      passkeyBtn.click();
      await vi.waitFor(() => expect(statusEl.textContent).toContain('Temporary options outage'));
      expect(passkeyBtn.hidden).toBe(false);
      expect(oobBtn.hidden).toBe(false);
      expect(oobBtn.disabled).toBe(false);

      oobBtn.click();
      await vi.waitFor(() => expect(statusEl.textContent).toContain('Sent to Inbox.'), { timeout: 4000 });
      expect(oobStarted).toBe(true);
      expect(sendAttempts).toBe(2);
    } finally {
      nowSpy.mockRestore();
    }
  });

  it('opens confirmation-code fallback when initial passkey finish and replacement challenge both fail', async () => {
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: webcrypto,
    });
    Object.defineProperty(window, 'isSecureContext', {
      configurable: true,
      value: true,
    });
    (globalThis as unknown as { PublicKeyCredential: unknown }).PublicKeyCredential = function PublicKeyCredential() {};

    Object.defineProperty(navigator, 'credentials', {
      configurable: true,
      value: {
        get: vi.fn(async () => ({
          rawId: new Uint8Array([1, 2, 3]).buffer,
          response: {
            clientDataJSON: new Uint8Array([4, 5, 6]).buffer,
            authenticatorData: new Uint8Array([7, 8, 9]).buffer,
            signature: new Uint8Array([10, 11, 12]).buffer,
          },
        })),
      },
    });

    let optionsCalls = 0;
    let sendAttempts = 0;
    let oobStarted = false;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith('/~/api/v1/diagnostic-bundles/options')) return Response.json(sampleOptions);
      if (url === '/~/api/v1/diagnostic-bundles/send') {
        sendAttempts += 1;
        if (sendAttempts === 1) {
          return Response.json(
            { error: 'Approval required', reason: 'approval_attestation_required', changed: false },
            { status: 403 },
          );
        }
        return Response.json({ destination: 'Inbox', report_code: null, recording: 'recorded' });
      }
      if (url === '/~/api/v1/auth/approval-keys/status') return Response.json({ enrolled: true });
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/options') {
        optionsCalls += 1;
        if (optionsCalls === 1) {
          return Response.json({
            challenge_id: 'ch-1',
            challenge: 'AQID',
            rp_id: 'localhost',
            allow_credentials: ['AQID'],
          });
        }
        return Response.json({ error: 'Challenge service down' }, { status: 503 });
      }
      if (url === '/~/api/v1/auth/approval-keys/webauthn/assert/finish') {
        return Response.json({ error: 'Signature verification failed' }, { status: 403 });
      }
      if (url === '/~/api/v1/auth/approval-keys/oob/request') {
        oobStarted = true;
        return Response.json({
          confirmation_id: 'oob-2',
          code: 'EFGH-5678',
        });
      }
      if (url === '/~/api/v1/auth/approval-keys/oob/status/oob-2') {
        return Response.json({
          status: 'confirmed',
          expires_at: Math.floor(Date.now() / 1000) + 3600,
        });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    }) as unknown as typeof fetch;

    const { link, sendBtn, passkeyBtn, oobBtn, statusEl } = mountSplash();
    link.click();
    await vi.waitFor(() => expect(sendBtn.disabled).toBe(false));

    sendBtn.click();
    await vi.waitFor(() => expect(statusEl.textContent).toContain('Challenge service down'));
    expect(passkeyBtn.hidden).toBe(false);
    expect(oobBtn.hidden).toBe(false);
    expect(oobBtn.disabled).toBe(false);

    oobBtn.click();
    await vi.waitFor(() => expect(statusEl.textContent).toContain('Sent to Inbox.'), { timeout: 4000 });
    expect(oobStarted).toBe(true);
    expect(sendAttempts).toBe(2);
  });
});
