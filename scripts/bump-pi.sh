#!/bin/bash
# Update the Rust pi pin from a release's SHA256SUMS. The new pin is kept only
# when the pi contract suite passes on that release's archive for this host.
# Usage: scripts/bump-pi.sh VERSION [--sha256sums FILE] [--release-json FILE]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PIN="$ROOT/crates/lucidos-engine/src/engine/pi_install/pin.rs"
CONTRACT="$ROOT/scripts/pi-contract/run.sh"
VERSION="${1:?Usage: bump-pi.sh VERSION [--sha256sums FILE]}"
shift
SUMS=
RELEASE_JSON=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --sha256sums) SUMS="${2:?Missing checksum file}"; shift 2 ;;
        --release-json) RELEASE_JSON="${2:?Missing release metadata file}"; shift 2 ;;
        *) echo 'Usage: bump-pi.sh VERSION [--sha256sums FILE] [--release-json FILE]' >&2; exit 2 ;;
    esac
done
if [ ! -f "$CONTRACT" ]; then
    echo "The pi pin is unchanged: the contract suite is missing: $CONTRACT" >&2
    exit 1
fi

# The suite runs the archive of this host, named as pin.rs names a Rust target.
case "$(uname -s)" in
    Darwin) HOST_OS=macos ;;
    Linux) HOST_OS=linux ;;
    *) HOST_OS= ;;
esac
case "$(uname -m)" in
    arm64 | aarch64) HOST_ARCH=aarch64 ;;
    x86_64 | amd64) HOST_ARCH=x86_64 ;;
    *) HOST_ARCH= ;;
esac
if [ -z "$HOST_OS" ] || [ -z "$HOST_ARCH" ]; then
    echo "The pi pin is unchanged: no pi archive runs on this host ($(uname -s) $(uname -m))," \
        'so the contract suite cannot check a new pin here' >&2
    exit 1
fi

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/pi-bump.XXXXXX")"
SCRATCH="$(cd "$SCRATCH" && pwd -P)"
REASON='the bump stopped early'
# A pin the contract suite did not pass on is never kept, whatever ends the bump.
# The saved pin is deleted only once the suite passed.
finish() {
    if [ -f "$SCRATCH/previous-pin" ]; then
        if ! cmp -s "$SCRATCH/previous-pin" "$PIN" &&
            ! { cp "$SCRATCH/previous-pin" "$PIN.restore" && mv -f "$PIN.restore" "$PIN"; }; then
            echo "Could not restore the previous pi pin. It is saved at $SCRATCH/previous-pin" >&2
            return
        fi
        echo "Kept the previous pi pin: $REASON" >&2
    fi
    rm -rf "$SCRATCH"
}
trap finish EXIT
trap 'REASON=interrupted; exit 130' INT
trap 'REASON=interrupted; exit 143' TERM
trap 'REASON=interrupted; exit 129' HUP
fail() {
    REASON="$1"
    exit 1
}
fetch() {
    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        "$1" --output "$2"
}
sha256_of() {
    local line
    if command -v sha256sum > /dev/null 2>&1; then
        line="$(sha256sum "$1")" || return 1
    elif command -v shasum > /dev/null 2>&1; then
        line="$(shasum -a 256 "$1")" || return 1
    else
        echo 'Neither sha256sum nor shasum is installed' >&2
        return 1
    fi
    printf '%s\n' "${line%% *}"
}

python3 -I - "$PIN" "$VERSION" "$SCRATCH/url" "$SCRATCH/archive-url" <<'PY'
import pathlib, re, sys
pin, version, sums_output, archive_output = sys.argv[1:]
number = r'(?:0|[1-9][0-9]*)'
prerelease = rf'(?:{number}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
semantic_version = (rf'{number}\.{number}\.{number}'
                    rf'(?:-{prerelease}(?:\.{prerelease})*)?'
                    r'(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?')
if not re.fullmatch(semantic_version, version):
    raise SystemExit('Expected a semantic version without a tag prefix')
source = pathlib.Path(pin).read_text()
match = re.search(r'pub const URL_TEMPLATE: &str\s*=\s*"([^"]+)";', source)
if not match:
    raise SystemExit('The pi pin URL template is missing or malformed')
release = match[1].replace('{version}', version)
url = release.replace('{archive}', 'SHA256SUMS')
if not url.startswith('https://') or '{' in url or '{archive}' not in release:
    raise SystemExit('The pi pin must have a complete HTTPS URL template')
pathlib.Path(sums_output).write_text(url)
pathlib.Path(archive_output).write_text(release)
PY
if [ -z "$SUMS" ]; then
    SUMS="$SCRATCH/SHA256SUMS"
    fetch "$(cat "$SCRATCH/url")" "$SUMS"
fi
if [ -z "$RELEASE_JSON" ]; then
    RELEASE_JSON="$SCRATCH/release.json"
    RELEASE_URL="$(python3 -I - "$SCRATCH/url" <<'PYURL'
import pathlib, re, sys
url = pathlib.Path(sys.argv[1]).read_text()
match = re.fullmatch(r'https://github.com/(.+)/releases/download/([^/]+)/SHA256SUMS', url)
if not match:
    raise SystemExit('Expected a GitHub release URL in the pi pin')
print(f'https://api.github.com/repos/{match[1]}/releases/tags/{match[2]}')
PYURL
)"
    fetch "$RELEASE_URL" "$RELEASE_JSON"
fi
cp "$PIN" "$SCRATCH/previous-pin"
python3 -I - "$PIN" "$VERSION" "$SUMS" "$RELEASE_JSON" <<'PY'
import json, pathlib, re, sys
pin_path, version, sums_path, release_path = sys.argv[1:]
assets = json.loads(pathlib.Path(release_path).read_text())["assets"]
sizes = {a["name"]: a["size"] for a in assets}
if len(sizes) != len(assets):
    raise SystemExit("Duplicate release asset")
pin = pathlib.Path(pin_path)
source = pin.read_text()
sums = {}
for line in pathlib.Path(sums_path).read_text().splitlines():
    match = re.fullmatch(r'([0-9a-fA-F]{64})\s+\*?(\S+)', line)
    if not match:
        raise SystemExit('Malformed SHA256SUMS line')
    digest, name = match.groups()
    if name in sums:
        raise SystemExit(f'Duplicate checksum for {name}')
    sums[name] = digest.lower()
pattern = r'(file_name: "([^"]+)",\s*sha256: ")[^"]+("[ ,]*\n)'
archives = re.findall(pattern, source)
if len(archives) != 4 or len({a[1] for a in archives}) != len(archives):
    raise SystemExit('Expected exactly four distinct archives in the pi pin')
for _, name, _ in archives:
    if name not in sums:
        raise SystemExit(f'Missing checksum for {name}')
    if type(sizes.get(name)) is not int or sizes[name] <= 0:
        raise SystemExit(f'Missing or invalid archive size for {name}')
source, count = re.subn(r'(pub const VERSION: &str = ")[^"]+(";)',
                        lambda m: m[1] + version + m[2], source)
if count != 1:
    raise SystemExit('Expected one pi version definition')
source = re.sub(pattern, lambda m: m[1] + sums[m[2]] + m[3], source)
source, count = re.subn(r'(file_name: "([^"]+)",\s*sha256: "[^"]+",\s*size_bytes: )\d+',
                        lambda m: m[1] + str(sizes[m[2]]), source)
if count != 4:
    raise SystemExit('Expected four archive sizes in the pi pin')
temporary = pin.with_suffix('.rs.tmp')
temporary.write_text(source)
temporary.replace(pin)
PY

# The archive is checked against the pin as rewritten: what an install will enforce.
python3 -I - "$PIN" "$HOST_OS" "$HOST_ARCH" "$SCRATCH/archive-url" > "$SCRATCH/host-archive" <<'PY'
import pathlib, re, sys
pin, host_os, host_arch, release = sys.argv[1:]
archive = re.search(
    rf'target_os: "{re.escape(host_os)}",\s*target_arch: "{re.escape(host_arch)}",\s*'
    r'file_name: "([^"/]+)",\s*sha256: "([0-9a-f]{64})",\s*size_bytes: (\d+)',
    pathlib.Path(pin).read_text())
if not archive:
    raise SystemExit(f'The pi pin lists no archive for {host_os} {host_arch}')
name, digest, size = archive.groups()
print(name, digest, size, pathlib.Path(release).read_text().replace('{archive}', name))
PY
read -r ARCHIVE_NAME ARCHIVE_SHA256 ARCHIVE_SIZE ARCHIVE_URL < "$SCRATCH/host-archive"
ARCHIVE="$SCRATCH/$ARCHIVE_NAME"
fetch "$ARCHIVE_URL" "$ARCHIVE" || fail "could not download $ARCHIVE_URL"
ACTUAL_SIZE="$(($(wc -c < "$ARCHIVE")))"
[ "$ACTUAL_SIZE" -eq "$ARCHIVE_SIZE" ] ||
    fail "$ARCHIVE_NAME is $ACTUAL_SIZE bytes, and the release lists $ARCHIVE_SIZE bytes"
ACTUAL_SHA256="$(sha256_of "$ARCHIVE")" || fail "could not hash $ARCHIVE_NAME"
[ "$ACTUAL_SHA256" = "$ARCHIVE_SHA256" ] ||
    fail "$ARCHIVE_NAME has SHA-256 $ACTUAL_SHA256, and SHA256SUMS lists $ARCHIVE_SHA256"

# The archive is untrusted data. It is unpacked into a folder of its own, and
# nothing runs from inside that folder but the pi executable, named by path.
UNPACKED="$SCRATCH/unpacked"
mkdir "$UNPACKED" "$SCRATCH/home" "$SCRATCH/empty"
# An install refuses an archive that system tar unpacks. These are the rules of
# `unpack` in crates/lucidos-engine/src/engine/pi_install/mod.rs, or stricter.
python3 -I - "$ARCHIVE" > "$SCRATCH/archive-refusal" <<'PY' ||
import posixpath, sys, tarfile

def stays_in_pi(path):
    stack = []
    for part in path.split('/'):
        if part in ('', '.'):
            continue
        if part != '..':
            stack.append(part)
        elif len(stack) > 1:
            stack.pop()
        else:
            return False
    return not path.startswith('/') and stack[:1] == ['pi']

seen = set()
with tarfile.open(sys.argv[1], 'r:gz') as archive:
    for member in archive:
        name, target = member.name, member.linkname
        parts = name.split('/')
        if parts[0] != 'pi' or {'', '.', '..'} & set(parts) or '\\' in name or name in seen:
            print(f'an invalid or duplicate path: {name}')
            raise SystemExit(1)
        seen.add(name)
        if member.issym() or member.islnk():
            reached = target if member.islnk() else posixpath.join(posixpath.dirname(name), target)
            if '\\' in target or not stays_in_pi(reached):
                print(f'a link that leaves pi/: {name}')
                raise SystemExit(1)
        elif not (member.isdir() or member.isfile()):
            print(f'an entry that is no file, folder or link: {name}')
            raise SystemExit(1)
PY
    fail "an install would refuse $ARCHIVE_NAME, which holds $(cat "$SCRATCH/archive-refusal")"
tar -xzf "$ARCHIVE" -C "$UNPACKED" || fail "could not unpack $ARCHIVE_NAME"
PI="$UNPACKED/pi/pi"
if [ ! -f "$PI" ] || [ -L "$PI" ] || [ ! -x "$PI" ]; then
    fail "$ARCHIVE_NAME holds no executable pi/pi"
fi
python3 -I - "$UNPACKED/pi/package.json" "$VERSION" <<'PY' ||
import json, pathlib, sys
if json.loads(pathlib.Path(sys.argv[1]).read_text()).get('version') != sys.argv[2]:
    raise SystemExit(1)
PY
    fail "pi/package.json in $ARCHIVE_NAME does not name version $VERSION, so an install would refuse it"
REPORTED="$(cd "$SCRATCH/empty" && env -i PATH="$PATH" HOME="$SCRATCH/home" PI_OFFLINE=1 "$PI" --version)" ||
    fail "the pi in $ARCHIVE_NAME could not report its version"
case " $(printf '%s' "$REPORTED" | tr '\n\r\t' '   ') " in
    *" $VERSION "* | *" v$VERSION "*) ;;
    *) fail "the pi in $ARCHIVE_NAME reports '$REPORTED', not version $VERSION" ;;
esac

# The suite gets this pi alone, never one an earlier bump left in the environment.
unset PI_CONTRACT_BIN
bash "$CONTRACT" --pi "$PI" || fail "the contract suite failed for pi $VERSION"
rm "$SCRATCH/previous-pin"
echo "Pinned pi $VERSION: the contract suite passed on $ARCHIVE_NAME"
