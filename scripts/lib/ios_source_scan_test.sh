#!/usr/bin/env bash
#
# ios_source_scan_test.sh: ios_forbidden_uses finds each banned API, passes
# ordinary shell code and fails on a file it cannot read.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/ios_source_scan.sh
source "$SCRIPT_DIR/ios_source_scan.sh"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
PASS=0
FAIL=0

# record <description> <expected status> <actual status>
record() {
    if [ "$3" -eq "$2" ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        echo "✗ $1: expected $2, got $3"
    fi
}

# expect <status> <description> <swift text>
expect() {
    printf '%s\n' "$3" > "$TMP/case.swift"
    ios_forbidden_uses "$TMP/case.swift" > /dev/null
    record "$2" "$1" $?
}

expect 1 'URLSession' 'let task = URLSession.shared.dataTask(with: url)'
expect 1 'Network import' 'import Network'
expect 1 'a connection' 'let c = NWConnection(host: h, port: p, using: .tcp)'
expect 1 'a trust override' 'completion(.useCredential, URLCredential(trust: space.serverTrust!))'
expect 1 'a challenge handler' 'didReceive challenge: URLAuthenticationChallenge,'
expect 0 'WebKit' 'import WebKit'
expect 0 'a word that starts the same' 'import NetworkingNotes'
expect 0 'an ordinary load' 'webView.load(URLRequest(url: url))'

ios_forbidden_uses "$TMP/missing.swift" > /dev/null 2>&1
record 'a missing file' 2 $?

echo "ios_source_scan_test: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
