#!/usr/bin/env bash
# release_sums_fixtures.sh: test keys, test installers and test-signed releases
# for every test of the release signature (ADR 0889): install_test.sh,
# release_sums_test.sh, release_draft_test.sh and install-smoke.yml.
#
# A test installer is a copy of install.sh that trusts ONLY the given keys,
# never an environment override: install.sh has no such seam (ADR 0889, I6).
# The copy drops whatever keys and first signed version the real one bakes, so
# these fixtures behave the same before and after signing is turned on.

# shellcheck source=scripts/lib/release_signature.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release_signature.sh"

# release_fixture_key <dir> <name>: <dir>/<name>.key (0600) and <name>.pem.
release_fixture_key() {
    (umask 077 && openssl ecparam -name prime256v1 -genkey -noout -out "$1/$2.key" 2>/dev/null) \
        && openssl ec -in "$1/$2.key" -pubout -out "$1/$2.pem" 2>/dev/null
}

# release_fixture_installer <install.sh> <out> <first-signed-version> <pem>...:
# a copy of <install.sh> baking exactly the given keys and first signed version.
release_fixture_installer() {
    local src="$1" out="$2" first="$3"
    shift 3
    awk -v first="$first" -v keys="$*" '
        /^LUCIDOS_FIRST_SIGNED_VERSION=/ { print "LUCIDOS_FIRST_SIGNED_VERSION=\"" first "\""; next }
        $0 == "    cat <<'"'"'LUCIDOS_RELEASE_KEYS'"'"'" {
            print
            n = split(keys, files, " ")
            for (i = 1; i <= n; i++) { while ((getline line < files[i]) > 0) print line; close(files[i]) }
            baked = 1
            next
        }
        baked && $0 == "LUCIDOS_RELEASE_KEYS" { baked = 0 }
        baked { next }
        { print }' "$src" > "$out"
}

# release_fixture_sign <release-dir> <key>: write SHA256SUMS over every tarball
# sidecar in <release-dir>, and SHA256SUMS.sig signed with <key>.
release_fixture_sign() {
    local dir="$1" key="$2" sidecar
    : > "$dir/$RELEASE_SUMS_NAME" || return 1
    for sidecar in "$dir"/*.tar.gz.sha256; do
        [ -f "$sidecar" ] || continue
        release_sums_line "$(awk '{print $1; exit}' "$sidecar")" "$(basename "${sidecar%.sha256}")" \
            >> "$dir/$RELEASE_SUMS_NAME"
    done
    openssl dgst -sha256 -sign "$key" -out "$dir/$RELEASE_SUMS_SIG_NAME" "$dir/$RELEASE_SUMS_NAME"
}
