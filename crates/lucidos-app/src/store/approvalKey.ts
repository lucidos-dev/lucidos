import { signal } from '@preact/signals';
import type { AnswerKind } from './thread-events';
import { isTauri } from '../utils/platform';
import { invoke } from '../utils/tauri';
import { pairingSession, type PairingSession } from '../api/client/pairing';
import { generateP256KeyPair, signP256 } from '../utils/p256Fallback';

export const HEADER_APPROVAL_KEY_ID = 'x-lucidos-approval-key-id';
export const HEADER_APPROVAL_NONCE = 'x-lucidos-approval-nonce';
export const HEADER_APPROVAL_TIMESTAMP = 'x-lucidos-approval-timestamp';
export const HEADER_APPROVAL_SIGNATURE = 'x-lucidos-approval-signature';
export const HEADER_APPROVAL_THREAD_ID = 'x-lucidos-approval-thread-id';

export const REASON_APPROVAL_ATTESTATION_REQUIRED = 'approval_attestation_required';

const CLIENT_SIGNATURE_DOMAIN = 'lucidos/owner-approval/v1';
const AUTH_APPROVAL_KEYS_BASE = '/~/api/v1/auth/approval-keys';
const EXPIRY_MARGIN_SECS = 60;
const OOB_POLL_INTERVAL_MS = 1500;
const GATEWAY_SESSION_TIMEOUT_MS = 5000;

export type OwnerApprovalCardKind =
  | 'answer-question'
  | 'command-permission'
  | 'mcp-permission'
  | 'coding-agent-permission';

export interface OwnerApprovalBindingInput {
  cardKind: OwnerApprovalCardKind;
  threadId: string;
  cardOrRequestId: string;
  decision: string;
  persistScope?: string;
  alwaysDeny?: boolean;
}

export type SessionApprovalKey =
  | {
      backend: 'webcrypto';
      id: string;
      keyPair: CryptoKeyPair;
      publicKeySpki: string;
      attested: boolean;
      expiresAt?: number;
    }
  | {
      backend: 'p256-fallback';
      id: string;
      privateKey: bigint;
      publicKeySpki: string;
      attested: boolean;
      expiresAt?: number;
    };

export interface ApprovalOobPrompt {
  confirmationId: string;
  code: string;
  expiresInSecs: number;
  cancel: () => void;
}

export const approvalOobPrompt = signal<ApprovalOobPrompt | null>(null);

let sessionKey: SessionApprovalKey | null = null;
let inFlightAttestation: Promise<SessionApprovalKey> | null = null;

export function resetApprovalKeyForTest(): void {
  sessionKey = null;
  inFlightAttestation = null;
  approvalOobPrompt.value = null;
}

export function getActiveApprovalKeyForTest(): SessionApprovalKey | null {
  return sessionKey;
}

export function canonicalAnswerDecision(answer: AnswerKind): string {
  switch (answer.kind) {
    case 'Selected':
      return `selected:${answer.option_id}`;
    case 'FreeText':
      return `free-text:${answer.text}`;
    case 'MultiSelected':
      return `multi-selected:${answer.option_ids.join(',')}:${answer.text ?? ''}`;
    case 'HookInput':
      return `hook-input:${Boolean(answer.create)}:${answer.value ?? ''}`;
    case 'Canceled':
      return 'canceled';
    case 'Superseded':
      return 'superseded';
  }
}

export function encodeCanonicalApprovalPayload(
  binding: OwnerApprovalBindingInput,
  nonce: string,
  timestamp: number,
): Uint8Array {
  const encoder = new TextEncoder();
  const fields = [
    CLIENT_SIGNATURE_DOMAIN,
    binding.cardKind,
    binding.threadId,
    binding.cardOrRequestId,
    binding.decision,
    binding.persistScope ?? '',
    binding.alwaysDeny ? 'true' : 'false',
    nonce,
    String(timestamp),
  ];
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (const field of fields) {
    const fieldBytes = encoder.encode(field);
    const prefix = encoder.encode(`${fieldBytes.byteLength}:`);
    const chunk = new Uint8Array(prefix.byteLength + fieldBytes.byteLength + 1);
    chunk.set(prefix, 0);
    chunk.set(fieldBytes, prefix.byteLength);
    chunk[prefix.byteLength + fieldBytes.byteLength] = 0x0a;
    chunks.push(chunk);
    total += chunk.byteLength;
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

function toBase64Url(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = '';
  for (let i = 0; i < view.byteLength; i++) {
    binary += String.fromCharCode(view[i]);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function fromBase64Url(encoded: string): Uint8Array<ArrayBuffer> {
  const padded = encoded.replace(/-/g, '+').replace(/_/g, '/');
  const padLen = (4 - (padded.length % 4)) % 4;
  const binary = atob(padded + '='.repeat(padLen));
  const buf = new ArrayBuffer(binary.length);
  const out = new Uint8Array(buf);
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

function randomBase64Url(byteLen: number): string {
  const buf = new Uint8Array(byteLen);
  crypto.getRandomValues(buf);
  return toBase64Url(buf);
}

function isKeyValidNow(key: SessionApprovalKey | null): key is SessionApprovalKey {
  if (!key || !key.attested) return false;
  if (key.expiresAt === undefined) return true;
  const nowSecs = Math.floor(Date.now() / 1000);
  return key.expiresAt - EXPIRY_MARGIN_SECS > nowSecs;
}

async function generateEphemeralKey(): Promise<SessionApprovalKey> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    const keyPair = await crypto.subtle.generateKey(
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['sign', 'verify'],
    );
    const spki = await crypto.subtle.exportKey('spki', keyPair.publicKey);
    return {
      backend: 'webcrypto',
      id: `ak_${randomBase64Url(16)}`,
      keyPair,
      publicKeySpki: toBase64Url(spki),
      attested: false,
    };
  }
  const fallback = generateP256KeyPair();
  return {
    backend: 'p256-fallback',
    id: `ak_${randomBase64Url(16)}`,
    privateKey: fallback.privateKey,
    publicKeySpki: toBase64Url(fallback.publicKeySpki),
    attested: false,
  };
}

async function signPayloadBytes(
  key: SessionApprovalKey,
  payload: Uint8Array,
): Promise<string | null> {
  if (key.backend === 'webcrypto') {
    if (typeof crypto === 'undefined' || !crypto.subtle) {
      return null;
    }
    const signature = await crypto.subtle.sign(
      { name: 'ECDSA', hash: 'SHA-256' },
      key.keyPair.privateKey,
      payload as BufferSource,
    );
    return toBase64Url(signature);
  }
  return toBase64Url(signP256(key.privateKey, payload));
}

function threadHeaderFor(binding: OwnerApprovalBindingInput): Record<string, string> {
  if (binding.cardKind !== 'answer-question' && binding.threadId) {
    return { [HEADER_APPROVAL_THREAD_ID]: binding.threadId };
  }
  return {};
}

export async function signOwnerApprovalHeaders(
  binding: OwnerApprovalBindingInput,
): Promise<Record<string, string>> {
  const base = threadHeaderFor(binding);
  if (!isKeyValidNow(sessionKey)) {
    return base;
  }
  const nonce = randomBase64Url(16);
  const timestamp = Math.floor(Date.now() / 1000);
  const payload = encodeCanonicalApprovalPayload(binding, nonce, timestamp);
  const signatureB64 = await signPayloadBytes(sessionKey, payload);
  if (!signatureB64) {
    return base;
  }
  return {
    ...base,
    [HEADER_APPROVAL_KEY_ID]: sessionKey.id,
    [HEADER_APPROVAL_NONCE]: nonce,
    [HEADER_APPROVAL_TIMESTAMP]: String(timestamp),
    [HEADER_APPROVAL_SIGNATURE]: signatureB64,
  };
}

async function authFetchJson<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${AUTH_APPROVAL_KEYS_BASE}${path}`, {
    credentials: 'same-origin',
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  if (!res.ok) {
    const body = await res.json().catch(() => null) as { error?: string } | null;
    const message = body?.error || `HTTP ${res.status}`;
    const err = new Error(message) as Error & { status?: number };
    err.status = res.status;
    throw err;
  }
  return res.json() as Promise<T>;
}

function canUseWebAuthn(): boolean {
  return (
    typeof window !== 'undefined' &&
    Boolean(window.isSecureContext) &&
    typeof navigator !== 'undefined' &&
    Boolean(navigator.credentials) &&
    typeof PublicKeyCredential !== 'undefined'
  );
}

async function fetchLocalGatewaySession(): Promise<PairingSession> {
  const controller = new AbortController();
  const sessionPromise = pairingSession(controller.signal);
  sessionPromise.catch(() => {});
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      controller.abort();
      reject(new Error('Timed out reading the local gateway session for approval attestation'));
    }, GATEWAY_SESSION_TIMEOUT_MS);
  });
  try {
    return await Promise.race([sessionPromise, timeout]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

async function attestViaTauri(key: SessionApprovalKey): Promise<SessionApprovalKey> {
  const session = await fetchLocalGatewaySession();
  if (!session.paired) {
    throw new Error('Desktop window is not paired with the local gateway');
  }
  const deviceId = session.device_id?.trim() || null;
  if (!deviceId) {
    throw new Error('Desktop device identity is unavailable for approval attestation');
  }
  const result = await invoke<{ approval_key_id: string; expires_at: number }>(
    'attest_approval_key',
    {
      deviceId,
      approvalKeyId: key.id,
      publicKeySpki: key.publicKeySpki,
    },
  );
  key.attested = true;
  key.expiresAt = result.expires_at;
  return key;
}

interface ApprovalKeyStatusResponse {
  enrolled: boolean;
  credential_ids: string[];
  active_key_count: number;
}

interface WebAuthnEnrollOptionsResponse {
  challenge_id: string;
  challenge: string;
  rp_id: string;
  user_id: string;
  user_name: string;
  exclude_credentials: string[];
}

interface WebAuthnEnrollFinishResponse {
  enrolled: boolean;
  credential_id: string;
  approval_key?: { approval_key_id: string; expires_at: number };
  pending_oob?: OobRequestResponse;
}

interface WebAuthnAssertOptionsResponse {
  challenge_id: string;
  challenge: string;
  rp_id: string;
  allow_credentials: string[];
}

interface RegisteredKeyResponse {
  approval_key_id: string;
  expires_at: number;
}

async function attestViaWebAuthn(key: SessionApprovalKey): Promise<SessionApprovalKey> {
  const status = await authFetchJson<ApprovalKeyStatusResponse>('/status', { method: 'GET' });
  if (status.enrolled && status.credential_ids.length > 0) {
    const opts = await authFetchJson<WebAuthnAssertOptionsResponse>('/webauthn/assert/options', {
      method: 'POST',
      body: JSON.stringify({
        approval_key_id: key.id,
        public_key_spki: key.publicKeySpki,
      }),
    });
    const credential = await navigator.credentials.get({
      publicKey: {
        challenge: fromBase64Url(opts.challenge),
        rpId: opts.rp_id,
        allowCredentials: opts.allow_credentials.map((id) => ({
          type: 'public-key' as const,
          id: fromBase64Url(id),
        })),
        userVerification: 'required',
        timeout: 120_000,
      },
    }) as PublicKeyCredential | null;
    if (!credential) {
      throw new DOMException('WebAuthn assertion was cancelled', 'NotAllowedError');
    }
    const response = credential.response as AuthenticatorAssertionResponse;
    const finish = await authFetchJson<RegisteredKeyResponse>('/webauthn/assert/finish', {
      method: 'POST',
      body: JSON.stringify({
        challenge_id: opts.challenge_id,
        credential_id: toBase64Url(credential.rawId),
        client_data_json: toBase64Url(response.clientDataJSON),
        authenticator_data: toBase64Url(response.authenticatorData),
        signature: toBase64Url(response.signature),
      }),
    });
    key.attested = true;
    key.expiresAt = finish.expires_at;
    return key;
  }

  const enrollOpts = await authFetchJson<WebAuthnEnrollOptionsResponse>('/webauthn/enroll/options', {
    method: 'POST',
    body: JSON.stringify({}),
  });
  const created = await navigator.credentials.create({
    publicKey: {
      challenge: fromBase64Url(enrollOpts.challenge),
      rp: { id: enrollOpts.rp_id, name: 'Lucidos' },
      user: {
        id: fromBase64Url(enrollOpts.user_id),
        name: enrollOpts.user_name,
        displayName: enrollOpts.user_name,
      },
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      authenticatorSelection: {
        userVerification: 'required',
      },
      excludeCredentials: enrollOpts.exclude_credentials.map((id) => ({
        type: 'public-key' as const,
        id: fromBase64Url(id),
      })),
      timeout: 120_000,
    },
  }) as PublicKeyCredential | null;
  if (!created) {
    throw new DOMException('WebAuthn enrollment was cancelled', 'NotAllowedError');
  }
  const attResp = created.response as AuthenticatorAttestationResponse;
  const enrolled = await authFetchJson<WebAuthnEnrollFinishResponse>('/webauthn/enroll/finish', {
    method: 'POST',
    body: JSON.stringify({
      challenge_id: enrollOpts.challenge_id,
      credential_id: toBase64Url(created.rawId),
      client_data_json: toBase64Url(attResp.clientDataJSON),
      attestation_object: toBase64Url(attResp.attestationObject),
      approval_key_id: key.id,
      approval_public_key_spki: key.publicKeySpki,
    }),
  });
  if (enrolled.pending_oob) {
    return awaitOobConfirmation(key, enrolled.pending_oob);
  }
  if (!enrolled.enrolled) {
    throw new Error('WebAuthn enrollment was not confirmed');
  }
  key.attested = true;
  key.expiresAt = enrolled.approval_key?.expires_at;
  return key;
}

interface OobRequestResponse {
  confirmation_id: string;
  code: string;
  expires_in_secs: number;
}

interface OobStatusResponse {
  status: 'pending' | 'confirmed' | 'expired';
  approval_key_id?: string;
  expires_at?: number;
}

function awaitOobConfirmation(
  key: SessionApprovalKey,
  req: OobRequestResponse,
): Promise<SessionApprovalKey> {
  return new Promise<SessionApprovalKey>((resolve, reject) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const cleanup = () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (approvalOobPrompt.value?.confirmationId === req.confirmation_id) {
        approvalOobPrompt.value = null;
      }
    };

    const fail = (err: Error) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(err);
    };

    const succeed = (expiresAt?: number) => {
      if (settled) return;
      settled = true;
      cleanup();
      key.attested = true;
      key.expiresAt = expiresAt;
      resolve(key);
    };

    approvalOobPrompt.value = {
      confirmationId: req.confirmation_id,
      code: req.code,
      expiresInSecs: req.expires_in_secs,
      cancel: () => fail(new Error('Approval session confirmation was cancelled')),
    };

    const poll = async () => {
      if (settled) return;
      try {
        const status = await authFetchJson<OobStatusResponse>(
          `/oob/status/${encodeURIComponent(req.confirmation_id)}`,
          { method: 'GET' },
        );
        if (status.status === 'confirmed') {
          succeed(status.expires_at);
          return;
        }
        if (status.status === 'expired') {
          fail(new Error('Approval confirmation code expired'));
          return;
        }
      } catch (err) {
        fail(err instanceof Error ? err : new Error(String(err)));
        return;
      }
      if (!settled) {
        timer = setTimeout(() => { void poll(); }, OOB_POLL_INTERVAL_MS);
      }
    };

    timer = setTimeout(() => { void poll(); }, OOB_POLL_INTERVAL_MS);
  });
}

async function attestViaOob(key: SessionApprovalKey): Promise<SessionApprovalKey> {
  const req = await authFetchJson<OobRequestResponse>('/oob/request', {
    method: 'POST',
    body: JSON.stringify({
      approval_key_id: key.id,
      public_key_spki: key.publicKeySpki,
    }),
  });
  return awaitOobConfirmation(key, req);
}

async function performAttestation(forceRenew: boolean): Promise<SessionApprovalKey> {
  if (!forceRenew && isKeyValidNow(sessionKey)) {
    return sessionKey;
  }
  const key = await generateEphemeralKey();
  if (isTauri()) {
    const attested = await attestViaTauri(key);
    sessionKey = attested;
    return attested;
  }
  if (canUseWebAuthn()) {
    try {
      const attested = await attestViaWebAuthn(key);
      sessionKey = attested;
      return attested;
    } catch (err) {
      if (!(err instanceof DOMException && err.name === 'NotSupportedError')) {
        throw err;
      }
    }
  }
  const attested = await attestViaOob(key);
  sessionKey = attested;
  return attested;
}

export async function confirmApprovalOobCode(rawCode: string): Promise<void> {
  const normalized = rawCode.replace(/\D/g, '');
  if (normalized.length !== 8) {
    throw new Error('Confirmation code must be 8 digits');
  }
  const submit = async (key: SessionApprovalKey): Promise<Response> => {
    const nonce = randomBase64Url(16);
    const timestamp = Math.floor(Date.now() / 1000);
    const payload = new TextEncoder().encode(
      `lucidos-oob-confirm-v1\n${normalized}\n${nonce}\n${timestamp}`,
    );
    const signatureB64 = await signPayloadBytes(key, payload);
    if (!signatureB64) {
      throw new Error('Approval key signing is unavailable');
    }
    return fetch(`${AUTH_APPROVAL_KEYS_BASE}/oob/confirm`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/json',
        [HEADER_APPROVAL_KEY_ID]: key.id,
        [HEADER_APPROVAL_NONCE]: nonce,
        [HEADER_APPROVAL_TIMESTAMP]: String(timestamp),
        [HEADER_APPROVAL_SIGNATURE]: signatureB64,
      },
      body: JSON.stringify({ code: rawCode }),
    });
  };
  let key = await ensureAttestedApprovalKey();
  let res = await submit(key);
  if (await isApprovalAttestationRequired(res)) {
    key = await ensureAttestedApprovalKey(true);
    res = await submit(key);
  }
  if (!res.ok) {
    const body = await res.json().catch(() => null) as { error?: string } | null;
    throw new Error(body?.error || `HTTP ${res.status}`);
  }
}

export async function ensureAttestedApprovalKey(forceRenew = false): Promise<SessionApprovalKey> {
  if (!forceRenew && isKeyValidNow(sessionKey)) {
    return sessionKey;
  }
  if (inFlightAttestation) {
    return inFlightAttestation;
  }
  const promise = performAttestation(forceRenew).finally(() => {
    if (inFlightAttestation === promise) {
      inFlightAttestation = null;
    }
  });
  inFlightAttestation = promise;
  return promise;
}

async function isApprovalAttestationRequired(res: Response): Promise<boolean> {
  if (res.status !== 403) return false;
  const body = await res.clone().json().catch(() => null) as { reason?: string } | null;
  return body?.reason === REASON_APPROVAL_ATTESTATION_REQUIRED;
}

export async function fetchWithOwnerApproval(
  binding: OwnerApprovalBindingInput,
  doFetch: (approvalHeaders: Record<string, string>) => Promise<Response>,
): Promise<Response> {
  const initialHeaders = await signOwnerApprovalHeaders(binding);
  const firstRes = await doFetch(initialHeaders);
  if (!(await isApprovalAttestationRequired(firstRes))) {
    return firstRes;
  }
  await ensureAttestedApprovalKey(true);
  const freshHeaders = await signOwnerApprovalHeaders(binding);
  return doFetch(freshHeaders);
}
