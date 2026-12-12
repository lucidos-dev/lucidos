import { hmacSha256, sha256Bytes } from './hmacSha256';

const P = 0xffffffff00000001000000000000000000000000ffffffffffffffffffffffffn;
const N = 0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551n;
const HALF_N = N >> 1n;
const GX = 0x6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296n;
const GY = 0x4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5n;

const P256_SPKI_PREFIX = new Uint8Array([
  0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86,
  0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
  0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03,
  0x42, 0x00, 0x04,
]);

interface JacobianPoint {
  x: bigint;
  y: bigint;
  z: bigint;
}

const INFINITY: JacobianPoint = { x: 0n, y: 1n, z: 0n };
const GENERATOR: JacobianPoint = { x: GX, y: GY, z: 1n };

function mod(a: bigint, m: bigint): bigint {
  const r = a % m;
  return r >= 0n ? r : r + m;
}

function modInv(a: bigint, m: bigint): bigint {
  let oldR = mod(a, m);
  let r = m;
  let oldS = 1n;
  let s = 0n;
  while (r !== 0n) {
    const q = oldR / r;
    const nextR = oldR - q * r;
    oldR = r;
    r = nextR;
    const nextS = oldS - q * s;
    oldS = s;
    s = nextS;
  }
  if (oldR !== 1n) {
    throw new Error('Modular inverse does not exist');
  }
  return mod(oldS, m);
}

function doublePoint(pt: JacobianPoint): JacobianPoint {
  if (pt.z === 0n || pt.y === 0n) return INFINITY;
  const y2 = mod(pt.y * pt.y, P);
  const s = mod(4n * pt.x * y2, P);
  const z2 = mod(pt.z * pt.z, P);
  const m = mod(3n * mod(pt.x - z2, P) * mod(pt.x + z2, P), P);
  const x3 = mod(m * m - 2n * s, P);
  const y4 = mod(y2 * y2, P);
  const y3 = mod(m * mod(s - x3, P) - 8n * y4, P);
  const z3 = mod(2n * pt.y * pt.z, P);
  return { x: x3, y: y3, z: z3 };
}

function addPoints(p1: JacobianPoint, p2: JacobianPoint): JacobianPoint {
  if (p1.z === 0n) return p2;
  if (p2.z === 0n) return p1;
  const z1_2 = mod(p1.z * p1.z, P);
  const z2_2 = mod(p2.z * p2.z, P);
  const u1 = mod(p1.x * z2_2, P);
  const u2 = mod(p2.x * z1_2, P);
  const s1 = mod(p1.y * p2.z * z2_2, P);
  const s2 = mod(p2.y * p1.z * z1_2, P);
  if (u1 === u2) {
    return s1 === s2 ? doublePoint(p1) : INFINITY;
  }
  const h = mod(u2 - u1, P);
  const r = mod(s2 - s1, P);
  const h2 = mod(h * h, P);
  const h3 = mod(h * h2, P);
  const u1h2 = mod(u1 * h2, P);
  const x3 = mod(r * r - h3 - 2n * u1h2, P);
  const y3 = mod(r * mod(u1h2 - x3, P) - s1 * h3, P);
  const z3 = mod(h * p1.z * p2.z, P);
  return { x: x3, y: y3, z: z3 };
}

function scalarMul(scalar: bigint, base: JacobianPoint): JacobianPoint {
  let result = INFINITY;
  let addend = base;
  let k = scalar;
  while (k > 0n) {
    if ((k & 1n) === 1n) {
      result = addPoints(result, addend);
    }
    addend = doublePoint(addend);
    k >>= 1n;
  }
  return result;
}

function toAffine(pt: JacobianPoint): { x: bigint; y: bigint } {
  if (pt.z === 0n) {
    throw new Error('Cannot convert point at infinity to affine');
  }
  const zInv = modInv(pt.z, P);
  const zInv2 = mod(zInv * zInv, P);
  const x = mod(pt.x * zInv2, P);
  const y = mod(pt.y * zInv2 * zInv, P);
  return { x, y };
}

function bytesToBigInt(bytes: Uint8Array): bigint {
  let value = 0n;
  for (let i = 0; i < bytes.length; i++) {
    value = (value << 8n) | BigInt(bytes[i]);
  }
  return value;
}

function bigIntToBytes32(value: bigint): Uint8Array {
  const out = new Uint8Array(32);
  let v = value;
  for (let i = 31; i >= 0; i--) {
    out[i] = Number(v & 0xffn);
    v >>= 8n;
  }
  return out;
}

function concatBytes(...arrays: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const arr of arrays) total += arr.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const arr of arrays) {
    out.set(arr, offset);
    offset += arr.length;
  }
  return out;
}

export interface P256FallbackKeyPair {
  privateKey: bigint;
  publicKeySpki: Uint8Array;
}

export function generateP256KeyPair(): P256FallbackKeyPair {
  if (typeof crypto === 'undefined' || typeof crypto.getRandomValues !== 'function') {
    throw new Error('Cryptographic randomness is unavailable in this browser context');
  }
  const raw = new Uint8Array(32);
  let privateKey = 0n;
  while (privateKey === 0n || privateKey >= N) {
    crypto.getRandomValues(raw);
    privateKey = bytesToBigInt(raw);
  }
  const { x, y } = toAffine(scalarMul(privateKey, GENERATOR));
  const publicKeySpki = concatBytes(P256_SPKI_PREFIX, bigIntToBytes32(x), bigIntToBytes32(y));
  return { privateKey, publicKeySpki };
}

export function signP256(privateKey: bigint, message: Uint8Array): Uint8Array {
  const hash = sha256Bytes(message);
  const z = mod(bytesToBigInt(hash), N);
  const xOctets = bigIntToBytes32(privateKey);
  const h1Octets = bigIntToBytes32(z);

  let v: Uint8Array = new Uint8Array(32).fill(0x01);
  let kKey: Uint8Array = new Uint8Array(32);
  kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x00]), xOctets, h1Octets));
  v = hmacSha256(kKey, v);
  kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x01]), xOctets, h1Octets));
  v = hmacSha256(kKey, v);

  for (;;) {
    v = hmacSha256(kKey, v);
    const k = bytesToBigInt(v);
    if (k >= 1n && k < N) {
      const { x } = toAffine(scalarMul(k, GENERATOR));
      const r = mod(x, N);
      if (r !== 0n) {
        let s = mod(modInv(k, N) * mod(z + mod(r * privateKey, N), N), N);
        if (s !== 0n) {
          if (s > HALF_N) s = N - s;
          return concatBytes(bigIntToBytes32(r), bigIntToBytes32(s));
        }
      }
    }
    kKey = hmacSha256(kKey, concatBytes(v, new Uint8Array([0x00])));
    v = hmacSha256(kKey, v);
  }
}
