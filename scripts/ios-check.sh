#!/usr/bin/env bash
#
# ios-check.sh: check the iOS shell in ios/ without a Mac (ADR 0938).
#
#   ./scripts/ios-check.sh
#
# Runs the ShellCore tests, parses every Swift source, and refuses the network
# and certificate APIs the shell must not use. It uses `swift` when installed,
# else the pinned container. Parsing finds syntax errors only: UIKit code is
# type-checked by Xcode on a Mac.
#
# Exit status: 0 every check passed, 1 any failed or no Swift is available.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/ios_source_scan.sh
source "$ROOT/scripts/lib/ios_source_scan.sh"

IMAGE='swift:6.1'
BUILD="$ROOT/.lucidos/ios-build"

case "${1:-}" in
    '') ;;
    -h | --help)
        awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
        exit 0
        ;;
    *)
        echo "ios-check: unknown argument '$1'. See --help." >&2
        exit 1
        ;;
esac

cd "$ROOT" || exit 1
mkdir -p "$BUILD" || exit 1

# The checkout is mounted at its own path, so both ways to run Swift take the
# same arguments.
if command -v swift > /dev/null 2>&1; then
    in_swift() { "$@"; }
elif command -v docker > /dev/null 2>&1; then
    in_swift() {
        docker run --rm --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
            -v "$ROOT:$ROOT:ro" -v "$BUILD:$BUILD" -w "$ROOT" "$IMAGE" "$@"
    }
else
    echo "ERROR: ios-check needs Swift 6 or Docker, and found neither." >&2
    exit 1
fi

SOURCES=()
while IFS= read -r file; do SOURCES+=("$file"); done < <(
    find ios -name '*.swift' -not -path '*/.build/*' -not -path '*/Tests/*' | sort
)
if [ "${#SOURCES[@]}" -eq 0 ]; then
    echo "ERROR: no Swift sources found under ios/." >&2
    exit 1
fi

FAILED=0
# report <what> <status>
report() {
    if [ "$2" -eq 0 ]; then
        echo "✓ $1"
    else
        echo "✗ $1" >&2
        FAILED=1
    fi
}

ios_forbidden_uses "${SOURCES[@]}"
report "no network or certificate API in ${#SOURCES[@]} sources" $?

in_swift swiftc -parse "${SOURCES[@]}"
report "${#SOURCES[@]} sources parse" $?

LOG="$BUILD/test.log"
in_swift swift test --package-path ios/ShellCore --scratch-path "$BUILD" --disable-sandbox > "$LOG" 2>&1
STATUS=$?
[ "$STATUS" -eq 0 ] || cat "$LOG" >&2
SUMMARY=$(grep -oE 'Test run with [1-9][0-9]* tests.*' "$LOG" | tail -1)
if [ -z "$SUMMARY" ]; then
    echo "ERROR: no ShellCore test ran." >&2
    STATUS=1
fi
report "ShellCore: ${SUMMARY:-no tests}" "$STATUS"

exit "$FAILED"
