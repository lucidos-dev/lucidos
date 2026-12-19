#!/usr/bin/env bash
# release_signature.sh: the signed checksum manifest of a release (ADR 0889).
#
# A release carries SHA256SUMS, one "<hex>  <file>" line per tarball, and
# SHA256SUMS.sig, an ECDSA P-256 signature over it. install.sh inlines this
# file and checks the signature against its baked public keys. The release
# signer (scripts/lib/release_sums.sh) writes the manifest with the same
# functions, and round-trips its own signature before it uploads one.
#
# The check is the one command that LibreSSL (macOS /usr/bin/openssl) and
# OpenSSL 1.1 and 3 all accept:
#
#   openssl dgst -sha256 -verify <pem> -signature SHA256SUMS.sig SHA256SUMS
#
# Definition-only, because install.sh inlines it (scripts/sync-installer-libs.sh).
# Tested by scripts/lib/release_signature_test.sh.

RELEASE_SUMS_NAME="SHA256SUMS"
RELEASE_SUMS_SIG_NAME="SHA256SUMS.sig"

# release_sums_url <base-url>: where a release keeps its manifest.
release_sums_url() {
    printf '%s/%s' "${1%/}" "$RELEASE_SUMS_NAME"
}

# release_sums_sig_url <base-url>: where a release keeps the manifest's signature.
release_sums_sig_url() {
    printf '%s/%s' "${1%/}" "$RELEASE_SUMS_SIG_NAME"
}

# release_sums_line <hex> <file-name>: one manifest line, in sha256sum's format.
release_sums_line() {
    printf '%s  %s\n' "$1" "$2"
}

# release_sums_lookup <manifest> <file-name>: print the hex the manifest gives
# for <file-name>. Fails unless every line naming it carries the same valid
# lowercase SHA-256. The C locale keeps [0-9a-f] to the 16 lowercase digits: a
# UTF-8 collation lets the range admit A-E (bash on macOS does).
release_sums_lookup() {
    local LC_ALL=C found
    found="$(awk -v name="$2" '
        { file = $2; sub(/^\*/, "", file) }
        NF == 2 && file == name { print $1 }' "$1" | sort -u)" || return 1
    case "$found" in
        "" | *"
"*) return 1 ;;
    esac
    [ "${#found}" -eq 64 ] || return 1
    case "$found" in
        *[!0-9a-f]*) return 1 ;;
    esac
    printf '%s\n' "$found"
}

# release_key_fingerprint <pem>: the SHA-256 of a public key's DER encoding,
# in hex. SECURITY.md lists the baked keys by this value.
release_key_fingerprint() {
    local fp
    fp="$(openssl pkey -pubin -in "$1" -outform DER 2>/dev/null \
        | openssl dgst -sha256 2>/dev/null | sed 's/^.*= *//')" || return 1
    [ "${#fp}" -eq 64 ] || return 1
    printf '%s\n' "$fp"
}

# release_signature_verify <keys> <manifest> <sig>: print the fingerprint of
# the key that signed <manifest>. <keys> holds PEM public keys, concatenated.
# Fails when no key verifies, including when <keys> holds none.
release_signature_verify() {
    local keys="$1" manifest="$2" sig="$3" dir pem out fp=""
    dir="$(mktemp -d)" || return 1
    awk -v dir="$dir" '
        $0 == "-----BEGIN PUBLIC KEY-----" { n++; file = dir "/key" n ".pem" }
        file != "" { print > file }
        $0 == "-----END PUBLIC KEY-----" { if (file != "") close(file); file = "" }' "$keys"
    for pem in "$dir"/key*.pem; do
        [ -f "$pem" ] || continue
        out="$(openssl dgst -sha256 -verify "$pem" -signature "$sig" "$manifest" 2>/dev/null)" || continue
        [ "$out" = "Verified OK" ] || continue
        fp="$(release_key_fingerprint "$pem")" || fp=""
        break
    done
    rm -rf "$dir"
    [ -n "$fp" ] || return 1
    printf '%s\n' "$fp"
}
