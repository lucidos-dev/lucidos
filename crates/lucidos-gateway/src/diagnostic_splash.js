(() => {
  const link = document.querySelector('[data-diagnostic-source]');
  const dialog = document.querySelector('[data-diagnostic-dialog]');
  const form = dialog.querySelector('[data-diagnostic-form]');
  const select = form.elements.destination;
  const note = form.elements.note;
  const consent = form.querySelector('[data-diagnostic-consent]');
  const status = form.querySelector('[data-diagnostic-status]');
  const passkeyBtn = form.querySelector('[data-diagnostic-passkey]');
  const oobBtn = form.querySelector('[data-diagnostic-oob]');
  const save = form.querySelector('[data-diagnostic-save]');
  const send = form.querySelector('[data-diagnostic-send]');
  const close = form.querySelector('[data-diagnostic-close]');
  const copy = form.querySelector('[data-diagnostic-copy]');
  const root = '/~/api/v1/diagnostic-bundles';
  const authRoot = '/~/api/v1/auth/approval-keys';
  const source = link.dataset.diagnosticSource;
  let options, working, awaitingApproval, finished, uncertain, code, approvalKey, activeDialog;

  const PRIMES = (() => {
    const out = [];
    for (let n = 2; out.length < 64; n++) {
      let ok = true;
      for (let d = 2; d * d <= n; d++) { if (n % d === 0) { ok = false; break; } }
      if (ok) out.push(n);
    }
    return out;
  })();
  const INIT_H = Uint32Array.from(PRIMES.slice(0, 8), (p) => Math.floor((Math.sqrt(p) % 1) * 0x100000000) >>> 0);
  const ROUND_K = Uint32Array.from(PRIMES, (p) => Math.floor((Math.cbrt(p) % 1) * 0x100000000) >>> 0);
  const P256_P = 0xffffffff00000001000000000000000000000000ffffffffffffffffffffffffn;
  const P256_N = 0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551n;
  const P256_HALF_N = P256_N >> 1n;
  const P256_G = {
    x: 0x6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296n,
    y: 0x4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5n,
    z: 1n,
  };
  const P256_INF = { x: 0n, y: 1n, z: 0n };
  const P256_SPKI_PREFIX = new Uint8Array([
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86,
    0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03,
    0x42, 0x00, 0x04,
  ]);

  function rotr(x, n) { return (x >>> n) | (x << (32 - n)); }

  function sha256Bytes(input) {
    const bitLen = input.length * 8;
    const totalLen = Math.ceil((input.length + 9) / 64) * 64;
    const padded = new Uint8Array(totalLen);
    padded.set(input, 0);
    padded[input.length] = 0x80;
    const view = new DataView(padded.buffer);
    view.setUint32(totalLen - 8, Math.floor(bitLen / 0x100000000), false);
    view.setUint32(totalLen - 4, bitLen >>> 0, false);
    const h = new Uint32Array(INIT_H);
    const w = new Uint32Array(64);
    for (let offset = 0; offset < totalLen; offset += 64) {
      for (let i = 0; i < 16; i++) w[i] = view.getUint32(offset + i * 4, false);
      for (let i = 16; i < 64; i++) {
        const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
        const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
        w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
      }
      let [a, b, c, d, e, f, g, j] = h;
      for (let i = 0; i < 64; i++) {
        const sum1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
        const ch = (e & f) ^ (~e & g);
        const t1 = (j + sum1 + ch + ROUND_K[i] + w[i]) >>> 0;
        const sum0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
        const maj = (a & b) ^ (a & c) ^ (b & c);
        const t2 = (sum0 + maj) >>> 0;
        j = g; g = f; f = e; e = (d + t1) >>> 0;
        d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      h[0] = (h[0] + a) >>> 0; h[1] = (h[1] + b) >>> 0;
      h[2] = (h[2] + c) >>> 0; h[3] = (h[3] + d) >>> 0;
      h[4] = (h[4] + e) >>> 0; h[5] = (h[5] + f) >>> 0;
      h[6] = (h[6] + g) >>> 0; h[7] = (h[7] + j) >>> 0;
    }
    const out = new Uint8Array(32);
    const outView = new DataView(out.buffer);
    for (let i = 0; i < 8; i++) outView.setUint32(i * 4, h[i], false);
    return out;
  }

  function hmacSha256(key, msg) {
    const k = new Uint8Array(64);
    k.set(key.length > 64 ? sha256Bytes(key) : key, 0);
    const inner = new Uint8Array(64 + msg.length);
    const outer = new Uint8Array(96);
    for (let i = 0; i < 64; i++) { inner[i] = k[i] ^ 0x36; outer[i] = k[i] ^ 0x5c; }
    inner.set(msg, 64);
    outer.set(sha256Bytes(inner), 64);
    return sha256Bytes(outer);
  }

  function mod(a, m) { const r = a % m; return r >= 0n ? r : r + m; }

  function modInv(a, m) {
    let oldR = mod(a, m), r = m, oldS = 1n, s = 0n;
    while (r !== 0n) {
      const q = oldR / r;
      [oldR, r] = [r, oldR - q * r];
      [oldS, s] = [s, oldS - q * s];
    }
    if (oldR !== 1n) throw new Error('Modular inverse does not exist.');
    return mod(oldS, m);
  }

  function doublePoint(pt) {
    if (pt.z === 0n || pt.y === 0n) return P256_INF;
    const y2 = mod(pt.y * pt.y, P256_P);
    const s = mod(4n * pt.x * y2, P256_P);
    const z2 = mod(pt.z * pt.z, P256_P);
    const m = mod(3n * mod(pt.x - z2, P256_P) * mod(pt.x + z2, P256_P), P256_P);
    const x3 = mod(m * m - 2n * s, P256_P);
    const y4 = mod(y2 * y2, P256_P);
    const y3 = mod(m * mod(s - x3, P256_P) - 8n * y4, P256_P);
    const z3 = mod(2n * pt.y * pt.z, P256_P);
    return { x: x3, y: y3, z: z3 };
  }

  function addPoints(p1, p2) {
    if (p1.z === 0n) return p2;
    if (p2.z === 0n) return p1;
    const z1_2 = mod(p1.z * p1.z, P256_P);
    const z2_2 = mod(p2.z * p2.z, P256_P);
    const u1 = mod(p1.x * z2_2, P256_P);
    const u2 = mod(p2.x * z1_2, P256_P);
    const s1 = mod(p1.y * p2.z * z2_2, P256_P);
    const s2 = mod(p2.y * p1.z * z1_2, P256_P);
    if (u1 === u2) return s1 === s2 ? doublePoint(p1) : P256_INF;
    const h = mod(u2 - u1, P256_P);
    const r = mod(s2 - s1, P256_P);
    const h2 = mod(h * h, P256_P);
    const h3 = mod(h * h2, P256_P);
    const u1h2 = mod(u1 * h2, P256_P);
    const x3 = mod(r * r - h3 - 2n * u1h2, P256_P);
    const y3 = mod(r * mod(u1h2 - x3, P256_P) - s1 * h3, P256_P);
    const z3 = mod(h * p1.z * p2.z, P256_P);
    return { x: x3, y: y3, z: z3 };
  }

  function scalarMul(scalar, base) {
    let result = P256_INF, addend = base, k = scalar;
    while (k > 0n) {
      if ((k & 1n) === 1n) result = addPoints(result, addend);
      addend = doublePoint(addend);
      k >>= 1n;
    }
    return result;
  }

  function toAffine(pt) {
    if (pt.z === 0n) throw new Error('Point at infinity.');
    const zInv = modInv(pt.z, P256_P);
    const zInv2 = mod(zInv * zInv, P256_P);
    return { x: mod(pt.x * zInv2, P256_P), y: mod(pt.y * zInv2 * zInv, P256_P) };
  }

  function bytesToBigInt(bytes) {
    let v = 0n;
    for (let i = 0; i < bytes.length; i++) v = (v << 8n) | BigInt(bytes[i]);
    return v;
  }

  function bigIntToBytes32(value) {
    const out = new Uint8Array(32);
    let v = value;
    for (let i = 31; i >= 0; i--) { out[i] = Number(v & 0xffn); v >>= 8n; }
    return out;
  }

  function concatBytes(...arrays) {
    const out = new Uint8Array(arrays.reduce((sum, a) => sum + a.length, 0));
    let offset = 0;
    for (const a of arrays) { out.set(a, offset); offset += a.length; }
    return out;
  }

  function generateP256Fallback() {
    if (typeof crypto === 'undefined' || typeof crypto.getRandomValues !== 'function') {
      throw unchangedError('Cryptographic randomness is unavailable in this browser context.');
    }
    const raw = new Uint8Array(32);
    let privateKey = 0n;
    while (privateKey === 0n || privateKey >= P256_N) {
      crypto.getRandomValues(raw);
      privateKey = bytesToBigInt(raw);
    }
    const { x, y } = toAffine(scalarMul(privateKey, P256_G));
    return {
      privateKey,
      publicKeySpki: concatBytes(P256_SPKI_PREFIX, bigIntToBytes32(x), bigIntToBytes32(y)),
    };
  }

  function signP256Fallback(privateKey, message) {
    const z = mod(bytesToBigInt(sha256Bytes(message)), P256_N);
    const xOctets = bigIntToBytes32(privateKey);
    const h1Octets = bigIntToBytes32(z);
    let v = new Uint8Array(32).fill(0x01);
    let kKey = new Uint8Array(32);
    kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x00]), xOctets, h1Octets));
    v = hmacSha256(kKey, v);
    kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x01]), xOctets, h1Octets));
    v = hmacSha256(kKey, v);
    for (;;) {
      v = hmacSha256(kKey, v);
      const k = bytesToBigInt(v);
      if (k >= 1n && k < P256_N) {
        const { x } = toAffine(scalarMul(k, P256_G));
        const r = mod(x, P256_N);
        if (r !== 0n) {
          let s = mod(modInv(k, P256_N) * mod(z + mod(r * privateKey, P256_N), P256_N), P256_N);
          if (s !== 0n) {
            if (s > P256_HALF_N) s = P256_N - s;
            return concatBytes(bigIntToBytes32(r), bigIntToBytes32(s));
          }
        }
      }
      kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x00])));
      v = hmacSha256(kKey, v);
    }
  }

  function toBase64Url(bytes) {
    const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    let binary = '';
    for (let i = 0; i < view.byteLength; i++) binary += String.fromCharCode(view[i]);
    return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  }

  function fromBase64Url(encoded) {
    const padded = encoded.replace(/-/g, '+').replace(/_/g, '/');
    const binary = atob(padded + '='.repeat((4 - (padded.length % 4)) % 4));
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
    return out;
  }

  function randomBase64Url(len) {
    const buf = new Uint8Array(len);
    crypto.getRandomValues(buf);
    return toBase64Url(buf);
  }

  function describeError(err, fallback) {
    if (typeof err === 'string' && err.trim()) return err;
    if (err && typeof err.message === 'string' && err.message.trim()) return err.message;
    return fallback;
  }

  function unchangedError(message) {
    return Object.assign(new Error(message), { httpCode: 403, unchanged: true });
  }

  function sha256Hex(text) {
    const digest = sha256Bytes(new TextEncoder().encode(text));
    let hex = '';
    for (let i = 0; i < digest.length; i++) hex += digest[i].toString(16).padStart(2, '0');
    return hex;
  }

  function encodeApprovalPayload(cardKind, bodySha256, decision, nonce, timestamp) {
    const encoder = new TextEncoder();
    const fields = ['lucidos/owner-approval/v1', cardKind, source, bodySha256, decision, '', 'false', nonce, String(timestamp)];
    const chunks = fields.map((field) => {
      const data = encoder.encode(field);
      const prefix = encoder.encode(`${data.byteLength}:`);
      const chunk = new Uint8Array(prefix.byteLength + data.byteLength + 1);
      chunk.set(prefix, 0);
      chunk.set(data, prefix.byteLength);
      chunk[prefix.byteLength + data.byteLength] = 0x0a;
      return chunk;
    });
    const out = new Uint8Array(chunks.reduce((sum, c) => sum + c.byteLength, 0));
    let offset = 0;
    for (const chunk of chunks) { out.set(chunk, offset); offset += chunk.byteLength; }
    return out;
  }

  function isKeyValid(key) {
    if (!key || !key.attested) return false;
    return key.expiresAt === undefined || key.expiresAt - 60 > Math.floor(Date.now() / 1000);
  }

  function setPasskeyPromptVisible(visible) {
    if (passkeyBtn) {
      passkeyBtn.hidden = !visible;
      passkeyBtn.disabled = !visible;
    }
    if (oobBtn) {
      oobBtn.hidden = !visible;
      oobBtn.disabled = !visible;
    }
  }

  async function generateApprovalKey() {
    if (globalThis.crypto?.subtle) {
      const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
      const spki = await crypto.subtle.exportKey('spki', pair.publicKey);
      return { id: `ak_${randomBase64Url(16)}`, backend: 'webcrypto', pair, publicKeySpki: toBase64Url(spki), attested: false };
    }
    const fallback = generateP256Fallback();
    return {
      id: `ak_${randomBase64Url(16)}`,
      backend: 'p256-fallback',
      privateKey: fallback.privateKey,
      publicKeySpki: toBase64Url(fallback.publicKeySpki),
      attested: false,
    };
  }

  async function signPayloadBytes(key, payload) {
    if (key.backend === 'webcrypto') {
      return crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key.pair.privateKey, payload);
    }
    return signP256Fallback(key.privateKey, payload);
  }

  async function authResponse(path, init, acceptedStatuses = []) {
    const res = await fetch(`${authRoot}${path}`, {
      credentials: 'same-origin',
      ...init,
      headers: { 'Content-Type': 'application/json', ...(init?.headers ?? {}) },
    });
    if (!res.ok && !acceptedStatuses.includes(res.status)) {
      const body = await res.json().catch(() => null);
      throw unchangedError(body?.error ?? `Approval check failed (${res.status}).`);
    }
    return res;
  }

  async function authJson(path, init) {
    return (await authResponse(path, init)).json();
  }

  const OOB_REQUEST_TIMEOUT_MS = 10_000;

  async function withOobDeadline(run, signal) {
    const controller = new AbortController();
    const abort = () => controller.abort(signal.reason);
    if (signal?.aborted) abort();
    else signal?.addEventListener('abort', abort, { once: true });
    const timer = setTimeout(() => controller.abort(unchangedError('Approval check timed out.')), OOB_REQUEST_TIMEOUT_MS);
    try {
      return await run(controller.signal);
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
    }
  }

  async function awaitOob(key, req, signal, purpose) {
    signal.throwIfAborted();
    const confirmationCopy = purpose === 'passkey-enrollment'
      ? 'You created a passkey on this device. Confirm this one-time code to activate your passkey and this browser session. Future sessions only need your passkey.'
      : 'Confirm this browser session to send the diagnostic bundle.';
    status.textContent = `${confirmationCopy} Enter ${req.code} under Settings → Devices on another confirmed device. On the host, run lucidos approvals confirm ${req.code}`;
    const id = encodeURIComponent(req.confirmation_id);
    const path = `/oob/request/${id}`;
    const readStatus = () => withOobDeadline(
      (signal) => authJson(`/oob/status/${id}`, { method: 'GET', signal }), signal,
    );
    const accept = (snapshot) => {
      signal.throwIfAborted();
      key.attested = true;
      key.expiresAt = snapshot.expires_at;
      return key;
    };
    try {
      let observed;
      if (req.listing_deferred) {
        try {
          await withOobDeadline((signal) => authResponse(path, { method: 'PUT', signal }), signal);
        } catch (error) {
          observed = await readStatus().catch(() => undefined);
          if (!observed || (observed.status === 'pending' && !observed.listed)) {
            throw unchangedError(`Couldn't show the pending approval to other devices: ${describeError(error, 'Connection failed.')}`);
          }
        }
      }
      while (!signal.aborted) {
        if (!observed) {
          await new Promise((resolve) => {
            const finish = () => {
              clearTimeout(timer);
              signal.removeEventListener('abort', finish);
              resolve();
            };
            const timer = setTimeout(finish, 1500);
            signal.addEventListener('abort', finish, { once: true });
          });
          signal.throwIfAborted();
          observed = await readStatus();
        }
        if (observed.status === 'confirmed') return accept(observed);
        if (observed.status === 'expired') break;
        observed = undefined;
      }
      signal.throwIfAborted();
    } catch (error) {
      if (req.listing_deferred) {
        const cancelled = await withOobDeadline(
          (signal) => authResponse(path, { method: 'DELETE', signal }, [404, 409]),
        );
        if (!signal.aborted && cancelled.status === 409) {
          const observed = await readStatus();
          if (observed.status === 'confirmed') return accept(observed);
        }
      }
      throw error;
    }
    throw unchangedError('Approval confirmation code expired.');
  }

  async function attestViaOob(key, signal) {
    const req = await authJson('/oob/request', {
      method: 'POST',
      signal,
      body: JSON.stringify({ approval_key_id: key.id, public_key_spki: key.publicKeySpki, defer_listing: true }),
    });
    return awaitOob(key, req, signal, 'session');
  }

  const WEBAUTHN_CHALLENGE_REFRESH_MS = 150_000;

  async function prepareWebAuthn(key, mode, signal) {
    if (mode === 'assert') {
      const opts = await authJson('/webauthn/assert/options', {
        method: 'POST',
        signal,
        body: JSON.stringify({ approval_key_id: key.id, public_key_spki: key.publicKeySpki }),
      });
      return {
        mode,
        challengeId: opts.challenge_id,
        fetchedAt: Date.now(),
        publicKey: {
          challenge: fromBase64Url(opts.challenge),
          rpId: opts.rp_id,
          allowCredentials: opts.allow_credentials.map((id) => ({ type: 'public-key', id: fromBase64Url(id) })),
          userVerification: 'required',
          timeout: 120000,
        },
      };
    }
    const opts = await authJson('/webauthn/enroll/options', { method: 'POST', signal, body: '{}' });
    return {
      mode,
      challengeId: opts.challenge_id,
      fetchedAt: Date.now(),
      publicKey: {
        challenge: fromBase64Url(opts.challenge),
        rp: { id: opts.rp_id, name: 'Lucidos' },
        user: { id: fromBase64Url(opts.user_id), name: opts.user_name, displayName: opts.user_name },
        pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
        authenticatorSelection: { userVerification: 'required' },
        excludeCredentials: opts.exclude_credentials.map((id) => ({ type: 'public-key', id: fromBase64Url(id) })),
        timeout: 120000,
      },
    };
  }

  function invokeWebAuthn(prepared, signal) {
    return prepared.mode === 'assert'
      ? navigator.credentials.get({ signal, publicKey: prepared.publicKey })
      : navigator.credentials.create({ signal, publicKey: prepared.publicKey });
  }

  async function finishWebAuthn(key, prepared, cred, signal) {
    if (prepared.mode === 'assert') {
      const finish = await authJson('/webauthn/assert/finish', {
        method: 'POST',
        signal,
        body: JSON.stringify({
          challenge_id: prepared.challengeId,
          credential_id: toBase64Url(cred.rawId),
          client_data_json: toBase64Url(cred.response.clientDataJSON),
          authenticator_data: toBase64Url(cred.response.authenticatorData),
          signature: toBase64Url(cred.response.signature),
        }),
      });
      key.attested = true;
      key.expiresAt = finish.expires_at;
      return key;
    }
    const finish = await authJson('/webauthn/enroll/finish', {
      method: 'POST',
      signal,
      body: JSON.stringify({
        challenge_id: prepared.challengeId,
        credential_id: toBase64Url(cred.rawId),
        client_data_json: toBase64Url(cred.response.clientDataJSON),
        attestation_object: toBase64Url(cred.response.attestationObject),
        approval_key_id: key.id,
        approval_public_key_spki: key.publicKeySpki,
        defer_listing: true,
      }),
    });
    if (finish.pending_oob) return awaitOob(key, finish.pending_oob, signal, 'passkey-enrollment');
    if (!finish.enrolled) throw unchangedError('Passkey setup was not confirmed.');
    key.attested = true;
    key.expiresAt = finish.approval_key?.expires_at;
    return key;
  }

  function promptPasskeyOrOob(key, initialPrepared, signal, initialMessage) {
    signal.throwIfAborted();
    if (!passkeyBtn || !oobBtn) return attestViaOob(key, signal);
    return new Promise((resolve, reject) => {
      let currentPrepared = initialPrepared;
      let settled = false;
      let busy = false;
      const cleanup = () => {
        passkeyBtn.removeEventListener('click', onPasskey);
        oobBtn.removeEventListener('click', onOob);
        signal.removeEventListener('abort', onAbort);
        setPasskeyPromptVisible(false);
      };
      const doneResolve = (val) => { if (!settled) { settled = true; cleanup(); resolve(val); } };
      const doneReject = (err) => { if (!settled) { settled = true; cleanup(); reject(err); } };
      const onAbort = () => doneReject(unchangedError('Approval confirmation was cancelled.'));
      const onOob = () => {
        if (settled || busy) return;
        busy = true;
        setPasskeyPromptVisible(false);
        attestViaOob(key, signal).then(doneResolve, doneReject);
      };
      const onPasskey = () => {
        if (settled || busy || !currentPrepared) return;
        if (Date.now() - currentPrepared.fetchedAt >= WEBAUTHN_CHALLENGE_REFRESH_MS) {
          busy = true;
          passkeyBtn.disabled = true;
          oobBtn.disabled = true;
          const refreshMode = currentPrepared.mode;
          void (async () => {
            try {
              currentPrepared = await prepareWebAuthn(key, refreshMode, signal);
              if (settled) return;
              busy = false;
              status.textContent = 'Verification challenge refreshed. Tap Confirm with passkey again, or use a code.';
              setPasskeyPromptVisible(true);
            } catch (prepErr) {
              if (settled) return;
              if (signal.aborted) { doneReject(unchangedError('Approval confirmation was cancelled.')); return; }
              busy = false;
              status.textContent = `${describeError(prepErr, 'Could not refresh passkey challenge.')} Tap Confirm with passkey to try again, or use a code.`;
              setPasskeyPromptVisible(true);
            }
          })();
          return;
        }
        busy = true;
        passkeyBtn.disabled = true;
        oobBtn.disabled = true;
        const attempt = currentPrepared;
        let credPromise;
        try {
          credPromise = invokeWebAuthn(attempt, signal);
        } catch (err) {
          busy = false;
          if (err instanceof DOMException && err.name === 'NotSupportedError') {
            onOob();
            return;
          }
          status.textContent = 'Passkey check could not start. Tap Confirm with passkey to retry, or use a code.';
          setPasskeyPromptVisible(true);
          return;
        }
        let finishCalled = false;
        void (async () => {
          try {
            const cred = await credPromise;
            if (settled) return;
            if (!cred) throw new DOMException('Passkey verification was cancelled.', 'NotAllowedError');
            finishCalled = true;
            const attested = await finishWebAuthn(key, attempt, cred, signal);
            doneResolve(attested);
          } catch (err) {
            if (settled) return;
            if (signal.aborted) { doneReject(unchangedError('Approval confirmation was cancelled.')); return; }
            if (err instanceof DOMException && err.name === 'NotSupportedError') {
              busy = false;
              onOob();
              return;
            }
            if (finishCalled) {
              try {
                currentPrepared = await prepareWebAuthn(key, attempt.mode, signal);
                if (settled) return;
              } catch (prepErr) {
                if (settled) return;
                if (signal.aborted) { doneReject(unchangedError('Approval confirmation was cancelled.')); return; }
                currentPrepared = { ...attempt, fetchedAt: 0 };
                busy = false;
                status.textContent = `${describeError(prepErr, 'Could not refresh passkey challenge.')} Tap Confirm with passkey to try again, or use a code.`;
                setPasskeyPromptVisible(true);
                return;
              }
            }
            busy = false;
            status.textContent = err instanceof DOMException && err.name === 'NotAllowedError'
              ? 'Passkey check was cancelled. Tap Confirm with passkey to try again, or use a code.'
              : `${describeError(err, 'Passkey check failed.')} Tap Confirm with passkey to try again, or use a code.`;
            setPasskeyPromptVisible(true);
          }
        })();
      };
      passkeyBtn.addEventListener('click', onPasskey);
      oobBtn.addEventListener('click', onOob);
      signal.addEventListener('abort', onAbort, { once: true });
      status.textContent = initialMessage;
      setPasskeyPromptVisible(true);
    });
  }

  async function attestViaWebAuthn(key, signal) {
    const info = await authJson('/status', { method: 'GET', signal });
    const mode = info.enrolled ? 'assert' : 'enroll';
    let prepared;
    try {
      prepared = await prepareWebAuthn(key, mode, signal);
    } catch (prepErr) {
      if (signal.aborted) throw unchangedError('Approval confirmation was cancelled.');
      return promptPasskeyOrOob(
        key,
        { mode, fetchedAt: 0 },
        signal,
        `${describeError(prepErr, 'Could not start passkey check.')} Tap Confirm with passkey to try again, or use a code.`,
      );
    }
    if (navigator.userActivation && !navigator.userActivation.isActive) {
      return promptPasskeyOrOob(
        key,
        prepared,
        signal,
        'Tap Confirm with passkey to continue, or use a confirmation code.',
      );
    }
    let finishCalled = false;
    try {
      const cred = await invokeWebAuthn(prepared, signal);
      if (!cred) throw new DOMException('Passkey verification was cancelled.', 'NotAllowedError');
      finishCalled = true;
      return await finishWebAuthn(key, prepared, cred, signal);
    } catch (err) {
      if (signal.aborted) throw unchangedError('Approval confirmation was cancelled.');
      if (err instanceof DOMException && err.name === 'NotSupportedError') throw err;
      let nextPrepared = prepared;
      let retryMessage = 'Tap Confirm with passkey to try again, or use a confirmation code.';
      if (finishCalled) {
        try {
          nextPrepared = await prepareWebAuthn(key, mode, signal);
        } catch (prepErr) {
          if (signal.aborted) throw unchangedError('Approval confirmation was cancelled.');
          nextPrepared = { mode, fetchedAt: 0 };
          retryMessage = `${describeError(prepErr, 'Could not refresh passkey challenge.')} Tap Confirm with passkey to try again, or use a code.`;
        }
      }
      return promptPasskeyOrOob(key, nextPrepared, signal, retryMessage);
    }
  }

  async function attestKey(signal) {
    const key = await generateApprovalKey();
    signal.throwIfAborted();
    if (typeof window.__TAURI_INTERNALS__?.invoke === 'function') {
      const sessionRes = await fetch('/~/api/v1/auth/session', { credentials: 'same-origin', signal });
      const session = sessionRes.ok ? await sessionRes.json().catch(() => null) : null;
      const deviceId = session?.paired ? session.device_id?.trim() : '';
      if (!deviceId) throw unchangedError('Desktop device identity is unavailable for approval attestation.');
      const res = await window.__TAURI_INTERNALS__.invoke('attest_approval_key', {
        deviceId,
        approvalKeyId: key.id,
        publicKeySpki: key.publicKeySpki,
      });
      key.attested = true;
      key.expiresAt = res?.expires_at;
      return key;
    }
    if (window.isSecureContext && navigator.credentials && typeof PublicKeyCredential !== 'undefined') {
      try {
        return await attestViaWebAuthn(key, signal);
      } catch (err) {
        if (signal.aborted) throw unchangedError('Approval confirmation was cancelled.');
        if (!(err instanceof DOMException && err.name === 'NotSupportedError')) {
          throw err;
        }
      }
    }
    return attestViaOob(key, signal);
  }

  async function signHeaders(path, body) {
    if (!isKeyValid(approvalKey)) return {};
    const nonce = randomBase64Url(16);
    const timestamp = Math.floor(Date.now() / 1000);
    const bodySha256 = sha256Hex(body);
    const cardKind = path === 'send' ? 'diagnostic-send' : 'diagnostic-download';
    const payload = encodeApprovalPayload(cardKind, bodySha256, path, nonce, timestamp);
    const sig = await signPayloadBytes(approvalKey, payload);
    return {
      'x-lucidos-approval-key-id': approvalKey.id,
      'x-lucidos-approval-nonce': nonce,
      'x-lucidos-approval-timestamp': String(timestamp),
      'x-lucidos-approval-signature': toBase64Url(sig),
    };
  }

  async function postSigned(path, body, signal) {
    const attempt = async () => {
      let approvalHeaders;
      try {
        approvalHeaders = await signHeaders(path, body);
      } catch (err) {
        throw unchangedError(describeError(err, 'Approval signing failed.'));
      }
      signal.throwIfAborted();
      return fetch(`${root}/${path}`, {
        method: 'POST',
        credentials: 'same-origin',
        signal,
        headers: { 'Content-Type': 'application/json', ...approvalHeaders },
        body,
      });
    };
    let response = await attempt();
    if (response.status === 403) {
      const errBody = await response.clone().json().catch(() => null);
      if (errBody?.reason === 'approval_attestation_required') {
        signal.throwIfAborted();
        awaitingApproval = true;
        update();
        try {
          const attested = await attestKey(signal);
          signal.throwIfAborted();
          approvalKey = attested;
        } catch (err) {
          throw unchangedError(describeError(err, 'Approval attestation failed.'));
        } finally {
          if (!signal.aborted) {
            awaitingApproval = false;
            setPasskeyPromptVisible(false);
            update();
          }
        }
        status.textContent = path === 'send' ? 'Sending…' : 'Preparing file…';
        response = await attempt();
      }
    }
    if (response.ok) return response;
    const error = await response.json().catch(() => null);
    throw Object.assign(new Error(error?.error ?? `The gateway refused the request (${response.status}).`), {
      httpCode: response.status,
      unchanged: error?.changed === false,
    });
  }

  function current() { return options?.destinations[select.selectedIndex]; }
  function overLimit() { return options && Array.from(note.value).length > options.note_max_chars; }
  function update() {
    const choice = current();
    const tooLong = overLimit();
    const noteText = note.value ? ` ${options?.note_consent ?? ''}` : '';
    consent.textContent = choice && !finished ? choice.consent + noteText : '';
    if (tooLong) status.textContent = `Use at most ${options.note_max_chars} characters.`;
    if (choice?.unavailable) status.textContent = choice.unavailable;
    const blocked = !choice || Boolean(choice.unavailable) || tooLong || working || finished;
    send.disabled = blocked || uncertain;
    save.disabled = blocked;
    close.disabled = working && !awaitingApproval;
    select.disabled = !options || working || finished;
    note.disabled = working || finished;
  }

  async function checked(path, init) {
    const response = await fetch(`${root}/${path}`, init);
    if (response.ok) return response;
    const error = await response.json().catch(() => null);
    throw Object.assign(new Error(error?.error ?? `The gateway refused the request (${response.status}).`), {
      httpCode: response.status,
      unchanged: error?.changed === false,
    });
  }

  function abortDialogWork() {
    const abort = activeDialog;
    activeDialog = null;
    abort?.abort();
  }

  link.addEventListener('click', async (event) => {
    event.preventDefault();
    if (dialog.open) return;
    abortDialogWork();
    const load = new AbortController();
    activeDialog = load;
    options = null;
    working = false;
    awaitingApproval = false;
    finished = false;
    uncertain = false;
    code = null;
    copy.hidden = true;
    setPasskeyPromptVisible(false);
    close.textContent = 'Cancel';
    select.replaceChildren();
    note.value = '';
    status.textContent = 'Finding recipients…';
    update();
    dialog.showModal();
    try {
      const query = new URLSearchParams({ source });
      const response = await checked(`options?${query}`, { signal: load.signal });
      const data = await response.json();
      if (load.signal.aborted) return;
      options = data;
      options.destinations.forEach((entry) => {
        const option = document.createElement('option');
        option.textContent = entry.label;
        option.disabled = Boolean(entry.unavailable);
        select.append(option);
      });
      const firstAvailable = options.destinations.findIndex((entry) => !entry.unavailable);
      select.selectedIndex = firstAvailable >= 0 ? firstAvailable : 0;
      status.textContent = options.unreachable_gateways.length
        ? `Unavailable gateways: ${options.unreachable_gateways.join(', ')}` : '';
      update();
    } catch (error) {
      if (!load.signal.aborted) status.textContent = describeError(error, 'Could not load recipients.');
    }
  });

  select.addEventListener('change', () => { status.textContent = ''; update(); });
  note.addEventListener('input', () => { status.textContent = ''; update(); });
  close.addEventListener('click', () => { abortDialogWork(); dialog.close(); });
  dialog.addEventListener('close', () => { if (!dialog.open) abortDialogWork(); });
  dialog.addEventListener('cancel', (event) => {
    if (working && !awaitingApproval) event.preventDefault();
    else abortDialogWork();
  });
  copy.addEventListener('click', async () => {
    try { await navigator.clipboard.writeText(code); copy.textContent = 'Copied'; }
    catch { status.textContent = `Copy this report code: ${code}`; }
  });

  async function submit(path) {
    const choice = current();
    const abort = activeDialog;
    if (!abort || !choice || choice.unavailable || overLimit() || working || finished || (uncertain && path === 'send')) return;
    working = true;
    status.textContent = path === 'send' ? 'Sending…' : 'Preparing file…';
    update();
    try {
      const body = JSON.stringify({ source, destination: choice.destination, note: note.value || null });
      const response = await postSigned(path, body, abort.signal);
      if (path === 'send') {
        const result = await response.json();
        if (activeDialog !== abort) return;
        code = result.report_code;
        const headline = code ? `Sent. Report code ${code}.` : `Sent to ${result.destination}.`;
        const recording = result.recording === 'pending' ? ' The workspace will record the send when it can.'
          : result.recording === 'unavailable' ? ' The workspace could not record the send.' : '';
        status.textContent = headline + recording;
        copy.hidden = !code;
        copy.textContent = 'Copy code';
      } else {
        const blob = await response.blob();
        if (activeDialog !== abort) return;
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = choice.destination.kind === 'maintainer' ? 'diagnostics.age' : 'diagnostics.json.zst';
        a.click();
        setTimeout(() => URL.revokeObjectURL(url), 0);
        status.textContent = 'Diagnostic file downloaded. Nothing was sent.';
      }
      finished = true;
      close.textContent = 'Done';
    } catch (error) {
      if (activeDialog !== abort) return;
      const definite = error?.httpCode !== undefined && (error.httpCode < 500 || error.unchanged);
      uncertain = uncertain || (path === 'send' && !definite);
      status.textContent = uncertain && path === 'send'
        ? 'Lucidos did not receive an answer. Check the recipient before sending again.'
        : describeError(error, 'The diagnostic request failed.');
    } finally {
      if (activeDialog === abort) {
        working = false;
        update();
      }
    }
  }

  form.addEventListener('submit', (event) => { event.preventDefault(); void submit('send'); });
  save.addEventListener('click', () => { void submit('download'); });
})();
