"""Test only: verify Tauri's payload signature with a fresh, trusted fixture key.

RFC 8032 section 6, affine Edwards coordinates. This checks the payload only,
not the trusted comment. Never use it as a release or installation gate.
"""
from base64 import b64decode
from hashlib import blake2b, sha512
from pathlib import Path
import sys

P = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, P - 2, P) % P


def little(data):
    return int.from_bytes(data, 'little')


def point(data):
    y = little(data) & (2**255 - 1)
    sign = data[-1] >> 7
    xx = (y*y - 1) * pow(D*y*y + 1, P - 2, P) % P
    x = pow(xx, (P + 3) // 8, P)
    if x*x % P != xx:
        x = x * pow(2, (P - 1) // 4, P) % P
    if y >= P or x*x % P != xx or (not x and sign):
        raise ValueError('invalid fixture point')
    return (x if x % 2 == sign else P - x), y


def add(a, b):
    x, y = a
    u, v = b
    t = D*x*y*u*v
    return ((x*v + y*u) * pow(1+t, P-2, P) % P,
            (y*v + x*u) * pow(1-t, P-2, P) % P)


def multiply(n, a):
    result = (0, 1)
    while n:
        if n & 1:
            result = add(result, a)
        a = add(a, a)
        n >>= 1
    return result


def packet(path):
    text = b64decode(path.read_bytes().strip(), validate=True)
    return b64decode(text.splitlines()[1], validate=True)


def verify(public, signature, payload):
    key, sig = packet(public), packet(signature)
    if len(key) != 42 or len(sig) != 74 or key[:2] != b'Ed' or key[2:10] != sig[2:10]:
        raise ValueError('unexpected fixture key or signature')
    msg = payload.read_bytes()
    if sig[:2] == b'ED':
        msg = blake2b(msg).digest()
    elif sig[:2] != b'Ed':
        raise ValueError('unknown signature algorithm')
    r, s = sig[10:42], little(sig[42:])
    h = little(sha512(r + key[10:] + msg).digest()) % L
    base = point(bytes.fromhex('58' + '66' * 31))
    return s < L and multiply(s, base) == add(point(r), multiply(h, point(key[10:])))


if __name__ == '__main__':
    sys.exit(0 if verify(*map(Path, sys.argv[1:])) else 1)
