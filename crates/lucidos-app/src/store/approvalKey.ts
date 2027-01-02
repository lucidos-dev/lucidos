import { closeWithRun, inRun, runFetch, runTimeout, whileRun } from './workspaceRun';
import { workspaceOwned, workspaceState } from './workspaceState';
import { computed, effect, untracked } from '@preact/signals';
import type { AnswerKind } from './thread-events';
import { gapRefreshedVersion } from './eventGap';
import { toFailed, type Loadable } from './types';
import { errorDetail } from '../utils/errorDetail';
import { isTauri } from '../utils/platform';
import { invoke } from '../utils/tauri';
import { pairingSession, type PairingSession } from '../api/client/pairingSession';
import { generateP256KeyPair, signP256 } from '../utils/p256Fallback';
import { inIosShell } from '../utils/iosShell';
import {
  ApprovalAttestationCancelled,
  ApprovalAttestationError,
  approvalPrompt,
  type ApprovalOobPrompt,
  type ApprovalPrompt,
  type ApprovalWebAuthnPrompt,
  type PairingApprovalPrompt,
} from './approvalPrompt';

export {
  ApprovalAttestationError,
  approvalPrompt,
  type ApprovalOobPrompt,
  type ApprovalPrompt,
  type ApprovalWebAuthnPrompt,
};

export const HEADER_APPROVAL_KEY_ID = 'x-lucidos-approval-key-id';
export const HEADER_APPROVAL_NONCE = 'x-lucidos-approval-nonce';
export const HEADER_APPROVAL_TIMESTAMP = 'x-lucidos-approval-timestamp';
export const HEADER_APPROVAL_SIGNATURE = 'x-lucidos-approval-signature';
export const HEADER_APPROVAL_THREAD_ID = 'x-lucidos-approval-thread-id';

export const REASON_APPROVAL_ATTESTATION_REQUIRED = 'approval_attestation_required';

const CLIENT_SIGNATURE_DOMAIN = 'lucidos/owner-approval/v1';
const PAIRING_SETUP_DOMAIN = 'lucidos/pairing-setup/v1';
const AUTH_APPROVAL_KEYS_BASE = '/~/api/v1/auth/approval-keys';
const EXPIRY_MARGIN_SECS = 60;
const OOB_POLL_INTERVAL_MS = 1500;
const PENDING_OOB_SNAPSHOT_TIMEOUT_MS = 10_000;
const GATEWAY_SESSION_TIMEOUT_MS = 5000;
const WEBAUTHN_CEREMONY_TIMEOUT_MS = 120_000;
const WEBAUTHN_CHALLENGE_REFRESH_MS = 150_000;
const WEBAUTHN_REQUEST_TIMEOUT_MS = 10_000;

export type OwnerApprovalCardKind =
  | 'answer-question'
  | 'command-permission'
  | 'mcp-permission'
  | 'coding-agent-permission'
  | 'diagnostic-send'
  | 'diagnostic-download'
  | 'pairing-mint';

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

export const approvalOobPrompt = computed<ApprovalOobPrompt | null>(() =>
  approvalPrompt.value?.kind === 'oob' ? approvalPrompt.value : null,
);

const sessionKey = workspaceState<SessionApprovalKey | null>(() => null);
const inFlightAttestation = workspaceState<Promise<SessionApprovalKey> | null>(() => null);

export function resetApprovalKeyForTest(): void {
  sessionKey.current = null;
  inFlightAttestation.current = null;
  approvalPrompt.value = null;
}

export function getActiveApprovalKeyForTest(): SessionApprovalKey | null {
  return sessionKey.current;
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
    case 'JudgeCleared':
      return `judge-cleared:${answer.judge}`;
    case 'ModelRetried':
      return `model-retried:${answer.model}`;
    case 'GrantCovered':
      return `grant-covered:${answer.by.thread_id}:${answer.by.card_id}`;
  }
}

export function encodeCanonicalApprovalPayload(
  binding: OwnerApprovalBindingInput,
  nonce: string,
  timestamp: number,
): Uint8Array {
  return encodeLengthPrefixed([
    CLIENT_SIGNATURE_DOMAIN,
    binding.cardKind,
    binding.threadId,
    binding.cardOrRequestId,
    binding.decision,
    binding.persistScope ?? '',
    binding.alwaysDeny ? 'true' : 'false',
    nonce,
    String(timestamp),
  ]);
}

function encodeLengthPrefixed(fields: string[]): Uint8Array {
  const encoder = new TextEncoder();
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

export async function generateEphemeralKey(): Promise<SessionApprovalKey> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    const keyPair = await inRun(crypto.subtle.generateKey(
      { name: 'ECDSA', namedCurve: 'P-256' },
      false,
      ['sign', 'verify'],
    ));
    const spki = await inRun(crypto.subtle.exportKey('spki', keyPair.publicKey));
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
    const signature = await inRun(crypto.subtle.sign(
      { name: 'ECDSA', hash: 'SHA-256' },
      key.keyPair.privateKey,
      payload as BufferSource,
    ));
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
  const key = sessionKey.current;
  if (!isKeyValidNow(key)) return base;
  const nonce = randomBase64Url(16);
  const timestamp = Math.floor(Date.now() / 1000);
  const payload = encodeCanonicalApprovalPayload(binding, nonce, timestamp);
  const signatureB64 = await signPayloadBytes(key, payload);
  if (!signatureB64) return base;
  return {
    ...base,
    [HEADER_APPROVAL_KEY_ID]: key.id,
    [HEADER_APPROVAL_NONCE]: nonce,
    [HEADER_APPROVAL_TIMESTAMP]: String(timestamp),
    [HEADER_APPROVAL_SIGNATURE]: signatureB64,
  };
}

async function authFetch(path: string, init?: RequestInit): Promise<Response> {
  const res = await runFetch(`${AUTH_APPROVAL_KEYS_BASE}${path}`, {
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
  return res;
}

async function authFetchJson<T>(path: string, init?: RequestInit): Promise<T> {
  return (await authFetch(path, init)).json() as Promise<T>;
}

async function authFetchJsonWithTimeout<T>(
  path: string,
  init: RequestInit,
  timeoutMs: number,
  timeoutMessage: string,
  externalSignal?: AbortSignal,
): Promise<T> {
  const controller = new AbortController();
  let timedOut = false;
  const onExternalAbort = () => controller.abort();
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort();
    } else {
      externalSignal.addEventListener('abort', onExternalAbort, { once: true });
    }
  }
  const timer = runTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs);
  try {
    return await authFetchJson<T>(path, { ...init, signal: controller.signal });
  } catch (err) {
    if (timedOut) {
      throw new Error(timeoutMessage);
    }
    throw err;
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener('abort', onExternalAbort);
  }
}

export function canUseWebAuthn(): boolean {
  return (
    typeof window !== 'undefined' &&
    !inIosShell() &&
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
    timer = runTimeout(() => {
      controller.abort();
      reject(new Error('Timed out reading the local gateway session for approval attestation'));
    }, GATEWAY_SESSION_TIMEOUT_MS);
  });
  try {
    return await inRun(Promise.race([sessionPromise, timeout]));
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
  const result = await inRun(invoke<{ approval_key_id: string; expires_at: number }>(
    'attest_approval_key',
    {
      deviceId,
      approvalKeyId: key.id,
      publicKeySpki: key.publicKeySpki,
    },
  ));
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

type WebAuthnMode = 'assert' | 'enroll';

type PreparedWebAuthn =
  | {
      mode: 'assert';
      challengeId: string;
      publicKey: PublicKeyCredentialRequestOptions;
      fetchedAt: number;
    }
  | {
      mode: 'enroll';
      challengeId: string;
      challengeB64: string;
      publicKey: PublicKeyCredentialCreationOptions;
      fetchedAt: number;
    };

type WebAuthnFinishOutcome =
  | { kind: 'attested'; key: SessionApprovalKey }
  | { kind: 'pending-oob'; pendingOob: OobRequestResponse };

function hasTransientUserActivation(): boolean {
  const ua = (navigator as Navigator & { userActivation?: { isActive?: boolean } }).userActivation;
  return ua ? Boolean(ua.isActive) : true;
}

function describeWebAuthnFailure(err: unknown, mode: WebAuthnMode): string {
  if (err instanceof DOMException && err.name === 'NotAllowedError') {
    return mode === 'assert'
      ? 'Passkey verification did not complete. Try again below, or use a confirmation code instead.'
      : 'Passkey setup did not complete. Try again below, or use a confirmation code instead.';
  }
  if (err instanceof Error && err.message) {
    return `${err.message}. Try again, or use a confirmation code instead.`;
  }
  return 'Passkey verification did not complete. Try again, or use a confirmation code instead.';
}

async function fetchPreparedWebAuthn(
  key: SessionApprovalKey,
  mode: WebAuthnMode,
  signal?: AbortSignal,
  options?: { replace?: boolean },
): Promise<PreparedWebAuthn> {
  if (mode === 'assert') {
    const opts = await authFetchJsonWithTimeout<WebAuthnAssertOptionsResponse>(
      '/webauthn/assert/options',
      {
        method: 'POST',
        body: JSON.stringify({
          approval_key_id: key.id,
          public_key_spki: key.publicKeySpki,
        }),
      },
      WEBAUTHN_REQUEST_TIMEOUT_MS,
      'Timed out preparing passkey verification',
      signal,
    );
    return {
      mode: 'assert',
      challengeId: opts.challenge_id,
      publicKey: {
        challenge: fromBase64Url(opts.challenge),
        rpId: opts.rp_id,
        allowCredentials: opts.allow_credentials.map((id) => ({
          type: 'public-key' as const,
          id: fromBase64Url(id),
        })),
        userVerification: 'required',
        timeout: WEBAUTHN_CEREMONY_TIMEOUT_MS,
      },
      fetchedAt: Date.now(),
    };
  }

  const enrollOpts = await authFetchJsonWithTimeout<WebAuthnEnrollOptionsResponse>(
    '/webauthn/enroll/options',
    {
      method: 'POST',
      body: JSON.stringify(options?.replace ? { replace: true } : {}),
    },
    WEBAUTHN_REQUEST_TIMEOUT_MS,
    'Timed out preparing passkey verification',
    signal,
  );
  return {
    mode: 'enroll',
    challengeId: enrollOpts.challenge_id,
    challengeB64: enrollOpts.challenge,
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
        residentKey: 'preferred',
        userVerification: 'required',
      },
      excludeCredentials: enrollOpts.exclude_credentials.map((id) => ({
        type: 'public-key' as const,
        id: fromBase64Url(id),
      })),
      timeout: WEBAUTHN_CEREMONY_TIMEOUT_MS,
    },
    fetchedAt: Date.now(),
  };
}

function invokePreparedWebAuthn(
  prepared: PreparedWebAuthn,
  signal?: AbortSignal,
): Promise<PublicKeyCredential | null> {
  if (prepared.mode === 'assert') {
    return inRun(navigator.credentials.get({
      publicKey: prepared.publicKey,
      signal,
    }) as Promise<PublicKeyCredential | null>);
  }
  return inRun(navigator.credentials.create({
    publicKey: prepared.publicKey,
    signal,
  }) as Promise<PublicKeyCredential | null>);
}

async function finishPreparedWebAuthn(
  key: SessionApprovalKey,
  prepared: PreparedWebAuthn,
  credential: PublicKeyCredential,
  signal?: AbortSignal,
  pairingSetup = false,
): Promise<WebAuthnFinishOutcome> {
  if (prepared.mode === 'assert') {
    const response = credential.response as AuthenticatorAssertionResponse;
    const finish = await authFetchJsonWithTimeout<RegisteredKeyResponse>(
      '/webauthn/assert/finish',
      {
        method: 'POST',
        body: JSON.stringify({
          challenge_id: prepared.challengeId,
          credential_id: toBase64Url(credential.rawId),
          client_data_json: toBase64Url(response.clientDataJSON),
          authenticator_data: toBase64Url(response.authenticatorData),
          signature: toBase64Url(response.signature),
        }),
      },
      WEBAUTHN_REQUEST_TIMEOUT_MS,
      'Timed out completing passkey verification',
      signal,
    );
    key.attested = true;
    key.expiresAt = finish.expires_at;
    return { kind: 'attested', key };
  }

  const attResp = credential.response as AuthenticatorAttestationResponse;
  const credentialId = toBase64Url(credential.rawId);
  let grantSignature: string | undefined;
  if (pairingSetup) {
    const payload = encodeLengthPrefixed([PAIRING_SETUP_DOMAIN, prepared.challengeB64, credentialId]);
    grantSignature = await signPayloadBytes(key, payload) ?? undefined;
    if (!grantSignature) throw new Error('Approval key signing is unavailable');
  }
  const enrolled = await authFetchJsonWithTimeout<WebAuthnEnrollFinishResponse>(
    '/webauthn/enroll/finish',
    {
      method: 'POST',
      body: JSON.stringify({
        challenge_id: prepared.challengeId,
        credential_id: credentialId,
        client_data_json: toBase64Url(attResp.clientDataJSON),
        attestation_object: toBase64Url(attResp.attestationObject),
        approval_key_id: key.id,
        approval_public_key_spki: key.publicKeySpki,
        pairing_grant_signature: grantSignature,
        defer_listing: true,
      }),
    },
    WEBAUTHN_REQUEST_TIMEOUT_MS,
    'Timed out completing passkey verification',
    signal,
  );
  if (enrolled.pending_oob) {
    return { kind: 'pending-oob', pendingOob: enrolled.pending_oob };
  }
  if (!enrolled.enrolled || (pairingSetup && enrolled.approval_key?.approval_key_id !== key.id)) {
    throw new Error('WebAuthn enrollment was not confirmed');
  }
  key.attested = true;
  key.expiresAt = enrolled.approval_key?.expires_at;
  return { kind: 'attested', key };
}

function webAuthnChallengeStale(prepared: PreparedWebAuthn): boolean {
  return Date.now() - prepared.fetchedAt >= WEBAUTHN_CHALLENGE_REFRESH_MS;
}

function webAuthnWasAborted(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

export function startPairingApprovalSetup(
  key: SessionApprovalKey,
  publish: (prompt: PairingApprovalPrompt) => void,
  onDone: () => void,
): () => void {
  const controller = new AbortController();
  const { signal } = controller;
  const dispose = () => controller.abort();
  const failureCopy = 'The passkey was not created. Try again, or tap Later to use a code from the workspace.';
  let prepared: PreparedWebAuthn | null = null;
  let working: 'preparing' | 'creating' | null = null;

  const continueToWorkspace = () => {
    if (signal.aborted) return;
    dispose();
    onDone();
  };
  const later = () => working === 'creating' ? false : continueToWorkspace();
  const showSetup = (errorMessage: string | null = null) => {
    if (signal.aborted) return;
    publish({ kind: 'pairing-setup', errorMessage, state: working ?? 'ready', createPasskey, later });
  };
  const prepare = async (readyMessage: string | null = null) => {
    working = 'preparing';
    showSetup(readyMessage);
    let message = readyMessage;
    try {
      prepared = await fetchPreparedWebAuthn(key, 'enroll', signal);
    } catch (err) {
      message = `${failureCopy} ${errorDetail(err)}`;
    }
    working = null;
    showSetup(message);
  };
  const createPasskey = async () => {
    if (working || signal.aborted) return;
    if (!prepared || webAuthnChallengeStale(prepared)) {
      await prepare('Tap Create passkey to continue.');
      return;
    }
    const attempt = prepared;
    working = 'creating';
    showSetup();
    try {
      const credential = await invokePreparedWebAuthn(attempt, signal);
      if (signal.aborted) return;
      if (!credential) {
        working = null;
        showSetup();
        return;
      }
      prepared = null;
      const outcome = await finishPreparedWebAuthn(key, attempt, credential, signal, true);
      let errorMessage: string | null = null;
      if (outcome.kind === 'pending-oob') {
        try {
          await cancelOobRequest(oobRequestPath(outcome.pendingOob));
        } catch (err) {
          errorMessage = errorDetail(err);
        }
      }
      if (!signal.aborted) publish({
        kind: 'pairing-result',
        result: outcome.kind === 'attested' ? 'enrolled' : 'timed-out',
        errorMessage,
        continueToWorkspace,
      });
    } catch (err) {
      working = null;
      if (signal.aborted) return;
      if (!prepared) await prepare(`${failureCopy} ${errorDetail(err)}`);
      else showSetup(webAuthnWasAborted(err) ? null : failureCopy);
    }
  };
  void prepare();
  return dispose;
}

function promptWebAuthnOrOob(
  key: SessionApprovalKey,
  mode: WebAuthnMode,
  initialPrepared: PreparedWebAuthn | null,
  initialError: string | null,
): Promise<SessionApprovalKey> {
  return new Promise<SessionApprovalKey>((resolve, reject) => {
    let settled = false;
    let busy = false;
    let activeMode: WebAuthnMode = mode;
    let replaceEnrollment = false;
    let current: PreparedWebAuthn | null = initialPrepared;
    let errorMessage: string | null = initialError;
    let offerSessionCode = Boolean(initialError);
    let activeAbort: AbortController | null = null;
    let refreshAbort: AbortController | null = null;
    let refreshPromise: Promise<PreparedWebAuthn> | null = null;

    const clearIfOurs = () => {
      if (approvalPrompt.value?.cancel === cancel) {
        approvalPrompt.value = null;
      }
    };

    const abortRefresh = () => {
      refreshAbort?.abort();
      refreshAbort = null;
      refreshPromise = null;
    };

    const startChallengeRefresh = (refreshMode: WebAuthnMode): Promise<PreparedWebAuthn> => {
      if (refreshPromise) return refreshPromise;
      const controller = new AbortController();
      refreshAbort = controller;
      const pending = fetchPreparedWebAuthn(
        key,
        refreshMode,
        controller.signal,
        refreshMode === 'enroll' && replaceEnrollment ? { replace: true } : undefined,
      )
        .then((refreshed) => {
          if (!settled && refreshAbort === controller) {
            current = refreshed;
          }
          return refreshed;
        })
        .finally(() => {
          if (refreshAbort === controller) {
            refreshAbort = null;
            refreshPromise = null;
          }
        });
      refreshPromise = pending;
      return pending;
    };

    const cancel = () => {
      if (settled) return;
      settled = true;
      activeAbort?.abort();
      activeAbort = null;
      abortRefresh();
      clearIfOurs();
      reject(new ApprovalAttestationCancelled());
    };

    const publish = () => {
      if (settled) return;
      approvalPrompt.value = activeMode === 'enroll'
        ? { kind: 'pair-again', errorMessage, busy, useCode: retryWebAuthn, useSessionCode: offerSessionCode ? useOobCode : undefined, cancel }
        : { kind: 'webauthn', errorMessage, busy, retryWebAuthn, useOobCode, reEnrollPasskey, cancel };
    };

    const reEnrollPasskey = () => {
      if (settled || busy || activeMode !== 'assert') return;
      abortRefresh();
      activeMode = 'enroll';
      replaceEnrollment = true;
      offerSessionCode = false;
      prepareForClick('enroll', null);
    };

    const useOobCode = () => {
      if (settled || busy) return;
      abortRefresh();
      busy = true;
      errorMessage = null;
      publish();
      const controller = new AbortController();
      activeAbort = controller;
      void (async () => {
        try {
          const req = await requestOobConfirmation(key, controller.signal);
          if (settled) return;
          settled = true;
          awaitOobConfirmation(key, req, 'session').then(resolve, reject);
        } catch (err) {
          if (settled) return;
          busy = false;
          errorMessage = err instanceof Error && err.message
            ? err.message
            : 'Could not request a confirmation code.';
          publish();
        } finally {
          if (activeAbort === controller) activeAbort = null;
        }
      })();
    };

    const prepareForClick = (nextMode: WebAuthnMode, readyMessage: string | null) => {
      busy = true;
      errorMessage = null;
      publish();
      void startChallengeRefresh(nextMode).then(
        () => {
          if (settled) return;
          busy = false;
          errorMessage = readyMessage;
          publish();
        },
        (err) => {
          if (settled) return;
          busy = false;
          offerSessionCode = true;
          errorMessage = describeWebAuthnFailure(err, nextMode);
          publish();
        },
      );
    };

    const retryWebAuthn = () => {
      if (settled || busy) return;
      if (!current || current.mode !== activeMode || webAuthnChallengeStale(current)) {
        prepareForClick(activeMode, 'Verification challenge refreshed. Tap again to continue.');
        return;
      }

      const attempt = current;
      const controller = new AbortController();
      activeAbort = controller;
      busy = true;
      errorMessage = null;
      publish();

      void (async () => {
        let finishCalled = false;
        try {
          const credential = await invokePreparedWebAuthn(attempt, controller.signal);
          if (settled) return;
          if (!credential && attempt.mode === 'enroll') {
            busy = false;
            publish();
            return;
          }
          if (!credential) throw new DOMException('WebAuthn assertion was cancelled', 'NotAllowedError');
          finishCalled = true;
          const outcome = await finishPreparedWebAuthn(key, attempt, credential, controller.signal);
          if (settled) return;
          if (outcome.kind === 'pending-oob') {
            settled = true;
            awaitOobConfirmation(key, outcome.pendingOob, 'passkey-enrollment').then(resolve, reject);
            return;
          }
          settled = true;
          clearIfOurs();
          resolve(outcome.key);
        } catch (err) {
          if (settled) return;
          busy = false;
          if (attempt.mode === 'assert' && err instanceof DOMException && err.name === 'NotSupportedError') {
            useOobCode();
            return;
          }
          if (attempt.mode === 'enroll' && !finishCalled && webAuthnWasAborted(err)) {
            publish();
            return;
          }
          offerSessionCode = true;
          if (finishCalled) {
            current = { ...attempt, fetchedAt: 0 };
            void startChallengeRefresh(attempt.mode).catch(() => {});
          }
          errorMessage = describeWebAuthnFailure(err, attempt.mode);
          publish();
        } finally {
          if (activeAbort === controller) activeAbort = null;
        }
      })();
    };

    if (current && current.fetchedAt === 0) {
      void startChallengeRefresh(mode).catch(() => {});
    }
    publish();
  });
}

async function attestViaWebAuthn(key: SessionApprovalKey): Promise<SessionApprovalKey> {
  const status = await authFetchJson<ApprovalKeyStatusResponse>('/status', { method: 'GET' });
  const mode: WebAuthnMode = status.enrolled && status.credential_ids.length > 0
    ? 'assert'
    : 'enroll';
  let prepared: PreparedWebAuthn;
  try {
    prepared = await fetchPreparedWebAuthn(key, mode);
  } catch (err) {
    return promptWebAuthnOrOob(key, mode, null, describeWebAuthnFailure(err, mode));
  }

  if (mode === 'enroll' || !hasTransientUserActivation()) {
    return promptWebAuthnOrOob(key, mode, prepared, null);
  }

  let outcome: WebAuthnFinishOutcome;
  let finishCalled = false;
  try {
    const credential = await invokePreparedWebAuthn(prepared);
    if (!credential) {
      throw new DOMException('WebAuthn assertion was cancelled', 'NotAllowedError');
    }
    finishCalled = true;
    outcome = await finishPreparedWebAuthn(key, prepared, credential);
  } catch (err) {
    if (err instanceof DOMException && err.name === 'NotSupportedError') {
      throw err;
    }
    const nextPrepared = finishCalled ? { ...prepared, fetchedAt: 0 } : prepared;
    return promptWebAuthnOrOob(key, 'assert', nextPrepared, describeWebAuthnFailure(err, 'assert'));
  }

  if (outcome.kind === 'pending-oob') {
    return awaitOobConfirmation(key, outcome.pendingOob, 'passkey-enrollment');
  }
  return outcome.key;
}

interface OobRequestResponse {
  confirmation_id: string;
  code: string;
  expires_in_secs: number;
  listing_deferred?: boolean;
}

interface OobStatusResponse {
  status: 'pending' | 'confirmed' | 'expired';
  listed?: boolean;
  approval_key_id?: string;
  expires_at?: number;
}

export interface PendingOobRow {
  device_id: string;
  device_label: string;
  expires_in_mins: number;
}

const pendingOobGapVersion = workspaceOwned(gapRefreshedVersion());

export function subscribePendingOob(update: (value: Loadable<PendingOobRow[]>) => void) {
  let close: ((replacement?: Promise<void>) => void) | undefined;
  const refresh = (): Promise<void> => {
    const previous = close;
    close = undefined;
    const snapshot = new Promise<void>((resolve, reject) => {
      let source: EventSource;
      try {
        source = closeWithRun(new EventSource(`${AUTH_APPROVAL_KEYS_BASE}/oob/pending/events`));
      } catch (e) {
        update(toFailed(e));
        reject(e);
        return;
      }
      const finish = () => clearTimeout(deadline);
      const fail = (error: unknown) => {
        update(toFailed(error));
        finish();
        reject(error);
      };
      const deadline = runTimeout(() => fail(new Error('Timed out waiting for this gateway')), PENDING_OOB_SNAPSHOT_TIMEOUT_MS);
      close = (replacement) => {
        source.onmessage = null;
        source.onerror = null;
        source.close();
        finish();
        if (replacement) resolve(replacement);
        else reject(new Error('Stopped waiting for pending approval sessions'));
      };
      source.onmessage = whileRun((event: MessageEvent<string>) => {
        try {
          const rows = JSON.parse(event.data) as PendingOobRow[];
          if (!Array.isArray(rows)) throw new Error('Invalid pending approval snapshot');
          update({ status: 'loaded', data: rows });
          finish();
          resolve();
        } catch (e) {
          fail(e);
        }
      });
      source.onerror = whileRun(() => fail(new Error('Lost the connection to this gateway')));
    });
    previous?.(snapshot);
    return snapshot;
  };
  const stop = effect(() => {
    void pendingOobGapVersion.value;
    untracked(() => { void refresh().catch(() => {}); });
  });
  return { refresh, dispose: () => { stop(); close?.(); } };
}

function oobRequestPath(req: OobRequestResponse): string {
  return `/oob/request/${encodeURIComponent(req.confirmation_id)}`;
}

async function cancelOobRequest(path: string): Promise<'cancelled' | 'confirmed'> {
  try {
    await authFetch(path, {
      method: 'DELETE',
      signal: AbortSignal.timeout(WEBAUTHN_REQUEST_TIMEOUT_MS),
    });
  } catch (error) {
    const status = error instanceof Error && 'status' in error ? error.status : undefined;
    if (status === 409) return 'confirmed';
    if (status !== 404) throw new Error(`Couldn't cancel the pending approval session: ${errorDetail(error)}`);
  }
  return 'cancelled';
}

function awaitOobConfirmation(
  key: SessionApprovalKey,
  req: OobRequestResponse,
  purpose: ApprovalOobPrompt['purpose'],
): Promise<SessionApprovalKey> {
  return new Promise<SessionApprovalKey>((resolve, reject) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const confirmationId = encodeURIComponent(req.confirmation_id);
    const path = oobRequestPath(req);
    const readStatus = () => authFetchJsonWithTimeout<OobStatusResponse>(
      `/oob/status/${confirmationId}`,
      { method: 'GET' },
      WEBAUTHN_REQUEST_TIMEOUT_MS,
      'Timed out checking the approval session',
    );
    let cancellation: ReturnType<typeof cancelOobRequest> | undefined;
    const cancelPending = () => cancellation ??= cancelOobRequest(path);

    const cleanup = () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (
        approvalPrompt.value?.kind === 'oob' &&
        approvalPrompt.value.confirmationId === req.confirmation_id
      ) {
        approvalPrompt.value = null;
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

    approvalPrompt.value = {
      kind: 'oob',
      purpose,
      confirmationId: req.confirmation_id,
      code: req.code,
      expiresInSecs: req.expires_in_secs,
      cancel: () => {
        if (settled) return;
        settled = true;
        cleanup();
        void cancelPending().then((outcome) => reject(outcome === 'confirmed'
          ? new Error('The approval session was already confirmed. Your original action was not sent.')
          : new ApprovalAttestationCancelled()), reject);
      },
    };

    const applyStatus = (status: OobStatusResponse): boolean => {
      if (status.status === 'confirmed') {
        succeed(status.expires_at);
        return true;
      }
      if (status.status === 'expired') {
        fail(new Error('Approval confirmation code expired'));
        return true;
      }
      return false;
    };

    const withdrawAfterFailure = async (message: string) => {
      if (settled) return;
      try {
        if (await cancelPending() === 'confirmed' && !settled && applyStatus(await readStatus())) return;
        fail(new Error(message));
      } catch (error) {
        fail(new Error(`${message}. ${errorDetail(error)}`));
      }
    };

    const poll = async () => {
      if (settled) return;
      try {
        if (applyStatus(await readStatus())) return;
      } catch (error) {
        await withdrawAfterFailure(`Couldn't check the approval session: ${errorDetail(error)}`);
        return;
      }
      schedulePoll();
    };

    const schedulePoll = () => {
      if (!settled) timer = runTimeout(() => { void poll(); }, OOB_POLL_INTERVAL_MS);
    };
    if (!req.listing_deferred) {
      schedulePoll();
      return;
    }
    void authFetch(path, {
      method: 'PUT',
      signal: AbortSignal.timeout(WEBAUTHN_REQUEST_TIMEOUT_MS),
    }).then(schedulePoll, async (error) => {
      if (settled) return;
      const observed = await readStatus().catch(() => undefined);
      if (settled || (observed && applyStatus(observed))) return;
      if (observed?.listed) {
        schedulePoll();
        return;
      }
      await withdrawAfterFailure(`Couldn't show the pending approval to other devices: ${errorDetail(error)}`);
    });
  });
}

async function requestOobConfirmation(key: SessionApprovalKey, signal?: AbortSignal): Promise<OobRequestResponse> {
  return authFetchJsonWithTimeout<OobRequestResponse>(
    '/oob/request',
    {
      method: 'POST',
      body: JSON.stringify({
        approval_key_id: key.id,
        public_key_spki: key.publicKeySpki,
        defer_listing: true,
      }),
    },
    WEBAUTHN_REQUEST_TIMEOUT_MS,
    'Timed out requesting a confirmation code',
    signal,
  );
}

async function attestViaOob(key: SessionApprovalKey): Promise<SessionApprovalKey> {
  const req = await requestOobConfirmation(key);
  return awaitOobConfirmation(key, req, 'session');
}

async function performAttestation(forceRenew: boolean): Promise<SessionApprovalKey> {
  if (!forceRenew && isKeyValidNow(sessionKey.current)) {
    return sessionKey.current;
  }
  const key = await generateEphemeralKey();
  if (isTauri()) {
    const attested = await attestViaTauri(key);
    sessionKey.current = attested;
    return attested;
  }
  if (canUseWebAuthn()) {
    try {
      const attested = await attestViaWebAuthn(key);
      sessionKey.current = attested;
      return attested;
    } catch (err) {
      if (!(err instanceof DOMException && err.name === 'NotSupportedError')) {
        throw err;
      }
    }
  }
  const attested = await attestViaOob(key);
  sessionKey.current = attested;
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
    return runFetch(`${AUTH_APPROVAL_KEYS_BASE}/oob/confirm`, {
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
  if (!forceRenew && isKeyValidNow(sessionKey.current)) {
    return sessionKey.current;
  }
  if (inFlightAttestation.current) {
    return inFlightAttestation.current;
  }
  const promise = performAttestation(forceRenew).finally(() => {
    if (inFlightAttestation.current === promise) {
      inFlightAttestation.current = null;
    }
  });
  inFlightAttestation.current = promise;
  return promise;
}

async function isApprovalAttestationRequired(res: Response): Promise<boolean> {
  if (res.status !== 403) return false;
  const body = await inRun(res.clone().json().catch(() => null)) as { reason?: string } | null;
  return body?.reason === REASON_APPROVAL_ATTESTATION_REQUIRED;
}

export async function fetchWithOwnerApproval(
  binding: OwnerApprovalBindingInput,
  doFetch: (approvalHeaders: Record<string, string>) => Promise<Response>,
): Promise<Response> {
  const initialHeaders = await signOwnerApprovalHeaders(binding);
  const firstRes = await inRun(doFetch(initialHeaders));
  if (!(await isApprovalAttestationRequired(firstRes))) {
    return firstRes;
  }
  try {
    await ensureAttestedApprovalKey(true);
  } catch (err) {
    if (err instanceof ApprovalAttestationError) throw err;
    const message = err instanceof Error ? err.message : String(err);
    throw new ApprovalAttestationError(message);
  }
  const freshHeaders = await signOwnerApprovalHeaders(binding);
  return doFetch(freshHeaders);
}
