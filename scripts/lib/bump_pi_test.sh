#!/bin/bash
# Hermetic: the repo copy and every scratch file live in one temp folder.
# Stubs stand in for curl, uname and the contract suite, so no request leaves the host.
# The only signal goes from the contract stub to the bump that started it.
set -Eeuo pipefail
trap 'echo "FAIL: bump_pi_test line $LINENO" >&2' ERR
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/pi-bump-test.XXXXXX")"
SCRATCH="$(cd "$SCRATCH" && pwd -P)"
trap 'rm -rf "$SCRATCH"' EXIT
REPO="$SCRATCH/repo"
CONTRACT_DIR="$REPO/scripts/pi-contract"
mkdir -p "$CONTRACT_DIR" "$SCRATCH/bin" "$SCRATCH/tmp" \
    "$REPO/crates/lucidos-engine/src/engine/pi_install"
cp "$ROOT/scripts/bump-pi.sh" "$REPO/scripts/"
PIN="$REPO/crates/lucidos-engine/src/engine/pi_install/pin.rs"
cp "$ROOT/crates/lucidos-engine/src/engine/pi_install/pin.rs" "$PIN"
SUMS="$SCRATCH/SHA256SUMS"
RELEASE="$SCRATCH/release.json"
export BUMP_PI_TEST_DIR="$SCRATCH"
export TMPDIR="$SCRATCH/tmp"

# A pi left over from an earlier bump. The suite must never run on it.
printf '#!/bin/sh\necho 0.0.1\n' > "$SCRATCH/stale-pi"
chmod +x "$SCRATCH/stale-pi"
export PI_CONTRACT_BIN="$SCRATCH/stale-pi"

# Serves the fixture archive at the release's archive URLs and refuses every other request.
cat > "$SCRATCH/bin/curl" <<'STUB'
#!/bin/bash
url=
output=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output) output="$2"; shift 2 ;;
        https://*) url="$1"; shift ;;
        *) shift ;;
    esac
done
printf '%s\n' "$url" >> "$BUMP_PI_TEST_DIR/requests"
if grep -Fxq -- "$url" "$BUMP_PI_TEST_DIR/archive-urls" 2>/dev/null; then
    cp "$BUMP_PI_TEST_DIR/archive.tar.gz" "$output"
    exit 0
fi
printf 'Network is forbidden in bump_pi_test\n' >&2
exit 99
STUB
cat > "$SCRATCH/bin/uname" <<'STUB'
#!/bin/bash
case "${1:-}" in
    -s) cat "$BUMP_PI_TEST_DIR/uname-s" ;;
    -m) cat "$BUMP_PI_TEST_DIR/uname-m" ;;
    *) exit 2 ;;
esac
STUB
chmod +x "$SCRATCH/bin/curl" "$SCRATCH/bin/uname"
export PATH="$SCRATCH/bin:$PATH"

# Records what the bump handed the suite, and the version of the pi it named.
contract_stub() {
    cat > "$CONTRACT_DIR/run.sh" <<'STUB'
#!/bin/bash
set -eu
here="$(dirname "$0")"
printf '%s\n' "$@" > "$here/arguments"
printf '%s\n' "${PI_CONTRACT_BIN-unset}" > "$here/inherited"
[ "$1" = --pi ]
"$2" --version > "$here/version"
STUB
}

host() {
    printf '%s\n' "$1" > "$SCRATCH/uname-s"
    printf '%s\n' "$2" > "$SCRATCH/uname-m"
}

# The archive pin.rs lists for a Rust target OS and architecture.
pinned_archive() {
    python3 - "$PIN" "$1" "$2" <<'PY'
import pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
print(re.search(rf'target_os: "{sys.argv[2]}",\s*target_arch: "{sys.argv[3]}",\s*file_name: "([^"]+)"', source)[1])
PY
}

# Builds release $1: an archive whose pi reports $2 and whose package.json names $3.
# $4 names one more top-level member. The checksums, sizes and archive URLs of
# that release go beside it.
fixture() {
    local version="$1" reported="${2:-$1}" packaged="${3:-$1}" beside="${4:-}"
    local -a members=(pi)
    rm -rf "$SCRATCH/tree"
    mkdir -p "$SCRATCH/tree/pi"
    printf '#!/bin/sh\necho %s\n' "$reported" > "$SCRATCH/tree/pi/pi"
    chmod +x "$SCRATCH/tree/pi/pi"
    printf '{"version": "%s"}\n' "$packaged" > "$SCRATCH/tree/pi/package.json"
    if [ -n "$beside" ]; then
        : > "$SCRATCH/tree/$beside"
        members+=("$beside")
    fi
    tar -czf "$SCRATCH/archive.tar.gz" -C "$SCRATCH/tree" "${members[@]}"
    python3 - "$PIN" "$version" "$SCRATCH" <<'PY'
import hashlib, json, pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
version, scratch = sys.argv[2], pathlib.Path(sys.argv[3])
files = re.findall(r'file_name: "([^"]+)"', source)
template = re.search(r'pub const URL_TEMPLATE: &str\s*=\s*"([^"]+)";', source)[1]
archive = (scratch / 'archive.tar.gz').read_bytes()
digest = hashlib.sha256(archive).hexdigest()
(scratch / 'release.json').write_text(json.dumps({'assets': [{'name': name, 'size': len(archive)} for name in files]}))
(scratch / 'SHA256SUMS').write_text(''.join(f'{digest}  {name}\n' for name in files))
(scratch / 'archive-urls').write_text(''.join(
    template.replace('{version}', version).replace('{archive}', name) + '\n' for name in files))
PY
}

# The bump leaves no scratch folder behind, in the temp folder or in the repo.
left_nothing_behind() {
    [ -z "$(ls -A "$TMPDIR")" ]
    [ -z "$(find "$REPO" -mindepth 1 -maxdepth 1 ! -name crates ! -name scripts)" ]
}

# The suite got `--pi <absolute path>` alone, for a pi of version $1 outside the repo.
suite_ran_on() {
    local pi
    [ "$(wc -l < "$CONTRACT_DIR/arguments")" -eq 2 ]
    [ "$(sed -n 1p "$CONTRACT_DIR/arguments")" = --pi ]
    pi="$(sed -n 2p "$CONTRACT_DIR/arguments")"
    case "$pi" in
        "$TMPDIR"/*) ;;
        *) echo "FAIL: the suite got a pi outside the bump's temp folder: $pi" >&2; exit 1 ;;
    esac
    [ "$(cat "$CONTRACT_DIR/inherited")" = unset ]
    [ "$(cat "$CONTRACT_DIR/version")" = "$1" ]
}

# Each row: uname -s, uname -m, the Rust target they name, and a release to pin there.
contract_stub
while read -r kernel machine target_os target_arch version; do
    host "$kernel" "$machine"
    fixture "$version"
    : > "$SCRATCH/requests"
    rm -f "$CONTRACT_DIR/arguments"
    bash "$REPO/scripts/bump-pi.sh" "$version" --sha256sums "$SUMS" --release-json "$RELEASE" < /dev/null
    grep -Fq "pub const VERSION: &str = \"$version\";" "$PIN"
    suite_ran_on "$version"
    archive="$(pinned_archive "$target_os" "$target_arch")"
    [ "$(cat "$SCRATCH/requests")" = "$(grep -F -- "/$archive" "$SCRATCH/archive-urls")" ]
    left_nothing_behind
done <<'HOSTS'
Darwin arm64 macos aarch64 9.8.7
Darwin x86_64 macos x86_64 9.8.8-alpha.1
Linux x86_64 linux x86_64 9.8.8+build.01
Linux aarch64 linux aarch64 9.8.8-rc.1+build.2
HOSTS
python3 - "$PIN" "$SCRATCH/archive.tar.gz" <<'PY'
import hashlib, pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
archive = pathlib.Path(sys.argv[2]).read_bytes()
assert re.findall(r'size_bytes: (\d+)', source) == [str(len(archive))] * 4
assert re.findall(r'sha256: "([^"]+)"', source) == [hashlib.sha256(archive).hexdigest()] * 4
PY

cp "$PIN" "$SCRATCH/before"
refused() {
    rm -f "$CONTRACT_DIR/arguments"
    if bash "$REPO/scripts/bump-pi.sh" "$@" > "$SCRATCH/error" 2>&1 < /dev/null; then
        echo "FAIL: accepted an invalid bump: $*" >&2
        exit 1
    fi
    cmp "$PIN" "$SCRATCH/before"
    left_nothing_behind
}
suite_did_not_run() {
    [ ! -e "$CONTRACT_DIR/arguments" ]
}

fixture 9.8.8
printf 'broken\n' > "$SCRATCH/bad-sums"
refused 9.8.8 --sha256sums "$SCRATCH/bad-sums" --release-json "$RELEASE"
head -n 3 "$SUMS" > "$SCRATCH/missing-sums"
refused 9.8.8 --sha256sums "$SCRATCH/missing-sums" --release-json "$RELEASE"
cat "$SUMS" "$SUMS" > "$SCRATCH/duplicate-sums"
refused 9.8.8 --sha256sums "$SCRATCH/duplicate-sums" --release-json "$RELEASE"
refused v9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
for version in 9.8.8-.. 9.8.8-01 9.8.8-alpha..1; do
    refused "$version" --sha256sums "$SUMS" --release-json "$RELEASE"
done

# The archive must be the one the pin names: its hash, its size and its version.
sed "s/^[0-9a-f]*/$(printf '%064d' 0)/" "$SUMS" > "$SCRATCH/other-sums"
refused 9.8.8 --sha256sums "$SCRATCH/other-sums" --release-json "$RELEASE"
grep -q 'SHA-256' "$SCRATCH/error"
suite_did_not_run
sed 's/"size": [0-9]*/"size": 12345/g' "$RELEASE" > "$SCRATCH/other-sizes.json"
refused 9.8.8 --sha256sums "$SUMS" --release-json "$SCRATCH/other-sizes.json"
grep -q 'bytes' "$SCRATCH/error"
suite_did_not_run
fixture 9.8.8 9.8.6
refused 9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'reports' "$SCRATCH/error"
suite_did_not_run
fixture 9.8.8 9.8.8 9.8.6
refused 9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'package.json' "$SCRATCH/error"
suite_did_not_run
# An archive the installer refuses is never pinned, though system tar unpacks it.
fixture 9.8.8 9.8.8 9.8.8 README
refused 9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'an install would refuse .* an invalid or duplicate path: README' "$SCRATCH/error"
suite_did_not_run

# A host no archive runs on stops before any request.
fixture 9.8.8
host Plan9 mips
: > "$SCRATCH/requests"
refused 9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'this host' "$SCRATCH/error"
[ ! -s "$SCRATCH/requests" ]
host Linux x86_64

rm "$CONTRACT_DIR/run.sh"
refused 9.8.8 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'contract suite is missing' "$SCRATCH/error"
# A failing contract fails the bump and keeps the previous pin.
fixture 9.8.9
printf '#!/bin/bash\nexit 17\n' > "$CONTRACT_DIR/run.sh"
refused 9.8.9 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'contract suite failed for pi 9.8.9' "$SCRATCH/error"
# So does a bump that is told to stop while the suite runs, even if the suite passes.
cat > "$CONTRACT_DIR/run.sh" <<'STUB'
#!/bin/bash
kill -TERM "$PPID"
exit 0
STUB
refused 9.8.9 --sha256sums "$SUMS" --release-json "$RELEASE"
grep -q 'interrupted' "$SCRATCH/error"
refused 9.9.0 --release-json "$RELEASE"
grep -q 'Network is forbidden' "$SCRATCH/error"
echo 'PASS bump-pi: suite runs on the pinned archive, validation, stop and failure keep the pin, no network'
