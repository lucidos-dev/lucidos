#!/bin/bash
# Tests for the lightweight packaging contract in scripts/build-dmg.sh.
# Run: ./scripts/lib/build_dmg_test.sh
set -u

# Offline validation fixtures must pass authentication without consulting gh.
export GH_TOKEN=offline-test-token

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/test_skip.sh
source "$SCRIPT_DIR/test_skip.sh"
test_skip_unless_darwin build-dmg.sh
PROJECT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"

PASS=0
FAIL=0
fail() { echo "  FAIL: $*"; FAIL=$((FAIL+1)); }
pass() { echo "  ok:   $*"; PASS=$((PASS+1)); }

echo "test: build-dmg resource contract includes packaged gateway stack"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --check 2>&1)"
rc=$?

if [ $rc -eq 0 ]; then
    pass "--check exits 0"
else
    fail "--check exited $rc; output: $out"
fi

for name in lucidos-gateway lucidos-engine frontend postgres sdk system-knowhow system-widgets; do
    if echo "$out" | grep -q "$name"; then
        pass "mentions $name"
    else
        fail "missing $name from --check output: $out"
    fi
done
# The `lucidos` CLI is a distinct bundled resource, and the loop above cannot
# assert it: every name there is a substring match, so a bare `lucidos` would
# pass on `lucidos-engine` alone. Match the space-delimited standalone token,
# as build_headless_test.sh does for the same resource.
if echo "$out" | grep -qE '(^| )lucidos( |$)'; then
    pass "mentions the lucidos CLI"
else
    fail "missing the lucidos CLI from --check output: $out"
fi

echo ""
echo "test: --release version-stamp guard rejects a release-version != RELEASE"
# The guard runs right after arg parsing — before the Darwin/tooling checks and
# the build — so this exits fast and never starts a build. CURRENT_STEP is unset
# at that point, so no event is emitted (no engine round-trip).
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release --release-version 99.99.99-build-dmg-test 2>&1)"
rc=$?
if [ $rc -ne 0 ]; then
    pass "--release with mismatched --release-version exits non-zero"
else
    fail "expected non-zero exit for version mismatch; got rc=$rc"
fi
case "$out" in
    *"version-stamp mismatch"*) pass "reports a version-stamp mismatch" ;;
    *) fail "missing version-stamp mismatch message; got: $out" ;;
esac

echo ""
echo "test: unknown argument is rejected"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --bogus-flag 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "unknown argument"; then
    pass "unknown argument exits non-zero with a clear message"
else
    fail "expected unknown-argument rejection; got rc=$rc out: $out"
fi

echo ""
echo "test: --release-build is recognized and shares the version-stamp guard"
# --release-build is a BUILD mode, so it runs the same up-front version guard as
# --release and exits fast (before any build) on a mismatch — proving it parses.
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-build --release-version 99.99.99-build-dmg-test 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "version-stamp mismatch"; then
    pass "--release-build rejects a mismatched --release-version (recognized as a build mode)"
else
    fail "expected version-stamp mismatch for --release-build; got rc=$rc out: $out"
fi

echo ""
echo "test: --release-attach requires --staging-dir"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-attach --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "requires --staging-dir"; then
    pass "--release-attach without --staging-dir exits non-zero with a clear message"
else
    fail "expected --staging-dir requirement; got rc=$rc out: $out"
fi

# ── --release-attach staging guard (offline) ─────────────────────────────────
# Build a staging fixture (fake artifacts + a real manifest) and corrupt it. Each
# case below fails at staging VERIFICATION — before any gh/network/event — so the
# whole suite stays offline + signing-free.
# shellcheck source=scripts/lib/release_staging.sh
source "$PROJECT_DIR/scripts/lib/release_staging.sh"
# Every fixture manifest needs a platform key, because release_staging_verify
# refuses one without it (F10) and would otherwise short-circuit each case below
# before it reached the thing it is actually testing. The case that IS about the
# missing key clears this locally.
export RELEASE_STAGING_PLATFORM_KEY="darwin-aarch64"
make_staging() {
    local dir; dir="$(mktemp -d)"
    printf 'dmg\n' > "$dir/Lucidos_0.0.0_aarch64.dmg"
    printf 'tar\n' > "$dir/Lucidos.app.tar.gz"
    printf 'sig\n' > "$dir/Lucidos.app.tar.gz.sig"
    release_staging_write_manifest "$dir" 0.0.0 abc123 \
        Lucidos_0.0.0_aarch64.dmg Lucidos.app.tar.gz Lucidos.app.tar.gz.sig >/dev/null
    printf '%s' "$dir"
}

echo ""
echo "test: --release-attach refuses a staging dir with no manifest"
EMPTY="$(mktemp -d)"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-attach --staging-dir "$EMPTY" --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "manifest"; then
    pass "missing manifest is refused"
else
    fail "expected missing-manifest refusal; got rc=$rc out: $out"
fi
rm -rf "$EMPTY"

# F10, end to end: --release-attach is the ONE path that can be pointed at a
# staging dir some earlier build-dmg.sh wrote, and it is also the path with no
# .app on disk to fall back to. A staging predating platform-key recording must
# stop here, before any gh call, rather than uploading a latest.json keyed off
# whichever machine happens to be running the attach.
echo ""
echo "test: --release-attach refuses a staging that predates platform-key recording"
S="$(RELEASE_STAGING_PLATFORM_KEY="" make_staging)"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-attach --staging-dir "$S" --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "records no platform_key"; then
    pass "a keyless staging is refused before anything is published"
else
    fail "expected a platform-key refusal; got rc=$rc out: $out"
fi
if echo "$out" | grep -q -- "--release-build"; then
    pass "the refusal names the re-stage command"
else
    fail "the refusal does not say how to recover: $out"
fi
rm -rf "$S"

echo ""
echo "test: --release-attach refuses a missing staged artifact"
S="$(make_staging)"
rm -f "$S/Lucidos.app.tar.gz.sig"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-attach --staging-dir "$S" --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "missing"; then
    pass "missing artifact is refused"
else
    fail "expected missing-artifact refusal; got rc=$rc out: $out"
fi
rm -rf "$S"

echo ""
echo "test: --release-attach refuses a checksum-mismatched staged artifact"
S="$(make_staging)"
printf 'tampered\n' >> "$S/Lucidos_0.0.0_aarch64.dmg"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --release-attach --staging-dir "$S" --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "checksum mismatch"; then
    pass "checksum mismatch is refused"
else
    fail "expected checksum-mismatch refusal; got rc=$rc out: $out"
fi
rm -rf "$S"

echo ""
echo "test: --emit-tarball is a recognized flag (not 'unknown argument')"
# Compose it with a build mode + a mismatched --release-version so it hits the
# fast version-stamp guard BEFORE any build — proving the flag parsed. A genuine
# emit needs a full macOS build, which this offline suite never runs.
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --emit-tarball --release-build --release-version 99.99.99-build-dmg-test 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "version-stamp mismatch" && ! echo "$out" | grep -q "unknown argument"; then
    pass "--emit-tarball parses and composes with a build mode"
else
    fail "expected --emit-tarball to parse and hit the version guard; got rc=$rc out: $out"
fi

echo ""
echo "test: --emit-tarball is documented in --help"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --help 2>&1)"
if echo "$out" | grep -q -- "--emit-tarball"; then
    pass "--help documents --emit-tarball"
else
    fail "--help does not mention --emit-tarball: $out"
fi

echo ""
echo "test: headless-tarball lib + its test ship alongside build-dmg.sh"
for f in scripts/lib/headless_tarball.sh scripts/lib/headless_tarball_test.sh; do
    if [ -f "$PROJECT_DIR/$f" ]; then
        pass "$f exists"
    else
        fail "$f is missing"
    fi
done

echo ""
echo "test: notarize-resume lib + its test ship alongside build-dmg.sh"
for f in scripts/lib/release_notarize.sh scripts/lib/release_notarize_test.sh; do
    if [ -f "$PROJECT_DIR/$f" ]; then
        pass "$f exists"
    else
        fail "$f is missing"
    fi
done

# ── resumable notarization (offline) ─────────────────────────────────────────
# The notarize stage must survive losing the process waiting on Apple: it submits
# with --no-wait, persists the submission id, and polls. Everything below stops
# BEFORE any notarytool call, so the suite stays offline.
#
# Apple credentials are genuinely present in a release-capable shell (the engine
# injects them), so every invocation here runs with them UNSET — otherwise a
# resume that passes the gate would go on to really ask Apple about a fake
# submission. run_notarize_resume checks credentials right after the gate, which
# is what makes "gate passed" observable without a network call.
no_apple_creds() {
    env -u APPLE_ID -u APPLE_PASSWORD -u APPLE_TEAM_ID -u APPLE_SIGNING_IDENTITY \
        -u APPLE_API_KEY_PATH -u APPLE_API_KEY_ID -u APPLE_API_ISSUER_ID "$@"
}

# shellcheck source=scripts/lib/release_notarize.sh
source "$PROJECT_DIR/scripts/lib/release_notarize.sh"
RELEASE_VERSION_UNDER_TEST="$(tr -d '[:space:]' < "$PROJECT_DIR/RELEASE")"
NOTARIZE_STATE="$(release_notarize_state_path "$PROJECT_DIR" "$RELEASE_VERSION_UNDER_TEST")"
# A real release may have a live handle for this version in this very tree —
# never clobber it. Stash it for the duration and put it back at the end.
NOTARIZE_STATE_BACKUP=""
if [ -f "$NOTARIZE_STATE" ]; then
    NOTARIZE_STATE_BACKUP="$(mktemp)"
    cp "$NOTARIZE_STATE" "$NOTARIZE_STATE_BACKUP"
fi
restore_notarize_state() {
    rm -f "$NOTARIZE_STATE" "${FAKE_DMG:-}"
    if [ -n "$NOTARIZE_STATE_BACKUP" ]; then
        mv "$NOTARIZE_STATE_BACKUP" "$NOTARIZE_STATE"
    fi
}
trap restore_notarize_state EXIT

FAKE_SUBMISSION="ca4778bf-bf0e-4c04-9f2c-7459885cdb51"
HEAD_COMMIT="$(git -C "$PROJECT_DIR" rev-parse HEAD)"

# A resume handle must point at a DMG inside THIS tree's bundle dir (the resume
# pairs it with the .app.tar.gz + .sig found there, so the two must come from the
# same build). The fixture therefore plants its fake DMG where a real one would
# live — and bails out entirely if a real build is already sitting there, rather
# than disturbing it.
BUNDLE_DMG_DIR="$PROJECT_DIR/target/release/bundle/dmg"
FAKE_DMG=""
REAL_BUILD_PRESENT=0
if [ -n "$(/usr/bin/find "$BUNDLE_DMG_DIR" -maxdepth 1 -name '*.dmg' 2>/dev/null | head -1)" ]; then
    REAL_BUILD_PRESENT=1
fi

seed_notarize_state() {  # <source-commit>
    mkdir -p "$BUNDLE_DMG_DIR"
    FAKE_DMG="$BUNDLE_DMG_DIR/Lucidos_${RELEASE_VERSION_UNDER_TEST}_test.dmg"
    printf 'pretend signed dmg\n' > "$FAKE_DMG"
    release_notarize_write_state "$NOTARIZE_STATE" "$RELEASE_NOTARIZE_STAGE_DMG" \
        "$FAKE_SUBMISSION" "$FAKE_DMG" "$(release_staging_sha256 "$FAKE_DMG")" \
        "$RELEASE_VERSION_UNDER_TEST" "$1" "2026-07-28T08:22:00Z"
}
clear_notarize_state() {
    rm -f "$NOTARIZE_STATE" "${FAKE_DMG:-}"
    FAKE_DMG=""
}

echo ""
echo "test: --resume-notarize without a handle refuses instead of rebuilding"
rm -f "$NOTARIZE_STATE"
out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "no notarize state"; then
    pass "a missing resume handle is refused with a clear message"
else
    fail "expected a missing-handle refusal; got rc=$rc out: $out"
fi

echo ""
echo "test: --resume-notarize accepts an intact handle (gate passes, then needs creds)"
if [ "$REAL_BUILD_PRESENT" = "1" ]; then
    echo "  skip: a real build sits in $BUNDLE_DMG_DIR (refusing to disturb it)"
else
seed_notarize_state "$HEAD_COMMIT"
out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "$FAKE_SUBMISSION" \
   && echo "$out" | grep -qi "needs APPLE_ID"; then
    pass "an intact handle passes the gate and reaches the credential check"
else
    fail "expected the gate to pass for an intact handle; got rc=$rc out: $out"
fi
if echo "$out" | grep -qi "checksum\|mismatch"; then
    fail "an intact handle should not report any mismatch: $out"
else
    pass "no spurious mismatch for an intact handle"
fi
out="$(no_apple_creds env APPLE_API_KEY_PATH="./AuthKey.p8" APPLE_API_KEY_ID="KEY123" \
        "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "$FAKE_SUBMISSION" \
   && echo "$out" | grep -q "must be an absolute path" \
   && ! echo "$out" | grep -qi "needs APPLE_ID"; then
    pass "--resume-notarize names the broken API key cause instead of asking for APPLE_ID"
else
    fail "expected API key path refusal on resume; got rc=$rc out: $out"
fi
clear_notarize_state
fi

echo ""
echo "test: --resume-notarize refuses a DMG whose checksum no longer matches"
# The load-bearing one: Apple scanned specific bytes. If the DMG on disk is not
# those bytes, stapling + staging it would ship something Apple never approved.
if [ "$REAL_BUILD_PRESENT" = "1" ]; then
    echo "  skip: a real build sits in $BUNDLE_DMG_DIR (refusing to disturb it)"
else
seed_notarize_state "$HEAD_COMMIT"
printf 'tampered\n' >> "$FAKE_DMG"
out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "checksum mismatch" \
   && echo "$out" | grep -qi "cannot resume notarization"; then
    pass "a mismatched DMG checksum refuses to resume"
else
    fail "expected a checksum-mismatch refusal; got rc=$rc out: $out"
fi
clear_notarize_state
fi

echo ""
echo "test: --resume-notarize refuses when the tree moved off the built commit"
# Resuming stamps the staging manifest with the RESUMING run's HEAD, so a moved
# tree would make manifest.source_commit name a commit the DMG was never built
# from — and release.sh --publish-verified's identity guard would pass on a lie.
if [ "$REAL_BUILD_PRESENT" = "1" ]; then
    echo "  skip: a real build sits in $BUNDLE_DMG_DIR (refusing to disturb it)"
else
seed_notarize_state "0000000000000000000000000000000000000000"
out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "source-commit mismatch"; then
    pass "a moved source commit refuses to resume"
else
    fail "expected a source-commit refusal; got rc=$rc out: $out"
fi
clear_notarize_state
fi

echo ""
echo "test: --resume-notarize refuses a handle pointing outside this tree's bundle"
# Staging pairs the recorded DMG with the .app.tar.gz + .sig found under the
# bundle dir, so a DMG from elsewhere could produce a manifest describing two
# different builds.
OUTSIDE_DMG="$(mktemp -t lucidos-outside)"
printf 'pretend signed dmg\n' > "$OUTSIDE_DMG"
release_notarize_write_state "$NOTARIZE_STATE" "$RELEASE_NOTARIZE_STAGE_DMG" \
    "$FAKE_SUBMISSION" "$OUTSIDE_DMG" "$(release_staging_sha256 "$OUTSIDE_DMG")" \
    "$RELEASE_VERSION_UNDER_TEST" "$HEAD_COMMIT" "2026-07-28T08:22:00Z"
out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "outside this tree's bundle dir"; then
    pass "a DMG outside the bundle dir refuses to resume"
else
    fail "expected an outside-bundle refusal; got rc=$rc out: $out"
fi
rm -f "$NOTARIZE_STATE" "$OUTSIDE_DMG"

echo ""
echo "test: --adopt-submission validates its argument"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --adopt-submission 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "requires a notary submission UUID"; then
    pass "--adopt-submission without an argument is refused"
else
    fail "expected a missing-argument refusal; got rc=$rc out: $out"
fi
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --adopt-submission not-a-uuid 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "expects a notary submission UUID"; then
    pass "--adopt-submission shape-checks the UUID before touching Apple"
else
    fail "expected a UUID shape refusal; got rc=$rc out: $out"
fi

echo ""
echo "test: --adopt-submission needs the submitted DMG still on disk"
if [ "$REAL_BUILD_PRESENT" = "1" ]; then
    echo "  skip: a real build sits in $BUNDLE_DMG_DIR (adoption would write a handle for it)"
else
    rm -f "$NOTARIZE_STATE"
    out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" \
            --adopt-submission "$FAKE_SUBMISSION" 2>&1)"
    rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -qi "no .dmg found directly under"; then
        pass "adoption without an on-disk DMG is refused"
    else
        fail "expected a no-DMG refusal; got rc=$rc out: $out"
    fi
fi

echo ""
echo "test: --adopt-submission picks the real DMG, and refuses to guess between two"
if [ "$REAL_BUILD_PRESENT" = "1" ]; then
    echo "  skip: a real build sits in $BUNDLE_DMG_DIR (adoption would write a handle for it)"
else
    # A run killed mid-refresh can leave dmg_volume_assemble's .rw.dmg behind;
    # adopting THAT would record a checksum for bytes Apple never scanned.
    rm -f "$NOTARIZE_STATE"
    mkdir -p "$BUNDLE_DMG_DIR"
    REAL="$BUNDLE_DMG_DIR/Lucidos_${RELEASE_VERSION_UNDER_TEST}_aarch64.dmg"
    printf 'real\n' > "$REAL"
    printf 'intermediate\n' > "$BUNDLE_DMG_DIR/Lucidos_${RELEASE_VERSION_UNDER_TEST}_aarch64.rw.dmg"
    out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" \
            --adopt-submission "$FAKE_SUBMISSION" 2>&1)"
    if echo "$out" | grep -q "Adopting in-flight submission .* for $(basename "$REAL")"; then
        pass "a leftover .rw.dmg is ignored in favour of the real DMG"
    else
        fail "expected adoption of $(basename "$REAL"); got: $out"
    fi
    if [ "$(release_notarize_field "$NOTARIZE_STATE" artifact_path 2>/dev/null)" = "$REAL" ]; then
        pass "the handle records the real DMG"
    else
        fail "the handle does not record $REAL"
    fi

    printf 'other\n' > "$BUNDLE_DMG_DIR/Lucidos_${RELEASE_VERSION_UNDER_TEST}_x86_64.dmg"
    rm -f "$NOTARIZE_STATE"
    out="$(no_apple_creds "$PROJECT_DIR/scripts/build-dmg.sh" \
            --adopt-submission "$FAKE_SUBMISSION" 2>&1)"
    rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -qi "candidate DMGs"; then
        pass "two candidate DMGs are refused rather than guessed between"
    else
        fail "expected an ambiguity refusal; got rc=$rc out: $out"
    fi
    if [ -f "$NOTARIZE_STATE" ]; then
        fail "an ambiguous adoption still wrote a handle"
    else
        pass "no handle is written when adoption is ambiguous"
    fi
    rm -f "$BUNDLE_DMG_DIR"/*.dmg "$NOTARIZE_STATE"
fi

echo ""
echo "test: --resume-notarize / --adopt-submission are rejected with --release-attach"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --resume-notarize --release-attach --staging-dir /tmp 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "cannot be combined with --release-attach"; then
    pass "resume + attach is refused (attach has nothing left to notarize)"
else
    fail "expected a resume+attach refusal; got rc=$rc out: $out"
fi

echo ""
echo "test: --help documents the resume flags"
out="$("$PROJECT_DIR/scripts/build-dmg.sh" --help 2>&1)"
for flag in --resume-notarize --adopt-submission; do
    if echo "$out" | grep -q -- "$flag"; then
        pass "--help documents $flag"
    else
        fail "--help does not mention $flag"
    fi
done

BUILD_DMG="$PROJECT_DIR/scripts/build-dmg.sh"
echo "test: local QA and release credentials are independent"
# shellcheck source=scripts/lib/tauri_signing_key.sh
source "$SCRIPT_DIR/tauri_signing_key.sh"
conf="$PROJECT_DIR/crates/lucidos-app/tauri.conf.json"
if tauri_updater_key_required "$conf" '{}' &&
    tauri_updater_key_required "$conf" '{"bundle":{"createUpdaterArtifacts":"v1Compatible"}}' &&
    ! tauri_updater_key_required "$conf" '{"bundle":{"createUpdaterArtifacts":false}}' &&
    ! tauri_updater_key_required "$conf" '{"plugins":{"updater":{"pubkey":null}}}'; then
    pass "merged Tauri config decides the key requirement"
else
    fail "Tauri key predicate disagrees with committed config or overlay"
fi
without_credentials() {
    env -u TAURI_SIGNING_PRIVATE_KEY -u TAURI_SIGNING_PRIVATE_KEY_PATH \
        -u TAURI_SIGNING_PRIVATE_KEY_PASSWORD -u APPLE_API_KEY_PATH -u APPLE_API_KEY_ID \
        -u APPLE_API_ISSUER_ID -u APPLE_ID -u APPLE_PASSWORD -u APPLE_TEAM_ID \
        APPLE_SIGNING_IDENTITY=fixture "$@"
}
if out="$(without_credentials "$BUILD_DMG" --release-build 2>&1)" ||
    [[ "$out" != *TAURI_SIGNING_PRIVATE_KEY* || "$out" == *Compiling* ]]; then
    fail "release must refuse missing updater key before compiling"
else
    pass "release requires updater key before compiling"
fi
if out="$(without_credentials PATH=/usr/bin:/bin:/usr/sbin:/sbin "$BUILD_DMG" 2>&1)" ||
    [[ "$out" != *TAURI_SIGNING_PRIVATE_KEY* || "$out" != *--local-qa* ]]; then
    fail "plain build must explain the missing updater key before toolchain checks"
else
    pass "plain build directs keyless callers to QA"
fi
if out="$(APPLE_SIGNING_IDENTITY='' "$BUILD_DMG" --local-qa --check 2>&1)" ||
    [[ "$out" != *APPLE_SIGNING_IDENTITY* ]]; then
    fail "QA must require an Apple identity"
fi
if out="$(without_credentials TAURI_SIGNING_PRIVATE_KEY_PATH=/missing/fixture \
    APPLE_API_KEY_PATH=/missing/notary "$BUILD_DMG" --local-qa --check 2>&1)" &&
    [[ "$out" == *'no updater artifacts'* ]]; then
    pass "QA checks the actual overlay without resolving inherited key paths"
else
    fail "QA preflight with inherited credentials"
fi
qa_conflict() {
    if out="$(without_credentials "$BUILD_DMG" "$@" --local-qa --check 2>&1)" ||
        [[ "$out" != *'--local-qa cannot'* ]]; then
        fail "QA should refuse $1"
    fi
}
for flag in --release --release-build --release-attach --emit-tarball --resume-notarize \
    --allow-pending-notarization --defer-notarization; do
    qa_conflict "$flag"
done
for flag in --staging-dir --upload-tag --release-version --notes-file --repo-slug \
    --adopt-submission --adopt-app-submission --notarize-deadline; do
    qa_conflict "$flag" 1234567890
done
if awk '/^ *packaged_app_signature_assert / {qa=1}
    qa && /^ *exit 0/ {done=1}
    /^ *repack_updater_payload$|^run_dmg_notarize_stage$|^finalize_release_artifacts$/ {if (!done) exit 1; n++}
    END {if (!done || n < 3) exit 1}' "$BUILD_DMG"; then
    pass "QA stops before repack, notarization and staging"
else
    fail "missing QA stop before release steps"
fi

echo ""
echo "test: the notary submit no longer holds a foreground --wait"
if grep -q -- '--no-wait' "$BUILD_DMG"; then
    pass "submit uses --no-wait"
else
    fail "build-dmg.sh no longer passes --no-wait to notarytool submit"
fi
if grep -qE 'notarytool[^|]*--wait' "$BUILD_DMG"; then
    fail "build-dmg.sh still runs a foreground 'notarytool … --wait'"
else
    pass "no foreground 'notarytool … --wait' remains"
fi
if grep -q 'release_notarize_write_state' "$BUILD_DMG"; then
    pass "the submission id is persisted to a resume handle"
else
    fail "build-dmg.sh never writes a notarize resume handle"
fi

echo ""
echo "test: notarization credentials never reach argv, and no keychain profile"
# argv is world-readable (`ps -eo command`). The password must only ever be piped
# on stdin, and `notarytool store-credentials` cannot come back: the release runs
# headless, where the Security framework refuses with "User interaction is not
# allowed" and the whole release dies at the notarize step.
# Check the notarytool CALL SITES, not the whole file: the comment block above
# notarytool_run deliberately names `--password` and `store-credentials` to record
# why neither may come back, and a bare `-p` also spells `mkdir -p`. Credential
# flags live on backslash-continuation lines, so drop comments, fold each command
# onto one line, and only then keep the notarytool invocations.
NOTARYTOOL_CALLS="$(grep -vE '^[[:space:]]*#' "$BUILD_DMG" \
    | sed -e ':a' -e '/\\$/{N;s/\\\n//;ba' -e '}' \
    | grep 'notarytool' || true)"
if [ -n "$NOTARYTOOL_CALLS" ]; then
    pass "notarytool is still invoked from build-dmg.sh"
else
    fail "found no notarytool invocation in build-dmg.sh"
fi
if printf '%s\n' "$NOTARYTOOL_CALLS" | grep -q -- '--password'; then
    fail "build-dmg.sh passes --password on the notarytool command line"
else
    pass "no --password in argv"
fi
if printf '%s\n' "$NOTARYTOOL_CALLS" \
        | grep -qE 'store-credentials|--keychain-profile|(^|[[:space:]])-p([[:space:]]|$)'; then
    fail "build-dmg.sh reintroduced a notarytool keychain profile"
else
    pass "no keychain profile / store-credentials at any notarytool call site"
fi
if grep -q "printf '%s' \"\$APPLE_PASSWORD\" | xcrun notarytool" "$BUILD_DMG"; then
    pass "the app-specific password is piped on stdin"
else
    fail "build-dmg.sh no longer pipes APPLE_PASSWORD on stdin"
fi
# -i (issuer) is REQUIRED for Team API keys and must be OMITTED for Individual
# keys, so the conditional branch is load-bearing, not a style choice.
if printf '%s\n' "$NOTARYTOOL_CALLS" | grep -q -- "-i \"\$APPLE_API_ISSUER_ID\""; then
    pass "-i is still passed conditionally on APPLE_API_ISSUER_ID"
else
    fail "the conditional -i (issuer) handling for Team vs Individual keys is gone"
fi

echo ""
echo "test: release scripts keep the failure-emit contract (errtrace + ERR trap)"
# A failing stage must emit ReleaseStepFailed, not exit silently. That relies on
# `set -E` (so the ERR trap inherits into shell functions) AND an `on_err` ERR
# trap. Without `-E` the trap never fires for failures inside sign/refresh/upload
# functions and the cockpit stalls — guard against a future edit dropping either.
#
# release.sh + release-to-lucidos.sh are in the release EXCLUDE_PATHS and are
# absent from the public mirror, so skip (never fail) when they aren't there.
for s in build-dmg.sh release.sh release-to-lucidos.sh; do
    f="$PROJECT_DIR/scripts/$s"
    if [ ! -f "$f" ]; then
        echo "  skip: $s is not present (stripped from the public mirror)"
        continue
    fi
    if grep -q 'set -Eeuo pipefail' "$f"; then
        pass "$s sets errtrace (set -Eeuo pipefail)"
    else
        fail "$s missing 'set -Eeuo pipefail' (ERR trap won't fire inside functions)"
    fi
    if grep -q 'trap on_err ERR' "$f"; then
        pass "$s arms the on_err ERR trap"
    else
        fail "$s missing 'trap on_err ERR'"
    fi
done

echo ""
echo "test: release.sh exposes the notarize resume as its own phase"
RELEASE_SH="$PROJECT_DIR/scripts/release.sh"
if [ ! -f "$RELEASE_SH" ]; then
    echo "  skip: release.sh is not present (stripped from the public mirror)"
else
    out="$("$RELEASE_SH" 2>&1)"
    if echo "$out" | grep -q -- "--resume-notarize"; then
        pass "usage documents --resume-notarize"
    else
        fail "release.sh usage does not mention --resume-notarize: $out"
    fi

    out="$("$RELEASE_SH" --resume-notarize --publish-verified 9.9.9 2>&1)"
    rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -qi "cannot combine"; then
        pass "--resume-notarize and --publish-verified are mutually exclusive"
    else
        fail "expected a phase-conflict refusal; got rc=$rc out: $out"
    fi

    # No worktree ⇒ nothing to resume. This refusal lands BEFORE the creds step,
    # so the check emits no ReleaseStep* event into the workspace.
    out="$("$RELEASE_SH" --resume-notarize 9.9.9 2>&1)"
    rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -qi "No Phase A worktree"; then
        pass "resuming without a Phase A worktree is refused"
    else
        fail "expected a missing-worktree refusal; got rc=$rc out: $out"
    fi

    # A Phase A killed mid-wait leaves the handle but no verify-build state, so
    # re-running --verify-build must RESUME rather than demand -c and rebuild.
    #
    # Two containment measures on every invocation below, via `sandboxed`:
    #   • a minimal PATH, so the `lucidos` CLI is not found and
    #     release_events.sh no-ops — otherwise this test would emit phantom
    #     ReleaseStep* events for 9.9.9 into the developer's workspace;
    #   • no signing credentials (no_apple_creds, above, plus the Tauri updater
    #     key), so the resume always stops at the credential gate. On a box that
    #     has them exported — a release machine; every Lucidos-spawned subprocess
    #     inherits them — the resume would run on, and its first real step is now
    #     the release-candidate push, which would force-push an rc/9.9.9 branch
    #     to the PUBLIC mirror from a test run.
    sandboxed() {
        no_apple_creds env -u TAURI_SIGNING_PRIVATE_KEY -u TAURI_SIGNING_PRIVATE_KEY_PATH \
            PATH="/usr/bin:/bin:/usr/sbin:/sbin" "$@"
    }
    FAKE_WT="$PROJECT_DIR/.lucidos/release-worktrees/9.9.9"
    if [ -e "$FAKE_WT" ]; then
        echo "  skip: $FAKE_WT already exists (refusing to disturb a real release)"
    else
        mkdir -p "$FAKE_WT/.lucidos/release-state"
        # release.sh promotes only on a genuinely resumable handle, so the fixture
        # needs a real DMG, its real sha256, and the worktree's HEAD.
        WT_DMG="$(mktemp -t lucidos-wt-dmg)"
        printf 'pretend signed dmg\n' > "$WT_DMG"
        release_notarize_write_state \
            "$FAKE_WT/.lucidos/release-state/notarize-9.9.9.json" \
            "$RELEASE_NOTARIZE_STAGE_DMG" "$FAKE_SUBMISSION" "$WT_DMG" \
            "$(release_staging_sha256 "$WT_DMG")" 9.9.9 \
            "$(git -C "$FAKE_WT" rev-parse HEAD)" "2026-07-28T08:22:00Z"
        out="$(sandboxed "$RELEASE_SH" --verify-build 9.9.9 2>&1)"
        if echo "$out" | grep -qi "found a resumable notarization"; then
            pass "--verify-build auto-promotes to a resume when a handle exists"
        else
            fail "expected --verify-build to auto-resume; got: $out"
        fi
        if echo "$out" | grep -qi "requires -c"; then
            fail "--verify-build still demanded -c on the resume path: $out"
        else
            pass "the resume path no longer demands -c (that changelog is committed)"
        fi
        if echo "$out" | grep -qi "Creating worktree\|Bumping RELEASE"; then
            fail "the resume path started a fresh Phase A instead of resuming: $out"
        else
            pass "no worktree creation / RELEASE bump on the resume path"
        fi

        # A handle that exists but is NOT resumable (DMG rebuilt, tree moved) must
        # NOT promote — otherwise --verify-build dead-ends on "cannot resume"
        # instead of doing the rebuild that was asked for.
        printf '{"stage":"dmg","submission_id":"%s","artifact_path":"/nonexistent/gone.dmg","version":"9.9.9","artifact_sha256":"deadbeef","source_commit":"abc","submitted_at":"t","app_path":"","app_cdhash":"","updater_tarball_path":"","updater_tarball_sha256":"","updater_sig_sha256":""}\n' \
            "$FAKE_SUBMISSION" > "$FAKE_WT/.lucidos/release-state/notarize-9.9.9.json"
        out="$(sandboxed "$RELEASE_SH" --verify-build 9.9.9 2>&1)"
        if echo "$out" | grep -qi "is NOT resumable"; then
            pass "a stale handle is reported as not resumable"
        else
            fail "expected a not-resumable notice; got: $out"
        fi
        if echo "$out" | grep -qi "Resuming it instead"; then
            fail "a stale handle was still promoted to the resume path: $out"
        else
            pass "a stale handle does not promote (the rebuild path stays reachable)"
        fi
        rm -rf "$FAKE_WT" "$WT_DMG"
    fi

    # Ordering invariant: build-dmg.sh drops the resume handle as soon as staging
    # succeeds, so the verify-build state must already be on disk by then. If this
    # write moved back after the build, a kill in that window would strand staged
    # artifacts that neither --resume-notarize nor --publish-verified can pick up.
    # There are exactly two of each call site (run_resume_notarize's, then Phase
    # A's), so comparing them pairwise in file order pins both blocks.
    #
    # The build marker is the run_release_build_dmg helper, which is where both
    # Phase-A entry points now invoke build-dmg.sh from: that helper is the one
    # place that interprets its exit status, because a --notarize-deadline expiry
    # is a PAUSE rather than a failure and the ERR trap must not see it. Matching
    # the helper name also cannot collide with the invocation printed inside an
    # error message, which the old closing-quote pattern was guarding against.
    WRITE_LINES="$(grep -n 'write_verify_build_state$' "$RELEASE_SH" | cut -d: -f1 | tr '\n' ' ')"
    BUILD_LINES="$(grep -n 'run_release_build_dmg --release-build' "$RELEASE_SH" | cut -d: -f1 | tr '\n' ' ')"
    for slot in 1:resume 2:phase-a; do
        idx="${slot%%:*}"; name="${slot#*:}"
        w="$(printf '%s' "$WRITE_LINES" | cut -d' ' -f"$idx")"
        b="$(printf '%s' "$BUILD_LINES" | cut -d' ' -f"$idx")"
        if [ -n "$w" ] && [ -n "$b" ] && [ "$w" -lt "$b" ]; then
            pass "$name writes the verify-build state before invoking build-dmg.sh"
        else
            fail "$name must write the verify-build state BEFORE the build (write=$w build=$b)"
        fi
    done
fi

# ── Deferred DMG (--defer-notarization) ──────────────────────────────────────
# The mode that lets a release publish without Apple's verdict. Its whole safety
# story is "an unnotarized DMG cannot ship without its banner", and that rests on
# three structural facts asserted here: the flag is refused on any path that
# would upload in the same process (where no banner can be composed), the state
# travels in the staging manifest, and the deferred path keeps the resume handle
# the attach step needs.
#
# All three refusals run before the Darwin/tooling checks and before the version
# is resolved, so they exit fast and offline — no build, no RELEASE file needed.
echo ""
echo "test: --defer-notarization is refused wherever it could ship unbannered"

out="$("$BUILD_DMG" --release --defer-notarization 2>&1)"; rc=$?
if [ $rc -ne 0 ]; then pass "--release --defer-notarization exits non-zero"; else fail "one-shot --release accepted --defer-notarization (rc=$rc)"; fi
case "$out" in
    *"two-phase"*) pass "names the two-phase flow as the way to defer" ;;
    *) fail "refusal did not point at the two-phase flow: $out" ;;
esac

out="$("$BUILD_DMG" --release-attach --defer-notarization --staging-dir /nonexistent --upload-tag v9.9.9 2>&1)"; rc=$?
if [ $rc -ne 0 ]; then pass "--release-attach --defer-notarization exits non-zero"; else fail "attach accepted --defer-notarization (rc=$rc)"; fi

out="$("$BUILD_DMG" --defer-notarization 2>&1)"; rc=$?
if [ $rc -ne 0 ]; then pass "--defer-notarization without a build exits non-zero"; else fail "a build-less --defer-notarization was accepted (rc=$rc)"; fi
case "$out" in
    *"nothing to defer"*) pass "says there is nothing to defer without a build" ;;
    *) fail "unexpected refusal for a build-less defer: $out" ;;
esac

# Refusing the flag COMBINATION is not enough: nothing stopped a separate later
# `--release-attach` aimed at a deferred staging dir, which would upload an
# unstapled DMG with no banner and no dmg_pending on LucidosReleased. The guard
# therefore lives on the MANIFEST, and only release-to-lucidos.sh — after
# composing the banner — may override it.
echo ""
echo "test: a bare --release-attach cannot ship a pending staging"
S="$(mktemp -d)"
printf 'dmg\n' > "$S/Lucidos_0.0.0_aarch64.dmg"
printf 'tar\n' > "$S/Lucidos.app.tar.gz"
printf 'sig\n' > "$S/Lucidos.app.tar.gz.sig"
RELEASE_STAGING_NOTARIZED=false release_staging_write_manifest "$S" 0.0.0 abc123 \
    Lucidos_0.0.0_aarch64.dmg Lucidos.app.tar.gz Lucidos.app.tar.gz.sig >/dev/null
out="$("$BUILD_DMG" --release-attach --staging-dir "$S" --upload-tag v9.9.9 2>&1)"; rc=$?
if [ $rc -ne 0 ]; then pass "a pending staging is refused by a bare --release-attach"; else fail "a bare attach uploaded a NOT-notarized DMG (rc=$rc)"; fi
case "$out" in
    *"NOT-notarized"*) pass "the refusal names the reason" ;;
    *) fail "unexpected refusal text: $out" ;;
esac
case "$out" in
    *"--publish-verified"*) pass "it points at the two-phase flow that adds the banner" ;;
    *) fail "the refusal does not say how to publish a deferred release" ;;
esac
# release-to-lucidos.sh's override must exist AND be reachable only on the
# banner branch — otherwise the guard above is decorative.
if grep -q -- '--allow-pending-notarization' "$PROJECT_DIR/scripts/release-to-lucidos.sh" 2>/dev/null; then
    pass "release-to-lucidos.sh carries the banner-backed override"
else
    # release-to-lucidos.sh is stripped from the mirror; only assert when present.
    if [ -f "$PROJECT_DIR/scripts/release-to-lucidos.sh" ]; then
        fail "the deferred publish has no way past the pending-attach guard"
    else
        pass "skip: release-to-lucidos.sh is stripped from the public mirror"
    fi
fi
rm -rf "$S"

echo ""
echo "test: the deferred path records its state and keeps the attach step's inputs"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if grep -q 'RELEASE_STAGING_NOTARIZED="$DMG_NOTARIZED_STATE"' "$BUILD_DMG"; then
    pass "staging writes the notarization state into the manifest"
else
    fail "stage_release_artifacts does not pass RELEASE_STAGING_NOTARIZED — the banner would have nothing to key off"
fi

# The single most dangerous regression: clearing the resume handle on a deferred
# run strands a PUBLISHED DMG with no way to find its submission, and the only
# recovery is the rebuild this feature exists to avoid.
FINALIZE="$(awk '/^finalize_release_artifacts\(\) \{/,/^\}/' "$BUILD_DMG")"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
case "$FINALIZE" in
    *'if [ "$DMG_NOTARIZED_STATE" = "false" ]'*) pass "finalize guards its cleanup on the notarization state" ;;
    *) fail "finalize_release_artifacts clears the handle unconditionally — a deferred release could not be finished" ;;
esac
CLEAR_LINE="$(printf '%s\n' "$FINALIZE" | grep -n 'release_notarize_clear' | cut -d: -f1 | head -1)"
GUARD_LINE="$(printf '%s\n' "$FINALIZE" | grep -n 'DMG_NOTARIZED_STATE' | cut -d: -f1 | head -1)"
if [ -n "$CLEAR_LINE" ] && [ -n "$GUARD_LINE" ] && [ "$GUARD_LINE" -lt "$CLEAR_LINE" ]; then
    pass "the guard precedes release_notarize_clear"
else
    fail "release_notarize_clear is not behind the deferred guard (guard=$GUARD_LINE clear=$CLEAR_LINE)"
fi

# A deferred resume must not poll: the point is to stage what is already built
# while the submission stays in flight.
RESUME="$(awk '/^run_notarize_resume\(\) \{/,/^\}/' "$BUILD_DMG")"
DEFER_LINE="$(printf '%s\n' "$RESUME" | grep -n 'DEFER_NOTARIZATION' | cut -d: -f1 | head -1)"
AWAIT_LINE="$(printf '%s\n' "$RESUME" | grep -n 'notarize_await_verdict' | cut -d: -f1 | head -1)"
if [ -n "$DEFER_LINE" ] && [ -n "$AWAIT_LINE" ] && [ "$DEFER_LINE" -lt "$AWAIT_LINE" ]; then
    pass "a deferred resume returns before notarize_await_verdict"
else
    fail "the deferred branch does not short-circuit the poll (defer=$DEFER_LINE await=$AWAIT_LINE)"
fi

if grep -q -- '--defer-notarization' "$BUILD_DMG" && "$BUILD_DMG" --help 2>&1 | grep -q -- '--defer-notarization'; then
    pass "usage documents --defer-notarization"
else
    fail "--defer-notarization is undocumented in usage"
fi

echo ""
# release.sh, release-to-lucidos.sh and release_notes.sh are all stripped from
# the public mirror (RELEASE_TREE_EXCLUDE_PATHS), but THIS test file ships. Guard
# the assertions about them exactly as the resume block above does, or a
# contributor running the suite from a clone gets a run of failures — plus one
# vacuous pass, since `grep -q` on a missing file returns non-zero, which would
# read as "the duplicate awk is gone".
if [ ! -f "$RELEASE_SH" ]; then
    echo "  skip: release.sh is not present (stripped from the public mirror)"
else
    echo ""
    echo "test: release.sh wires the deferred mode through Phase A without laundering it"
    if grep -q -- '--defer-notarization' "$RELEASE_SH"; then
        pass "release.sh exposes --defer-notarization"
    else
        fail "release.sh does not expose --defer-notarization"
    fi
    # A restamp that dropped the flag would turn a pending staging into one that
    # reads as notarized — publishing an unstapled DMG with clean notes.
    RESTAMP="$(awk '/^restage_manifest_for_commit\(\) \{/,/^\}/' "$RELEASE_SH")"
    case "$RESTAMP" in
        *RELEASE_STAGING_NOTARIZED*) pass "the manifest restamp carries the notarization state forward" ;;
        *) fail "restage_manifest_for_commit drops the notarized flag — a re-fold would launder a deferred staging" ;;
    esac
    # The DMG-verify leg asserts a stapled ticket, so arming it for a deferred DMG
    # would guarantee a red run.
    case "$(awk '/^arm_dmg_gate_if_notarized\(\) \{/,/^\}/' "$RELEASE_SH")" in
        *release_staging_is_notarized*) pass "the rc draft release is armed only for a notarized staging" ;;
        *) fail "arm_dmg_gate_if_notarized does not consult the manifest" ;;
    esac
    if grep -q 'refresh_release_candidate_draft$' "$RELEASE_SH" \
       && [ "$(grep -c '^  refresh_release_candidate_draft$' "$RELEASE_SH")" -eq 0 ]; then
        pass "every Phase-A caller goes through the notarization-aware wrapper"
    else
        fail "a Phase-A path still calls refresh_release_candidate_draft directly"
    fi

    echo ""
    echo "test: --attach-notarized finishes a deferred release and refuses anything else"
    # Through `sandboxed` for the reason documented on its definition above: a
    # minimal PATH (so release_events.sh no-ops instead of emitting phantom
    # ReleaseStep* events into the developer's workspace) and no signing
    # credentials (so nothing can run on into the release-candidate force-push).
    out="$(sandboxed "$RELEASE_SH" --attach-notarized 99.99.99 2>&1)"; rc=$?
    if [ $rc -ne 0 ]; then pass "attaching without Phase A state is refused"; else fail "attach accepted a version with no state (rc=$rc)"; fi
    case "$out" in
        *"DEFERRED release"*) pass "explains that it finishes a deferred release" ;;
        *) fail "refusal does not explain what the phase is for: $out" ;;
    esac
    out="$(sandboxed "$RELEASE_SH" --attach-notarized -c /tmp/whatever 99.99.99 2>&1)"; rc=$?
    if [ $rc -ne 0 ]; then pass "--attach-notarized takes no changelog"; else fail "attach accepted -c (rc=$rc)"; fi
    out="$(sandboxed "$RELEASE_SH" --publish-verified --defer-notarization 99.99.99 2>&1)"; rc=$?
    if [ $rc -ne 0 ]; then pass "--defer-notarization is refused on --publish-verified"; else fail "publish accepted --defer-notarization (rc=$rc)"; fi
    case "$out" in
        *"read from the staging manifest"*) pass "says the publish reads the state from the manifest" ;;
        *) fail "refusal does not explain where deferral is decided: $out" ;;
    esac
    case "$(sandboxed "$RELEASE_SH" 2>&1)" in
        *"--attach-notarized"*) pass "usage documents --attach-notarized" ;;
        *) fail "usage does not mention --attach-notarized" ;;
    esac

    echo ""
    echo "test: the attach step orders its irreversible steps safely"
    ATTACH="$(awk '/^run_attach_notarized\(\) \{/,/^\}/' "$RELEASE_SH")"
    # The banner is the ONLY warning a user gets about the pending DMG. Removing it
    # before the stapled asset is actually up would leave a Gatekeeper block with no
    # explanation, so the upload must come first.
    UPLOAD_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'release-attach' | cut -d: -f1 | head -1)"
    EDIT_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'gh release edit' | cut -d: -f1 | head -1)"
    if [ -n "$UPLOAD_LINE" ] && [ -n "$EDIT_LINE" ] && [ "$UPLOAD_LINE" -lt "$EDIT_LINE" ]; then
        pass "the stapled asset is uploaded before the banner is removed"
    else
        fail "the banner is dropped before the upload (upload=$UPLOAD_LINE edit=$EDIT_LINE)"
    fi
    # Likewise the site must not be told to bump until the asset exists.
    EMIT_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'emit_release_dmg_notarized' | cut -d: -f1 | head -1)"
    if [ -n "$EMIT_LINE" ] && [ "$UPLOAD_LINE" -lt "$EMIT_LINE" ]; then
        pass "ReleaseDmgNotarized is emitted only after the upload"
    else
        fail "the site bump is announced before the asset is uploaded (upload=$UPLOAD_LINE emit=$EMIT_LINE)"
    fi
    # Re-verify the manifest after the resume: without it, a resume that somehow
    # staged nothing would still swap the asset.
    # shellcheck disable=SC2016 # matching the literal source text, not expanding it
    case "$ATTACH" in
        *'release_staging_is_notarized "$STAGING_DIR"'*) pass "re-asserts the staging is notarized before swapping" ;;
        *) fail "attach does not re-check the manifest after the resume" ;;
    esac
    # A published, un-notarizable DMG needs a stated way out.
    case "$ATTACH" in
        *"delete-asset"*) pass "names the recovery for an Invalid/Rejected verdict" ;;
        *) fail "no recovery path for a rejected verdict on an already-published asset" ;;
    esac
    # Cleanup is what Phase B deferred; it belongs here and nowhere else.
    case "$ATTACH" in
        *"worktree remove"*) pass "the attach step performs the cleanup the publish deferred" ;;
        *) fail "the deferred worktree/staging are never cleaned up" ;;
    esac

    # THE RETRY GAP. Stapling rewrites the manifest to notarized=true and drops the
    # resume handle, so a failure in the upload right after it leaves a PUBLISHED
    # release whose DMG is still pending and whose stapled bytes are sitting in
    # staging. Re-running must resume from the upload — refusing there would strand
    # it with no recovery at all (the deferred publish already deleted the rc branch,
    # so --publish-verified's preflight refuses too).
    case "$ATTACH" in
        *already_stapled*) pass "an already-stapled staging resumes instead of refusing" ;;
        *) fail "a re-run after a failed upload has no path forward — the release would stay pending forever" ;;
    esac
    STAPLED_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'already_stapled=1' | cut -d: -f1 | head -1)"
    POLL_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'resume-notarize' | cut -d: -f1 | head -1)"
    if [ -n "$STAPLED_LINE" ] && [ -n "$POLL_LINE" ] && [ "$STAPLED_LINE" -lt "$POLL_LINE" ]; then
        pass "the already-stapled check precedes (and skips) the poll"
    else
        fail "the resume poll is not skipped for an already-stapled staging (stapled=$STAPLED_LINE poll=$POLL_LINE)"
    fi
    # The published-release check must come FIRST, or a normal Phase A that was
    # never published would be mistaken for a half-finished attach.
    VIEW_LINE="$(printf '%s\n' "$ATTACH" | grep -n 'gh release view' | cut -d: -f1 | head -1)"
    if [ -n "$VIEW_LINE" ] && [ "$VIEW_LINE" -lt "$STAPLED_LINE" ]; then
        pass "an unpublished release is rejected before the resume-from-upload branch"
    else
        fail "the release-exists check does not precede the already-stapled branch (view=$VIEW_LINE stapled=$STAPLED_LINE)"
    fi

    echo ""
    echo "test: the deferred paths do not weaken the guards that already existed"
    # Each of these was a real regression caught in review; they are asserted
    # here so the deferred mode cannot quietly re-open them.

    # --attach-notarized is a SECOND poller entry point. A detector that only
    # knew --resume-notarize would let two pollers for one version run blind —
    # the 2026-07-28 incident this function exists for.
    case "$(awk '/^warn_on_concurrent_pollers\(\) \{/,/^\}/' "$RELEASE_SH")" in
        *attach-notarized*) pass "the concurrent-poller detector covers both poller entry points" ;;
        *) fail "warn_on_concurrent_pollers cannot see an --attach-notarized poller" ;;
    esac

    # The attach step --clobbers an asset on a PUBLISHED release, so it must run
    # the same identity guard Phase B runs before going public.
    case "$ATTACH" in
        *release_staging_assert_commit*) pass "attach asserts the staging still belongs to the published tree" ;;
        *) fail "attach swaps a public asset without Phase B's identity guard" ;;
    esac

    # A MISSING staging must still hard-fail (as it did before this branch);
    # only an existing manifest that says notarized:false may skip the gate.
    case "$(awk '/^arm_dmg_gate_if_notarized\(\) \{/,/^\}/' "$RELEASE_SH")" in
        *'manifest.json'*) pass "a missing staging still reaches the loud refusal, not the skip" ;;
        *) fail "arm_dmg_gate_if_notarized turns a broken Phase A into a silent gate skip" ;;
    esac

    # The re-fold gate must not carry a PENDING staging into a run that never
    # asked to defer — that would publish a deferred release nobody chose, with
    # the handle gone and no way to finish it.
    case "$(awk '/^refold_can_reuse_staged_build\(\) \{/,/^\}/' "$RELEASE_SH")" in
        *release_staging_is_notarized*) pass "the re-fold gate refuses a pending staging unless deferring" ;;
        *) fail "the re-fold gate would reuse an unstapled DMG for a non-deferred release" ;;
    esac

    echo ""
    echo "test: one changelog extractor, shared by publish and attach"
    if [ "$(grep -c 'release_notes_extract_section' "$PROJECT_DIR/scripts/lib/release_notes.sh")" -ge 1 ] \
       && grep -q 'release_notes_extract_section' "$PROJECT_DIR/scripts/release-to-lucidos.sh" \
       && grep -q 'release_notes_extract_section' "$RELEASE_SH"; then
        pass "publish and attach both call the shared extractor"
    else
        fail "the changelog extractor is not shared — the attach step could rewrite notes that differ from the published ones"
    fi
    if grep -q 'matched = *1\|matched=1' "$PROJECT_DIR/scripts/release-to-lucidos.sh"; then
        fail "release-to-lucidos.sh still has its own copy of the extraction awk"
    else
        pass "the duplicate extraction awk is gone from release-to-lucidos.sh"
    fi
fi

# ── Updater payload: repacked from the SIGNED app, and gated on it ───────────
# The v0.19.0 incident: `cargo tauri build` packs Lucidos.app.tar.gz from the app
# BEFORE this script signs it, and the build deliberately runs with
# APPLE_SIGNING_IDENTITY stripped from its env, so the payload shipped ad-hoc
# while the DMG shipped Developer ID. The mechanics live in
# scripts/lib/updater_payload.sh (unit-tested by updater_payload_test.sh); what
# is asserted here is the WIRING, which is where the bug actually was.
echo ""
echo "test: the updater payload is repacked from the signed app, in the right order"
for f in scripts/lib/updater_payload.sh scripts/lib/updater_payload_test.sh; do
    if [ -f "$PROJECT_DIR/$f" ]; then
        pass "$f exists"
    else
        fail "$f is missing"
    fi
done

# Ordering is the whole fix: pack AFTER the bundle is signed (or the tarball is
# the unsigned one again) and BEFORE the DMG is assembled (which is what
# makes the DMG correct and must stay untouched).
#
# Compared at the CALL sites, not the definitions. dmg_volume_assemble now lives
# inside run_dmg_notarize_stage, whose definition sits near the top of the file
# with the other helpers the resume path needs, so definition order says nothing
# about execution order any more.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
L_SIGN="$(grep -n 'sign_app_bundle "\$APP_PATH" "\$APPLE_SIGNING_IDENTITY"' "$BUILD_DMG" | cut -d: -f1 | head -1)"
L_REPACK="$(grep -n '^    repack_updater_payload$' "$BUILD_DMG" | cut -d: -f1 | head -1)"
L_APP_NOTARIZE="$(grep -n '^    notarize_app_submit_and_persist$' "$BUILD_DMG" | cut -d: -f1 | head -1)"
L_DMG_STAGE="$(grep -n '^run_dmg_notarize_stage$' "$BUILD_DMG" | cut -d: -f1 | head -1)"
if [ -n "$L_SIGN" ] && [ -n "$L_REPACK" ] && [ -n "$L_APP_NOTARIZE" ] && [ -n "$L_DMG_STAGE" ] \
   && [ "$L_SIGN" -lt "$L_REPACK" ] && [ "$L_REPACK" -lt "$L_APP_NOTARIZE" ] \
   && [ "$L_APP_NOTARIZE" -lt "$L_DMG_STAGE" ]; then
    pass "the repack runs after sign_app_bundle and before both notary stages"
else
    fail "repack ordering is wrong (sign=$L_SIGN repack=$L_REPACK app=$L_APP_NOTARIZE dmg=$L_DMG_STAGE)"
fi

# ── F5: the .app is stapled BEFORE the DMG is built around it ────────────────
# The finding: the only copy this script ever stapled was the standalone build
# output, which is never shipped, so the .app inside every published DMG had no
# ticket. All ten releases the audit tested report "does not have a ticket
# stapled to it". The fix is Apple's ordering, and the ordering IS the fix.
echo ""
echo "test: the .app is notarized and stapled before the DMG is built around it"
L_APP_STAPLE="$(grep -n '^    notarize_app_await_and_staple$' "$BUILD_DMG" | cut -d: -f1 | head -1)"
if [ -n "$L_APP_STAPLE" ] && [ -n "$L_DMG_STAGE" ] && [ "$L_APP_STAPLE" -lt "$L_DMG_STAGE" ]; then
    pass "the .app staple precedes run_dmg_notarize_stage"
else
    fail "the .app is not stapled before the DMG stage (staple=$L_APP_STAPLE dmg=$L_DMG_STAGE)"
fi
# Inside that stage, the refresh (which injects the stapled app) must precede the
# DMG's own signature and submission, or the image is signed around stale bytes.
DMG_STAGE_FN="$(awk '/^run_dmg_notarize_stage\(\) \{/,/^\}/' "$BUILD_DMG")"
D_REFRESH="$(printf '%s\n' "$DMG_STAGE_FN" | grep -n 'dmg_volume_assemble "' | cut -d: -f1 | head -1)"
D_SIGN="$(printf '%s\n' "$DMG_STAGE_FN" | grep -n 'sign_dmg "' | cut -d: -f1 | head -1)"
D_SUBMIT="$(printf '%s\n' "$DMG_STAGE_FN" | grep -n 'notarize_submit_and_wait\|notarize_submit_and_persist' | cut -d: -f1 | head -1)"
if [ -n "$D_REFRESH" ] && [ -n "$D_SIGN" ] && [ -n "$D_SUBMIT" ] \
   && [ "$D_REFRESH" -lt "$D_SIGN" ] && [ "$D_SIGN" -lt "$D_SUBMIT" ]; then
    pass "the DMG stage refreshes, then signs, then submits"
else
    fail "the DMG stage is out of order (refresh=$D_REFRESH sign=$D_SIGN submit=$D_SUBMIT)"
fi
# The staple must be proved, not assumed: a stapler that reported success without
# attaching a ticket would reproduce the finding silently.
APP_STAPLE_FN="$(awk '/^notarize_app_await_and_staple\(\) \{/,/^\}/' "$BUILD_DMG")"
A_VERDICT="$(printf '%s\n' "$APP_STAPLE_FN" | grep -n 'notarize_await_verdict' | cut -d: -f1 | head -1)"
A_STAPLE="$(printf '%s\n' "$APP_STAPLE_FN" | grep -n 'staple_idempotent' | cut -d: -f1 | head -1)"
A_VALIDATE="$(printf '%s\n' "$APP_STAPLE_FN" | grep -n 'stapler validate' | cut -d: -f1 | head -1)"
A_CODESIGN="$(printf '%s\n' "$APP_STAPLE_FN" | grep -n 'codesign --verify' | cut -d: -f1 | head -1)"
if [ -n "$A_VERDICT" ] && [ -n "$A_STAPLE" ] && [ "$A_VERDICT" -lt "$A_STAPLE" ]; then
    pass "the .app is stapled only after Apple returns a verdict"
else
    fail "the .app staple does not follow the verdict (verdict=$A_VERDICT staple=$A_STAPLE)"
fi
if [ -n "$A_VALIDATE" ] && [ -n "$A_CODESIGN" ] \
   && [ "$A_STAPLE" -lt "$A_VALIDATE" ] && [ "$A_STAPLE" -lt "$A_CODESIGN" ]; then
    pass "the ticket AND the signature are re-verified after stapling"
else
    fail "stapling the .app is not verified (staple=$A_STAPLE validate=$A_VALIDATE codesign=$A_CODESIGN)"
fi
# The identity assertion is by cdhash, which is what a ticket is issued for. A
# file hash of the ditto archive could not serve: ditto is not reproducible.
case "$APP_STAPLE_FN" in
    *app_bundle_cdhash*) pass "the bundle identity is re-asserted by cdhash before stapling" ;;
    *) fail "nothing proves the .app being stapled is the one Apple scanned" ;;
esac

echo ""
echo "test: --defer-notarization cannot defer the .app half"
# It structurally cannot: the DMG is built FROM the stapled app, so there is
# nothing to stage until that verdict lands. The app stage sits outside every
# DEFER_NOTARIZATION branch, and the resume says so rather than silently waiting.
RESUME_FN="$(awk '/^run_notarize_resume\(\) \{/,/^\}/' "$BUILD_DMG")"
case "$RESUME_FN" in
    *"cannot be deferred"*) pass "an app-stage resume says the .app verdict is not deferrable" ;;
    *) fail "a deferred app-stage resume gives no account of why it still waits" ;;
esac
if printf '%s\n' "$DMG_STAGE_FN" | grep -q 'notarize_app_submit_and_persist'; then
    fail "the .app submission sits inside the DMG stage, where deferral could skip it"
else
    pass "the .app submission is outside the DMG stage's deferral branch"
fi

echo ""
echo "test: --adopt-app-submission parses, shape-checks, and excludes its sibling"
out="$("$BUILD_DMG" --adopt-app-submission 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "requires a notary submission UUID"; then
    pass "--adopt-app-submission without an argument is refused"
else
    fail "expected a missing-argument refusal; got rc=$rc out: $out"
fi
out="$("$BUILD_DMG" --adopt-app-submission not-a-uuid 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "expects a notary submission UUID"; then
    pass "--adopt-app-submission shape-checks the UUID before touching Apple"
else
    fail "expected a UUID shape refusal; got rc=$rc out: $out"
fi
out="$("$BUILD_DMG" --adopt-submission "$FAKE_SUBMISSION" --adopt-app-submission "$FAKE_SUBMISSION" 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "only one can be outstanding"; then
    pass "adopting both halves at once is refused"
else
    fail "expected a both-adopt refusal; got rc=$rc out: $out"
fi
if "$BUILD_DMG" --help 2>&1 | grep -q -- '--adopt-app-submission'; then
    pass "--help documents --adopt-app-submission"
else
    fail "--help does not mention --adopt-app-submission"
fi

# A repack with a stale .sig next to it makes EVERY updater reject the update, so
# the re-sign must live inside the repack step and follow the pack.
REPACK_FN="$(awk '/^repack_updater_payload\(\) \{/,/^\}/' "$BUILD_DMG")"
R_PACK="$(printf '%s\n' "$REPACK_FN" | grep -n 'updater_payload_repack' | cut -d: -f1 | head -1)"
R_SIGN="$(printf '%s\n' "$REPACK_FN" | grep -n 'updater_payload_resign' | cut -d: -f1 | head -1)"
if [ -n "$R_PACK" ] && [ -n "$R_SIGN" ] && [ "$R_PACK" -lt "$R_SIGN" ]; then
    pass "the .sig is regenerated after the repack, in the same step"
else
    fail "the repack does not re-sign the new bytes (pack=$R_PACK sign=$R_SIGN)"
fi

# The repack must run INSIDE the still-open `codesign` cockpit step. die/on_err
# emit ReleaseStepFailed only while CURRENT_STEP is set, so a repack sitting in
# the gap between two steps would exit non-zero with NO event and leave the
# Release Cockpit stalled on a green codesign, which is the silent stall the
# script's `set -E` + on_err rationale exists to prevent.
L_BEGIN="$(grep -n 'begin_step codesign' "$BUILD_DMG" | cut -d: -f1 | head -1)"
L_END="$(grep -n 'end_step codesign' "$BUILD_DMG" | cut -d: -f1 | tail -1)"
if [ -n "$L_BEGIN" ] && [ -n "$L_END" ] && [ -n "$L_REPACK" ] \
   && [ "$L_BEGIN" -lt "$L_REPACK" ] && [ "$L_REPACK" -lt "$L_END" ]; then
    pass "the repack runs inside the open codesign step, so a failure reds the cockpit"
else
    fail "the repack is outside the codesign step bracket (begin=$L_BEGIN repack=$L_REPACK end=$L_END)"
fi
# Both signing branches must reach that single end_step, or one of them closes
# the step with an empty summary.
if [ "$(grep -c 'CODESIGN_STEP_SUMMARY=' "$BUILD_DMG")" -eq 3 ]; then
    pass "both signing branches set the deferred codesign summary"
else
    fail "a signing branch does not set CODESIGN_STEP_SUMMARY"
fi

echo ""
echo "test: no path can stage or upload a payload that is not Developer ID signed"
# Both gates must precede the irreversible act they guard: the copy into staging,
# and the upload. A gate after the fact is not a gate.
STAGE_FN="$(awk '/^stage_release_artifacts\(\) \{/,/^\}/' "$BUILD_DMG")"
S_GATE="$(printf '%s\n' "$STAGE_FN" | grep -n 'updater_payload_assert_developer_id' | cut -d: -f1 | head -1)"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
S_COPY="$(printf '%s\n' "$STAGE_FN" | grep -n 'cp "\$app_tarball"' | cut -d: -f1 | head -1)"
if [ -n "$S_GATE" ] && [ -n "$S_COPY" ] && [ "$S_GATE" -lt "$S_COPY" ]; then
    pass "staging verifies the payload before copying it in"
else
    fail "stage_release_artifacts does not gate the payload before staging it (gate=$S_GATE copy=$S_COPY)"
fi

echo ""
echo "test: staging refuses a DMG with no stapled ticket, before it copies it in"
# The v0.19.1 failure: the staple was undone between stapling and staging, and
# nothing on the path said so, because spctl resolves the ticket ONLINE and
# happily reports `accepted / source=Notarized Developer ID` without one. The
# gate has to precede the copy, and it has to be skipped on a deferred release,
# which stages unstapled by design.
S_TICKET="$(printf '%s\n' "$STAGE_FN" | grep -n 'dmg_ticket_is_stapled' | cut -d: -f1 | head -1)"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
S_DMG_COPY="$(printf '%s\n' "$STAGE_FN" | grep -n 'cp "\$DMG_PATH"' | cut -d: -f1 | head -1)"
if [ -n "$S_TICKET" ] && [ -n "$S_DMG_COPY" ] && [ "$S_TICKET" -lt "$S_DMG_COPY" ]; then
    pass "staging validates the ticket before copying the DMG in"
else
    fail "stage_release_artifacts can stage an unstapled DMG (validate=$S_TICKET copy=$S_DMG_COPY)"
fi
if printf '%s\n' "$STAGE_FN" | grep -q 'DMG_NOTARIZED_STATE" = "true"'; then
    pass "the ticket gate is skipped on a deferred release, which stages unstapled"
else
    fail "the ticket gate would fire on --defer-notarization, which stages unstapled by design"
fi

# Whole-file line numbers here, not an awk-extracted body: upload_staged_assets
# embeds a python heredoc whose closing brace sits at column 0, so the usual
# /^fn\(\) \{/,/^\}/ range truncates the function well before the upload.
U_FN="$(grep -n '^upload_staged_assets() {' "$BUILD_DMG" | cut -d: -f1 | head -1)"
U_GATE="$(grep -n 'updater_payload_assert_developer_id' "$BUILD_DMG" | cut -d: -f1 | sed -n '2p')"
U_PUSH="$(grep -n 'gh release upload' "$BUILD_DMG" | cut -d: -f1 | head -1)"
if [ -n "$U_FN" ] && [ -n "$U_GATE" ] && [ -n "$U_PUSH" ] \
   && [ "$U_FN" -lt "$U_GATE" ] && [ "$U_GATE" -lt "$U_PUSH" ]; then
    pass "the upload chokepoint re-verifies the STAGED payload before publishing"
else
    fail "upload_staged_assets can publish an unverified payload (fn=$U_FN gate=$U_GATE upload=$U_PUSH)"
fi

# The ticket gate has to be duplicated at the upload chokepoint for exactly the
# reason the Developer ID one is: --release-attach can be pointed at a staging
# dir written by an older build-dmg.sh, or by the run that shipped v0.19.1, and
# run_release_attach's own pending check reads the manifest FLAG, which is the
# thing that said notarized:true over a DMG with no ticket.
U_TICKET="$(grep -n 'dmg_ticket_is_stapled' "$BUILD_DMG" | cut -d: -f1 \
    | awk -v lo="$U_FN" -v hi="$U_PUSH" '$1 > lo && $1 < hi { print; exit }')"
if [ -n "$U_TICKET" ]; then
    pass "the upload chokepoint re-derives the STAPLED ticket from the staged DMG"
else
    fail "upload_staged_assets can publish an unstapled DMG (fn=$U_FN upload=$U_PUSH)"
fi
if awk -v lo="$U_FN" -v hi="$U_PUSH" 'NR > lo && NR < hi' "$BUILD_DMG" \
   | grep -q 'release_staging_is_notarized'; then
    pass "the upload ticket gate is skipped for a deferred (pending) staging"
else
    fail "the upload ticket gate would refuse a deferred release, which uploads unstapled by design"
fi
# Both upload paths must funnel through that one function, or the gate is
# decorative: --release-attach and the one-shot --release.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if [ "$(grep -c 'upload_staged_assets "\$STAGING_DIR"' "$BUILD_DMG")" -eq 2 ]; then
    pass "both upload paths go through the gated upload_staged_assets"
else
    fail "an upload path bypasses upload_staged_assets"
fi

echo ""
echo "test: --release-attach refuses a staging whose payload is not Developer ID signed"
# The end-to-end version of the guard above, and the closest offline reproduction
# of v0.19.0: a perfectly valid staging dir (manifest verifies, checksums match,
# notarized) whose .app.tar.gz holds an unsigned bundle. It must die at the gate
# and never reach `gh`.
#
# Sandboxed with a minimal PATH for the reason the resume tests document: no
# `lucidos` on PATH means release_events.sh no-ops, so this cannot emit phantom
# ReleaseStep* events into the developer's workspace. A FAKE gh is planted on that
# PATH because upload_staged_assets checks `command -v gh` before it reaches the
# gate; the fake records that it ran, and the test asserts it never did.
S="$(mktemp -d)"
FAKEBIN="$(mktemp -d)"
printf '#!/bin/sh\ntouch "%s/gh-was-called"\nexit 1\n' "$FAKEBIN" > "$FAKEBIN/gh"
chmod +x "$FAKEBIN/gh"
PAYLOAD_SRC="$(mktemp -d)"
mkdir -p "$PAYLOAD_SRC/Lucidos.app/Contents/MacOS"
printf 'not a real bundle\n' > "$PAYLOAD_SRC/Lucidos.app/Contents/Info.plist"
( cd "$PAYLOAD_SRC" && COPYFILE_DISABLE=1 tar -czf "$S/Lucidos.app.tar.gz" Lucidos.app )
printf 'dmg\n' > "$S/Lucidos_0.0.0_aarch64.dmg"
printf 'sig\n' > "$S/Lucidos.app.tar.gz.sig"
release_staging_write_manifest "$S" 0.0.0 abc123 \
    Lucidos_0.0.0_aarch64.dmg Lucidos.app.tar.gz Lucidos.app.tar.gz.sig >/dev/null
out="$(PATH="$FAKEBIN:/usr/bin:/bin:/usr/sbin:/sbin" \
        "$BUILD_DMG" --release-attach --staging-dir "$S" --upload-tag v9.9.9 2>&1)"
rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "not Developer ID signed"; then
    pass "an unsigned staged payload is refused at the upload gate"
else
    fail "expected a Developer-ID refusal; got rc=$rc out: $out"
fi
if [ -e "$FAKEBIN/gh-was-called" ]; then
    fail "the refusal came AFTER gh ran; the upload was already attempted"
else
    pass "gh was never invoked, so nothing was published"
fi
rm -rf "$S" "$FAKEBIN" "$PAYLOAD_SRC"

# ── The local dev-identity fallback ──────────────────────────────────────────
# Same root symptom as the shipping bug, one layer down: an ad-hoc .app has a
# cdhash-anchored designated requirement, so every local rebuild is a new code
# identity and macOS discards the developer's TCC grants.
echo ""
echo "test: the dev identity is a fallback only, and never satisfies a release"
SIGN_BLOCK="$(awk '/^if \[ -n "\$\{APPLE_SIGNING_IDENTITY:-\}" \]; then$/,/^fi$/' "$BUILD_DMG" \
    | awk '/begin_step codesign/,0')"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
B_DEVID="$(printf '%s\n' "$SIGN_BLOCK" | grep -n 'sign_app_bundle "\$APP_PATH" "\$APPLE_SIGNING_IDENTITY"' | cut -d: -f1 | head -1)"
B_DEV="$(printf '%s\n' "$SIGN_BLOCK" | grep -n 'lucidos_signing_identity_ready' | cut -d: -f1 | head -1)"
if [ -n "$B_DEVID" ] && [ -n "$B_DEV" ] && [ "$B_DEVID" -lt "$B_DEV" ]; then
    pass "an explicit APPLE_SIGNING_IDENTITY is tried before the dev identity"
else
    fail "the dev identity is not strictly a fallback (devid=$B_DEVID dev=$B_DEV)"
fi
# Release mode asserts APPLE_SIGNING_IDENTITY up front and refuses again at the
# DMG step, so a self-signed certificate can never carry a release.
if grep -q 'release mode requires signing but APPLE_SIGNING_IDENTITY is not set' "$BUILD_DMG"; then
    pass "release mode still refuses when no Developer ID is configured"
else
    fail "the release-mode signing refusal is gone"
fi
# Notarization must stay keyed on APPLE_SIGNING_IDENTITY, not on "the bundle was
# signed": Apple would reject a self-signed submission, and the local build has
# no business talking to the notary service at all.
NOTARIZE_GATE="$(grep -n 'step "Codesigning DMG + notarizing"' "$BUILD_DMG" | cut -d: -f1 | head -1)"
if [ -n "$NOTARIZE_GATE" ] \
   && sed -n "$((NOTARIZE_GATE - 1))p" "$BUILD_DMG" | grep -q 'APPLE_SIGNING_IDENTITY'; then
    pass "notarization is still gated on APPLE_SIGNING_IDENTITY alone"
else
    fail "the notarize block is no longer gated on APPLE_SIGNING_IDENTITY"
fi
if grep -q 'release mode requires \.app notarization' "$BUILD_DMG"; then
    pass "release mode refuses instead of silently skipping .app notarization"
else
    fail "the release-mode .app notarization refusal is missing"
fi
# Configured-but-invalid API key credentials must fail fast in both local signed
# builds and release builds, at both .app and DMG notarization gates.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if [ "$(grep -Fc 'App Store Connect API key is not ready: $(notarize_missing_summary)' "$BUILD_DMG")" -ge 2 ]; then
    pass "both .app and DMG notarization gates reject a broken API key in signed builds"
else
    fail "expected both .app and DMG notarization gates to reject a broken API key"
fi
# notarytool_run runs inside command substitutions during retryable polls, so a
# broken API key must return 1 with stderr output and never call die or xcrun.
NOTARY_RUN_FN="$(awk '/^notarytool_run\(\) \{$/,/^\}$/' "$BUILD_DMG")"
NOTARY_SUMMARY_FN="$(awk '/^notarize_missing_summary\(\) \{$/,/^\}$/' "$BUILD_DMG")"
out="$(bash -c '
    set -Eeuo pipefail
    err_fired=0
    trap "err_fired=1" ERR
    source "$1"
    die() { echo "DIE_CALLED:$*" >&2; exit 99; }
    xcrun() { echo "XCRUN_CALLED:$*" >&2; exit 98; }
    eval "$2"
    eval "$3"
    export APPLE_API_KEY_PATH="/nonexistent/missing.p8"
    export APPLE_API_KEY_ID="KEY123"
    export APPLE_ID="user@example.com"
    export APPLE_PASSWORD="secret"
    export APPLE_TEAM_ID="TEAM123"
    errfile="$(mktemp)"
    if res="$(notarytool_run info fake-id 2>"$errfile")"; then
        echo "UNEXPECTED_OK"
        rm -f "$errfile"
        exit 1
    fi
    err="$(cat "$errfile")"
    rm -f "$errfile"
    printf "ERR_FIRED=%s\nSTDERR=%s\n" "$err_fired" "$err"
' _ "$PROJECT_DIR/scripts/lib/release_notarize.sh" "$NOTARY_SUMMARY_FN" "$NOTARY_RUN_FN" 2>&1)"
rc=$?
if [ $rc -eq 0 ] \
   && grep -q '^ERR_FIRED=0$' <<<"$out" \
   && grep -q 'App Store Connect API key is not ready:.*readable, non-empty' <<<"$out" \
   && ! grep -q 'DIE_CALLED\|XCRUN_CALLED' <<<"$out"; then
    pass "notarytool_run returns non-zero with stderr on broken API key without die, ERR trap, or Apple ID fallback"
else
    fail "notarytool_run misbehaved on broken API key (rc=$rc): $out"
fi
# The hardened runtime + secure timestamp are required for notarization and
# deliberately NOT used for the self-signed identity (no team for library
# validation to match; ~200 network round trips for a cert nobody trusts).
if printf '%s\n' "$SIGN_BLOCK" | grep -q 'APPLE_SIGNING_IDENTITY" --options runtime --timestamp'; then
    pass "the Developer ID path keeps --options runtime --timestamp"
else
    fail "the Developer ID path lost the flags notarization requires"
fi
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
DEV_SIGN_CALL="$(printf '%s\n' "$SIGN_BLOCK" | grep -A1 'sign_app_bundle "\$APP_PATH" "\$LUCIDOS_SIGNING_IDENTITY"')"
if printf '%s\n' "$DEV_SIGN_CALL" | grep -q -- '--timestamp=none' \
   && ! printf '%s\n' "$DEV_SIGN_CALL" | grep -q -- '--options runtime'; then
    pass "the dev-identity path uses neither the hardened runtime nor a timestamp"
else
    fail "the dev-identity sign call does not match the documented decision: $DEV_SIGN_CALL"
fi
# The repack follows whichever identity signed, so a dev-signed .app never sits
# next to a tarball holding the unsigned one.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if grep -q 'if \[ -n "\$BUNDLE_SIGNED_WITH" \]; then' "$BUILD_DMG"; then
    pass "the repack is gated on the bundle having been signed, either way"
else
    fail "the repack gate does not follow the signing branch"
fi

# ── The capture capabilities ─────────────────────────────────────────────────
# The composer's Camera item and its call toggle both call getUserMedia in the
# WKWebView. wry grants the WebKit-level permission itself, so what decides is
# macOS TCC, and each device needs BOTH halves: a usage string, without which
# there is no consent prompt and getUserMedia never settles, and an entitlement,
# without which the hardened runtime the release path signs with denies the
# device whatever Info.plist says. The camera shipped with neither. The real
# proof is a build's readback assertions; these keep the wiring that feeds them
# from being quietly undone.
#
# Each key is matched as a <key> element, so prose about one is never read as
# the key itself. Add a pair here only in the change that starts using it: an
# entitlement with no capture site behind it widens what the app may do for
# nothing.
echo ""
echo "test: the packaged app claims both capture devices, and only the outer .app does"
ENT_PLIST="$PROJECT_DIR/crates/lucidos-app/Entitlements.plist"
INFO_PLIST="$PROJECT_DIR/crates/lucidos-app/Info.plist"
for capability in \
    'camera:com.apple.security.device.camera:NSCameraUsageDescription' \
    'microphone:com.apple.security.device.audio-input:NSMicrophoneUsageDescription'
do
    device="${capability%%:*}"
    rest="${capability#*:}"
    entitlement="${rest%%:*}"
    usage_key="${rest#*:}"
    if grep -q "<key>$entitlement</key>" "$ENT_PLIST" 2>/dev/null; then
        pass "Entitlements.plist claims the $device"
    else
        fail "no $device entitlement ($entitlement) in $ENT_PLIST"
    fi
    if grep -q "<key>$usage_key</key>" "$INFO_PLIST" 2>/dev/null; then
        pass "Info.plist carries the $device consent-prompt string"
    else
        fail "no $usage_key in $INFO_PLIST"
    fi
done
if command -v plutil >/dev/null 2>&1; then
    if plutil -lint "$ENT_PLIST" >/dev/null 2>&1 && plutil -lint "$INFO_PLIST" >/dev/null 2>&1; then
        pass "both plists parse"
    else
        fail "a plist does not parse (plutil -lint)"
    fi
fi
# plutil is NOT a sufficient parse check for an entitlements file. codesign
# hands it to AMFIUnserializeXML, a stricter XML parser that rejects a double
# hyphen inside a comment (XML forbids it) and dies with "syntax error near
# line N". plutil lints the same bytes as OK, so the file looks fine right up
# until a signing run fails minutes into a release build. This is what broke
# the v0.27.0 Phase A: prose naming codesign flags by their hyphenated names.
ENT_COMMENT="$(awk '/<!--/{f=1} f{print} /-->/{f=0}' "$ENT_PLIST" \
    | sed -e 's/<!--//' -e 's/-->//')"
if printf '%s\n' "$ENT_COMMENT" | grep -q -- '--'; then
    fail "$ENT_PLIST has a double hyphen inside a comment; AMFIUnserializeXML will reject it at codesign time"
else
    pass "no double hyphen inside the entitlements comment (AMFI-parseable)"
fi
# A plain `cargo tauri build` that DOES sign must claim the same thing, or the
# two signing paths disagree about what the app may do.
if grep -q '"entitlements": "Entitlements.plist"' "$PROJECT_DIR/crates/lucidos-app/tauri.conf.json"; then
    pass "tauri.conf.json points bundle.macOS.entitlements at the same file"
else
    fail "tauri.conf.json does not carry the entitlements file"
fi
# Placement: on the outer .app codesign, never in the array the ~200 loose
# Mach-O files are signed with (least privilege, and --deep has no nested
# bundle to propagate to anyway).
SIGN_FN="$(awk '/^sign_app_bundle\(\) \{$/,/^\}$/' "$BUILD_DMG")"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
LOOP_SIGN="$(printf '%s\n' "$SIGN_FN" | grep -- '--sign "\$identity" "\$path"')"
APP_SIGN="$(printf '%s\n' "$SIGN_FN" | grep -A2 'codesign --force --deep')"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$APP_SIGN" | grep -q -- '--entitlements "\$APP_ENTITLEMENTS"'; then
    pass "the outer .app is signed with the entitlements file"
else
    fail "the outer .app codesign no longer passes --entitlements"
fi
# The loop carries entitlements for exactly one file. Everything else in it must
# stay bare, so the check is on what supplies them: a `per_file` array that only
# the engine's basename fills. A literal `--entitlements` on the codesign line
# would mean all ~200 files got them.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$LOOP_SIGN" | grep -q -- '--entitlements'; then
    fail "the per-file signing loop passes entitlements unconditionally: $LOOP_SIGN"
else
    pass "the signing loop takes its entitlements from the per-file array alone"
fi
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$SIGN_FN" | grep -q 'basename "\$path")" = "\$JIT_EXECUTABLE"'; then
    pass "the per-file array is gated on an exact basename match"
else
    fail "the engine's entitlements are no longer selected by exact filename"
fi
# Fail closed on a missing file: signing without it is precisely the state that
# shipped, and it looks identical to a good build from the outside.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$SIGN_FN" | grep -q 'expected entitlements at \$APP_ENTITLEMENTS'; then
    pass "a missing entitlements file kills the build"
else
    fail "sign_app_bundle no longer refuses a missing entitlements file"
fi
# Both halves of both devices are read back OFF THE ARTIFACT, so an upstream
# loss (a dropped Tauri plist merge, an entitlements file that parsed to
# nothing) fails the build rather than shipping.
if printf '%s\n' "$SIGN_FN" | grep -q 'codesign -d --entitlements -' \
   && printf '%s\n' "$SIGN_FN" | grep -q 'plutil -extract NSCameraUsageDescription' \
   && printf '%s\n' "$SIGN_FN" | grep -q 'com.apple.security.device.audio-input' \
   && printf '%s\n' "$SIGN_FN" | grep -q 'plutil -extract NSMicrophoneUsageDescription'; then
    pass "the signed bundle is re-read for every capture half"
else
    fail "sign_app_bundle no longer verifies the camera and microphone halves off the artifact"
fi

# ── The engine may execute the code it compiles ──────────────────────────────
# The engine embeds wasmtime and compiles a signer module on the proxy auth
# path. It is a separate process, so the outer .app entitlements never reach it,
# and under the hardened runtime macOS SIGKILLed it the moment it called
# compiled code. That shipped in 2026.08.28.0 and crashed the engine once per
# turn. These keep the wiring that fixes it; the build's own selftest is the
# real proof.
echo ""
echo "test: the bundled engine is allowed to run its own compiled code"
ENGINE_ENT_PLIST="$PROJECT_DIR/crates/lucidos-app/EngineEntitlements.plist"
EXEC_MEMORY_KEY="com.apple.security.cs.allow-unsigned-executable-memory"
if grep -q "$EXEC_MEMORY_KEY" "$ENGINE_ENT_PLIST" 2>/dev/null; then
    pass "EngineEntitlements.plist lets the engine execute compiled code"
else
    fail "no $EXEC_MEMORY_KEY in $ENGINE_ENT_PLIST"
fi
# allow-jit is NOT a milder version of the key above and must not be swapped in
# for it. It covers MAP_JIT mappings, which wasmtime never asks for: measured
# under a Developer ID signature, allow-jit alone still dies with SIGKILL.
# Matched as a <key> element so the comment explaining its absence is not read
# as the key itself.
if grep -q '<key>com.apple.security.cs.allow-jit</key>' "$ENGINE_ENT_PLIST" 2>/dev/null; then
    fail "$ENGINE_ENT_PLIST claims allow-jit, which is measured not to work here"
else
    pass "no allow-jit (it does not cover wasmtime's mappings)"
fi
# Least privilege in the other direction: the app process runs no Wasm.
if grep -q 'com.apple.security.cs.allow-' "$ENT_PLIST" 2>/dev/null; then
    fail "$ENT_PLIST claims a code-execution entitlement; it belongs on the engine"
else
    pass "the outer .app claims no code-execution entitlement"
fi
# Same AMFI parser trap as the sibling plist above, and the same consequence:
# invisible until a signing run dies minutes into a release build.
ENGINE_ENT_COMMENT="$(awk '/<!--/{f=1} f{print} /-->/{f=0}' "$ENGINE_ENT_PLIST" \
    | sed -e 's/<!--//' -e 's/-->//')"
if printf '%s\n' "$ENGINE_ENT_COMMENT" | grep -q -- '--'; then
    fail "$ENGINE_ENT_PLIST has a double hyphen inside a comment; AMFI will reject it"
else
    pass "no double hyphen inside the engine entitlements comment"
fi
if command -v plutil >/dev/null 2>&1; then
    if plutil -lint "$ENGINE_ENT_PLIST" >/dev/null 2>&1; then
        pass "the engine entitlements plist parses"
    else
        fail "$ENGINE_ENT_PLIST does not parse (plutil -lint)"
    fi
fi
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$SIGN_FN" | grep -q 'expected entitlements at \$ENGINE_ENTITLEMENTS'; then
    pass "a missing engine entitlements file kills the build"
else
    fail "sign_app_bundle no longer refuses a missing engine entitlements file"
fi
# The readback names the plist a future reader has to edit. The selftest below
# is what proves the kernel agreed.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$SIGN_FN" | grep -q 'codesign -d --entitlements - "\$resources/\$JIT_EXECUTABLE"'; then
    pass "the signed engine is re-read for its entitlement"
else
    fail "sign_app_bundle no longer verifies the engine entitlement off the artifact"
fi
# The gate that cannot pass while the app still crashes. A static entitlement
# check reports what the plist asked for; only running the signed bytes reports
# what macOS allowed.
if printf '%s\n' "$SIGN_FN" | grep -q -- '--wasm-selftest'; then
    pass "the build runs the engine's wasm selftest"
else
    fail "sign_app_bundle no longer runs --wasm-selftest against the signed engine"
fi
# Ordering, and it is the finding this test exists for. The selftest must run
# on the bytes the function hands back, so it goes AFTER every step that can
# write to the engine file, the outer .app codesign included. Run earlier it
# proves the kernel accepted an intermediate artifact, which is a weaker claim
# than the one the gate makes.
L_SELFTEST="$(printf '%s\n' "$SIGN_FN" | grep -n -- '--wasm-selftest' | cut -d: -f1 | tail -1)"
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
L_LOOP="$(printf '%s\n' "$SIGN_FN" | grep -n -- '--sign "\$identity" "\$path"' | cut -d: -f1 | head -1)"
L_APPSIGN="$(printf '%s\n' "$SIGN_FN" | grep -n 'codesign --force --deep' | cut -d: -f1 | head -1)"
if [ -n "$L_SELFTEST" ] && [ -n "$L_LOOP" ] && [ -n "$L_APPSIGN" ] \
   && [ "$L_LOOP" -lt "$L_SELFTEST" ] && [ "$L_APPSIGN" -lt "$L_SELFTEST" ]; then
    pass "the selftest runs after every step that can rewrite the engine binary"
else
    fail "the selftest does not run after the .app codesign; it would test an intermediate artifact"
fi
# A SIGKILL prints nothing and shows up only as a status over 128, which is the
# exact shape of the defect. Reading `$?` after an `if !` would report 0.
# shellcheck disable=SC2016 # matching the literal source text, not expanding it
if printf '%s\n' "$SIGN_FN" | grep -q 'selftest_rc=\$?'; then
    pass "the selftest's real exit status is captured, signal included"
else
    fail "sign_app_bundle no longer captures the selftest exit status"
fi
# The flag must settle before the engine builds anything, or a packaging gate
# would need a database to answer.
ENGINE_MAIN="$PROJECT_DIR/crates/lucidos-engine-bin/src/main.rs"
L_FLAG="$(grep -n -- '--wasm-selftest' "$ENGINE_MAIN" | cut -d: -f1 | head -1)"
L_RUN="$(grep -n 'block_on(run())' "$ENGINE_MAIN" | cut -d: -f1 | head -1)"
if [ -n "$L_FLAG" ] && [ -n "$L_RUN" ] && [ "$L_FLAG" -lt "$L_RUN" ]; then
    pass "the engine answers --wasm-selftest before it constructs anything"
else
    fail "--wasm-selftest is not an early exit in $ENGINE_MAIN"
fi

echo ""
echo "build_dmg: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
