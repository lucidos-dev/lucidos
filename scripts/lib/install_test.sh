#!/usr/bin/env bash
# Tests for install.sh (step 3 of docs/plans/2026-06-30-installer-step3-download-and-run.md)
# and its pure helper lib scripts/lib/install_common.sh. Coverage:
#   • PACKAGING: staging, Linux ELF closure, and headless tarball regressions.
#   • PURE helpers — sourced + asserted directly (triple→URL, version, runtime dir),
#     the same way stage_runtime_test.sh / headless_tarball_test.sh do.
#   • INTEGRATION — install.sh invoked as a subprocess in --no-launch mode against a
#     LOCALLY built tarball (--from-tarball) and a file:// "release" dir, so the FULL
#     download path (resolve → curl file:// → verify → extract) runs with NO network.
# Run: ./scripts/lib/install_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
INSTALL="$PROJECT_DIR/install.sh"

python3 "$SCRIPT_DIR/linux_dev_install_test.py" || exit 1

bash "$SCRIPT_DIR/stage_runtime_test.sh" || exit 1
python3 "$SCRIPT_DIR/stage_runtime_linux_test.py" || exit 1
python3 "$SCRIPT_DIR/stage_runtime_packaged_smoke_test.py" || exit 1
bash "$SCRIPT_DIR/headless_tarball_test.sh" || exit 1

# Sandbox env-as-flag inputs a live dev workspace exports (its engine carries
# LUCIDOS_TLS_CERT/KEY for https serving) so they can't leak into the installer
# subprocesses under test.
unset LUCIDOS_TLS_CERT LUCIDOS_TLS_KEY LUCIDOS_BIND LUCIDOS_GATEWAY_DATA

# Pure libs (release_staging for sha256, used by headless_tarball_emit to build the
# fake artifact; the rest are what install.sh + install_common share).
# shellcheck source=scripts/lib/release_staging.sh
source "$SCRIPT_DIR/release_staging.sh"
# shellcheck source=scripts/lib/headless_tarball.sh
source "$SCRIPT_DIR/headless_tarball.sh"
# shellcheck source=scripts/lib/stage_runtime.sh
source "$SCRIPT_DIR/stage_runtime.sh"
# shellcheck source=scripts/lib/install_common.sh
source "$SCRIPT_DIR/install_common.sh"

# install.sh records each install in the private subtree. Never the real one here.
LUCIDOS_PRIVATE_DIR="$(mktemp -d)/private"
export LUCIDOS_PRIVATE_DIR

PASS=0
FAIL=0
fail() { echo "  FAIL: $*"; FAIL=$((FAIL+1)); }
pass() { echo "  ok:   $*"; PASS=$((PASS+1)); }
has()  { case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac; }

VERSION="0.14.0"
TRIPLE="$(stage_runtime_host_triple)"   # the host triple — the artifact the download path resolves
STEM="lucidos-$VERSION-$TRIPLE"
NAMES=(lucidos-engine lucidos-gateway lucidos frontend postgres sdk system-knowhow system-widgets)

# A fake runtime tree shaped like the staged 8-resource bundle (three "binaries",
# three static dirs, a relocatable-PG-like nested tree) — same shape as
# headless_tarball_test.sh / stage_runtime_test.sh.
new_resources() {
    local dir; dir="$(mktemp -d)"
    # Executable SCRIPT fakes, not bare text: finish_install runs the extracted
    # gateway once (`lucidos-gateway --build-id`, the execution smoke that catches
    # a too-old glibc at install time), so the fake must execute and answer —
    # same shape as service_test.sh's fakes.
    printf '#!/bin/sh\necho engine\n'        > "$dir/lucidos-engine"
    printf '#!/bin/sh\necho fake-build-id\n' > "$dir/lucidos-gateway"
    printf '#!/bin/sh\necho cli\n'           > "$dir/lucidos"
    chmod +x "$dir/lucidos-engine" "$dir/lucidos-gateway" "$dir/lucidos"
    mkdir -p "$dir/frontend" && printf '<html>\n' > "$dir/frontend/index.html"
    mkdir -p "$dir/sdk"      && printf 'sdk\n'     > "$dir/sdk/sdk.js"
    mkdir -p "$dir/system-knowhow" && printf '# glossary\n' > "$dir/system-knowhow/glossary.md"
    mkdir -p "$dir/system-widgets/lucidos-sound-player" && printf '{}\n' > "$dir/system-widgets/lucidos-sound-player/manifest.json"
    mkdir -p "$dir/postgres/bin" "$dir/postgres/lib"
    printf 'postgres\n' > "$dir/postgres/bin/postgres"; chmod +x "$dir/postgres/bin/postgres"
    printf 'libpq\n'    > "$dir/postgres/lib/libpq.5"
    printf '%s' "$dir"
}

# Build lucidos-<version>-<triple>.tar.gz + .sha256 into a fresh dir; echo the dir.
new_release_dir() {
    local res out
    res="$(new_resources)"
    out="$(mktemp -d)"
    headless_tarball_emit "$res" "$out" "$VERSION" "$TRIPLE" "${NAMES[@]}" >/dev/null \
        || { echo "ERROR: could not build fake tarball" >&2; return 1; }
    rm -rf "$res"
    printf '%s' "$out"
}

# ── PURE: URL + version + dir helpers (no divergent mapping) ──────────────────
echo "test: install_default_base_url targets the GitHub Releases path for v<version>"
got="$(install_default_base_url "$VERSION")"
want="https://github.com/lucidos-dev/lucidos/releases/download/v$VERSION"
if [ "$got" = "$want" ]; then pass "default base url = $got"; else fail "base url wrong: $got"; fi

echo ""
echo "test: install_tarball_url = <base>/<stem>.tar.gz and matches headless_tarball_stem"
base="https://example.test/dl"
got="$(install_tarball_url "$base" "$VERSION" "$TRIPLE")"
want="$base/$(headless_tarball_stem "$VERSION" "$TRIPLE").tar.gz"
if [ "$got" = "$want" ]; then pass "tarball url = $got"; else fail "tarball url wrong: $got (want $want)"; fi
# A trailing slash on the base must not double up.
got2="$(install_tarball_url "$base/" "$VERSION" "$TRIPLE")"
if [ "$got2" = "$want" ]; then pass "trailing slash on base tolerated"; else fail "trailing slash not handled: $got2"; fi

echo ""
echo "test: install_stem_version undoes headless_tarball_stem for every published triple"
for triple in aarch64-apple-darwin x86_64-apple-darwin x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
    for v in "$VERSION" "$VERSION-rc.1"; do
        got="$(install_stem_version "$(headless_tarball_stem "$v" "$triple")")"
        if [ "$got" = "$v" ]; then pass "$v from $triple"; else fail "stem version wrong for $triple: $got (want $v)"; fi
    done
done

echo ""
echo "test: install_checksum_url is the tarball url + .sha256"
got="$(install_checksum_url "$base" "$VERSION" "$TRIPLE")"
want="$(install_tarball_url "$base" "$VERSION" "$TRIPLE").sha256"
if [ "$got" = "$want" ]; then pass "checksum url = $got"; else fail "checksum url wrong: $got"; fi

echo ""
echo "test: install_resolve_version precedence (override > RELEASE file > default)"
if [ "$(install_resolve_version "9.9.9" "" "0.0.0")" = "9.9.9" ]; then pass "override wins"; else fail "override ignored"; fi
rel="$(mktemp)"; printf '0.77.0\n' > "$rel"
if [ "$(install_resolve_version "" "$rel" "0.0.0")" = "0.77.0" ]; then pass "RELEASE file used + trimmed"; else fail "RELEASE file ignored"; fi
if [ "$(install_resolve_version "" "/no/such/RELEASE" "0.0.0")" = "0.0.0" ]; then pass "falls back to default"; else fail "default fallback wrong"; fi
if [ "$(install_resolve_version "1.2.3" "$rel" "0.0.0")" = "1.2.3" ]; then pass "override beats RELEASE file"; else fail "override should beat RELEASE"; fi
rm -f "$rel"

echo ""
echo "test: install.sh's baked LUCIDOS_DEFAULT_VERSION equals the repo-root RELEASE"
# The DEFAULT branch above is the one the PUBLIC one-liner takes: piped through sh
# there is no checkout, so no RELEASE file sits next to the script and every
# `curl … | sh` install downloads whatever this constant says. Drifted, it 404s
# (0.14.0 shipped no headless tarball) rather than installing something merely old.
# release.sh rewrites the line when it bumps RELEASE; this catches a hand-edit — or
# a removed substitution — that pulls the two apart.
baked="$(sed -n 's/^LUCIDOS_DEFAULT_VERSION="\([^"]*\)".*/\1/p' "$INSTALL" | head -1)"
release_version="$(tr -d '[:space:]' < "$PROJECT_DIR/RELEASE" 2>/dev/null)"
if [ -z "$baked" ]; then
    fail "install.sh has no ^LUCIDOS_DEFAULT_VERSION=\"…\" assignment to parse"
elif [ "$baked" = "$release_version" ]; then
    pass "baked default = RELEASE = $baked"
else
    fail "install.sh LUCIDOS_DEFAULT_VERSION='$baked' != RELEASE '$release_version' — a piped 'curl | sh' install would fetch the wrong version"
fi

echo ""
echo "test: the dash re-exec pins the version it was piped with"
# REGRESSION (clean-machine smoke, 2026-07-28): on Debian/Ubuntu /bin/sh is dash,
# so `curl … | sh` re-fetches the installer from LUCIDOS_INSTALL_URL and execs
# THAT under bash. The re-fetched copy used to re-resolve its own baked default,
# so a user who piped lucidos.dev's current installer actually installed whatever
# older version happened to be baked into github main. The guard must carry its
# resolved version across the re-exec. Exercised against install.sh's REAL guard
# text, extracted verbatim, with curl+bash stubbed out.
GUARD_DIR="$(mktemp -d)"
# Extract from the baked-version constant through the guard's closing `fi`.
awk '/^LUCIDOS_DEFAULT_VERSION=/{on=1} on{print} on && /^fi$/{exit}' "$INSTALL" > "$GUARD_DIR/guard.sh"
if ! grep -q 'exec bash -s' "$GUARD_DIR/guard.sh"; then
    fail "could not extract the re-exec guard from install.sh (shape changed)"
else
    cat > "$GUARD_DIR/curl" <<'SH'
#!/bin/sh
# Stand in for the re-fetch: the payload just reports what it inherited. The
# leading shebang is load-bearing, not decoration: the guard sniffs for it
# before exec'ing (a soft-404 origin returns its landing page at status 200),
# so a stub without one is refused exactly like HTML would be.
printf '#!/usr/bin/env bash\necho "SEEN=${LUCIDOS_VERSION:-unset}"\n'
SH
    chmod +x "$GUARD_DIR/curl"
    baked_now="$(sed -n 's/^LUCIDOS_DEFAULT_VERSION="\([^"]*\)".*/\1/p' "$INSTALL" | head -1)"
    # `unset BASH_VERSION` + sourcing with $0 not a readable file = the piped-dash path.
    out="$(PATH="$GUARD_DIR:$PATH" sh -c 'unset BASH_VERSION; . '"$GUARD_DIR"'/guard.sh' 2>&1 || true)"
    if [ "$out" = "SEEN=$baked_now" ]; then
        pass "piped re-exec carries the version across ($out)"
    else
        fail "piped re-exec did not pin the version: got '$out', want 'SEEN=$baked_now'"
    fi
    # The default re-fetch URL pins the release tag matching LUCIDOS_DEFAULT_VERSION
    # so a piped tag run cannot fall back to an older copy on main before main advances.
    cat > "$GUARD_DIR/curl" <<'SH'
#!/bin/sh
last=""
for arg in "$@"; do last="$arg"; done
printf '#!/usr/bin/env bash\necho "FETCHED=%s"\n' "$last"
SH
    chmod +x "$GUARD_DIR/curl"
    want_url="https://raw.githubusercontent.com/lucidos-dev/lucidos/v$baked_now/install.sh"
    out="$(PATH="$GUARD_DIR:$PATH" sh -c 'unset BASH_VERSION; . '"$GUARD_DIR"'/guard.sh' 2>&1 || true)"
    if [ "$out" = "FETCHED=$want_url" ]; then
        pass "piped re-exec fetches the tag matching LUCIDOS_DEFAULT_VERSION ($want_url)"
    else
        fail "piped re-exec fetched wrong URL: got '$out', want 'FETCHED=$want_url'"
    fi
    cat > "$GUARD_DIR/curl" <<'SH'
#!/bin/sh
printf '#!/usr/bin/env bash\necho "SEEN=${LUCIDOS_VERSION:-unset}"\n'
SH
    chmod +x "$GUARD_DIR/curl"
    # An explicit LUCIDOS_VERSION must still win over the baked default.
    out="$(PATH="$GUARD_DIR:$PATH" LUCIDOS_VERSION=1.2.3 sh -c 'unset BASH_VERSION; . '"$GUARD_DIR"'/guard.sh' 2>&1 || true)"
    if [ "$out" = "SEEN=1.2.3" ]; then
        pass "explicit LUCIDOS_VERSION still beats the baked default"
    else
        fail "explicit LUCIDOS_VERSION lost across the re-exec: $out"
    fi
    # A payload as large as the real installer must survive the re-exec. Linux
    # caps one exec argument at 128 KiB, which `bash -c "$payload"` exceeded
    # once the libs were inlined. Arguments must still arrive as "$@".
    {
        printf '#!/usr/bin/env bash\n'
        awk -v n="$(wc -c < "$INSTALL")" 'BEGIN { for (i = 0; i < n; i += 80) printf "#%079d\n", 0 }'
        printf 'echo "ARGS=$*"\n'
    } > "$GUARD_DIR/big-payload.sh"
    cat > "$GUARD_DIR/curl" <<SH
#!/bin/sh
cat "$GUARD_DIR/big-payload.sh"
SH
    chmod +x "$GUARD_DIR/curl"
    out="$(PATH="$GUARD_DIR:$PATH" sh -c 'unset BASH_VERSION; g=$1; shift; . "$g"' piped "$GUARD_DIR/guard.sh" --name demo 2>&1 || true)"
    if [ "$out" = "ARGS=--name demo" ]; then
        pass "an installer-sized payload re-execs and keeps its arguments"
    else
        fail "an installer-sized payload did not survive the re-exec: $(printf '%s' "$out" | head -c 300)"
    fi
    # Soft-404 on the installer ITSELF. The lib sniff cannot help here: this runs
    # before a single lib is fetched, and the payload goes to `exec bash -s`.
    cat > "$GUARD_DIR/curl" <<'SH'
#!/bin/sh
printf '<!DOCTYPE html>\n<html><head><title>Lucidos</title></head></html>\n'
SH
    chmod +x "$GUARD_DIR/curl"
    out="$(PATH="$GUARD_DIR:$PATH" sh -c 'unset BASH_VERSION; . '"$GUARD_DIR"'/guard.sh' 2>&1 || true)"
    if echo "$out" | grep -q "did not return a shell script" \
       && ! echo "$out" | grep -qiE "syntax error|unexpected token"; then
        pass "an HTML re-fetch is refused before it reaches exec bash -s"
    else
        fail "expected the re-exec guard to refuse an HTML payload: $out"
    fi
fi
rm -rf "$GUARD_DIR"

echo ""
echo "test: install_runtime_dir = <prefix>/runtime/<stem>"
got="$(install_runtime_dir "/opt/x" "$VERSION" "$TRIPLE")"
if [ "$got" = "/opt/x/runtime/$STEM" ]; then pass "runtime dir = $got"; else fail "runtime dir wrong: $got"; fi

echo ""
echo "test: install_ca_bundle_candidates lists the bundles rustls-native-certs reads"
got="$(install_ca_bundle_candidates)"
if echo "$got" | grep -qx '/etc/ssl/certs/ca-certificates.crt'; then pass "Debian/Ubuntu bundle listed"; else fail "Debian bundle missing: $got"; fi
if echo "$got" | grep -qx '/etc/pki/tls/certs/ca-bundle.crt'; then pass "Fedora/RHEL bundle listed"; else fail "RHEL bundle missing: $got"; fi

# ── PURE: the piped-install scope stays in the bash-3.2 posix subset ──────────
# REGRESSION (production macOS, 2026-09-16): the advertised
# `curl -fsSL https://lucidos.dev/install.sh | sh` died with
# `line 570: syntax error near unexpected token '<'` and exit 2, over a
# `done < <(service_desktop_app_present …)` in report_coexisting_app.
#
# Linux never saw it. There /bin/sh is dash, BASH_VERSION is empty, and
# install.sh's re-exec guard re-fetches the script under bash. On macOS
# /bin/sh IS bash 3.2, so the guard deliberately does not fire and these files
# must survive bash 3.2 in posix mode. Nothing enforced that until this check.
echo ""
echo "test: install.sh and uninstall.sh, inlined libs included, stay bash-3.2 clean"

# What a piped install actually runs: the two front doors, which carry every
# helper lib inline (scripts/sync-installer-libs.sh). The build and release
# libs are out of scope on purpose: they only ever run under a real bash,
# where their bash 4 features are correct.
POSIX_SCOPE=("$INSTALL" "$PROJECT_DIR/uninstall.sh")
for f in "${POSIX_SCOPE[@]}"; do
    if grep -q '^# >>> inlined from scripts/lib/' "$f"; then
        pass "$(basename "$f") carries its libs inline, so the scan covers them"
    else
        fail "$(basename "$f") has no inlined lib block, so the scan would miss its libs"
    fi
done

# Constructs bash 3.2 cannot run, as one ERE. This scan sits BESIDE the parse
# check below because most of them are invisible to any `-n`: the bash 4
# builtins and ${x^^} parse cleanly on every bash and fail only at RUN time on
# 3.2, half way through an install. Process substitution needs the scan too,
# since bash 5 in posix mode still ACCEPTS what bash 3.2 rejects, so a Linux
# runner's parse check stays green over the very line that broke production.
#
# Here-strings (<<<) are deliberately absent, and so are arrays: bash has had
# both since 3.2 or earlier, so they run fine. Probe a construct against a real
# bash 3.2 before widening this, rather than banning it on a guess.
BASH32_FORBIDDEN='[<>]\(|(mapfile|readarray)[[:space:]]|declare[[:space:]]+-[A-Za-z]*A|local[[:space:]]+-[A-Za-z]*n[[:space:]]|[$]\{[A-Za-z_][A-Za-z0-9_]*(\[[^]}]*\])?(\^\^?|,,?)\}'

# posix_subset_hits <file>…: "<file>:<line>:<text>" per offending line. Empty
# means clean, which is exactly why the fixture below exists: a regex that
# quietly stops matching anything looks identical to a clean tree.
#
# Whole-line comments are dropped, because a comment naming a banned construct
# is documentation rather than a use, and the fix in install.sh is exactly that.
# -H forces the filename even for one file, so the filter has one shape.
posix_subset_hits() {
    grep -HnE "$BASH32_FORBIDDEN" "$@" | grep -vE ':[0-9]+:[[:space:]]*#' || true
}

hits="$(posix_subset_hits "${POSIX_SCOPE[@]}")"
if [ -z "$hits" ]; then
    pass "no construct bash 3.2 rejects, across ${#POSIX_SCOPE[@]} files"
else
    fail "macOS /bin/sh is bash 3.2 and cannot run these:
$hits"
fi

# Positive proof the scan still bites. Every line of the fixture is bad and
# exercises exactly one alternative, so the count must come back whole.
BADDIR="$(mktemp -d)"
cat > "$BADDIR/bad.sh" <<'SH'
while read -r l; do :; done < <(echo hi)
diff <(echo a) <(echo b)
tee >(cat) </dev/null
mapfile -t arr < /etc/hosts
readarray -t arr < /etc/hosts
declare -A map
local -n ref=$1
echo "${name^^}"
echo "${name,,}"
SH
bad_total="$(grep -c . "$BADDIR/bad.sh")"
bad_flagged="$(posix_subset_hits "$BADDIR/bad.sh" | grep -c . || true)"
if [ "$bad_flagged" = "$bad_total" ]; then
    pass "the scan flags all $bad_total known-bad constructs"
else
    fail "the scan flagged $bad_flagged of $bad_total known-bad lines:
$(posix_subset_hits "$BADDIR/bad.sh")"
fi
rm -rf "$BADDIR"

# Second net, for anything the list above has not learned yet: parse each file
# under bash IN POSIX MODE, the way macOS runs it. /bin/sh there IS bash, which
# is the exact condition the re-exec guard tests, so use it when that holds.
# Elsewhere /bin/sh is dash, which would reject the arrays the guard re-execs to
# GET, so stand in with a `sh`-named symlink to bash (bash picks posix mode off
# argv[0]). That stand-in is weaker, and the scan above is why that is tolerable.
SHDIR="$(mktemp -d)"
posix_sh_bash="$(/bin/sh -c 'echo "${BASH_VERSION:-}"' 2>/dev/null)"
if [ -n "$posix_sh_bash" ]; then
    POSIX_SH=/bin/sh
else
    ln -s "${BASH:-$(command -v bash)}" "$SHDIR/sh"
    POSIX_SH="$SHDIR/sh"
    posix_sh_bash="$BASH_VERSION"
fi
echo "  (posix parse via $POSIX_SH, bash $posix_sh_bash)"
for f in "${POSIX_SCOPE[@]}"; do
    if err="$("$POSIX_SH" -n "$f" 2>&1)"; then
        pass "$(basename "$f") parses as sh"
    else
        fail "$(basename "$f") does not parse as sh: $err"
    fi
done
rm -rf "$SHDIR"

# ── INTEGRATION: --help + flag parsing ───────────────────────────────────────
echo ""
echo "test: --help documents the modes, flags, and env contract"
out="$(bash "$INSTALL" --help 2>&1)"
for token in --dev --source --from-tarball --version --base-url --prefix --force --no-launch \
             LUCIDOS_RELEASE_BASE_URL LUCIDOS_VERSION LUCIDOS_FORCE LUCIDOS_PREFIX; do
    if echo "$out" | grep -q -- "$token"; then pass "--help documents $token"; else fail "--help missing $token"; fi
done

echo ""
echo "test: unknown argument is rejected with a clear message"
out="$(bash "$INSTALL" --bogus 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "unknown argument"; then
    pass "unknown argument refused"
else
    fail "expected unknown-argument refusal (rc=$rc): $out"
fi

echo ""
echo "test: flags that need a value reject a missing one"
for flag in --from-tarball --version --base-url --prefix --port; do
    out="$(bash "$INSTALL" "$flag" 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -q "requires"; then
        pass "$flag without a value is refused"
    else
        fail "expected '$flag requires …' (rc=$rc): $out"
    fi
done

echo ""
echo "test: --from-tarball with a missing file fails clearly"
out="$(bash "$INSTALL" --from-tarball /no/such/file.tar.gz --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "not found"; then
    pass "missing --from-tarball file refused"
else
    fail "expected missing-file refusal (rc=$rc): $out"
fi

# ── INTEGRATION: --from-tarball install (checksum pass) ───────────────────────
echo ""
echo "test: --from-tarball extracts the 6 resources and verifies the sidecar"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"
out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
RUNTIME="$PREFIX/runtime/$STEM"
if [ $rc -eq 0 ]; then pass "--from-tarball exits 0"; else fail "--from-tarball failed (rc=$rc): $out"; fi
if echo "$out" | grep -qi "checksum verified"; then pass "checksum verified on the local path"; else fail "no checksum-verified line: $out"; fi
for n in "${NAMES[@]}"; do
    if [ -e "$RUNTIME/$n" ]; then pass "extracted $n"; else fail "missing $n under $RUNTIME"; fi
done
if [ -x "$RUNTIME/lucidos-gateway" ]; then pass "lucidos-gateway is executable"; else fail "gateway not executable"; fi
if [ -L "$PREFIX/runtime/current" ]; then pass "current symlink created"; else fail "current symlink missing"; fi
want_record="prefix=$(cd "$PREFIX" && pwd -P)
data=$PREFIX/default"
got_record="$(cat "$LUCIDOS_PRIVATE_DIR"/installs/* 2>&1)"
if [ "$got_record" = "$want_record" ]; then pass "recorded the install for the agent sandbox"; else fail "wrong install record: $got_record"; fi

echo ""
echo "test: --no-launch did NOT start anything (prints how to start)"
if echo "$out" | grep -qi "installed"; then pass "prints the installed banner"; else fail "no installed banner: $out"; fi

echo ""
echo "test: the --no-launch launch command carries the service's whole env contract"
# A hand-written copy drifted once: it lacked LUCIDOS_BOOT_WITHOUT_PROVIDER, so a
# fresh install launched that way refused to boot every engine.
contract_names="$(bash -c 'source "$1" && service_runtime_env_pairs /rt /data 1' _ \
    "$SCRIPT_DIR/service.sh" | sed 's/=.*//')"
if [ -n "$contract_names" ]; then pass "derived the env contract names"; else fail "derived no env contract names from service.sh"; fi
for name in $contract_names; do
    if echo "$out" | grep -q "$name="; then
        pass "launch command sets $name"
    else
        fail "launch command lacks $name: $out"
    fi
done

echo ""
echo "test: the --no-launch launch command survives a prefix with a space and a quote"
ODD_PREFIX="$(mktemp -d)/o'neil dir"
odd_out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$ODD_PREFIX" --no-launch 2>&1)"; rc=$?
# The command runs from the line after "launch directly:" up to "Then open:".
launch_cmd="$(printf '%s\n' "$odd_out" | sed -n '/launch directly:/,/Then open:/p' | sed '1d;$d')"
if [ $rc -eq 0 ] && [ -n "$launch_cmd" ] && bash -n -c "$launch_cmd" 2>/dev/null; then
    pass "launch command parses as shell"
else
    fail "launch command does not parse (rc=$rc): $odd_out"
fi
# Swap the program for a printer, so running the command shows what it would exec.
probe="$(bash -c "${launch_cmd%$'\n'*}"$'\n    printenv LUCIDOS_ENGINE_BIN' 2>&1)"
if [ "$probe" = "$ODD_PREFIX/runtime/$STEM/lucidos-engine" ]; then
    pass "env values keep the space and the quote"
else
    fail "LUCIDOS_ENGINE_BIN did not survive (got '$probe'): $launch_cmd"
fi
program="$(bash -c "printf '%s' ${launch_cmd##*$'\n'}" 2>&1)"
if [ "$program" = "$ODD_PREFIX/runtime/$STEM/lucidos-gateway" ] && [ -x "$program" ]; then
    pass "program path keeps the space and the quote"
else
    fail "program path did not survive (got '$program'): $launch_cmd"
fi

# ── INTEGRATION: idempotency (skip unless --force) ───────────────────────────
echo ""
echo "test: a second --from-tarball run is idempotent (no re-extract); --force re-extracts"
touch "$RUNTIME/.keep"
out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ -e "$RUNTIME/.keep" ] && echo "$out" | grep -qi "already installed"; then
    pass "second run skipped extraction (marker survived)"
else
    fail "expected an idempotent skip (rc=$rc, marker present=$([ -e "$RUNTIME/.keep" ] && echo y || echo n)): $out"
fi
out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch --force 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$RUNTIME/.keep" ] && [ -x "$RUNTIME/lucidos-gateway" ]; then
    pass "--force re-extracted (marker gone, runtime intact)"
else
    fail "expected --force to re-extract (rc=$rc, marker present=$([ -e "$RUNTIME/.keep" ] && echo y || echo n)): $out"
fi
rm -rf "$PREFIX"

# ── INTEGRATION: --force never leaves the SHARED runtime missing ─────────────
echo ""
echo "test: a --force re-extract keeps the shared runtime present the whole way"
# Every registered instance's service runs <prefix>/runtime/current/<binary>, so
# the old code's "rm -rf then untar" left those binaries gone for the length of
# the extract and a KeepAlive respawn inside that window failed. The extract now
# stages beside the live tree and swaps. Two things to hold: the tree is never
# absent on the happy path, and a swap that fails restores the previous one.
PREFIX="$(mktemp -d)"
RUNTIME="$PREFIX/runtime/$STEM"
bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch >/dev/null 2>&1
printf 'old\n' > "$RUNTIME/.generation"
out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch --force 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ -x "$RUNTIME/lucidos-gateway" ] && [ ! -e "$RUNTIME/.generation" ]; then
    pass "--force swapped in a fresh runtime"
else
    fail "expected a clean swap (rc=$rc): $out"
fi
# No staging or rollback residue is left under runtime/.
leftovers="$(find "$PREFIX/runtime" -maxdepth 1 -name '.staging-*' -o -maxdepth 1 -name '.previous-*' 2>/dev/null)"
if [ -z "$leftovers" ]; then pass "left no .staging-/.previous- residue"; else fail "residue: $leftovers"; fi
rm -rf "$PREFIX"

echo ""
echo "test: a --force whose swap cannot complete restores the previous runtime"
# The rollback arm. Forcing the failure needs care: making the runtime parent
# read-only fails the EARLIER `mkdir -p "$staging"`, so the run dies before it
# has moved anything and the test passes without reaching the rollback at all.
# Shim `mv` instead, and fail only the first move whose destination is the live
# runtime dir. That is the staging swap; the rollback move that follows has the
# same destination, so the shim is one-shot and lets it through.
PREFIX="$(mktemp -d)"
RUNTIME="$PREFIX/runtime/$STEM"
bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch >/dev/null 2>&1
printf 'original\n' > "$RUNTIME/.generation"
MVBIN="$(mktemp -d)"; MVFIRED="$MVBIN/fired"
# Quoted heredoc, and the three values arrive as env vars rather than being
# baked in: nothing in the shim body may expand HERE, and taking them from the
# environment says so without a suppression.
cat > "$MVBIN/mv" <<'MV_SHIM'
#!/bin/sh
last=""
for a in "$@"; do last="$a"; done
if [ "$last" = "$SHIM_TARGET" ] && [ ! -f "$SHIM_FIRED" ]; then
    : > "$SHIM_FIRED"
    exit 1
fi
exec "$SHIM_REAL_MV" "$@"
MV_SHIM
chmod +x "$MVBIN/mv"
# Resolve the real `mv` BEFORE the shim is on PATH. Doing it in the assignment
# prefix resolves it through the prepended PATH, so the shim execs itself and
# the run hangs.
SHIM_REAL_MV="$(command -v mv)"; export SHIM_REAL_MV
out="$(PATH="$MVBIN:$PATH" SHIM_TARGET="$RUNTIME" SHIM_FIRED="$MVFIRED" \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch --force 2>&1)"; rc=$?
# Assert the shim actually fired, or the two checks below prove nothing: that is
# how the first version of this test passed while never reaching the rollback.
if [ -f "$MVFIRED" ]; then pass "the swap really did fail (shim fired)"; else fail "the shim never fired, so the rollback was not exercised: $out"; fi
if [ $rc -ne 0 ]; then pass "a failed swap exits non-zero"; else fail "a failed swap reported success: $out"; fi
if [ -x "$RUNTIME/lucidos-gateway" ] && [ -e "$RUNTIME/.generation" ]; then
    pass "the previous runtime is restored for the running services"
else
    fail "the shared runtime went missing on a failed swap: $out"
fi
rm -rf "$PREFIX" "$MVBIN"

# ── INTEGRATION: --from-tarball tamper → fail closed ─────────────────────────
echo ""
echo "test: --from-tarball with a tampered tarball fails closed"
PREFIX="$(mktemp -d)"
printf 'tampered' >> "$TARBALL"          # sidecar no longer matches
out="$(bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "checksum verification failed"; then
    pass "tampered local tarball refused"
else
    fail "expected a checksum failure (rc=$rc): $out"
fi
if [ -e "$PREFIX/runtime/$STEM" ]; then fail "runtime should not exist after a refusal"; else pass "nothing extracted on tamper"; fi
rm -rf "$REL" "$PREFIX"

# ── INTEGRATION: a MANY-ENTRY tarball installs cleanly (GNU-tar SIGPIPE guard) ─
echo ""
echo "test: --from-tarball installs a many-entry tarball cleanly"
# A real runtime tarball has thousands of PG files, so `tar -tzf | head -1` closes
# the pipe long before tar finishes. On GNU tar (Linux — a must-work download
# platform) tar then dies on SIGPIPE (exit 141), which under `set -euo pipefail`
# aborted the whole installer; the `|| true` guard on the stem line fixes it.
# (BSD tar on macOS handles the broken pipe gracefully, so this case can't fail
# here — but it IS the regression guard on a GNU-tar host, and a many-file install
# smoke everywhere.) ~6000 small files under postgres/share to overflow the pipe.
BIGRES="$(new_resources)"
mkdir -p "$BIGRES/postgres/share/extension"
for i in $(seq 1 6000); do : > "$BIGRES/postgres/share/extension/f$i.sql"; done
BIGOUT="$(mktemp -d)"
headless_tarball_emit "$BIGRES" "$BIGOUT" "$VERSION" "$TRIPLE" "${NAMES[@]}" >/dev/null
PREFIX="$(mktemp -d)"
out="$(bash "$INSTALL" --from-tarball "$BIGOUT/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ]; then
    pass "many-entry tarball installed (no SIGPIPE abort)"
else
    fail "expected a clean install of a many-entry tarball (rc=$rc): $out"
fi
rm -rf "$BIGRES" "$BIGOUT" "$PREFIX"

# ── INTEGRATION: execution smoke — a runtime that can't run here fails loud ───
echo ""
echo "test: a runtime that cannot execute on this machine fails loud at install time"
# Emulates the too-old-glibc / wrong-arch case: an executable file that is not a
# runnable program (no shebang, not a valid binary). finish_install's
# verify_runtime_executes must refuse with the portability message instead of
# registering a service that would crash-loop.
BROKENRES="$(new_resources)"
printf 'ELF-not-really\n' > "$BROKENRES/lucidos-gateway"
chmod +x "$BROKENRES/lucidos-gateway"
BROKENOUT="$(mktemp -d)"
headless_tarball_emit "$BROKENRES" "$BROKENOUT" "$VERSION" "$TRIPLE" "${NAMES[@]}" >/dev/null
PREFIX="$(mktemp -d)"
out="$(bash "$INSTALL" --from-tarball "$BROKENOUT/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "do not run on this machine"; then
    pass "non-executing runtime refused with the portability message"
else
    fail "expected the execution-smoke refusal (rc=$rc): $out"
fi
rm -rf "$BROKENRES" "$BROKENOUT" "$PREFIX"

# ── INTEGRATION: full download path over file:// (offline) ───────────────────
# The plain download cases below test the checksum path. They run a copy that
# requires no signature, whatever the committed installer bakes.
# shellcheck source=scripts/lib/release_sums_fixtures.sh
source "$SCRIPT_DIR/release_sums_fixtures.sh"
PLAIN_DIR="$(mktemp -d)"
PLAIN_INSTALL="$PLAIN_DIR/install.sh"
release_fixture_installer "$INSTALL" "$PLAIN_INSTALL" ""

echo ""
echo "test: default download path over file:// resolves, verifies, and extracts"
REL="$(new_release_dir)"
PREFIX="$(mktemp -d)"
out="$(LUCIDOS_RELEASE_BASE_URL="file://$REL" LUCIDOS_VERSION="$VERSION" \
        bash "$PLAIN_INSTALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
RUNTIME="$PREFIX/runtime/$STEM"
if [ $rc -eq 0 ] && [ -x "$RUNTIME/lucidos-gateway" ]; then
    pass "file:// download installed the runtime"
else
    fail "expected a file:// download install (rc=$rc): $out"
fi
if echo "$out" | grep -qi "checksum verified"; then pass "download path verified the checksum"; else fail "download did not verify: $out"; fi
rm -rf "$PREFIX"

echo ""
echo "test: download path fails closed on a tampered file:// artifact"
PREFIX="$(mktemp -d)"
printf 'tampered' >> "$REL/$STEM.tar.gz"
out="$(LUCIDOS_RELEASE_BASE_URL="file://$REL" LUCIDOS_VERSION="$VERSION" \
        bash "$PLAIN_INSTALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "checksum verification failed"; then
    pass "tampered download refused"
else
    fail "expected a download checksum failure (rc=$rc): $out"
fi
if [ -e "$PREFIX/runtime/$STEM" ]; then fail "runtime should not exist after a tampered download"; else pass "nothing extracted on tampered download"; fi
rm -rf "$REL" "$PREFIX"

echo ""
echo "test: a missing release (404) surfaces an actionable message pointing at --dev"
PREFIX="$(mktemp -d)"; EMPTY="$(mktemp -d)"
out="$(LUCIDOS_RELEASE_BASE_URL="file://$EMPTY" LUCIDOS_VERSION="$VERSION" \
        bash "$PLAIN_INSTALL" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -qi "download failed" && echo "$out" | grep -q -- "--dev"; then
    pass "missing release points the user at --dev / --from-tarball"
else
    fail "expected an actionable 404 message (rc=$rc): $out"
fi
rm -rf "$PREFIX" "$EMPTY"

# ── INTEGRATION: the release signature (ADR 0889) ────────────────────────────
# These cases bake generated test keys into a temporary COPY of install.sh,
# never through the environment: no variable may change which keys are trusted.
# The copy trusts only those keys, whatever the committed installer bakes.
SIGWORK="$(mktemp -d)"
# sig_key <name>: a P-256 key pair in $SIGWORK, <name>.key and <name>.pem.
sig_key() { release_fixture_key "$SIGWORK" "$1"; }
# signed_installer <dest> <first-signed-version> [<key-name>...]: a copy of
# install.sh that trusts exactly the named keys.
signed_installer() {
    local dest="$1" first="$2" k
    local -a pems=()
    shift 2
    for k in "$@"; do pems+=("$SIGWORK/$k.pem"); done
    release_fixture_installer "$INSTALL" "$dest" "$first" ${pems[@]+"${pems[@]}"}
}
# sign_release <release-dir> <key-name>: write SHA256SUMS + .sig for its tarball.
sign_release() { release_fixture_sign "$1" "$SIGWORK/$2.key"; }
# run_signed <installer> <release-dir> [extra args]: the download path over file://.
run_signed() {
    local installer="$1" rel="$2"
    shift 2
    LUCIDOS_RELEASE_BASE_URL="file://$rel" LUCIDOS_VERSION="$VERSION" \
        bash "$installer" --prefix "$PREFIX" --no-launch "$@" 2>&1
}
if ! { sig_key primary && sig_key recovery && sig_key stranger; }; then
    echo "FAIL: openssl could not generate a P-256 test key" >&2
    exit 1
fi
SIGNED="$SIGWORK/install.sh"
signed_installer "$SIGNED" "0.10.0" primary recovery
PRIMARY_FP="$(release_key_fingerprint "$SIGWORK/primary.pem")"

echo ""
echo "test: a signed release installs and names the verifying key"
REL="$(new_release_dir)"; sign_release "$REL" primary; PREFIX="$(mktemp -d)"
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ]; then pass "signed release installed"; else fail "signed release did not install (rc=$rc): $out"; fi
if echo "$out" | grep -q "Checksum verified"; then pass "the sha256 checksum still ran"; else fail "no checksum line: $out"; fi
if echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then pass "prints the primary key's fingerprint"; else fail "no signature line naming $PRIMARY_FP: $out"; fi
rm -rf "$PREFIX"

echo ""
echo "test: the recovery key verifies too"
sign_release "$REL" recovery; PREFIX="$(mktemp -d)"
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Signature verified (key $(release_key_fingerprint "$SIGWORK/recovery.pem"))"; then
    pass "recovery-key signature accepted"
else
    fail "recovery-key signature refused (rc=$rc): $out"
fi
rm -rf "$PREFIX"

# expect_refusal <label> <pattern> <installer> <release-dir>: the run fails,
# prints <pattern>, and extracts nothing.
expect_refusal() {
    local label="$1" pattern="$2" installer="$3" rel="$4" out rc
    PREFIX="$(mktemp -d)"
    out="$(run_signed "$installer" "$rel")"; rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -q "$pattern"; then
        pass "$label: refused"
    else
        fail "$label: expected a refusal matching '$pattern' (rc=$rc): $out"
    fi
    if [ -e "$PREFIX/runtime/$STEM" ]; then fail "$label: a runtime was extracted"; else pass "$label: nothing extracted"; fi
    rm -rf "$PREFIX"
}

echo ""
echo "test: every signature failure the network can cause fails closed"
sign_release "$REL" primary
mv "$REL/SHA256SUMS" "$SIGWORK/held"
expect_refusal "missing SHA256SUMS" "Could NOT fetch the signed checksum manifest" "$SIGNED" "$REL"
mv "$SIGWORK/held" "$REL/SHA256SUMS"; mv "$REL/SHA256SUMS.sig" "$SIGWORK/held"
expect_refusal "missing SHA256SUMS.sig" "Could NOT fetch the signed checksum manifest" "$SIGNED" "$REL"
expect_refusal "a mirror with one file missing" "A mirror must copy SHA256SUMS and SHA256SUMS.sig" "$SIGNED" "$REL"
expect_refusal "a fork's unsigned release" "A fork bakes its own keys: see SECURITY.md" "$SIGNED" "$REL"
mv "$SIGWORK/held" "$REL/SHA256SUMS.sig"
sign_release "$REL" stranger
expect_refusal "unknown key" "Signature verification FAILED for SHA256SUMS. Refusing to install." "$SIGNED" "$REL"
expect_refusal "unknown key on a custom base URL" "A mirror must copy SHA256SUMS and SHA256SUMS.sig" "$SIGNED" "$REL"
sign_release "$REL" primary
printf '%s  lucidos-9.9.9-evil.tar.gz\n' "$(printf 'a%.0s' $(seq 1 64))" >> "$REL/SHA256SUMS"
expect_refusal "tampered manifest" "Signature verification FAILED" "$SIGNED" "$REL"
release_sums_line "$(printf 'a%.0s' $(seq 1 64))" "lucidos-other.tar.gz" > "$REL/SHA256SUMS"
openssl dgst -sha256 -sign "$SIGWORK/primary.key" -out "$REL/SHA256SUMS.sig" "$REL/SHA256SUMS"
expect_refusal "manifest without the tarball" "has no single line for $STEM.tar.gz" "$SIGNED" "$REL"
release_sums_line "$(printf 'a%.0s' $(seq 1 64))" "$STEM.tar.gz" > "$REL/SHA256SUMS"
openssl dgst -sha256 -sign "$SIGWORK/primary.key" -out "$REL/SHA256SUMS.sig" "$REL/SHA256SUMS"
expect_refusal "manifest hash differs" "does not match its line in the signed SHA256SUMS" "$SIGNED" "$REL"
NOKEYS="$SIGWORK/nokeys.sh"; signed_installer "$NOKEYS" "0.10.0"
sign_release "$REL" primary
expect_refusal "first-signed version set, no key baked" "Signature verification FAILED" "$NOKEYS" "$REL"

echo ""
echo "test: a release before the first signed version installs on the checksum, with a warning"
PREDATES="$SIGWORK/predates.sh"; signed_installer "$PREDATES" "0.20.0" primary
rm -f "$REL/SHA256SUMS" "$REL/SHA256SUMS.sig"; PREFIX="$(mktemp -d)"
out="$(run_signed "$PREDATES" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Lucidos $VERSION predates release signing: checksum only."; then
    pass "older version warned and installed"
else
    fail "expected a predates warning and an install (rc=$rc): $out"
fi
rm -rf "$PREFIX"

echo ""
echo "test: with no openssl the install warns and continues on the checksum"
NOSSL="$SIGWORK/nossl-bin"; mkdir -p "$NOSSL"
old_ifs="$IFS"; IFS=":"
for d in $PATH; do
    [ -d "$d" ] || continue
    for f in "$d"/*; do
        b="${f##*/}"
        [ "$b" = "openssl" ] && continue
        [ -x "$f" ] && [ ! -e "$NOSSL/$b" ] && ln -s "$f" "$NOSSL/$b"
    done
done
IFS="$old_ifs"
sign_release "$REL" primary; PREFIX="$(mktemp -d)"
out="$(PATH="$NOSSL" run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "openssl not found: skipping the signature check." \
    && echo "$out" | grep -q "The sha256 checksum was still verified."; then
    pass "no openssl: warned and installed"
else
    fail "expected the no-openssl warning and an install (rc=$rc): $out"
fi

echo ""
echo "test: a checksum-only runtime is verified once openssl exists"
MARK="$PREFIX/runtime/$STEM/.checksum-only"
if [ -f "$MARK" ]; then pass "the unverified runtime is marked"; else fail "no .checksum-only mark after a no-openssl install"; fi
out="$(PATH="$NOSSL" run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Runtime already installed" && [ -f "$MARK" ]; then
    pass "still no openssl: reused, and still marked"
else
    fail "a no-openssl re-run did not reuse the marked runtime (rc=$rc): $out"
fi
sign_release "$REL" stranger
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "Downloading it again to verify" && [ -f "$MARK" ]; then
    pass "openssl present, bad signature: refused, never reused"
else
    fail "a marked runtime with a bad signature was not refused (rc=$rc): $out"
fi
sign_release "$REL" primary
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)" \
    && [ ! -e "$MARK" ] && [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ]; then
    pass "openssl present: downloaded again, verified, mark gone"
else
    fail "a marked runtime was not re-verified (rc=$rc): $out"
fi
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Runtime already installed"; then
    pass "a verified runtime is reused"
else
    fail "a verified runtime was downloaded again (rc=$rc): $out"
fi
rm -rf "$PREFIX"

echo ""
echo "test: --from-tarball verifies a signed manifest beside the tarball"
PREFIX="$(mktemp -d)"
out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then pass "local signed manifest verified"; else fail "local signed manifest not verified (rc=$rc): $out"; fi
rm -rf "$PREFIX"

echo ""
echo "test: --from-tarball replaces a checksum-only runtime only after verifying a signature"
for initial_mode in download local; do
    PREFIX="$(mktemp -d)"
    MARK="$PREFIX/runtime/$STEM/.checksum-only"
    if [ "$initial_mode" = download ]; then
        out="$(PATH="$NOSSL" run_signed "$SIGNED" "$REL")"; rc=$?
    else
        out="$(PATH="$NOSSL" bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    fi
    if [ $rc -ne 0 ] || [ ! -f "$MARK" ]; then
        fail "$initial_mode did not install a marked runtime without openssl (rc=$rc): $out"
        rm -rf "$PREFIX"
        continue
    fi
    stale="$PREFIX/runtime/$STEM/not-in-tarball"
    : > "$stale"
    out="$(PATH="$NOSSL" bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ -f "$stale" ] && [ -f "$MARK" ] && echo "$out" | grep -q "Runtime already installed"; then
        pass "without openssl, the marked runtime from $initial_mode is still reused"
    else
        fail "the marked runtime was not reused without openssl (rc=$rc): $out"
    fi
    out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ ! -e "$MARK" ] && [ ! -e "$stale" ] \
        && [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ] \
        && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then
        pass "local signature verified and the marked runtime from $initial_mode was replaced"
    else
        fail "the verified local tarball did not replace the marked runtime (rc=$rc): $out"
    fi
    out="$(PATH="$NOSSL" bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ ! -e "$MARK" ] && echo "$out" | grep -q "Runtime already installed"; then
        pass "a verified runtime is not marked when reused without openssl"
    else
        fail "reusing a verified runtime without openssl changed its provenance (rc=$rc): $out"
    fi
    rm -rf "$PREFIX"
done

echo ""
echo "test: an unverified local runtime is never reused as a signed install"
LOCAL_ONLY="$(mktemp -d)"
cp "$REL/$STEM.tar.gz" "$LOCAL_ONLY/$STEM.tar.gz"
for verify_mode in download local; do
    PREFIX="$(mktemp -d)"
    out="$(bash "$SIGNED" --from-tarball "$LOCAL_ONLY/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -ne 0 ] || [ ! -x "$PREFIX/runtime/$STEM/lucidos-gateway" ]; then
        fail "unsigned --from-tarball failed (rc=$rc): $out"
        rm -rf "$PREFIX"
        continue
    fi
    stale="$PREFIX/runtime/$STEM/not-in-tarball"
    : > "$stale"
    if [ "$verify_mode" = download ]; then
        out="$(run_signed "$SIGNED" "$REL")"; rc=$?
    else
        out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    fi
    if [ $rc -eq 0 ] && [ ! -e "$stale" ] \
        && [ -f "$PREFIX/runtime/$STEM/.signature-verified" ] \
        && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then
        pass "unverified local runtime replaced by signed $verify_mode install"
    else
        fail "unverified local runtime was reused on signed $verify_mode install (rc=$rc): $out"
    fi
    rm -rf "$PREFIX"
done
# A forged .signature-verified inside an unsigned tarball must not survive extraction,
# even when the archive's top-level directory is read-only.
FORGED_STAGE="$(mktemp -d)"
tar -xzf "$REL/$STEM.tar.gz" -C "$FORGED_STAGE"
: > "$FORGED_STAGE/$STEM/.signature-verified"
tar -czf "$LOCAL_ONLY/forged.tar.gz" -C "$FORGED_STAGE" "$STEM"
chmod 0555 "$FORGED_STAGE/$STEM"
tar -czf "$LOCAL_ONLY/forged-ro.tar.gz" -C "$FORGED_STAGE" "$STEM"
chmod 0755 "$FORGED_STAGE/$STEM"
rm -rf "$FORGED_STAGE"
for forged_name in forged.tar.gz forged-ro.tar.gz; do
    PREFIX="$(mktemp -d)"
    out="$(bash "$SIGNED" --from-tarball "$LOCAL_ONLY/$forged_name" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ ! -e "$PREFIX/runtime/$STEM/.signature-verified" ]; then
        pass "forged .signature-verified inside $forged_name is stripped"
    else
        fail "forged .signature-verified survived extraction of $forged_name (rc=$rc): $out"
    fi
    chmod -R u+w "$PREFIX" 2>/dev/null || true
    rm -rf "$PREFIX"
done

has_paired_sig_proof() {
    local prefix="$1" stem="$2" tok
    [ -f "$prefix/runtime/$stem/.signature-verified" ] || return 1
    tok="$(cat "$prefix/runtime/$stem/.signature-verified" 2>/dev/null)" || return 1
    [ "${#tok}" -eq 32 ] || return 1
    [ -f "$prefix/runtime/.$stem.signature-verified.$tok" ] || return 1
    [ "$(cat "$prefix/runtime/.$stem.signature-verified.$tok" 2>/dev/null)" = "$tok" ]
}

# An older installer could unpack a tarball containing .signature-verified without
# stripping it, leaving an inner marker with no matching sibling proof. Both signed
# paths must reject that leftover marker and replace the runtime.
for verify_mode in download local; do
    PREFIX="$(mktemp -d)"
    out="$(bash "$SIGNED" --from-tarball "$LOCAL_ONLY/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    if [ $rc -ne 0 ]; then
        fail "pre-fix setup install failed (rc=$rc): $out"
        rm -rf "$PREFIX"
        continue
    fi
    : > "$PREFIX/runtime/$STEM/.signature-verified"
    stale="$PREFIX/runtime/$STEM/not-in-tarball"
    : > "$stale"
    if [ "$verify_mode" = download ]; then
        out="$(run_signed "$SIGNED" "$REL")"; rc=$?
    else
        out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    fi
    if [ $rc -eq 0 ] && [ ! -e "$stale" ] \
        && has_paired_sig_proof "$PREFIX" "$STEM" \
        && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then
        pass "leftover inner .signature-verified without sibling proof replaced by signed $verify_mode"
    else
        fail "leftover inner .signature-verified was trusted by signed $verify_mode (rc=$rc): $out"
    fi
    rm -rf "$PREFIX"
done

# A signed runtime whose inner token no longer matches its sibling proof (for
# example after an older --force install replaced the directory) is replaced too.
PREFIX="$(mktemp -d)"
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && has_paired_sig_proof "$PREFIX" "$STEM"; then
    old_tok="$(cat "$PREFIX/runtime/$STEM/.signature-verified")"
    printf '00000000000000000000000000000000\n' > "$PREFIX/runtime/$STEM/.signature-verified"
    stale="$PREFIX/runtime/$STEM/not-in-tarball"
    : > "$stale"
    out="$(run_signed "$SIGNED" "$REL")"; rc=$?
    if [ $rc -eq 0 ] && [ ! -e "$stale" ] \
        && has_paired_sig_proof "$PREFIX" "$STEM" \
        && [ "$(cat "$PREFIX/runtime/$STEM/.signature-verified")" != "$old_tok" ] \
        && echo "$out" | grep -q "Signature verified (key $PRIMARY_FP)"; then
        pass "mismatched inner/sibling provenance tokens trigger replacement"
    else
        fail "mismatched provenance tokens were trusted (rc=$rc): $out"
    fi
else
    fail "initial signed install for mismatch test failed (rc=$rc): $out"
fi
rm -rf "$PREFIX"

# A failed sibling proof publish during a signed --force reinstall must leave the
# previous verified runtime intact instead of discarding the rollback copy.
PREFIX="$(mktemp -d)"
FAIL_BIN="$(mktemp -d)"
REAL_MV="$(command -v mv)"
out="$(run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && has_paired_sig_proof "$PREFIX" "$STEM"; then
    prev_tok="$(cat "$PREFIX/runtime/$STEM/.signature-verified")"
    : > "$PREFIX/runtime/$STEM/keep-me"
    cat > "$FAIL_BIN/mv" <<'FAIL_MV'
#!/bin/sh
case "$1" in
    */.sibling-signature-verified)
        : > "$FAIL_MV_FIRED"
        exit 1 ;;
esac
exec "$REAL_MV" "$@"
FAIL_MV
    chmod +x "$FAIL_BIN/mv"
    out="$(PATH="$FAIL_BIN:$PATH" \
        FAIL_MV_FIRED="$FAIL_BIN/fired" \
        REAL_MV="$REAL_MV" \
        bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --force --no-launch 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && [ -f "$FAIL_BIN/fired" ] \
        && [ -f "$PREFIX/runtime/$STEM/keep-me" ] \
        && has_paired_sig_proof "$PREFIX" "$STEM" \
        && [ "$(cat "$PREFIX/runtime/$STEM/.signature-verified")" = "$prev_tok" ]; then
        pass "failed sibling proof publish preserves previous runtime and its proof"
    else
        fail "failed sibling proof publish broke previous runtime (rc=$rc): $out"
    fi
else
    fail "initial signed install for proof-failure test failed (rc=$rc): $out"
fi
rm -rf "$PREFIX" "$FAIL_BIN"

# Concurrent signed installs must leave a valid matching token pair so a later
# install recognizes the active runtime as verified without re-downloading.
PREFIX="$(mktemp -d)"
CONC_BIN="$(mktemp -d)"
REAL_MV="$(command -v mv)"
CLEAN_PATH="$PATH"
cat > "$CONC_BIN/mv" <<'CONC_MV'
#!/bin/sh
"$REAL_MV" "$@" || exit $?
if [ ! -f "$CONC_FIRED" ] && [ "$2" = "$CONC_PREFIX/runtime/$CONC_STEM" ]; then
    : > "$CONC_FIRED"
    if PATH="$CONC_CLEAN_PATH" bash "$CONC_INSTALLER" \
        --from-tarball "$CONC_TARBALL" --prefix "$CONC_PREFIX" --force --no-launch >/dev/null 2>&1 \
        && [ -f "$CONC_PREFIX/runtime/$CONC_STEM/.signature-verified" ]; then
        cat "$CONC_PREFIX/runtime/$CONC_STEM/.signature-verified" > "$CONC_B_TOKEN"
    else
        exit 1
    fi
fi
CONC_MV
chmod +x "$CONC_BIN/mv"
out="$(PATH="$CONC_BIN:$PATH" \
    REAL_MV="$REAL_MV" \
    CONC_FIRED="$CONC_BIN/fired" \
    CONC_PREFIX="$PREFIX" \
    CONC_STEM="$STEM" \
    CONC_CLEAN_PATH="$CLEAN_PATH" \
    CONC_INSTALLER="$SIGNED" \
    CONC_TARBALL="$REL/$STEM.tar.gz" \
    CONC_B_TOKEN="$CONC_BIN/b-token" \
    run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && [ -s "$CONC_BIN/b-token" ] && has_paired_sig_proof "$PREFIX" "$STEM" \
    && [ "$(cat "$PREFIX/runtime/$STEM/.signature-verified")" = "$(cat "$CONC_BIN/b-token")" ]; then
    out2="$(run_signed "$SIGNED" "$REL")"; rc2=$?
    if [ $rc2 -eq 0 ] && echo "$out2" | grep -q "Runtime already installed"; then
        pass "concurrent signed installs preserve matching provenance proof"
    else
        fail "follow-up signed install rejected concurrent runtime proof (rc=$rc2): $out2"
    fi
else
    fail "concurrent signed installs corrupted provenance proof (rc=$rc): $out"
fi
rm -rf "$PREFIX" "$CONC_BIN"

# A concurrent unsigned install arriving while a signed download is in flight must
# not be reused by extract_tarball after the download verifies its signature.
PREFIX="$(mktemp -d)"
RACE_BIN="$(mktemp -d)"
REAL_CURL="$(command -v curl)"
cat > "$RACE_BIN/curl" <<'RACE_CURL'
#!/bin/sh
if [ ! -f "$RACE_FIRED" ]; then
    : > "$RACE_FIRED"
    if bash "$RACE_INSTALLER" --from-tarball "$RACE_TARBALL" --prefix "$RACE_PREFIX" --no-launch >/dev/null 2>&1 \
        && [ -x "$RACE_PREFIX/runtime/$RACE_STEM/lucidos-gateway" ] \
        && : > "$RACE_PREFIX/runtime/$RACE_STEM/not-in-tarball"; then
        : > "$RACE_SEEDED"
    else
        exit 1
    fi
fi
exec "$RACE_REAL_CURL" "$@"
RACE_CURL
chmod +x "$RACE_BIN/curl"
out="$(PATH="$RACE_BIN:$PATH" \
    RACE_FIRED="$RACE_BIN/fired" \
    RACE_SEEDED="$RACE_BIN/seeded" \
    RACE_INSTALLER="$SIGNED" \
    RACE_TARBALL="$LOCAL_ONLY/$STEM.tar.gz" \
    RACE_PREFIX="$PREFIX" \
    RACE_STEM="$STEM" \
    RACE_REAL_CURL="$REAL_CURL" \
    run_signed "$SIGNED" "$REL")"; rc=$?
if [ $rc -eq 0 ] && [ -f "$RACE_BIN/seeded" ] \
    && [ ! -e "$PREFIX/runtime/$STEM/not-in-tarball" ] \
    && has_paired_sig_proof "$PREFIX" "$STEM"; then
    pass "signed download replaces a concurrent unsigned runtime installed mid-download"
else
    fail "signed download reused a concurrent unsigned runtime (rc=$rc): $out"
fi
rm -rf "$PREFIX" "$RACE_BIN" "$LOCAL_ONLY"

sign_release "$REL" stranger; PREFIX="$(mktemp -d)"
out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && [ ! -e "$PREFIX/runtime/$STEM" ] && echo "$out" | grep -q "Signature verification FAILED"; then
    pass "local manifest signed by an unknown key refused"
else
    fail "expected a local signature refusal (rc=$rc): $out"
fi
if echo "$out" | grep -q "A mirror must"; then
    fail "a local refusal talks about mirrors: $out"
else
    pass "a local refusal does not talk about mirrors"
fi
rm -rf "$PREFIX"
rm -f "$REL/SHA256SUMS.sig"; PREFIX="$(mktemp -d)"
out="$(bash "$SIGNED" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && echo "$out" | grep -q "found only one of"; then pass "a lone SHA256SUMS refused"; else fail "expected a lone-manifest refusal (rc=$rc): $out"; fi
rm -rf "$PREFIX"

echo ""
echo "test: --from-tarball with no manifest says the signature was not checked"
rm -f "$REL/SHA256SUMS" "$REL/SHA256SUMS.sig"
# local_unsigned <installer>: install $REL's tarball with no manifest beside it.
local_unsigned() {
    PREFIX="$(mktemp -d)"
    out="$(bash "$1" --from-tarball "$REL/$STEM.tar.gz" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
    [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ] || rc=1
    rm -rf "$PREFIX"
}
local_unsigned "$SIGNED"
if [ $rc -eq 0 ] && echo "$out" | grep -q "The release signature was NOT checked"; then
    pass "warned and installed"
else
    fail "expected a not-checked warning and an install (rc=$rc): $out"
fi
for quiet in "$PREDATES" "$PLAIN_INSTALL"; do
    local_unsigned "$quiet"
    if [ $rc -eq 0 ] && ! echo "$out" | grep -q "NOT checked"; then
        pass "no warning when the release needs no signature"
    else
        fail "warned about a signature the release does not need (rc=$rc): $out"
    fi
done
rm -rf "$REL"

echo ""
echo "test: no variable or flag changes the trusted keys or the first signed version"
if grep -qE '^LUCIDOS_FIRST_SIGNED_VERSION="[0-9.]*"$' "$INSTALL"; then
    pass "LUCIDOS_FIRST_SIGNED_VERSION is a plain literal"
else
    fail "LUCIDOS_FIRST_SIGNED_VERSION is not a plain literal assignment"
fi
if grep -nE 'LUCIDOS_FIRST_SIGNED_VERSION=' "$INSTALL" | grep -vqE '^[0-9]+:LUCIDOS_FIRST_SIGNED_VERSION="[0-9.]*"$'; then
    fail "LUCIDOS_FIRST_SIGNED_VERSION is assigned somewhere else"
else
    pass "LUCIDOS_FIRST_SIGNED_VERSION is assigned once"
fi
if [ "$(grep -vE '^[[:space:]]*#' "$INSTALL" | grep -c "release_signing_keys")" -eq 2 ] \
    && grep -q "release_signing_keys > \"\$keys\"" "$INSTALL"; then
    pass "the keys come only from the baked release_signing_keys"
else
    fail "release_signing_keys is defined or read somewhere unexpected"
fi
if grep -q "    cat <<'LUCIDOS_RELEASE_KEYS'" "$INSTALL"; then
    pass "the key block is a quoted heredoc (nothing expands into it)"
else
    fail "the key block is not a quoted heredoc"
fi

echo ""
echo "test: SECURITY.md lists exactly the baked keys' fingerprints"
baked_fps="$(sed -n "/^    cat <<'LUCIDOS_RELEASE_KEYS'\$/,/^LUCIDOS_RELEASE_KEYS\$/p" "$INSTALL" \
    | sed '1d;$d' > "$SIGWORK/baked.pem"
    awk -v dir="$SIGWORK" '
        $0 == "-----BEGIN PUBLIC KEY-----" { n++; f = dir "/baked" n ".pem" }
        f != "" { print > f }
        $0 == "-----END PUBLIC KEY-----" { close(f); f = "" }' "$SIGWORK/baked.pem"
    for pem in "$SIGWORK"/baked[0-9]*.pem; do
        [ -f "$pem" ] && release_key_fingerprint "$pem"
    done | sort)"
# shellcheck disable=SC2016 # the backticks are literal markdown, not a command
listed_fps="$(sed -n '/^<!-- release-key-fingerprints/,/^<!-- \/release-key-fingerprints -->/p' "$PROJECT_DIR/SECURITY.md" \
    | sed -n 's/^- `\([0-9a-f]\{64\}\)`.*/\1/p' | sort)"
if [ "$baked_fps" = "$listed_fps" ]; then
    pass "SECURITY.md and install.sh agree (${baked_fps:-no keys yet})"
else
    fail "SECURITY.md lists '$listed_fps' but install.sh bakes '$baked_fps'"
fi
if [ -z "$baked_fps" ] && ! grep -qE '^LUCIDOS_FIRST_SIGNED_VERSION=""$' "$INSTALL"; then
    fail "a first signed version is set but no key is baked: every install would fail"
else
    pass "a first signed version is set only with a baked key"
fi

echo ""
echo "test: the committed install.sh refuses a release signed by any other key"
# Runs install.sh itself, never a fixture copy: the real baked keys must refuse.
FIRST_SIGNED="$(sed -n 's/^LUCIDOS_FIRST_SIGNED_VERSION="\([^"]*\)"$/\1/p' "$INSTALL")"
if [ -z "$FIRST_SIGNED" ]; then
    pass "this tree does not sign (SECURITY.md, Mirrors and forks): nothing to refuse"
else
    REL="$(VERSION="$FIRST_SIGNED" new_release_dir)"
    FIRST_STEM="$(headless_tarball_stem "$FIRST_SIGNED" "$TRIPLE")"
    VERSION="$FIRST_SIGNED" STEM="$FIRST_STEM" expect_refusal "committed installer, unsigned release" \
        "Could NOT fetch the signed checksum manifest" "$INSTALL" "$REL"
    sign_release "$REL" stranger
    VERSION="$FIRST_SIGNED" STEM="$FIRST_STEM" expect_refusal "committed installer, unknown key" \
        "Signature verification FAILED" "$INSTALL" "$REL"
    # The same release installs once its key is trusted, so only the key refused it.
    signed_installer "$SIGWORK/trusts-stranger.sh" "$FIRST_SIGNED" stranger
    PREFIX="$(mktemp -d)"
    out="$(VERSION="$FIRST_SIGNED" run_signed "$SIGWORK/trusts-stranger.sh" "$REL")"; rc=$?
    if [ $rc -eq 0 ] && [ -x "$PREFIX/runtime/$FIRST_STEM/lucidos-gateway" ]; then
        pass "the same release installs when its key is baked"
    else
        fail "the control install failed (rc=$rc): $out"
    fi
    rm -rf "$PREFIX" "$REL"
fi
rm -rf "$SIGWORK"

# ── INTEGRATION: a piped install runs only what its reader read (I1) ─────────
echo ""
echo "test: the front doors fetch, source and execute no helper code"
# A piped `curl … | sh` has no checkout. The front doors used to fetch their
# helper libs from the origin and source them, so the code that ran was not
# the code a reader had read. They now carry those libs inline. Neither may
# source anything or name a lib URL.
for f in "$INSTALL" "$PROJECT_DIR/uninstall.sh"; do
    name="$(basename "$f")"
    hits="$(grep -vE '^[[:space:]]*#' "$f" \
        | grep -nE '^[[:space:]]*(\.|source)[[:space:]]|scripts/lib' || true)"
    if [ -z "$hits" ]; then
        pass "$name sources nothing and names no lib URL"
    else
        fail "$name still sources or fetches helper code:
$hits"
    fi
done
if "$PROJECT_DIR/scripts/sync-installer-libs.sh" --check "$PROJECT_DIR" >/dev/null 2>&1; then
    pass "the inlined blocks equal scripts/lib"
else
    fail "the inlined blocks drifted from scripts/lib: run scripts/sync-installer-libs.sh"
fi

echo ""
echo "test: install.sh installs from a directory with no scripts/lib and a dead origin"
# The piped shape, offline: no checkout beside the script, and an installer
# URL that answers nothing. A run that still needed the origin for code
# would die here. The release itself comes over file://.
NOCHECKOUT="$(mktemp -d)"; PREFIX="$(mktemp -d)"; REL="$(new_release_dir)"
cp "$PLAIN_INSTALL" "$NOCHECKOUT/install.sh"
out="$(LUCIDOS_INSTALL_URL="file://$NOCHECKOUT/dead/install.sh" \
        LUCIDOS_RELEASE_BASE_URL="file://$REL" LUCIDOS_VERSION="$VERSION" \
        bash "$NOCHECKOUT/install.sh" --prefix "$PREFIX" --no-launch 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ -x "$PREFIX/runtime/$STEM/lucidos-gateway" ]; then
    pass "the self-contained installer completed with nothing to fetch but the release"
else
    fail "expected the checkout-less install to complete (rc=$rc): $out"
fi
if echo "$out" | grep -qi "helper lib"; then
    fail "the installer still announced a helper-lib fetch: $out"
else
    pass "no helper-lib fetch was announced"
fi
rm -rf "$PREFIX" "$REL" "$NOCHECKOUT"

# ── uninstall_hint: never name a file the user does not have ─────────────────
echo ""
echo "test: uninstall_hint adapts to whether install.sh ran from a checkout"
# The success banner used to hardcode `./uninstall.sh --name <slug>`, which is a
# file that exists only in a checkout. The default audience pipes the installer
# and the runtime tarball ships no uninstaller, so that line named nothing on
# disk. Extracted and exercised directly (install.sh runs main at the bottom, so
# it cannot simply be sourced), against both self-dir outcomes.
HINT_DIR="$(mktemp -d)"
sed -n '/^installer_self_dir()/,/^}/p;/^uninstall_hint()/,/^}/p' "$INSTALL" > "$HINT_DIR/hint.sh"
if ! grep -q '^uninstall_hint()' "$HINT_DIR/hint.sh"; then
    fail "could not extract uninstall_hint from install.sh (shape changed)"
else
    # No sibling uninstall.sh in $HINT_DIR = the piped case.
    got="$(cd "$HINT_DIR" && bash -c '. ./hint.sh; LUCIDOS_REPO_URL=https://example.invalid/repo.git; uninstall_hint demo')"
    if [ "${got#uninstall.sh --name demo}" != "$got" ] && echo "$got" | grep -qF "https://example.invalid/repo"; then
        pass "no checkout: points at the repository copy ($got)"
    else
        fail "expected a downloadable-uninstaller hint, got: $got"
    fi
    : > "$HINT_DIR/uninstall.sh"
    got="$(cd "$HINT_DIR" && bash -c '. ./hint.sh; LUCIDOS_REPO_URL=https://example.invalid/repo.git; uninstall_hint demo')"
    if [ "$got" = "./uninstall.sh --name demo" ]; then
        pass "checkout: points at the sibling script ($got)"
    else
        fail "expected the ./uninstall.sh form from a checkout, got: $got"
    fi
fi
rm -rf "$HINT_DIR"

echo ""
echo "test: the installer trusts the local certificate only in a desktop session"
# Extracted like uninstall_hint. launchctl and uname are stubs, and the CLI
# records its arguments, so no real keychain or NSS database is touched.
TRUST_DIR="$(mktemp -d)"
{
    sed -n '/^install_has_gui_session()/,/^}/p;/^trust_local_certificate()/,/^}/p' "$INSTALL"
    sed -n '/^service_runtime_cli()/,/^}/p' "$SCRIPT_DIR/service.sh"
    printf 'step() { echo "$*"; }\ninfo() { echo "$*"; }\nok() { echo "$*"; }\nwarn() { echo "$*"; }\n'
} > "$TRUST_DIR/trust.sh"
mkdir -p "$TRUST_DIR/bin" "$TRUST_DIR/runtime"
printf '#!/bin/sh\necho Darwin\n' > "$TRUST_DIR/bin/uname"
# shellcheck disable=SC2016 # the stub expands these when it runs
printf '#!/bin/sh\necho "$*" >> "$(dirname "$0")/../ran"\n' > "$TRUST_DIR/runtime/lucidos"
chmod +x "$TRUST_DIR/bin/uname" "$TRUST_DIR/runtime/lucidos"
run_trust() { # <managername answer>
    printf '#!/bin/sh\necho %s\n' "$1" > "$TRUST_DIR/bin/launchctl"
    chmod +x "$TRUST_DIR/bin/launchctl"
    rm -f "$TRUST_DIR/ran"
    # shellcheck disable=SC2016 # the inner bash expands $1
    PATH="$TRUST_DIR/bin:$PATH" LUCIDOS_PORT=5252 \
        bash -c '. "$1/trust.sh"; trust_local_certificate "$1/runtime"' _ "$TRUST_DIR"
}
out="$(run_trust Aqua)"
if [ "$(cat "$TRUST_DIR/ran" 2>/dev/null)" = "tls trust" ]; then
    pass "a desktop session runs lucidos tls trust"
else
    fail "expected the CLI to run 'tls trust' in Aqua: $out"
fi
out="$(run_trust Background)"
if [ ! -e "$TRUST_DIR/ran" ] && has "$out" "$TRUST_DIR/runtime/lucidos tls trust"; then
    pass "an SSH session prints the command and trusts nothing"
else
    fail "expected only a printed command outside Aqua: $out"
fi
rm -rf "$TRUST_DIR"

# ── stop_running_instance: a re-run stops the old stack before it registers ──
echo ""
echo "test: a re-run over a running instance stops its service, engines and Postgres"
# The gateway's own stop leaves its engines and embedded Postgres running, and
# the new gateway would adopt engines holding the old DATABASE_URL (ADR 0452).
# Extracted, with the service.sh wrappers stubbed to record what ran.
STOP_DIR="$(mktemp -d)"
sed -n '/^stop_running_instance()/,/^}/p' "$INSTALL" > "$STOP_DIR/stop.sh"
cat > "$STOP_DIR/stubs.sh" <<'STUBS'
step() { :; }
die() { echo "die: $*"; exit 1; }
service_launchd_label() { echo "label-$1"; }
service_systemd_unit_name() { echo "unit-$1"; }
service_launchd_is_loaded() { [ "$RUNNING" = 1 ]; }
service_launchd_unload() { echo "unload $2"; [ "$STOP_OK" = 1 ]; }
service_systemd_is_active() { [ "$RUNNING" = 1 ]; }
service_systemd_stop() { echo "stop $1"; [ "$STOP_OK" = 1 ]; }
service_stop_embedded_runtime() { echo "runtime $1 $2"; }
STUBS
stop_case() {
    (cd "$STOP_DIR" && RUNNING="$2" STOP_OK="$3" bash -c \
        '. ./stubs.sh; . ./stop.sh; stop_running_instance "$0" demo /d /r' "$1" 2>&1 | tr '\n' ';')
}
if ! grep -q '^stop_running_instance()' "$STOP_DIR/stop.sh"; then
    fail "could not extract stop_running_instance from install.sh (shape changed)"
else
    expect_stop() {
        if [ "$1" = "$2" ]; then pass "$3"; else fail "$3: got '$1'"; fi
    }
    expect_stop "$(stop_case systemd-user 1 1)" "stop unit-demo;runtime /d /r;" \
        "systemd: stops the unit, then the runtime"
    expect_stop "$(stop_case launchd 1 1)" "unload label-demo;runtime /d /r;" \
        "launchd: unloads the agent, then the runtime"
    expect_stop "$(stop_case systemd-user 0 1)" "runtime /d /r;" \
        "a service stopped by hand still has its engines and Postgres stopped"
    expect_stop "$(stop_case launchd 0 1)" "runtime /d /r;" \
        "an unloaded agent still has its engines and Postgres stopped"
    got="$(stop_case launchd 1 0)"
    case "$got" in
        *runtime*) fail "the runtime stopped under a gateway that would not stop: $got" ;;
        *die:*) pass "a service that will not stop fails the install before the runtime" ;;
        *) fail "a failed unload was not fatal: $got" ;;
    esac
fi
rm -rf "$STOP_DIR"

# ── INTEGRATION: the FETCHED UNINSTALLER gets the same soft-404 treatment ─────
echo ""
echo "test: a fetched uninstaller that is HTML is refused and never exec'd"
# dispatch_uninstall is where unknown remote content reaches a shell:
# `exec bash -s`. It was unguarded until a docs audit, and it was
# NOT hypothetical: the site publisher then uploaded install.sh but not
# uninstall.sh, so <origin>/uninstall.sh soft-404ed and a piped
# `install.sh --uninstall` handed the landing page to bash. A checkout-less
# install.sh (so the sibling-uninstall.sh branch is skipped) runs against a
# file:// "origin".
NOCHECKOUT="$(mktemp -d)"
cp "$INSTALL" "$NOCHECKOUT/install.sh"
for flag in --uninstall --list; do
    UDIR="$(mktemp -d)"; PREFIX="$(mktemp -d)"
    printf '<!DOCTYPE html>\n<html><head><title>Lucidos</title></head></html>\n' > "$UDIR/uninstall.sh"
    out="$(LUCIDOS_UNINSTALL_URL="file://$UDIR/uninstall.sh" \
            bash "$NOCHECKOUT/install.sh" "$flag" --prefix "$PREFIX" 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -q "did not return a shell script" \
       && echo "$out" | grep -qF "file://$UDIR/uninstall.sh"; then
        pass "$flag refuses an HTML uninstaller, naming the origin"
    else
        fail "expected an HTML refusal naming the origin for $flag (rc=$rc): $out"
    fi
    # Positive proof it never reached `exec bash -s`: that is what turns the
    # landing page into shell syntax errors.
    if echo "$out" | grep -qiE "syntax error|unexpected token"; then
        fail "the HTML uninstaller was exec'd anyway ($flag): $out"
    else
        pass "$flag payload never reached the shell"
    fi
    rm -rf "$UDIR" "$PREFIX"
done

echo ""
echo "test: the real uninstaller fetched over file:// is exec'd and runs"
# Fail-closed's other half: the sniff must not reject legitimate shell. --list on
# an empty prefix is read-only (it touches no service, no data dir), so this is
# the safe end-to-end proof that the fetch+exec path still works.
UDIR="$(mktemp -d)"; PREFIX="$(mktemp -d)"
cp "$PROJECT_DIR/uninstall.sh" "$UDIR/uninstall.sh"
out="$(LUCIDOS_UNINSTALL_URL="file://$UDIR/uninstall.sh" \
        bash "$NOCHECKOUT/install.sh" --list --prefix "$PREFIX" 2>&1)"; rc=$?
if [ $rc -eq 0 ] && echo "$out" | grep -qi "Lucidos uninstaller"; then
    pass "the fetched uninstaller was exec'd and produced its own banner"
else
    fail "expected the fetched uninstaller to run (rc=$rc): $out"
fi
rm -rf "$UDIR" "$PREFIX" "$NOCHECKOUT"

# ── INTEGRATION: --dev routing (no compile — just assert the branch is taken) ─
echo ""
echo "test: --dev routes to the source-build branch (not the download path)"
# DO NOT run a real source build — it would clone/compile/launch a stack and mutate
# the dev machine. Instead, shim `uname` to an unsupported OS so detect_platform —
# the FIRST step of the dev branch — dies immediately, BEFORE any toolchain/clone/
# launch side effect. The download branch resolves the triple a different way and
# never prints "mode=source", so this cleanly proves the dev branch was selected.
FAKEBIN="$(mktemp -d)"
cat > "$FAKEBIN/uname" <<'SH'
#!/bin/sh
echo "PlanNine"
SH
chmod +x "$FAKEBIN/uname"
out="$(PATH="$FAKEBIN:$PATH" bash "$INSTALL" --dev 2>&1 || true)"
if echo "$out" | grep -qi "mode=source" && echo "$out" | grep -qi "Unsupported OS"; then
    pass "--dev enters the source branch and stops at detect_platform (no build)"
else
    fail "--dev did not route to the source branch safely: $out"
fi
rm -rf "$FAKEBIN"

# ── configure_provider never exposes the key in data/.env ───────────────────
# configure_provider runs only inside a source build, so it is extracted
# verbatim and run against a temp workspace with the output helpers stubbed.
# The chmod and mv fakes look for a readable copy of the key at both steps.
# The existing 0644 data/.env is the re-run case a umask alone would miss.
echo ""
echo "test: configure_provider writes data/.env owner-only from the first byte"
mode_of() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }
CP_DIR="$(mktemp -d)"
awk '/^configure_provider\(\) \{$/{on=1} on{print} on && /^\}$/{exit}' "$INSTALL" > "$CP_DIR/configure_provider.sh"
CP_ENV="$CP_DIR/ws/data/.env"
CP_KEY='sk-cp-test'
if ! grep -q 'OPENAI_API_KEY=' "$CP_DIR/configure_provider.sh"; then
    fail "could not extract configure_provider from install.sh (shape changed)"
else
    # shellcheck disable=SC2329 # the stubs and fakes are called by configure_provider
    run_configure_provider() {
        (
            umask 022
            step() { :; }; info() { :; }; ok() { :; }; warn() { :; }
            die() { echo "died: $*"; exit 1; }
            ensure_storage_root() { mkdir -p "$1"; }
            cp_scan() {
                local f
                for f in "$CP_DIR/ws/data"/* "$CP_DIR/ws/data"/.[!.]*; do
                    [ -f "$f" ] || continue
                    grep -qF "$CP_KEY" "$f" || continue
                    case "$(mode_of "$f")" in *00) ;; *) echo "exposed: $(basename "$f") $(mode_of "$f")"; exit 2 ;; esac
                done
            }
            chmod() { [ -z "${CP_CHMOD_FAILS:-}" ] || return 1; cp_scan; command chmod "$@"; }
            mv() { cp_scan; command mv "$@"; }
            export LUCIDOS_WORKSPACE="$CP_DIR/ws" LUCIDOS_HOME="$CP_DIR" OPENAI_API_KEY="${CP_RUN_KEY-$CP_KEY}" VERTEX_PROJECT_ID=''
            # shellcheck source=/dev/null
            . "$CP_DIR/configure_provider.sh"
            configure_provider
        )
    }
    mkdir -p "$CP_DIR/ws/data"
    printf 'MY_SETTING=kept\n' > "$CP_ENV"; chmod 644 "$CP_ENV"
    out="$(run_configure_provider 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ "$(mode_of "$CP_ENV")" = 600 ] && grep -qx "OPENAI_API_KEY=$CP_KEY" "$CP_ENV" \
       && grep -qx 'MY_SETTING=kept' "$CP_ENV"; then
        pass "an existing 0644 data/.env is rewritten at 600 with no readable copy at any step"
    else
        fail "rc=$rc mode=$(mode_of "$CP_ENV"): $out"
    fi
    out="$(run_configure_provider 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ "$(grep -c "^OPENAI_API_KEY=" "$CP_ENV")" = 1 ]; then
        pass "a re-run replaces the managed block instead of adding a second"
    else
        fail "re-run: rc=$rc: $out $(cat "$CP_ENV")"
    fi
    if [ -z "$(find "$CP_DIR/ws/data" -name '.env?*')" ]; then pass "no temp file is left behind"; else fail "left behind: $(ls -A "$CP_DIR/ws/data")"; fi
    rm -f "$CP_ENV"
    out="$(run_configure_provider 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ "$(mode_of "$CP_ENV")" = 600 ] && grep -qx "OPENAI_API_KEY=$CP_KEY" "$CP_ENV"; then
        pass "a first install creates data/.env at 600"
    else
        fail "first install: rc=$rc mode=$(mode_of "$CP_ENV" 2>/dev/null): $out"
    fi
    out="$(CP_CHMOD_FAILS=1 run_configure_provider 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -q "died:"; then
        pass "a failed chmod stops the install"
    else
        fail "a failed chmod was swallowed (rc=$rc): $out"
    fi
    # A re-run with no credentials keeps the existing provider and only
    # tightens the mode. The old key differs from CP_KEY, so the scan ignores it.
    printf 'OPENAI_API_KEY=sk-cp-old\n' > "$CP_ENV"; chmod 644 "$CP_ENV"
    out="$(CP_RUN_KEY='' run_configure_provider 2>&1)"; rc=$?
    if [ $rc -eq 0 ] && [ "$(mode_of "$CP_ENV")" = 600 ] && grep -qx 'OPENAI_API_KEY=sk-cp-old' "$CP_ENV"; then
        pass "a re-run with no credentials tightens an existing data/.env to 600"
    else
        fail "no-credential re-run: rc=$rc mode=$(mode_of "$CP_ENV"): $out"
    fi
    chmod 644 "$CP_ENV"
    out="$(CP_RUN_KEY='' CP_CHMOD_FAILS=1 run_configure_provider 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && echo "$out" | grep -q "died:"; then
        pass "a failed chmod on a no-credential re-run stops the install"
    else
        fail "a failed chmod on a no-credential re-run was swallowed (rc=$rc): $out"
    fi
fi
rm -rf "$CP_DIR"

# ── INTEGRATION: a re-run keeps the unit's TLS and provider env ──────────────
# The Settings update command passes only --name and --prefix, so such a re-run
# must keep the unit's TLS pair and provider keys. Fake service managers let both
# the launchd and the systemd path register on any host; the health wait then
# fails fast, after the unit is written.
make_service_fakebin() {   # <uname -s>
    local dir; dir="$(mktemp -d)"
    # shellcheck disable=SC2016 # $1 and $0 belong to the generated stubs
    {
        printf '#!/bin/sh\n[ "$1" = "-s" ] && { echo %s; exit 0; }\nexec /usr/bin/uname "$@"\n' "$1" > "$dir/uname"
        printf '#!/bin/sh\nS="$(dirname "$0")/loaded"\ncase "$1" in\n  print) [ -f "$S" ]; exit ;;\n  bootstrap|load) : > "$S" ;;\n  bootout|remove) rm -f "$S" ;;\nesac\nexit 0\n' > "$dir/launchctl"
        printf '#!/bin/sh\n[ "$2" = "is-active" ] && exit 1\nexit 0\n' > "$dir/systemctl"
        printf '#!/bin/sh\nexit 0\n' > "$dir/loginctl"
    }
    chmod +x "$dir"/*
    printf '%s' "$dir"
}
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
# Every character the two unit escapers rewrite, so the read-back must decode.
KEEP_KEY='sk-keep%2"q\b&<x>'
for KEEP_OS in Darwin Linux; do
    echo ""
    echo "test: a bare re-run keeps the TLS and provider env ($KEEP_OS)"
    FB="$(make_service_fakebin "$KEEP_OS")"
    PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
    CERTS="$(mktemp -d)"; : > "$CERTS/a.crt"; : > "$CERTS/a.key"; : > "$CERTS/b.crt"; : > "$CERTS/b.key"
    if [ "$KEEP_OS" = Darwin ]; then
        UNIT="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.keep.plist"
    else
        UNIT="$FAKEHOME/.config/systemd/user/lucidos-gateway-keep.service"
    fi
    keep_install() {   # <OPENAI_API_KEY> <VERTEX_PROJECT_ID> <install.sh args...>
        local key="$1" project="$2"; shift 2
        PATH="$FB:$PATH" HOME="$FAKEHOME" XDG_CONFIG_HOME='' LUCIDOS_GATEWAY_DATA='' LUCIDOS_HEALTH_TIMEOUT=1 \
            OPENAI_API_KEY="$key" VERTEX_PROJECT_ID="$project" VERTEX_REGION='' LUCIDOS_BIND='' \
            LUCIDOS_TLS_CERT='' LUCIDOS_TLS_KEY='' LUCIDOS_NO_TLS='' LUCIDOS_NO_PROVIDER_KEYS='' \
            bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name keep "$@" 2>&1
    }
    keep_install "$KEEP_KEY" proj-1 --port 59261 --tls-cert "$CERTS/a.crt" --tls-key "$CERTS/a.key" >/dev/null
    first="$(cat "$UNIT" 2>/dev/null)"
    if has "$first" "LUCIDOS_TLS_CERT" && has "$first" "proj-1"; then
        pass "the first install baked TLS and provider env"
    else
        fail "the first install wrote no TLS or provider env at $UNIT: $first"
    fi

    out="$(keep_install '' '')"
    if [ -n "$first" ] && [ "$(cat "$UNIT" 2>/dev/null)" = "$first" ]; then
        pass "a re-run with only --name and --prefix rewrites the unit unchanged"
    else
        fail "the bare re-run changed the unit: $(diff <(printf '%s\n' "$first") "$UNIT")"
    fi
    if [ "$(mode_of "$UNIT")" = 600 ]; then pass "the kept provider key stays at mode 600"; else fail "unit mode $(mode_of "$UNIT")"; fi
    if has "$out" "https://localhost:59261"; then pass "the re-run opens https on localhost"; else fail "expected an https local URL: $out"; fi

    keep_install sk-new '' --tls-cert "$CERTS/b.crt" --tls-key "$CERTS/b.key" >/dev/null
    now="$(cat "$UNIT" 2>/dev/null)"
    if has "$now" "$CERTS/b.crt" && has "$now" "$CERTS/b.key" && ! has "$now" "$CERTS/a.crt"; then
        pass "explicit TLS flags replace the kept pair"
    else
        fail "the new TLS pair did not win: $now"
    fi
    if has "$now" "sk-new" && ! has "$now" "sk-keep" && has "$now" "proj-1"; then
        pass "an explicit key wins, and the unset one is still kept"
    else
        fail "provider env after an explicit key: $now"
    fi

    out="$(keep_install '' '' --no-tls)"
    now="$(cat "$UNIT" 2>/dev/null)"
    if ! has "$now" "LUCIDOS_TLS_" && has "$out" "https://localhost:59261"; then
        pass "--no-tls drops the kept pair"
    else
        fail "--no-tls kept TLS: $out"
    fi

    keep_install '' '' --no-provider-keys >/dev/null
    now="$(cat "$UNIT" 2>/dev/null)"
    if ! has "$now" "OPENAI_API_KEY" && ! has "$now" "proj-1" && [ "$(mode_of "$UNIT")" = 644 ]; then
        pass "--no-provider-keys drops the kept keys"
    else
        fail "--no-provider-keys kept a key (mode $(mode_of "$UNIT")): $now"
    fi

    rm -f "$CERTS/b.crt" "$CERTS/b.key"
    keep_install '' '' --tls-cert "$CERTS/a.crt" --tls-key "$CERTS/a.key" >/dev/null
    # A hand edit the reader cannot parse: a trailing comment, or systemd's unquoted form.
    if [ "$KEEP_OS" = Darwin ]; then
        sed 's|<key>LUCIDOS_TLS_CERT</key>|& <!-- edited -->|' "$UNIT" > "$UNIT.new"
    else
        sed 's|^Environment="\(LUCIDOS_TLS_CERT=.*\)"$|Environment=\1|' "$UNIT" > "$UNIT.new"
    fi
    mv "$UNIT.new" "$UNIT"
    out="$(keep_install '' '')"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "$UNIT sets LUCIDOS_TLS_CERT"; then
        pass "a unit edited into an unreadable form fails closed"
    else
        fail "expected a refusal for the unreadable unit (rc=$rc): $out"
    fi

    keep_install '' '' --tls-cert "$CERTS/a.crt" --tls-key "$CERTS/a.key" >/dev/null
    rm -f "$CERTS/a.crt"
    out="$(keep_install '' '' --bind all)"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "$CERTS/a.crt" && has "$out" "--no-tls"; then
        pass "a kept cert that is gone fails closed and names --no-tls"
    else
        fail "expected a refusal for the missing kept cert (rc=$rc): $out"
    fi
    if [ ! -e "$FAKEHOME/.lucidos/network.toml" ]; then
        pass "the refusal comes before the machine-global network.toml write"
    else
        fail "the refused re-run still wrote network.toml"
    fi
    # The service starts in another folder, so it needs full paths.
    WORK="$(mktemp -d)"; : > "$WORK/host.crt"; : > "$WORK/host.key"
    in_work() {   # <LUCIDOS_GATEWAY_DATA> <install.sh args...>
        local data="$1"; shift
        (cd "$WORK" && PATH="$FB:$PATH" HOME="$FAKEHOME" XDG_CONFIG_HOME='' LUCIDOS_GATEWAY_DATA="$data" \
            LUCIDOS_HEALTH_TIMEOUT=1 OPENAI_API_KEY='' VERTEX_PROJECT_ID='' VERTEX_REGION='' LUCIDOS_BIND='' \
            LUCIDOS_TLS_CERT='' LUCIDOS_TLS_KEY='' LUCIDOS_NO_TLS='' LUCIDOS_NO_PROVIDER_KEYS='' \
            bash "$INSTALL" --from-tarball "$TARBALL" "$@" 2>&1)
    }
    RELUNIT="$(dirname "$UNIT")/$(basename "$UNIT" | sed 's/keep/rel/')"
    out="$(in_work mydata --prefix pfx --name rel --port 59262 --tls-cert host.crt --tls-key ./host.key)"
    now="$(cat "$RELUNIT" 2>/dev/null)"
    missing=""
    for want in "$WORK/host.crt" "$WORK/host.key" "$WORK/mydata/fastembed" "$WORK/pfx/runtime/current/lucidos-gateway"; do
        has "$now" "$want" || missing="$missing $want"
    done
    if [ -n "$now" ] && [ -z "$missing" ]; then
        pass "relative flags and LUCIDOS_GATEWAY_DATA reach the unit as full paths"
    else
        fail "the unit lacks:$missing: $out $now"
    fi
    if [ -x "$WORK/pfx/runtime/current/lucidos-gateway" ]; then
        pass "a relative --prefix leaves a working runtime/current"
    else
        fail "runtime/current dangles: $(readlink "$WORK/pfx/runtime/current")"
    fi

    out="$(in_work '' --prefix pfx --name rel --no-launch --tls-cert gone.crt --tls-key host.key)"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "file not found: $WORK/gone.crt"; then
        pass "a missing relative cert is refused by its full path"
    else
        fail "expected a refusal naming $WORK/gone.crt (rc=$rc): $out"
    fi

    # An older installer wrote the flags as typed. The files exist here, so only
    # the relative form can be what stops the run.
    sed "s|$WORK/host|host|" "$RELUNIT" > "$RELUNIT.new"; mv "$RELUNIT.new" "$RELUNIT"
    before="$(cat "$RELUNIT")"
    out="$(in_work mydata --prefix pfx --name rel)"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "--tls-cert" && has "$out" "host.crt" && [ "$(cat "$RELUNIT")" = "$before" ]; then
        pass "a unit that holds a relative TLS pair is refused, unchanged"
    else
        fail "expected a refusal for the relative TLS pair (rc=$rc): $out"
    fi
    in_work mydata --prefix pfx --name rel --tls-cert host.crt --tls-key host.key >/dev/null
    if has "$(cat "$RELUNIT")" "$WORK/host.crt"; then
        pass "passing the pair again repairs that unit"
    else
        fail "the unit still holds a relative pair: $(cat "$RELUNIT")"
    fi

    # A custom data folder: the unit is the only record of it.
    MNT="$(cd "$(mktemp -d)" && pwd -P)"
    DEF="$(dirname "$UNIT")/$(basename "$UNIT" | sed 's/keep/default/')"
    fresh_home() { rm -rf "$FAKEHOME"; mkdir -p "$FAKEHOME"; rm -f "$FB/loaded"; }
    re_run() {   # <LUCIDOS_GATEWAY_DATA> <LUCIDOS_PREFIX> <install.sh args...>
        local data="$1" pfx="$2"; shift 2
        PATH="$FB:$PATH" HOME="$FAKEHOME" XDG_CONFIG_HOME='' LUCIDOS_GATEWAY_DATA="$data" LUCIDOS_PREFIX="$pfx" \
            LUCIDOS_INSTANCE='' LUCIDOS_PORT='' LUCIDOS_HEALTH_TIMEOUT=1 OPENAI_API_KEY='' VERTEX_PROJECT_ID='' \
            VERTEX_REGION='' LUCIDOS_BIND='' LUCIDOS_NO_TLS='' LUCIDOS_NO_PROVIDER_KEYS='' \
            bash "$INSTALL" --from-tarball "$TARBALL" "$@" 2>&1
    }
    unchanged() {   # <before> <label> <output>
        if [ -n "$1" ] && [ "$(cat "$DEF" 2>/dev/null)" = "$1" ]; then
            pass "$2"
        else
            fail "$2: $(diff <(printf '%s\n' "$1") "$DEF" 2>&1): $3"
        fi
    }
    make_unreadable() {   # <variable>, by a hand edit the reader cannot parse
        if [ "$KEEP_OS" = Darwin ]; then
            sed "s|<key>$1</key>|& <!-- edited -->|" "$DEF" > "$DEF.new"
        else
            sed "s|^Environment=\"\\($1=.*\\)\"\$|Environment=\\1|" "$DEF" > "$DEF.new"
        fi
        mv "$DEF.new" "$DEF"
    }

    fresh_home
    CUSTOM="$MNT/data/My & 100% \"files\""; PFX="$MNT/pfx"
    re_run "$CUSTOM" "$PFX" --port 59263 >/dev/null
    first="$(cat "$DEF" 2>/dev/null)"
    out="$(re_run '' "$PFX")"
    unchanged "$first" "a bare re-run keeps the custom data folder and port" "$out"
    if has "$out" "Keeping the data folder $CUSTOM"; then
        pass "the re-run names the folder it keeps"
    else
        fail "no mention of the kept folder: $out"
    fi
    out="$(re_run '' '')"
    unchanged "$first" "a re-run without --prefix keeps the prefix too" "$out"
    if [ ! -e "$FAKEHOME/.lucidos/runtime" ]; then
        pass "no runtime lands in the default prefix"
    else
        fail "a second runtime was extracted: $out"
    fi
    out="$(re_run '' '' --prefix "$MNT/pfx2")"; now="$(cat "$DEF")"
    if has "$now" "$MNT/pfx2/runtime/current" && has "$now" 59263 && has "$out" "Keeping the data folder $CUSTOM"; then
        pass "--prefix moves the runtime and leaves the data folder"
    else
        fail "--prefix: $out $now"
    fi
    re_run "$MNT/moved" '' >/dev/null; now="$(cat "$DEF")"
    if has "$now" "$MNT/moved/fastembed" && ! has "$now" "My "; then
        pass "LUCIDOS_GATEWAY_DATA on this run moves the instance"
    else
        fail "the explicit folder did not win: $now"
    fi

    # An older Settings card guesses the name and prefix from the data folder.
    for BASE in lucidos My_Data; do
        fresh_home
        re_run "$MNT/guess/$BASE" '' --port 59264 >/dev/null
        first="$(cat "$DEF")"; : > "$FB/loaded"
        out="$(re_run '' '' --name "$BASE" --prefix "$MNT/guess")"; rc=$?
        if [ $rc -ne 0 ] && has "$out" "belongs to instance 'default'" && has "$out" "sh -s -- --name default" \
            && [ ! -e "$MNT/guess/runtime" ] && [ "$(find "$(dirname "$DEF")" -type f | wc -l)" -eq 1 ] && [ -f "$FB/loaded" ]; then
            pass "an old Settings command for '$BASE' stops and prints the right one"
        else
            fail "expected a refusal that changes nothing (rc=$rc): $out"
        fi
        unchanged "$first" "the owner's unit is untouched" "$out"
    done
    ln -s "$MNT/guess" "$MNT/link"
    out="$(re_run "$MNT/link/My_Data" '' --name other)"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "belongs to instance 'default'"; then
        pass "a symlink to an owned folder is refused"
    else
        fail "symlinked folder (rc=$rc): $out"
    fi
    # An install that already ran the wrong command has two services on one folder.
    TWIN="$(dirname "$UNIT")/$(basename "$UNIT" | sed 's/keep/twin/')"
    cp "$DEF" "$TWIN"
    out="$(re_run '' '')"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "--name twin"; then
        pass "two services on one folder stop the run and name the one to remove"
    else
        fail "expected a way out of a shared folder (rc=$rc): $out"
    fi

    for VAR in LUCIDOS_GATEWAY_DATA LUCIDOS_ENGINE_BIN; do
        fresh_home
        re_run "$MNT/bad" "$PFX" --port 59265 >/dev/null
        make_unreadable "$VAR"; first="$(cat "$DEF")"
        out="$(re_run '' '')"; rc=$?
        if [ $rc -ne 0 ] && has "$out" "$DEF" && has "$out" "$VAR"; then
            pass "an unreadable $VAR stops the run"
        else
            fail "expected a refusal for $VAR (rc=$rc): $out"
        fi
        unchanged "$first" "and changes nothing" "$out"
        re_run "$MNT/bad" '' --prefix "$PFX" >/dev/null
        if [ "$(cat "$DEF")" != "$first" ] && has "$(cat "$DEF")" "$MNT/bad/fastembed"; then
            pass "naming both on the run gets past it"
        else
            fail "naming the values did not repair the unit"
        fi
    done
    sed "s|$MNT/bad|bad|; s|$PFX|pfx|" "$DEF" > "$DEF.new"; mv "$DEF.new" "$DEF"
    out="$(re_run '' '')"; rc=$?
    if [ $rc -ne 0 ] && has "$out" "relative"; then
        pass "a relative path in the unit stops the run"
    else
        fail "relative unit path (rc=$rc): $out"
    fi
    rm -rf "$MNT"
    rm -rf "$FB" "$PREFIX" "$FAKEHOME" "$CERTS" "$WORK"
done
rm -rf "$REL"

echo ""
echo "install: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
