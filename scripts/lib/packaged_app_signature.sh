#!/bin/bash
# Both callers enable pipefail so a failed find cannot certify a partial walk.
# shellcheck source=scripts/lib/updater_payload.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/updater_payload.sh"

packaged_drop_release_credentials() {
    unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD
    unset APPLE_API_KEY_PATH APPLE_API_KEY_ID APPLE_API_ISSUER_ID APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
}

packaged_signature_check() {
    local dv=$1 dr=$2
    if ! grep -Eq '^Authority=Developer ID Application: .+' <<< "$dv" || ! updater_payload_dr_is_developer_id "$dr"; then
        echo 'missing Developer ID Application signature' >&2
        return 1
    fi
    updater_payload_team_id_is_set "$dv" || { echo 'missing team' >&2; return 1; }
    grep -Eq '^Timestamp=.+' <<< "$dv" || { echo 'missing secure timestamp' >&2; return 1; }
    grep -Eq 'flags=.*[(,]runtime[,)]' <<< "$dv" || { echo 'missing hardened runtime' >&2; return 1; }
}

packaged_entitlements_match() {
    python3 -c '
import plistlib, sys
expected = {}
if sys.argv[1]:
    with open(sys.argv[1], "rb") as f:
        expected = plistlib.load(f)
raw = sys.stdin.buffer.read()
actual = plistlib.loads(raw) if raw else {}
sys.exit(plistlib.dumps(actual) != plistlib.dumps(expected))
' "$1"
}

packaged_build_id_matches() {
    local short
    short=$(git rev-parse --short "$1") || return 1
    [[ "$2" == "$short" || "$2" == "$short"-* ]]
}

# Current codesign defaults to an abstract dump. Older versions lack --xml;
# their colon-prefixed output path requests the same header-free plist XML.
packaged_entitlements() {
    local xml
    xml=$(codesign -d --xml --entitlements - "$1" 2>/dev/null) ||
        xml=$(codesign -d --entitlements :- "$1" 2>/dev/null) || return 1
    printf '%s' "$xml"
}

packaged_verify_code() {
    local path=$1 expected=$2 dv dr entitlements
    codesign --verify --strict "$path" || return 1
    dv=$(codesign -dv --verbose=4 "$path" 2>&1) || return 1
    dr=$(codesign -d -r- "$path" 2>&1) || return 1
    packaged_signature_check "$dv" "$dr" || return 1
    entitlements=$(packaged_entitlements "$path") || return 1
    printf '%s' "$entitlements" | packaged_entitlements_match "$expected" || {
        echo "unexpected entitlements (expected ${expected:-none})" >&2
        return 1
    }
}

packaged_app_signature_assert() (
    local app=$1 commit=$2 root=$3 config resources executable path kind expected id
    cd "$root" || return 1
    config="$root/crates/lucidos-app"
    resources="$app/Contents/Resources"
    packaged_verify_code "$app" "$config/Entitlements.plist" || {
        echo "signature check failed: $app" >&2; return 1
    }
    executable=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist") || return 1
    /usr/bin/find "$app" -type f -print0 | while IFS= read -r -d '' path; do
        kind=$(file -b "$path") || return 1
        [[ "$kind" == *Mach-O* ]] || continue
        case "$path" in
            "$app/Contents/MacOS/$executable") expected="$config/Entitlements.plist" ;;
            "$resources/lucidos-engine") expected="$config/EngineEntitlements.plist" ;;
            *) expected='' ;;
        esac
        packaged_verify_code "$path" "$expected" || {
            echo "signature check failed: $path" >&2; return 1
        }
    done || return 1
    for path in "$resources/lucidos-engine" "$resources/lucidos-gateway"; do
        [[ -x "$path" && ! -L "$path" && $(file -b "$path") == *Mach-O* ]] || {
            echo "missing bundled Mach-O: $path" >&2; return 1
        }
    done
    id=$("$resources/lucidos-gateway" --build-id) || return 1
    packaged_build_id_matches "$commit" "$id" || {
        echo "stale gateway build ID: $id (expected $commit)" >&2; return 1
    }
    echo "Verified app and all Mach-O files: Developer ID Application, team, secure timestamp, hardened runtime, exact entitlements; gateway $id"
)
