#!/usr/bin/env bash
# Tests for scripts/lib/release_signature.sh: the signed SHA256SUMS manifest.
#
# Runs with whatever `openssl` is first on PATH. The sh-compat job in
# install-smoke.yml runs it with macOS's /usr/bin/openssl (LibreSSL), so the
# one verify command is proven on both families (ADR 0889).
#
# Run: ./scripts/lib/release_signature_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/release_signature.sh
source "$SCRIPT_DIR/release_signature.sh"

PASS=0
FAIL=0
fail() { echo "  FAIL: $*"; FAIL=$((FAIL+1)); }
pass() { echo "  ok:   $*"; PASS=$((PASS+1)); }

if ! command -v openssl >/dev/null 2>&1; then
    echo "FAIL: openssl is not on PATH, so no signature case can run." >&2
    exit 1
fi
echo "openssl: $(command -v openssl) ($(openssl version))"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# new_key <name>: a P-256 key pair, <name>.key and <name>.pem, in $WORK.
new_key() {
    openssl ecparam -name prime256v1 -genkey -noout -out "$WORK/$1.key" 2>/dev/null \
        && openssl ec -in "$WORK/$1.key" -pubout -out "$WORK/$1.pem" 2>/dev/null
}
# sign <key-name> <file>: write <file>.sig with the named private key.
sign() {
    openssl dgst -sha256 -sign "$WORK/$1.key" -out "$2.sig" "$2"
}

HEX_A="$(printf 'a%.0s' $(seq 1 64))"
HEX_B="$(printf 'b%.0s' $(seq 1 64))"

echo "test: release_sums_url, release_sums_sig_url and release_sums_line"
got="$(release_sums_url "https://example.test/dl/")"
if [ "$got" = "https://example.test/dl/SHA256SUMS" ]; then pass "manifest url = $got"; else fail "manifest url wrong: $got"; fi
got="$(release_sums_sig_url "https://example.test/dl")"
if [ "$got" = "https://example.test/dl/SHA256SUMS.sig" ]; then pass "signature url = $got"; else fail "signature url wrong: $got"; fi
got="$(release_sums_line "$HEX_A" "lucidos-1.0.0-x.tar.gz")"
if [ "$got" = "$HEX_A  lucidos-1.0.0-x.tar.gz" ]; then pass "line uses sha256sum's two-space format"; else fail "line wrong: $got"; fi

echo ""
echo "test: release_sums_lookup finds exactly one valid hash per file"
M="$WORK/manifest"
{
    release_sums_line "$HEX_A" "lucidos-1.0.0-a.tar.gz"
    release_sums_line "$HEX_B" "lucidos-1.0.0-b.tar.gz"
    printf '%s *%s\n' "$HEX_B" "lucidos-1.0.0-star.tar.gz"
} > "$M"
if [ "$(release_sums_lookup "$M" "lucidos-1.0.0-a.tar.gz")" = "$HEX_A" ]; then pass "finds a's hash"; else fail "a's hash not found"; fi
if [ "$(release_sums_lookup "$M" "lucidos-1.0.0-star.tar.gz")" = "$HEX_B" ]; then pass "accepts the binary-mode '*' marker"; else fail "binary-mode line not read"; fi
if release_sums_lookup "$M" "lucidos-1.0.0-c.tar.gz" >/dev/null; then fail "a missing file was found"; else pass "a missing file fails"; fi
if release_sums_lookup "$M" "lucidos-1.0.0" >/dev/null; then fail "a prefix matched"; else pass "a prefix of a name does not match"; fi
release_sums_line "$HEX_B" "lucidos-1.0.0-a.tar.gz" >> "$M"
if release_sums_lookup "$M" "lucidos-1.0.0-a.tar.gz" >/dev/null; then fail "two disagreeing lines passed"; else pass "two disagreeing lines fail"; fi
release_sums_line "NOTHEX" "lucidos-1.0.0-bad.tar.gz" >> "$M"
if release_sums_lookup "$M" "lucidos-1.0.0-bad.tar.gz" >/dev/null; then fail "a malformed hash passed"; else pass "a malformed hash fails"; fi
release_sums_line "$(printf 'A%.0s' $(seq 1 64))" "lucidos-1.0.0-upper.tar.gz" >> "$M"
if release_sums_lookup "$M" "lucidos-1.0.0-upper.tar.gz" >/dev/null; then fail "an uppercase hash passed"; else pass "only lowercase hex is a hash"; fi
if locale -a 2>/dev/null | grep -qx 'en_US.UTF-8'; then
    if (LC_ALL=en_US.UTF-8; release_sums_lookup "$M" "lucidos-1.0.0-upper.tar.gz" >/dev/null); then
        fail "an uppercase hash passed under en_US.UTF-8"
    else
        pass "only lowercase hex is a hash under en_US.UTF-8 collation"
    fi
fi

echo ""
echo "test: release_signature_verify accepts a baked key's signature"
new_key primary || { echo "FAIL: could not generate a P-256 key" >&2; exit 1; }
new_key recovery
new_key stranger
S="$WORK/SHA256SUMS"
release_sums_line "$HEX_A" "lucidos-1.0.0-a.tar.gz" > "$S"
sign primary "$S"
cat "$WORK/primary.pem" "$WORK/recovery.pem" > "$WORK/keys"
want_fp="$(openssl pkey -pubin -in "$WORK/primary.pem" -outform DER | openssl dgst -sha256 | sed 's/^.*= *//')"
if fp="$(release_signature_verify "$WORK/keys" "$S" "$S.sig")"; then
    pass "a primary-key signature verifies"
else
    fail "a primary-key signature did not verify"
fi
if [ "$fp" = "$want_fp" ] && [ "${#fp}" -eq 64 ]; then pass "it prints the signing key's fingerprint"; else fail "fingerprint '$fp', want '$want_fp'"; fi
if [ "$(release_key_fingerprint "$WORK/primary.pem")" = "$want_fp" ]; then pass "release_key_fingerprint is the DER SHA-256"; else fail "release_key_fingerprint differs"; fi

sign recovery "$S"
fp="$(release_signature_verify "$WORK/keys" "$S" "$S.sig")" || fp=""
if [ "$fp" = "$(release_key_fingerprint "$WORK/recovery.pem")" ]; then
    pass "the second baked key verifies too, and is the one named"
else
    fail "a recovery-key signature did not verify as the recovery key: '$fp'"
fi

echo ""
echo "test: release_signature_verify fails closed"
sign stranger "$S"
if release_signature_verify "$WORK/keys" "$S" "$S.sig" >/dev/null; then fail "an unknown key verified"; else pass "an unknown key fails"; fi
sign primary "$S"
cp "$S" "$WORK/tampered"; cp "$S.sig" "$WORK/tampered.sig"
release_sums_line "$HEX_B" "lucidos-1.0.0-evil.tar.gz" >> "$WORK/tampered"
if release_signature_verify "$WORK/keys" "$WORK/tampered" "$WORK/tampered.sig" >/dev/null; then fail "a tampered manifest verified"; else pass "a tampered manifest fails"; fi
: > "$WORK/nokeys"
if release_signature_verify "$WORK/nokeys" "$S" "$S.sig" >/dev/null; then fail "an empty key list verified"; else pass "an empty key list fails"; fi
: > "$WORK/empty.sig"
if release_signature_verify "$WORK/keys" "$S" "$WORK/empty.sig" >/dev/null; then fail "an empty signature verified"; else pass "an empty signature fails"; fi
if release_signature_verify "$WORK/keys" "$S" "$WORK/no-such.sig" >/dev/null; then fail "a missing signature verified"; else pass "a missing signature fails"; fi

echo ""
echo "release_signature: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
