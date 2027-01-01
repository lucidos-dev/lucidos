#!/usr/bin/env bash
# Tests for scripts/sync-installer-libs.sh, which inlines scripts/lib into the
# two front doors. Each case runs against a throwaway fixture tree.
# Run: ./scripts/lib/sync_installer_libs_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
SYNC="$PROJECT_DIR/scripts/sync-installer-libs.sh"

PASS=0
FAIL=0
fail() { echo "  FAIL: $*"; FAIL=$((FAIL+1)); }
pass() { echo "  ok:   $*"; PASS=$((PASS+1)); }

# new_fixture: a tree with one lib and two front doors holding empty blocks.
new_fixture() {
    local root
    root="$(mktemp -d)"
    mkdir -p "$root/scripts/lib"
    printf '#!/usr/bin/env bash\ngreet() { echo hi; }\n' > "$root/scripts/lib/greet.sh"
    printf '#!/usr/bin/env bash\nbefore\n# >>> inlined from scripts/lib/greet.sh\n# <<< inlined from scripts/lib/greet.sh\nafter\n' \
        > "$root/install.sh"
    cp "$root/install.sh" "$root/uninstall.sh"
    printf '%s' "$root"
}

echo "test: the real tree is in sync"
if "$SYNC" --check >/dev/null 2>&1; then
    pass "install.sh and uninstall.sh equal their libs"
else
    fail "the committed front doors drifted: run scripts/sync-installer-libs.sh"
fi

echo ""
echo "test: write fills each block byte for byte, and --check then passes"
root="$(new_fixture)"
"$SYNC" "$root" >/dev/null 2>&1
want="$(printf '#!/usr/bin/env bash\nbefore\n# >>> inlined from scripts/lib/greet.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)\n#!/usr/bin/env bash\ngreet() { echo hi; }\n# <<< inlined from scripts/lib/greet.sh\nafter')"
if [ "$(cat "$root/install.sh")" = "$want" ] && [ "$(cat "$root/uninstall.sh")" = "$want" ]; then
    pass "both front doors carry the lib between its markers"
else
    fail "unexpected render: $(cat "$root/install.sh")"
fi
if "$SYNC" --check "$root" >/dev/null 2>&1; then
    pass "--check passes right after a write"
else
    fail "--check failed on a freshly written tree"
fi

echo ""
echo "test: --check fails when a lib changes (I2)"
printf 'greet() { echo changed; }\n' >> "$root/scripts/lib/greet.sh"
before="$(cat "$root/install.sh")"
out="$("$SYNC" --check "$root" 2>&1)"; rc=$?
if [ $rc -ne 0 ] && printf '%s' "$out" | grep -q "DRIFT: install.sh"; then
    pass "--check names the drifted front door"
else
    fail "--check passed a drifted fixture (rc=$rc): $out"
fi
if [ "$(cat "$root/install.sh")" = "$before" ]; then
    pass "--check rewrote nothing"
else
    fail "--check modified the front door"
fi
rm -rf "$root"

echo ""
echo "test: an edit inside a block is drift too"
root="$(new_fixture)"
"$SYNC" "$root" >/dev/null 2>&1
sed 's/echo hi/echo patched/' "$root/uninstall.sh" > "$root/u.tmp" && cat "$root/u.tmp" > "$root/uninstall.sh"
if ! "$SYNC" --check "$root" >/dev/null 2>&1; then
    pass "a hand edit to an inlined block fails --check"
else
    fail "a hand edit to an inlined block passed --check"
fi
rm -rf "$root"

echo ""
echo "test: a lib that sources a file is refused (I3)"
# shellcheck disable=SC2016 # literal shell lines, written unexpanded into a fixture lib
for line in 'source "$(dirname "$0")/x.sh"' '. ./x.sh' '    . "$dir/x.sh"'; do
    root="$(new_fixture)"
    printf '%s\n' "$line" >> "$root/scripts/lib/greet.sh"
    out="$("$SYNC" "$root" 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && printf '%s' "$out" | grep -q "sources another file"; then
        pass "refused: $line"
    else
        fail "accepted a sourcing lib ($line, rc=$rc): $out"
    fi
    if grep -q 'greet()' "$root/install.sh"; then
        fail "a refused lib was still written into install.sh"
    fi
    rm -rf "$root"
done

echo ""
echo "test: malformed markers fail closed"
root="$(new_fixture)"
printf '# >>> inlined from scripts/lib/greet.sh\nno end\n' > "$root/install.sh"
if ! "$SYNC" --check "$root" >/dev/null 2>&1; then
    pass "an unclosed block fails"
else
    fail "an unclosed block passed"
fi
printf 'nothing inlined\n' > "$root/install.sh"
if ! "$SYNC" --check "$root" >/dev/null 2>&1; then
    pass "a front door with no block fails"
else
    fail "a front door with no block passed"
fi
printf '# >>> inlined from scripts/lib/missing.sh\n# <<< inlined from scripts/lib/missing.sh\n' > "$root/install.sh"
if ! "$SYNC" --check "$root" >/dev/null 2>&1; then
    pass "a block naming a missing lib fails"
else
    fail "a block naming a missing lib passed"
fi
rm -rf "$root"

echo ""
echo "sync_installer_libs: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
