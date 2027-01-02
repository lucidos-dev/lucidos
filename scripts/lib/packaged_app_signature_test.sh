#!/bin/bash
set -euo pipefail
lib=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/lib/test_skip.sh
source "$lib/test_skip.sh"
test_skip_unless_darwin packaged_app_signature
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
# An inherited GIT_DIR or GIT_INDEX_FILE would aim fixture commits at the caller's repo.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)

# Run a copy so no failure can start a real build or service.
mkdir -p "$work/scripts/lib"
cp "$lib/../e2e-packaged.sh" "$work/scripts/"
cp "$lib"/{storage_root,loopback_curl,updater_payload,tauri_signing_key}.sh "$work/scripts/lib/"
if [ -f "$lib/packaged_app_signature.sh" ]; then
    cp "$lib/packaged_app_signature.sh" "$work/scripts/lib/"
fi
cd "$work"
git init -q
printf 'target/\n' > .gitignore
cat > scripts/build-dmg.sh <<'STUB'
#!/bin/bash
set -eu
[[ "$*" == '--local-qa --check' ]] && exit 0
[[ "$*" == '--local-qa' ]] || exit 9
app=target/release/bundle/macos/Probe.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp /bin/echo "$app/Contents/MacOS/probe"
cp /bin/echo "$app/Contents/Resources/lucidos-engine"
cat > "$app/Contents/Info.plist" <<'PLIST'
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>probe</string>
<key>CFBundleIdentifier</key><string>com.example.probe</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
codesign -f -s - "$app"
echo 'ad hoc fixture ready'
exit "$BUILD_RESULT"
STUB
chmod +x scripts/build-dmg.sh
git add .
git -c user.name=Fixture -c user.email=test@example.org -c commit.gpgsign=false commit -qm fixture
run_harness() {
    if out=$(APPLE_SIGNING_IDENTITY=fixture BUILD_RESULT="$1" bash scripts/e2e-packaged.sh 2>&1); then
        fail 'harness accepted fixture'
    fi
    [[ "$out" != *'launched disposable package'* && "$out" == *"$2"* ]] || fail "$out"
}
touch dirty
run_harness 0 'clean'
rm dirty
run_harness 1 'build-dmg.sh failed'
[[ "$out" == *'ad hoc fixture ready'* ]] || fail "$out"
run_harness 0 'Developer ID'
[[ "$out" == *'ad hoc fixture ready'* ]] || fail "$out"
echo 'PASS: dirty checkout, failed build and ad hoc success rejected before launch'

# shellcheck source=scripts/lib/packaged_app_signature.sh
source "$lib/packaged_app_signature.sh"
for var in TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD \
    APPLE_API_KEY_PATH APPLE_API_KEY_ID APPLE_API_ISSUER_ID APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do
    export "$var=fixture"
    packaged_drop_release_credentials
    if printenv "$var" >/dev/null; then fail "inherited $var"; fi
done
dv='CodeDirectory v=20500 size=123 flags=0x10000(runtime) hashes=1+5
Authority=Developer ID Application: Example (ABC123)
TeamIdentifier=ABC123
Timestamp=Dec 1, 2025 at 10:00:00 AM'
dr='designated => anchor apple generic and certificate leaf[subject.OU] = ABC123'
packaged_signature_check "$dv" "$dr" || fail 'valid signature rejected'
for field in Timestamp= 'Developer ID Application:' TeamIdentifier= runtime; do
    if packaged_signature_check "${dv/$field/removed}" "$dr" 2>/dev/null; then
        fail "accepted missing $field"
    fi
done
if packaged_signature_check "$dv" 'cdhash H"00"' 2>/dev/null; then fail 'accepted cdhash'; fi
app_dir="$lib/../../crates/lucidos-app"
plutil -convert xml1 -o - "$app_dir/Entitlements.plist" | packaged_entitlements_match "$app_dir/Entitlements.plist"
packaged_entitlements_match '' < /dev/null
for expected in '' "$app_dir/EngineEntitlements.plist"; do
    if packaged_entitlements_match "$expected" < "$app_dir/Entitlements.plist"; then fail 'wrong entitlements'; fi
done
head=$(git rev-parse HEAD)
short=$(git rev-parse --short HEAD)
packaged_build_id_matches "$head" "$short"
packaged_build_id_matches "$head" "$short-1234567890abcdef"
if packaged_build_id_matches "$head" deadbeef; then fail 'stale build'; fi
echo 'PASS: signature facts, exact entitlements and build ID'
