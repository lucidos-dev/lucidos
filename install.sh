#!/usr/bin/env bash
#
# install.sh: the Lucidos installer.
#
#   curl -fsSL https://lucidos.dev/install.sh | sh
#
# What it does, in plain terms:
#
# - Installs: the prebuilt runtime for your platform goes to
#   ~/.lucidos/runtime/lucidos-<version>-<platform>. Instance data goes to
#   ~/.lucidos/<name> ("default" unless you pass --name). LUCIDOS_PREFIX moves both.
# - Service: it registers a per-user service, a launchd LaunchAgent on macOS or
#   a `systemd --user` unit on Linux. Pass --no-service to run in the foreground.
# - Privileges: the default path never calls sudo. On macOS, trusting the local
#   https certificate asks for your password once. Only --dev may call a package
#   manager (apt, dnf, Homebrew) or a toolchain installer (rustup).
# - Downloads: from GitHub Releases, lucidos-<version>-<platform>.tar.gz, its
#   .sha256 file, and the release's SHA256SUMS and SHA256SUMS.sig.
# - Verification: the tarball must match its sha256 checksum, or nothing is
#   extracted. From LUCIDOS_FIRST_SIGNED_VERSION (below) on, SHA256SUMS must also
#   carry a valid signature from a release key baked into this file. A host
#   without openssl cannot check it: the installer warns and uses the checksum.
#   SECURITY.md lists the key fingerprints.
# - Nothing else: no other code is fetched. Every helper is inline below, marked
#   with the scripts/lib file it came from. A run piped into a shell that is not
#   bash re-fetches this same file once, to run it under bash (the guard below).
#   No telemetry is sent.
# - Removal: `install.sh --uninstall`, or
#   `curl -fsSL https://lucidos.dev/uninstall.sh | sh`. Data is kept unless you
#   add --purge. A piped --uninstall fetches uninstall.sh from the same origin
#   as this file.
#
# Other modes: --from-tarball <path> installs a local tarball offline, and
# --dev builds from source. `install.sh --help` lists every flag and variable.
#
# ── bash re-exec guard ──────────────────────────────────────────────────────
# The installer uses bashisms (`set -o pipefail`, arrays). When started by a
# non-bash POSIX shell — e.g. `curl … | sh` on a Debian host whose /bin/sh is
# dash — re-exec under bash. On macOS /bin/sh IS bash, so the common `| sh`
# path never re-execs there. This block must parse under plain POSIX sh, so it
# uses no bashisms itself.
# The baked fallback version lives ABOVE the re-exec guard on purpose: the guard
# exports it so a re-fetched copy cannot resolve a DIFFERENT version than the
# copy the user actually piped in (see the piped branch below). release.sh
# rewrites this line in the same step that bumps RELEASE; install_test.sh and
# version_sources_test.sh assert the two match.
LUCIDOS_DEFAULT_VERSION="0.70.1"
# Where a PIPED dash run re-fetches itself from. Pin to the release tag matching
# LUCIDOS_DEFAULT_VERSION so a piped tag run cannot re-fetch an older copy from
# main before main advances. A mirror serving this script under its own domain
# (lucidos.dev) rewrites this line at publish time so the re-fetch pulls THAT copy.
LUCIDOS_INSTALL_URL="${LUCIDOS_INSTALL_URL:-https://raw.githubusercontent.com/lucidos-dev/lucidos/v${LUCIDOS_DEFAULT_VERSION}/install.sh}"
if [ -z "${BASH_VERSION:-}" ]; then
    if command -v bash >/dev/null 2>&1; then
        if [ -f "$0" ] && [ -r "$0" ]; then
            # Started as `sh install.sh` — re-run the file under bash. The
            # adjacent RELEASE file (if any) still wins, so nothing is pinned.
            exec bash "$0" "$@"
        else
            # Piped (`curl … | sh`) — no file to re-run, so re-fetch under bash.
            #
            # Pin the version BEFORE re-fetching. Without this the re-fetched
            # copy re-resolves its own baked default, so a user who piped a
            # 0.16.0 installer from lucidos.dev silently installed whatever
            # github main was baked at (0.14.0 in the wild). Only the version is
            # carried over — an explicit LUCIDOS_VERSION / --version still wins.
            LUCIDOS_VERSION="${LUCIDOS_VERSION:-$LUCIDOS_DEFAULT_VERSION}"
            export LUCIDOS_VERSION
            # Capture first and fail loudly if the fetch came back empty, rather
            # than handing bash an empty script (a silent no-op exit 0).
            _lucidos_payload="$(curl -fsSL "$LUCIDOS_INSTALL_URL")" || _lucidos_payload=""
            if [ -z "$_lucidos_payload" ]; then
                echo "ERROR: could not re-fetch the installer from $LUCIDOS_INSTALL_URL to run it under bash." >&2
                echo "       Re-run explicitly under bash:  curl -fsSL $LUCIDOS_INSTALL_URL | bash" >&2
                exit 1
            fi
            # Shebang sniff BEFORE the payload reaches bash. An
            # origin that answers an unknown path with its
            # landing page and a 200 makes `curl -fsSL` succeed and the
            # non-empty test pass, and bash then executes HTML. Assert the
            # shebang rather than reject a leading '<': fail-closed, and it is
            # the same test the front-door CI rung applies to what the origin
            # serves. Must stay POSIX sh, like the rest of this guard.
            case "$_lucidos_payload" in
                '#!'*) : ;;
                *)
                    echo "ERROR: $LUCIDOS_INSTALL_URL did not return a shell script." >&2
                    echo "       The origin likely served its 404/SPA fallback page with a 200 status." >&2
                    echo "       Re-run against a known-good origin, or download install.sh and run it directly." >&2
                    exit 1 ;;
            esac
            # The script goes to bash on stdin, never as a `bash -c` argument:
            # Linux caps one argument at 128 KiB and this file is larger.
            exec bash -s -- "$@" <<LUCIDOS_PAYLOAD
$_lucidos_payload
LUCIDOS_PAYLOAD
        fi
    else
        echo "ERROR: this installer requires bash, which was not found on PATH." >&2
        echo "       Install bash and re-run, or run with: curl -fsSL <url>/install.sh | bash" >&2
        exit 1
    fi
fi

set -euo pipefail

# ── configuration (all overridable via environment) ─────────────────────────
# Download-path config (the default mode). LUCIDOS_DEFAULT_VERSION and
# LUCIDOS_INSTALL_URL are set above the re-exec guard.
LUCIDOS_VERSION="${LUCIDOS_VERSION:-}"                          # version to download; empty = resolve (RELEASE file when run from a checkout, else the baked default)
LUCIDOS_RELEASE_BASE_URL="${LUCIDOS_RELEASE_BASE_URL:-}"       # base URL holding lucidos-<version>-<triple>.tar.gz + .sha256; empty = the GitHub Releases default
LUCIDOS_PREFIX_EXPLICIT="${LUCIDOS_PREFIX:+1}"             # non-empty if the user chose a prefix via env LUCIDOS_PREFIX (or --prefix, set in parse_args)
LUCIDOS_PREFIX="${LUCIDOS_PREFIX:-$HOME/.lucidos}"             # install home; the runtime extracts to $LUCIDOS_PREFIX/runtime/<stem>/ (SHARED across instances)
LUCIDOS_INSTANCE_EXPLICIT="${LUCIDOS_INSTANCE:+1}"         # non-empty if the user chose an instance via env LUCIDOS_INSTANCE (or --name, set in parse_args)
LUCIDOS_INSTANCE="${LUCIDOS_INSTANCE:-default}"             # instance slug (--name); its data lives at $LUCIDOS_PREFIX/<slug>/
LUCIDOS_GATEWAY_DATA="${LUCIDOS_GATEWAY_DATA:-}"            # override the instance data dir (registry + embedded PG + fastembed + logs); empty = $LUCIDOS_PREFIX/<slug>
LUCIDOS_PORT_EXPLICIT="${LUCIDOS_PORT:+1}"                  # non-empty if the user PINNED a port via env LUCIDOS_PORT (or --port, set in parse_args)
LUCIDOS_PORT="${LUCIDOS_PORT:-5252}"                         # gateway port — a mutable PROPERTY of the instance; the default is the packaged gateway's, pinned by crates/lucidos-gateway/src/value_pins_tests.rs
LUCIDOS_FORCE="${LUCIDOS_FORCE:-}"                            # set to 1 to re-download/re-extract even if the runtime is already present
LUCIDOS_NO_LAUNCH="${LUCIDOS_NO_LAUNCH:-}"                    # set to 1 to install without launching (start it later)
LUCIDOS_NO_SERVICE="${LUCIDOS_NO_SERVICE:-}"                 # set to 1 (or --no-service) to launch in the FOREGROUND instead of registering a user service
LUCIDOS_HEALTH_TIMEOUT="${LUCIDOS_HEALTH_TIMEOUT:-120}"     # seconds to wait for the registered gateway's health endpoint before failing loud
LUCIDOS_FROM_SOURCE="${LUCIDOS_FROM_SOURCE:-}"               # set to 1 (or pass --dev/--source) to build from source instead of downloading
LUCIDOS_FROM_TARBALL="${LUCIDOS_FROM_TARBALL:-}"            # path to a LOCAL tarball to install (or pass --from-tarball <path>)
LUCIDOS_UNINSTALL=""                                          # set by --uninstall: stop + unregister an instance (delegates to uninstall.sh)
LUCIDOS_LIST=""                                               # set by --list: list installed instances (delegates to uninstall.sh)
LUCIDOS_ALL="${LUCIDOS_ALL:-}"                               # with --uninstall: act on ALL instances (forwarded to uninstall.sh as --all)
LUCIDOS_PURGE="${LUCIDOS_PURGE:-}"                           # with --uninstall: also delete the instance data (and, with --all, the shared runtime)
LUCIDOS_UNINSTALL_URL="${LUCIDOS_UNINSTALL_URL:-}"          # URL for uninstall.sh when piped (curl|sh); empty = derived from LUCIDOS_INSTALL_URL
LUCIDOS_TLS_CERT="${LUCIDOS_TLS_CERT:-}"                    # opt-in TLS (--tls-cert): cert path; with --tls-key the gateway serves https
LUCIDOS_TLS_KEY="${LUCIDOS_TLS_KEY:-}"                      # opt-in TLS (--tls-key): private-key path; both-or-neither
LUCIDOS_NO_TLS="${LUCIDOS_NO_TLS:-}"                        # set to 1 (or --no-tls) to drop the TLS pair a re-run would keep from the service
LUCIDOS_BIND="${LUCIDOS_BIND:-}"                            # optional (--bind): all | loopback | <IP> — written to the machine-global network.toml
INSTALL_EXTERNAL_ADDRESS=""                                  # optional (--external-address): origin written to network.toml. Flag only: the gateway reads LUCIDOS_EXTERNAL_ADDRESS itself, as a lock

# Source-build (--dev) config — preserves the legacy behavior verbatim.
LUCIDOS_REPO_URL="${LUCIDOS_REPO_URL:-https://github.com/lucidos-dev/lucidos.git}"
LUCIDOS_REF="${LUCIDOS_REF:-}"                                   # branch/tag/sha; empty = repo default
LUCIDOS_HOME="${LUCIDOS_HOME:-$HOME/lucidos}"                    # --dev only: where the repo is cloned (distinct from LUCIDOS_PREFIX)
LUCIDOS_WORKSPACE="${LUCIDOS_WORKSPACE:-$HOME/workspaces/lucidos}" # --dev only: the workspace (data) directory
LUCIDOS_DEBUG_BUILD="${LUCIDOS_DEBUG_BUILD:-}"                  # --dev only: set to 1 for a faster (debug) engine build; default is a release build
LUCIDOS_SKIP_DEPS="${LUCIDOS_SKIP_DEPS:-}"                      # --dev only: set to 1 to skip dependency bootstrap

# Provider config — if supplied, made visible to the launched runtime so the
# engine boots configured. With none set, the gateway boots WITHOUT a provider
# (clear onboarding state); configure one in Settings → Providers afterwards. The
# --dev path additionally persists these to <workspace>/data/.env.
#   OPENAI_API_KEY   — GPT models via OpenAI
#   VERTEX_PROJECT_ID + (optional) VERTEX_REGION — Claude/Gemini via Vertex AI
OPENAI_API_KEY="${OPENAI_API_KEY:-}"
VERTEX_PROJECT_ID="${VERTEX_PROJECT_ID:-}"
VERTEX_REGION="${VERTEX_REGION:-}"
LUCIDOS_NO_PROVIDER_KEYS="${LUCIDOS_NO_PROVIDER_KEYS:-}"  # set to 1 (or --no-provider-keys) to drop the provider creds a re-run would keep from the service

# ── output helpers ──────────────────────────────────────────────────────────
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    C_BOLD="$(printf '\033[1m')"; C_DIM="$(printf '\033[2m')"
    C_BLUE="$(printf '\033[34m')"; C_GREEN="$(printf '\033[32m')"
    C_YELLOW="$(printf '\033[33m')"; C_RED="$(printf '\033[31m')"; C_RESET="$(printf '\033[0m')"
else
    C_BOLD=""; C_DIM=""; C_BLUE=""; C_GREEN=""; C_YELLOW=""; C_RED=""; C_RESET=""
fi

step() { printf '%s==>%s %s%s%s\n' "$C_BLUE" "$C_RESET" "$C_BOLD" "$*" "$C_RESET"; }
info() { printf '    %s\n' "$*"; }
ok()   { printf '%s  ✓%s %s\n' "$C_GREEN" "$C_RESET" "$*"; }
warn() { printf '%s  !%s %s\n' "$C_YELLOW" "$C_RESET" "$*" >&2; }
die()  { printf '\n%sERROR:%s %s\n' "$C_RED" "$C_RESET" "$*" >&2; exit 1; }

have() { command -v "$1" >/dev/null 2>&1; }

# installer_self_dir: the directory install.sh was run from, when it is a real
# file (a checkout, or `bash install.sh`). Empty when piped (`curl … | sh`).
installer_self_dir() {
    local src=""
    if [ -n "${BASH_SOURCE:-}" ] && [ -f "${BASH_SOURCE[0]:-}" ]; then
        src="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    fi
    printf '%s' "$src"
}

# ── helper libraries, inlined ───────────────────────────────────────────────
# Everything this installer runs is in this file: a piped run fetches no code.
# Each block below is a copy of a lib the build scripts and tests share,
# written by scripts/sync-installer-libs.sh. Edit the lib, never the block;
# `/harden` fails on drift.

# >>> inlined from scripts/lib/storage_root.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# storage_root.sh: the storage-root rule for the dev scripts, the shell twin of
# the lucidos-home crate (ADR 0456).
#
# A storage root is a directory Lucidos stores data in, kept at mode 0700 so
# another local user cannot traverse into it (docs/glossary.md § Storage root).
#
# crates/lucidos-home pins the names below and the body of ensure_storage_root.
# install.sh inlines this file (scripts/sync-installer-libs.sh).

LUCIDOS_HOME_DIR_NAME=".lucidos"
LUCIDOS_PRIVATE_DIR_NAME="private"

# lucidos_home_dir: $HOME/.lucidos, without touching the disk.
lucidos_home_dir() {
    printf '%s/%s\n' "$HOME" "$LUCIDOS_HOME_DIR_NAME"
}

# lucidos_private_dir: the private subtree, ~/.lucidos/private (ADR 0645), or
# $LUCIDOS_PRIVATE_DIR when set (lucidos_home::private::relocated).
lucidos_private_dir() {
    if [ -n "${LUCIDOS_PRIVATE_DIR:-}" ]; then
        printf '%s\n' "$LUCIDOS_PRIVATE_DIR"
        return 0
    fi
    printf '%s/%s\n' "$(lucidos_home_dir)" "$LUCIDOS_PRIVATE_DIR_NAME"
}

# lucidos_private_entry_in <lucidos-home> <name>: where the private entry
# <name> lives, the twin of lucidos_home::private::entry_in. A home an older
# release used keeps its entries in place, so an older binary and this one
# meet one copy (docs/temporary-measures.md). Reads the disk, writes nothing.
lucidos_private_entry_in() {
    local home="$1" name="$2" legacy
    local names="network.toml network.toml.lock paired-devices.json webhook-token run secret-keys snapshots gateway local-token hook-socket-token pg-shared-password .local-token.lock .hook-socket-token.lock .pg-shared-password.lock"
    case " $names " in
        *" $name "*) ;;
        *) printf '%s/private/%s\n' "$home" "$name"; return 0 ;;
    esac
    if [ -e "$home/$name" ] || [ -L "$home/$name" ]; then
        printf '%s/%s\n' "$home" "$name"; return 0
    fi
    if [ -e "$home/private/$name" ] || [ -L "$home/private/$name" ]; then
        printf '%s/private/%s\n' "$home" "$name"; return 0
    fi
    for legacy in $names; do
        if [ -e "$home/$legacy" ] || [ -L "$home/$legacy" ]; then
            printf '%s/%s\n' "$home" "$name"; return 0
        fi
    done
    printf '%s/private/%s\n' "$home" "$name"
}

# lucidos_private_entry <name>: inside $LUCIDOS_PRIVATE_DIR when set, with no
# older path considered, else lucidos_private_entry_in for this HOME.
lucidos_private_entry() {
    if [ -n "${LUCIDOS_PRIVATE_DIR:-}" ]; then
        printf '%s/%s\n' "$LUCIDOS_PRIVATE_DIR" "$1"
        return 0
    fi
    lucidos_private_entry_in "$(lucidos_home_dir)" "$1"
}

# gateway_data_dir: $LUCIDOS_GATEWAY_DATA, else the private entry gateway.
gateway_data_dir() {
    printf '%s\n' "${LUCIDOS_GATEWAY_DATA:-$(lucidos_private_entry gateway)}"
}

# lucidos_record_install <prefix> <data>: record a headless install, so the
# agent sandbox protects its runtime. lucidos_installs::records writes the same
# shape, and a repeat adds no second file.
lucidos_record_install() {
    local dir prefix data text name staged newline='
'
    prefix="$(cd "$1" && pwd -P)" || return 1
    data="$(cd "$2" 2>/dev/null && pwd -P)" || data="$2"
    case "$data" in /*) ;; *) data="$(pwd -P)/$data" ;; esac
    case "$prefix$data" in *"$newline"*) return 1 ;; esac
    dir="$(lucidos_private_entry installs)"
    ensure_storage_root "$(dirname "$dir")" || return 1
    ensure_storage_root "$dir" || return 1
    text="prefix=$prefix${newline}data=$data"
    for name in "$dir"/*; do
        if [ -f "$name" ] && [ "$(cat "$name")" = "$text" ]; then return 0; fi
    done
    staged="$(mktemp "$dir/.install-XXXXXXXX")" || return 1
    printf '%s\n' "$text" > "$staged" && mv "$staged" "$dir/${staged##*/.}"
}

# lucidos_forget_install <prefix>: drop every record of <prefix>.
lucidos_forget_install() {
    local dir name prefix
    prefix="$(cd "$1" 2>/dev/null && pwd -P)" || prefix="$1"
    dir="$(lucidos_private_entry installs)"
    for name in "$dir"/*; do
        [ -f "$name" ] || continue
        if [ "$(sed -n 's/^prefix=//p' "$name")" = "$prefix" ]; then
            rm -f "$name" || return 1
        fi
    done
}

# ensure_storage_root <dir>: create <dir> and any missing parents owner-only,
# then set <dir> to 0700 unconditionally, so an older root converges.
ensure_storage_root() {
    (umask 077 && mkdir -p "$1") && chmod 700 "$1"
}
# <<< inlined from scripts/lib/storage_root.sh

# >>> inlined from scripts/lib/loopback_curl.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# loopback_curl.sh: the shell twin of `lucidos_local_token::client`, the one
# way a script reaches a gateway's loopback listener (decision 12,
# docs/plans/2026-11-19-desktop-window-https.md).
#
# Every gateway loopback listener serves TLS from the loopback CA. So a call
# trusts that CA alone, never `-k`, and has no http fallback: plaintext
# loopback gets the outbox hand-off or a 301, and `curl -f` passes a 301.
# A directly launched engine serves plain http and stays outside this file.
#
# crates/lucidos-local-token pins the file name and the origin below.
#
# Definition-only, because install.sh inlines it: a caller sources
# storage_root.sh first, for lucidos_home_dir.

LUCIDOS_LOOPBACK_CA_FILE="loopback-ca.pem"

# loopback_ca_cert: the loopback CA's public copy. It sits beside a relocated
# private subtree, else in the Lucidos home (loopback_cert::public_cert_path).
loopback_ca_cert() {
    if [ -n "${LUCIDOS_PRIVATE_DIR:-}" ]; then
        printf '%s/%s\n' "$(dirname "$LUCIDOS_PRIVATE_DIR")" "$LUCIDOS_LOOPBACK_CA_FILE"
        return 0
    fi
    printf '%s/%s\n' "$(lucidos_home_dir)" "$LUCIDOS_LOOPBACK_CA_FILE"
}

# loopback_origin <port>: the origin of a gateway loopback listener.
loopback_origin() {
    printf 'https://127.0.0.1:%s\n' "$1"
}

# loopback_curl <curl args...>: curl that trusts only the loopback CA and never
# routes through an exported proxy. Follows no redirect, like the Rust client.
loopback_curl() {
    curl --noproxy '*' --cacert "$(loopback_ca_cert)" "$@"
}
# <<< inlined from scripts/lib/loopback_curl.sh

# >>> inlined from scripts/lib/install_common.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# install_common.sh — the PURE, install-specific helpers install.sh shares with its
# unit test (scripts/lib/install_test.sh): how a target triple + version map to the
# download URL, how the version is resolved, and where the runtime extracts. Step 3
# of docs/plans/2026-06-30-installer-step3-download-and-run.md.
#
# These live in a lib, which install.sh inlines, so they're unit-testable by
# sourcing, the same way stage_runtime.sh / headless_tarball.sh are — and so there
# is exactly ONE source of truth for the artifact name install.sh downloads and the
# build scripts emit. The tarball STEM comes from headless_tarball_stem and the
# TRIPLE from stage_runtime.sh's uname maps, so a download URL can never diverge
# from the artifact a release actually ships.
#
# Pure shell — no network, no filesystem writes (install_resolve_version only READS
# an optional RELEASE file). Depends on headless_tarball_stem, so the caller
# also loads scripts/lib/headless_tarball.sh (install.sh inlines both).

# install_default_base_url <version> — the default base URL where the per-platform
# tarball + .sha256 live: the GitHub Releases download path for the umbrella version
# tag. CI attaches the assets ~30 min AFTER the Release is published, so a download
# in that window still 404s — install.sh surfaces that and points the user at an
# older --version / --dev / --from-tarball.
install_default_base_url() {
    printf 'https://github.com/lucidos-dev/lucidos/releases/download/v%s' "$1"
}

# install_tarball_url <base-url> <version> <triple> — the full tarball URL,
# <base>/<stem>.tar.gz, with the stem from headless_tarball_stem (so it matches the
# emitted artifact exactly). A trailing slash on <base-url> is tolerated.
install_tarball_url() {
    local base="${1%/}" version="$2" triple="$3" stem
    stem="$(headless_tarball_stem "$version" "$triple")"
    printf '%s/%s.tar.gz' "$base" "$stem"
}

# install_checksum_url <base-url> <version> <triple> — the .sha256 sidecar URL
# (the tarball URL + .sha256), matching headless_tarball_emit's sidecar name.
install_checksum_url() {
    printf '%s.sha256' "$(install_tarball_url "$1" "$2" "$3")"
}

# install_resolve_version <override> <release-file> <default> — resolve the version
# to download. Precedence: a non-empty <override> (the --version flag / LUCIDOS_VERSION)
# wins; else the trimmed contents of <release-file> when it exists and is non-empty
# (the repo-root RELEASE file, present when install.sh runs from a checkout — mirrors
# stage_runtime_version's first source); else the baked <default>. Pure: it only
# reads <release-file>.
install_resolve_version() {
    local override="$1" release_file="$2" default="$3" v=""
    if [ -n "$override" ]; then
        printf '%s' "$override"
        return 0
    fi
    if [ -n "$release_file" ] && [ -f "$release_file" ]; then
        v="$(tr -d '[:space:]' < "$release_file")"
    fi
    if [ -n "$v" ]; then
        printf '%s' "$v"
    else
        printf '%s' "$default"
    fi
}

# install_ca_bundle_candidates — the system CA-bundle files rustls-native-certs
# (the engine's outbound-TLS root source on Linux) actually reads, one per line:
# Debian/Ubuntu, Fedora/RHEL (two spellings), SUSE, then the Alpine/BSD/macOS
# fallback. install.sh's preflight warns when NONE exists (a minimal server image
# without the ca-certificates package — every outbound TLS call would fail).
# Pure: prints paths, probes nothing.
install_ca_bundle_candidates() {
    printf '%s\n' \
        /etc/ssl/certs/ca-certificates.crt \
        /etc/pki/tls/certs/ca-bundle.crt \
        /etc/pki/tls/cacert.pem \
        /etc/ssl/ca-bundle.pem \
        /etc/ssl/cert.pem
}

# install_runtime_dir <prefix> <version> <triple> — where the tarball extracts:
# <prefix>/runtime/<stem>. The stem (headless_tarball_stem) is also the tarball's
# own top-level dir, so `tar -C <prefix>/runtime` lands the staged resources exactly here
# — which makes the idempotency check (does <runtime>/lucidos-gateway exist?) and
# step 4's uninstall a single, predictable path.
install_runtime_dir() {
    local prefix="${1%/}" version="$2" triple="$3" stem
    stem="$(headless_tarball_stem "$version" "$triple")"
    printf '%s/runtime/%s' "$prefix" "$stem"
}

# install_stem_version <stem>: the version in a lucidos-<version>-<triple> stem,
# the inverse of headless_tarball_stem. Every published triple starts with one of
# these two architectures (stage_runtime_arch).
install_stem_version() {
    local version="${1#lucidos-}"
    version="${version%-aarch64-*}"
    printf '%s' "${version%-x86_64-*}"
}

# install_version_lt <a> <b>: true when release <a> sorts before <b>. Compares
# the dotted numbers and ignores a pre-release suffix, so 0.43.76-rc.1 is not
# before 0.43.76. Returns 2 for a part that is not a number.
install_version_lt() {
    local a="${1%%-*}" b="${2%%-*}" x y
    while [ -n "$a" ] || [ -n "$b" ]; do
        x="${a%%.*}"; y="${b%%.*}"
        case "${x:-0}${y:-0}" in *[!0-9]*) return 2 ;; esac
        if [ "${x:-0}" -lt "${y:-0}" ]; then return 0; fi
        if [ "${x:-0}" -gt "${y:-0}" ]; then return 1; fi
        case "$a" in *.*) a="${a#*.}" ;; *) a="" ;; esac
        case "$b" in *.*) b="${b#*.}" ;; *) b="" ;; esac
    done
    return 1
}
# <<< inlined from scripts/lib/install_common.sh

# >>> inlined from scripts/lib/release_signature.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# release_signature.sh: the signed checksum manifest of a release (ADR 0889).
#
# A release carries SHA256SUMS, one "<hex>  <file>" line per tarball, and
# SHA256SUMS.sig, an ECDSA P-256 signature over it. install.sh inlines this
# file and checks the signature against its baked public keys. The release
# signer (scripts/lib/release_sums.sh) writes the manifest with the same
# functions, and round-trips its own signature before it uploads one.
#
# The check is the one command that LibreSSL (macOS /usr/bin/openssl) and
# OpenSSL 1.1 and 3 all accept:
#
#   openssl dgst -sha256 -verify <pem> -signature SHA256SUMS.sig SHA256SUMS
#
# Definition-only, because install.sh inlines it (scripts/sync-installer-libs.sh).
# Tested by scripts/lib/release_signature_test.sh.

RELEASE_SUMS_NAME="SHA256SUMS"
RELEASE_SUMS_SIG_NAME="SHA256SUMS.sig"

# release_sums_url <base-url>: where a release keeps its manifest.
release_sums_url() {
    printf '%s/%s' "${1%/}" "$RELEASE_SUMS_NAME"
}

# release_sums_sig_url <base-url>: where a release keeps the manifest's signature.
release_sums_sig_url() {
    printf '%s/%s' "${1%/}" "$RELEASE_SUMS_SIG_NAME"
}

# release_sums_line <hex> <file-name>: one manifest line, in sha256sum's format.
release_sums_line() {
    printf '%s  %s\n' "$1" "$2"
}

# release_sums_lookup <manifest> <file-name>: print the hex the manifest gives
# for <file-name>. Fails unless every line naming it carries the same valid
# lowercase SHA-256. The C locale keeps [0-9a-f] to the 16 lowercase digits: a
# UTF-8 collation lets the range admit A-E (bash on macOS does).
release_sums_lookup() {
    local LC_ALL=C found
    found="$(awk -v name="$2" '
        { file = $2; sub(/^\*/, "", file) }
        NF == 2 && file == name { print $1 }' "$1" | sort -u)" || return 1
    case "$found" in
        "" | *"
"*) return 1 ;;
    esac
    [ "${#found}" -eq 64 ] || return 1
    case "$found" in
        *[!0-9a-f]*) return 1 ;;
    esac
    printf '%s\n' "$found"
}

# release_key_fingerprint <pem>: the SHA-256 of a public key's DER encoding,
# in hex. SECURITY.md lists the baked keys by this value.
release_key_fingerprint() {
    local fp
    fp="$(openssl pkey -pubin -in "$1" -outform DER 2>/dev/null \
        | openssl dgst -sha256 2>/dev/null | sed 's/^.*= *//')" || return 1
    [ "${#fp}" -eq 64 ] || return 1
    printf '%s\n' "$fp"
}

# release_signature_verify <keys> <manifest> <sig>: print the fingerprint of
# the key that signed <manifest>. <keys> holds PEM public keys, concatenated.
# Fails when no key verifies, including when <keys> holds none.
release_signature_verify() {
    local keys="$1" manifest="$2" sig="$3" dir pem out fp=""
    dir="$(mktemp -d)" || return 1
    awk -v dir="$dir" '
        $0 == "-----BEGIN PUBLIC KEY-----" { n++; file = dir "/key" n ".pem" }
        file != "" { print > file }
        $0 == "-----END PUBLIC KEY-----" { if (file != "") close(file); file = "" }' "$keys"
    for pem in "$dir"/key*.pem; do
        [ -f "$pem" ] || continue
        out="$(openssl dgst -sha256 -verify "$pem" -signature "$sig" "$manifest" 2>/dev/null)" || continue
        [ "$out" = "Verified OK" ] || continue
        fp="$(release_key_fingerprint "$pem")" || fp=""
        break
    done
    rm -rf "$dir"
    [ -n "$fp" ] || return 1
    printf '%s\n' "$fp"
}
# <<< inlined from scripts/lib/release_signature.sh

# >>> inlined from scripts/lib/headless_tarball.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# headless_tarball.sh — package the self-contained Lucidos runtime tree (engine +
# gateway + frontend + postgres + sdk) as a plain per-platform tarball plus a
# sha256 sidecar: the headless twin of the .app/.dmg.
#
# This is step 1 of docs/plans/2026-06-30-installer-step1-headless-tarball.md — the headless
# artifact a later install.sh rewrite downloads instead of compiling from source.
#
# Pure shell + tar/gzip + python3 (sha256 via release_staging_sha256). No git, gh,
# or network, and NO dependence on build-dmg.sh globals, so the caller passes
# everything explicitly and scripts/lib/headless_tarball_test.sh exercises it
# offline with fake resource files. The CALLER chooses the source dir; build-dmg.sh
# passes the SIGNED .app Contents/Resources so the Mach-O code signatures survive
# into the tarball (bundle-resources/ itself is never signed). scripts/build-headless.sh
# (the Linux/Tauri-free path, step 2) passes a plain staged runtime tree.
#
# Cross-platform: macOS copies with `ditto` (preserves the embedded Mach-O code
# signatures of the .app-sourced tree); Linux falls back to `cp -a` (perms +
# symlinks, no code signatures to preserve), so the same lib runs on a CI Linux
# runner. COPYFILE_DISABLE=1 keeps BSD tar from emitting AppleDouble members and is
# a harmless no-op for GNU tar.
#
# Depends on release_staging_sha256 from scripts/lib/release_staging.sh — the
# caller must source that lib first (build-dmg.sh, build-headless.sh, and the test
# all do).

# headless_tarball_stem <version> <triple> — print the artifact stem (no extension),
# e.g. lucidos-0.14.0-aarch64-apple-darwin.
headless_tarball_stem() {
    printf 'lucidos-%s-%s' "$1" "$2"
}

# headless_tarball_copy <src> <dst> — copy preserving perms + symlinks. Uses
# `ditto` on macOS (also preserves embedded Mach-O code signatures); `cp -a`
# elsewhere (Linux runners have no `ditto`, and there are no signatures to keep).
headless_tarball_copy() {
    if command -v ditto >/dev/null 2>&1; then
        ditto "$1" "$2"
    else
        cp -a "$1" "$2"
    fi
}

# headless_tarball_emit <resources-dir> <out-dir> <version> <triple> <name…>
# Copy each <name> out of <resources-dir> into a clean <stem>/ prefix, tar+gzip it
# to <out-dir>/<stem>.tar.gz, and write <out-dir>/<stem>.tar.gz.sha256 (a
# `shasum -a 256 -c`-compatible "<hex>  <file>" line). Prints the tarball path on
# success; returns non-zero with a stderr message on any problem.
headless_tarball_emit() {
    local resources="$1" out_dir="$2" version="$3" triple="$4"
    shift 4
    [ "$#" -ge 1 ]      || { echo "ERROR: headless_tarball_emit needs at least one resource name" >&2; return 1; }
    [ -d "$resources" ] || { echo "ERROR: resources dir '$resources' does not exist" >&2; return 1; }

    local stem tar_path sha_path name tmp sum
    stem="$(headless_tarball_stem "$version" "$triple")"
    tar_path="$out_dir/$stem.tar.gz"
    sha_path="$tar_path.sha256"

    for name in "$@"; do
        [ -e "$resources/$name" ] || { echo "ERROR: resource '$name' missing under $resources" >&2; return 1; }
    done

    mkdir -p "$out_dir" || return 1
    tmp="$(mktemp -d)"  || return 1
    mkdir -p "$tmp/$stem" || { rm -rf "$tmp"; return 1; }
    for name in "$@"; do
        # headless_tarball_copy preserves perms, symlinks, and (on macOS) the
        # embedded Mach-O code signatures.
        headless_tarball_copy "$resources/$name" "$tmp/$stem/$name" || { rm -rf "$tmp"; return 1; }
    done

    rm -f "$tar_path"
    # COPYFILE_DISABLE=1 keeps BSD tar from injecting ._ AppleDouble members; the
    # code signature lives inside the Mach-O file, not in an xattr, so dropping
    # AppleDouble is safe and yields a clean cross-platform tarball.
    if ! COPYFILE_DISABLE=1 tar -C "$tmp" -czf "$tar_path" "$stem"; then
        rm -rf "$tmp"; return 1
    fi
    rm -rf "$tmp"

    sum="$(release_staging_sha256 "$tar_path")" || return 1
    printf '%s  %s\n' "$sum" "$stem.tar.gz" > "$sha_path" || return 1

    printf '%s\n' "$tar_path"
}
# <<< inlined from scripts/lib/headless_tarball.sh

# >>> inlined from scripts/lib/stage_runtime.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# stage_runtime.sh — assemble the self-contained Lucidos runtime tree (the 7
# RESOURCE_NAMES: lucidos-engine + lucidos-gateway + lucidos (CLI) + frontend +
# relocatable PostgreSQL 18 + pgvector + sdk + system-knowhow) that both delivery
# vehicles share. The LIST itself lives in scripts/lib/resource_contract.sh, which
# this file deliberately does not source: install.sh fetches this lib over the
# network when piped, so a transitive dependency would have to be published
# beside it. The build scripts own the contract check; this one takes named
# resources and stages them.
#
#   • build-dmg.sh        (macOS) stages into bundle-resources/, wraps it in a
#                         .app via `cargo tauri build`, codesigns, notarizes.
#   • build-headless.sh   (Linux + macOS) stages into a plain tree and tars it
#                         (step 2 of docs/plans/2026-06-30-installer-step2-linux-tarball.md).
#
# Both vehicles share assembly. PostgreSQL fetch handles Darwin's PGXS sysroot
# override and Linux's non-glibc library bundle before either wrapper stages it.
#
# These functions take everything explicitly (no build-dmg.sh / build-headless.sh
# globals) so scripts/lib/stage_runtime_test.sh exercises the pure ones — triple
# resolution, the theseus/pgvector URL builders, the Darwin-sysroot decision, and
# stage_runtime_assemble — offline with fake files. The build steps
# (build_frontend / build_binaries / fetch_postgres) need cargo/npm/network and are
# covered by a real build (the macOS build-headless smoke + the CI matrix).
#
# Linux fetch also needs readelf/patchelf/ldconfig and dpkg-query.
# Assembly/build helpers shell out to cp/cargo/npm. No dependence on caller `set -e`:
# every step guards its own failure with `|| return 1`.

# ── target-triple resolution ─────────────────────────────────────────────────
# The theseus-rs relocatable-PostgreSQL release assets are named by the Rust
# target triple, e.g. postgresql-18.4.0-x86_64-unknown-linux-gnu.tar.gz. We resolve
# the SAME triple for the PG fetch and for the tarball name, from `uname`.

# stage_runtime_theseus_os <uname-s> — map `uname -s` to the triple's OS segment.
stage_runtime_theseus_os() {
    case "$1" in
        Darwin) printf 'apple-darwin' ;;
        Linux)  printf 'unknown-linux-gnu' ;;
        *) echo "ERROR: unsupported OS '$1' (expected Darwin or Linux)" >&2; return 1 ;;
    esac
}

# stage_runtime_arch <uname-m> — map `uname -m` to the triple's arch segment.
stage_runtime_arch() {
    case "$1" in
        arm64|aarch64) printf 'aarch64' ;;
        x86_64|amd64)  printf 'x86_64' ;;
        *) echo "ERROR: unsupported arch '$1' (expected arm64/aarch64 or x86_64)" >&2; return 1 ;;
    esac
}

# stage_runtime_triple <uname-s> <uname-m> — print the full target triple, e.g.
# x86_64-unknown-linux-gnu or aarch64-apple-darwin.
stage_runtime_triple() {
    local os arch
    arch="$(stage_runtime_arch "$2")" || return 1
    os="$(stage_runtime_theseus_os "$1")" || return 1
    printf '%s-%s' "$arch" "$os"
}

# stage_runtime_host_triple — the target triple of the current host.
stage_runtime_host_triple() {
    stage_runtime_triple "$(uname -s)" "$(uname -m)"
}

# stage_runtime_version <repo-root> <app-dir> — resolve the version stamped into
# artifact names: the RELEASE file at the repo root when present + non-empty, else
# the committed tauri.conf.json version, else 0.0.0. Mirrors how the .dmg is named.
stage_runtime_version() {
    local repo_root="$1" app_dir="$2" v=""
    [ -f "$repo_root/RELEASE" ] && v="$(tr -d '[:space:]' < "$repo_root/RELEASE")"
    if [ -n "$v" ]; then
        printf '%s' "$v"
        return 0
    fi
    python3 - "$app_dir/tauri.conf.json" <<'PY' 2>/dev/null || printf '0.0.0'
import json, sys
try:
    print(json.load(open(sys.argv[1]))["version"])
except Exception:
    print("0.0.0")
PY
}

# ── download URL builders (pure — unit-tested offline) ───────────────────────

# stage_runtime_pg_url <pg-version> <triple> — the theseus-rs relocatable PG asset.
stage_runtime_pg_url() {
    printf 'https://github.com/theseus-rs/postgresql-binaries/releases/download/%s/postgresql-%s-%s.tar.gz' \
        "$1" "$1" "$2"
}

# stage_runtime_pgvector_url <pgvector-version> — the pgvector source tarball.
stage_runtime_pgvector_url() {
    printf 'https://github.com/pgvector/pgvector/archive/refs/tags/v%s.tar.gz' "$1"
}

# stage_runtime_needs_macos_sysroot <uname-s> — return 0 on Darwin, 1 otherwise.
# The theseus tarball bakes its CI Xcode SDK path into PGXS, so compiling pgvector
# against it on a Mac needs PG_SYSROOT overridden to a local SDK. Linux uses system
# gcc and needs no override. We compile pgvector for the HOST (PGXS needs the host
# C toolchain), so this keys on the host OS, not the requested triple.
stage_runtime_needs_macos_sysroot() {
    [ "$1" = "Darwin" ]
}

# Linux build tools stay outside the installed runtime and the Darwin path.
stage_runtime_linux_postgres() {
    python3 "$(dirname "${BASH_SOURCE[0]}")/stage_runtime_linux.py" "$@"
}

# ── build steps (network / toolchain — not offline-testable) ─────────────────

# stage_runtime_build_frontend <repo-root> <app-dir> — write the generated files
# and the SDK bundles (scripts/codegen.sh), then build the bundled frontend (Vite
# dist/). Runs AFTER stage_runtime_build_binaries: a codegen cache miss renders
# with the release lucidos-codegen that build left beside the engine.
stage_runtime_build_frontend() {
    local repo_root="$1" app_dir="$2" codegen_bin="$1/target/release/lucidos-codegen"
    [ -x "$codegen_bin" ] || { echo "ERROR: $codegen_bin not found: build the release binaries first" >&2; return 1; }
    ( cd "$repo_root" && npm ci ) || return 1   # strict: install exactly from the committed package-lock.json
    "$repo_root/scripts/codegen.sh" --bin "$codegen_bin" || return 1   # also /api/v1/sdk.js for app UIs
    stage_runtime_assert_sdk_built "$repo_root/packages/lucidos-sdk/dist" || return 1
    ( cd "$app_dir" && npm run build ) || return 1
    [ -f "$app_dir/dist/index.html" ] || { echo "ERROR: frontend build did not produce $app_dir/dist/index.html" >&2; return 1; }
}

# The SDK files the engine reads at runtime from its staged SDK dir. A packaged
# build missing one serves app frames no boot script, so staging fails closed.
# `served_sdk_files_are_staged` in api/sdk.rs pins this list to the engine's.
STAGE_RUNTIME_SERVED_SDK_FILES=(sdk.js appearance-boot.iframe.js sse-worker.js)

# stage_runtime_assert_sdk_built <sdk-dist> — fail naming every served SDK file
# that is missing from <sdk-dist>.
stage_runtime_assert_sdk_built() {
    local dist="$1" name rc=0
    for name in "${STAGE_RUNTIME_SERVED_SDK_FILES[@]}"; do
        [ -s "$dist/$name" ] || { echo "ERROR: the SDK build did not produce $dist/$name" >&2; rc=1; }
    done
    return "$rc"
}

# stage_runtime_build_binaries <repo-root> <pkg…> — release-build the given cargo
# packages. The caller passes the package set it needs (both build-dmg.sh and
# build-headless.sh build engine + gateway + the load-bearing lucidos CLI).
stage_runtime_build_binaries() {
    local repo_root="$1"; shift
    [ "$#" -ge 1 ] || { echo "ERROR: stage_runtime_build_binaries needs at least one package" >&2; return 1; }
    local -a pkg_args=()
    local p
    for p in "$@"; do pkg_args+=(-p "$p"); done
    # .cargo/config.toml sets rustc-wrapper=sccache; disable it if sccache is absent
    # so the build doesn't fail on a missing wrapper (an empty RUSTC_WRAPPER env var
    # overrides the config). CI runners have no sccache; this is the same guard
    # build-dmg.sh has always used.
    command -v sccache >/dev/null || export RUSTC_WRAPPER=""
    ( cd "$repo_root" && cargo build --locked "${pkg_args[@]}" --release ) || return 1
}

# stage_runtime_assert_static_onnxruntime <binary> — fail if <binary> loads a
# libonnxruntime dylib at run time. The vendored ort-sys links the pinned static
# archive (ADR 0595), so any onnxruntime entry means a host library crept in and
# the shipped engine would not start on a machine without it. Fails closed when
# the inspection tool is missing.
stage_runtime_assert_static_onnxruntime() {
    local bin="$1" listing
    if [ "$(uname -s)" = "Darwin" ]; then
        # The first line of otool -L is the binary's own path, not a load command.
        listing="$(otool -L "$bin")" || { echo "ERROR: otool -L failed on $bin" >&2; return 1; }
        listing="$(printf '%s\n' "$listing" | tail -n +2)"
    else
        listing="$(readelf -d "$bin")" || { echo "ERROR: readelf -d failed on $bin" >&2; return 1; }
    fi
    if printf '%s\n' "$listing" | grep -qi 'onnxruntime'; then
        echo "ERROR: $bin links a dynamic onnxruntime library; it must link the static archive (ADR 0595)." >&2
        return 1
    fi
}

# stage_runtime_fetch_postgres <pg-version> <pgvector-version> <triple> <work-dir>
# Fetch the relocatable PostgreSQL <pg-version> for <triple> into <work-dir> and
# compile pgvector <pgvector-version> against it (cached: re-extract / re-build only
# when missing). Prints the PG prefix dir on stdout; ALL progress goes to stderr so
# the caller can capture the prefix via command substitution. Mirrors build-dmg.sh's
# step 3 / scripts/prototype/desktop-pg-pgvector-spike.sh — the proven recipe.
stage_runtime_fetch_postgres() {
    local pg_version="$1" pgvector_version="$2" triple="$3" work="$4"
    mkdir -p "$work" || return 1

    local dirname="postgresql-${pg_version}-${triple}"
    local prefix="$work/$dirname"
    local pgconfig="$prefix/bin/pg_config"

    if [ ! -x "$pgconfig" ]; then
        echo "--- fetching relocatable PostgreSQL $pg_version ($triple)" >&2
        curl -fsSL -m 300 -o "$work/$dirname.tar.gz" "$(stage_runtime_pg_url "$pg_version" "$triple")" >&2 || return 1
        tar -xzf "$work/$dirname.tar.gz" -C "$work" >&2 || return 1
    fi
    [ -x "$pgconfig" ] || { echo "ERROR: pg_config missing after extract ($pgconfig)" >&2; return 1; }

    case "$triple" in
        *-unknown-linux-gnu)
            stage_runtime_linux_postgres bundle "$prefix" >&2 || return 1 ;;
    esac

    local sharedir
    sharedir="$("$pgconfig" --sharedir)" || return 1
    if [ ! -f "$sharedir/extension/vector.control" ]; then
        echo "--- compiling pgvector $pgvector_version against the bundled PG" >&2
        curl -fsSL -m 180 -o "$work/pgvector.tar.gz" "$(stage_runtime_pgvector_url "$pgvector_version")" >&2 || return 1
        rm -rf "$work/pgvector" && mkdir -p "$work/pgvector" || return 1
        tar -xzf "$work/pgvector.tar.gz" -C "$work/pgvector" --strip-components=1 >&2 || return 1

        local -a make_args=(PG_CONFIG="$pgconfig")
        if stage_runtime_needs_macos_sysroot "$(uname -s)"; then
            # Override the theseus tarball's baked-in CI SDK path with a local SDK.
            make_args+=(PG_SYSROOT="$(xcrun --show-sdk-path)")
        fi
        ( cd "$work/pgvector" \
            && make -s "${make_args[@]}" \
            && make -s install "${make_args[@]}" ) >&2 || return 1
        case "$triple" in
            *-unknown-linux-gnu)
                stage_runtime_linux_postgres bundle "$prefix" >&2 || return 1 ;;
        esac
    fi
    [ -f "$sharedir/extension/vector.control" ] || { echo "ERROR: pgvector did not install into the bundled PG" >&2; return 1; }

    printf '%s\n' "$prefix"
}

# ── assemble (offline — unit-tested with fake inputs) ────────────────────────

# stage_runtime_assemble <stage-dir> <name>=<path> ...
# Assemble the self-contained runtime tree into a CLEAN <stage-dir>, one entry
# per named resource. Pure cp/chmod over already-built inputs (no
# network/toolchain), so the unit test drives it with fakes. Prints <stage-dir>
# on success. Mirrors build-dmg.sh's step 4.
#
# NAMED, not positional. It used to take eight ordered paths, so adding a
# resource meant a new argument in the middle of two call sites and swapping any
# two of the same kind staged a tree that looked fine. The name is the
# destination, so a caller cannot be wrong about which input is which, and a
# missing one is a missing NAME rather than a shifted list.
#
# What each entry is kept honest by the resource contract, not by this function:
# scripts/lib/resource_contract.sh owns the set, and its
# resource_contract_assert_staged reads the tree this writes. A directory input
# is copied recursively; an executable file is copied and chmod +x'd. Anything
# else is refused rather than guessed at.
#
# `lucidos` (the CLI) is load-bearing, not optional: the engine resolves it as a
# sibling of `lucidos-engine` (find_lucidos_cli_dir) to launch the Claude Code
# permission-prompt MCP server (`lucidos mcp-permission-server`). Omitting it
# breaks every coding-agent thread in the packaged build on its first tool call.
#
# `system-knowhow/` is the engine-shipped reference set the workspace LLM is told
# to load (load_knowhow('system-knowhow/…'), GET /api/v1/knowhow, the data-API
# read path). The engine finds it via LUCIDOS_SYSTEM_KNOWHOW_DIR (set by the
# desktop/gateway launcher + install service to <resources>/system-knowhow);
# omitting it silently degrades every packaged install to no reference docs.
# `system-widgets/` holds the built-in widgets, found the same way through
# LUCIDOS_SYSTEM_WIDGETS_DIR (ADR 0415).
stage_runtime_assemble() {
    local stage="$1"; shift
    [ -n "$stage" ] || { echo "ERROR: stage_runtime_assemble needs a stage dir" >&2; return 1; }
    [ "$#" -ge 1 ] || { echo "ERROR: stage_runtime_assemble needs at least one <name>=<path>" >&2; return 1; }

    # Validate EVERY entry before touching the stage. The first act below is an
    # `rm -rf`, so a refusal halfway through would leave the caller with no tree
    # at all and no way to tell that from a fresh checkout.
    local entry name path seen=""
    for entry in "$@"; do
        case "$entry" in
            *=*) ;;
            *) echo "ERROR: stage_runtime_assemble expects <name>=<path>, got '$entry'" >&2; return 1 ;;
        esac
        name="${entry%%=*}"
        path="${entry#*=}"
        [ -n "$name" ] || { echo "ERROR: empty resource name in '$entry'" >&2; return 1; }
        case " $seen " in
            *" $name "*) echo "ERROR: resource '$name' given twice" >&2; return 1 ;;
        esac
        seen="$seen $name"
        if [ -d "$path" ]; then
            continue
        elif [ -f "$path" ] && [ -x "$path" ]; then
            continue
        elif [ -e "$path" ]; then
            echo "ERROR: resource '$name' is neither a directory nor an executable: $path" >&2
            return 1
        else
            echo "ERROR: resource '$name' not found: $path" >&2
            return 1
        fi
    done

    rm -rf "$stage" || return 1
    mkdir -p "$stage" || return 1
    for entry in "$@"; do
        name="${entry%%=*}"
        path="${entry#*=}"
        if [ -d "$path" ]; then
            cp -R "$path" "$stage/$name" || return 1
        else
            cp "$path" "$stage/$name" || return 1
            chmod +x "$stage/$name" || return 1
        fi
    done

    printf '%s\n' "$stage"
}

# ── staged source-tree freshness (the hand-run-build guard) ──────────────────

# stage_runtime_staged_copy_fresh <stage-dir> <live-dir>
# Exit 0 when <stage-dir>/<basename of live-dir> either does not exist or is
# byte-identical to <live-dir>; non-zero with the diff on stderr when it has
# drifted. Asked of every staged SOURCE tree: system-knowhow/ and
# system-widgets/.
#
# WHY THIS EXISTS. stage_runtime_assemble above rm -rf's the stage and re-copies,
# so every sanctioned build path is correct by construction. What is NOT correct
# by construction is the stage BETWEEN builds: build-dmg.sh's stage is
# crates/lucidos-app/bundle-resources/, it is gitignored, and it survives from one
# run to the next. A `cargo tauri build --config '<resource map>'` typed by hand
# skips step 4 and hands Tauri whatever that leftover holds, so a months-old copy
# of a source tree gets packaged and nothing says a word. That is the hole: not
# a wrong copy (the builds fix that), a stale one nobody is told about. Found
# with 12,732 chars of stale system-knowhow descriptions staged against 6,584
# live, including a whole doc that had been rewritten.
#
# Only a git-tracked SOURCE tree with an exact live counterpart can be asked,
# since the comparison is a byte diff. The binaries, postgres/, frontend/ and
# sdk/ are build outputs where "fresh" is undefined without rebuilding them, and
# a timestamp heuristic there would fail open.
#
# An absent stage, or a stage without this tree in it, is CLEAN. A developer who
# has never run build-dmg.sh has no bundle-resources/ at all, and this must not
# turn their `cargo tauri build` red. The fast path tests -e rather than -d so that
# ABSENT is the only thing it waves through: a staged copy that is not a
# directory is something gone wrong, and `diff -r` reports the type mismatch as the
# drift it is instead of the guard reading it as nothing to check.
stage_runtime_staged_copy_fresh() {
    local stage="$1" live="$2" name staged drift
    name="$(basename "$live")"
    staged="$stage/$name"
    [ -e "$staged" ] || return 0
    [ -d "$live" ] || {
        echo "ERROR: $name dir not found: $live" >&2
        return 1
    }

    drift="$(diff -r "$live" "$staged" 2>&1)" && return 0

    {
        echo "ERROR: the staged $name copy has drifted from the live tree."
        echo "  live:   $live"
        echo "  staged: $staged"
        echo ""
        echo "$drift"
        echo ""
        echo "A packaged build would ship the STAGED copy, not the tree in git. Restage it:"
        echo "  ./scripts/build-dmg.sh          # restages from scratch, then builds"
        echo "or drop the leftover so the next build rebuilds it:"
        echo "  rm -rf '$stage'"
    } >&2
    return 1
}
# <<< inlined from scripts/lib/stage_runtime.sh

# >>> inlined from scripts/lib/service.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
#!/usr/bin/env bash
# service.sh — register/unregister the bundled Lucidos GATEWAY as a USER-level
# service so a terminal install survives terminal-close + reboot and restarts on
# failure. Step 4 of docs/plans/2026-06-30-installer-step4-service-mode.md — the
# final step of the bundled-installer rework.
#
# SLUG-KEYED INSTANCES. Each gateway is an "instance" identified by a stable
# slug (`--name`, default `default`). The PORT is a MUTABLE PROPERTY of an
# instance, not its identity — so an instance's port can be changed on a re-run
# without orphaning its data dir. Multiple gateways coexist — each instance owns
# `<prefix>/<slug>/` (registry + embedded PG + fastembed + logs + a `port`
# marker), while the RUNTIME (binaries + PG + frontend + sdk) is downloaded once
# and SHARED at `<prefix>/runtime/current`. This is how a terminal install
# coexists with a dev gateway (`~/.lucidos/gateway`) and the packaged `.app`
# (port 5252, data under Application Support) without colliding on a port, a data
# dir, or a service id. The slugs `gateway`/`runtime`/`current` are reserved so a
# `--name` can never alias the dev data dir or the shared runtime.
#
# The service supervises the GATEWAY ONLY (never per-engine): the gateway is the
# long-lived supervisor (ADR 0014) that provisions the embedded Postgres and
# spawns/supervises one engine per workspace. This mirrors the packaged macOS
# .app model in crates/lucidos-app/src/desktop.rs, except the headless tarball has
# no Tauri `--service` wrapper, so the service runs `lucidos-gateway` DIRECTLY with
# the same env contract spawn_gateway sets.
#
# Two managers: launchd LaunchAgent (macOS) and systemd --user (Linux). The
# gateway ignores SIGTERM and stops gracefully on SIGUSR1 (crates/lucidos-gateway/
# src/server.rs install_shutdown), so the systemd unit sets KillSignal=SIGUSR1 +
# KillMode=process (stop the gateway gracefully; leave engines + PG for a relaunch
# to re-adopt — engine statelessness). launchd has no kill-signal knob, so a
# `bootout` SIGTERMs (ignored) then SIGKILLs after the exit timeout; Postgres is
# crash-safe, so that is acceptable.
#
# Split, exactly like stage_runtime.sh / install_common.sh:
#   • PURE helpers (identity, paths, templating, manager DECISION, compose
#     decision, env pairs, command-arg builders, slug/port validation, port
#     candidates, uninstall paths) — no side effects, unit-tested offline by
#     scripts/lib/service_test.sh.
#   • EFFECTFUL wrappers (the actual launchctl/systemctl/curl/kill/pg_ctl calls,
#     port probing, instance listing): thin, clearly sectioned, and never run
#     against a real service manager by the tests. The launchd pair is the one
#     exception the tests DO drive, through a stateful fake launchctl on PATH,
#     because its contract is a TIMING one that no pure helper can express (see
#     the async-bootout rule further down).
#
# Pure shell. No dependence on the caller's `set -e`; helpers return explicit
# status. install.sh and uninstall.sh inline this file
# (scripts/sync-installer-libs.sh); the dev scripts and tests source it.

# ════════════════════════════════════════════════════════════════════════════
# PURE helpers — offline-testable; no side effects.
# ════════════════════════════════════════════════════════════════════════════

# ── identity (slug-suffixed labels / unit names) ─────────────────────────────

# service_launchd_label <slug> — the macOS LaunchAgent label for an instance.
# Slug-suffixed so instances coexist and never collide with the DMG's
# `com.lucidos.engine`.
service_launchd_label() { printf 'com.lucidos.gateway.%s' "$1"; }

# service_systemd_unit_name <slug> — the systemd --user unit name for an instance.
service_systemd_unit_name() { printf 'lucidos-gateway-%s.service' "$1"; }

# ── validation ───────────────────────────────────────────────────────────────

# service_is_instance_name <s> — true iff <s> is a valid instance slug: lowercase
# alphanumerics + internal dashes, and NOT a reserved name (`runtime`/`current`
# are the shared-runtime paths; `gateway` is the dev gateway's data dir; `logs`).
# LC_ALL=C forces byte-wise glob ranges — under a UTF-8 locale `[a-z]` collates to
# include uppercase, so without it "UP" would slip through as valid.
service_is_instance_name() {
    local LC_ALL=C
    case "$1" in
        ''|*[!a-z0-9-]*) return 1 ;;
        -*|*-) return 1 ;;
        runtime|current|gateway|logs) return 1 ;;
        *) return 0 ;;
    esac
}

# service_is_port_number <s> — true iff <s> is a valid 1..65535 port.
service_is_port_number() {
    case "$1" in
        ''|*[!0-9]*) return 1 ;;
        *) [ "$1" -ge 1 ] 2>/dev/null && [ "$1" -le 65535 ] 2>/dev/null ;;
    esac
}

# ── paths ────────────────────────────────────────────────────────────────────

# service_absolute_path <path>: <path> from the root, with no `.` or `..` left.
# A unit runs in another folder, and systemd wants a normalized
# WorkingDirectory. A `..` climbs from the real folder, so a symlinked parent
# works; behind a missing folder it climbs by name. An empty path stays empty,
# for the callers' `:?` guards.
service_absolute_path() {
    local rest="$1" out="" part real
    [ -n "$rest" ] || return 0
    service_is_absolute_path "$rest" || rest="$PWD/$rest"
    while [ -n "$rest" ]; do
        part="${rest%%/*}"
        case "$rest" in */*) rest="${rest#*/}" ;; *) rest="" ;; esac
        case "$part" in
            '' | .) ;;
            ..)
                real="$(cd -P "${out:-/}" 2>/dev/null && pwd -P)" || real="$out"
                out="${real%/*}"
                ;;
            *) out="$out/$part" ;;
        esac
    done
    printf '%s' "${out:-/}"
}

service_is_absolute_path() { case "$1" in /*) return 0 ;; *) return 1 ;; esac; }

# service_instance_data_dir <prefix> <slug> — the per-instance data dir
# `<prefix>/<slug>` (registry + embedded PG + fastembed + logs + `port` marker).
# Keyed by slug so two gateways never share a data dir, and (since `gateway` is a
# reserved slug) it is never `~/.lucidos/gateway` (the dev gateway's dir).
service_instance_data_dir() { printf '%s/%s' "${1%/}" "$2"; }

# service_instance_port_file <data> — the file recording an instance's current
# port. Its presence marks a registered instance (so listing can find it) and a
# bare re-run reuses the port it holds.
service_instance_port_file() { printf '%s/port' "${1%/}"; }

# service_launchd_plist_path <home> <slug> — ~/Library/LaunchAgents/<label>.plist.
service_launchd_plist_path() {
    printf '%s/Library/LaunchAgents/%s.plist' "${1%/}" "$(service_launchd_label "$2")"
}

# service_systemd_unit_path <home> <slug> [xdg-config-home] — the user unit path,
# honoring $XDG_CONFIG_HOME when set, else <home>/.config.
service_systemd_unit_path() {
    local home="${1%/}" slug="$2" xdg="${3:-}" base
    if [ -n "$xdg" ]; then base="${xdg%/}"; else base="$home/.config"; fi
    printf '%s/systemd/user/%s' "$base" "$(service_systemd_unit_name "$slug")"
}

# service_log_dir <data> — where the service writes stdout/stderr (launchd):
# inside the instance data dir, so everything for an instance lives under
# `<prefix>/<slug>/`.
service_log_dir() { printf '%s/logs' "${1%/}"; }

# service_runtime_root <prefix> — the SHARED, upgrade-stable runtime path every
# instance points at: the `current` symlink install.sh maintains over the active
# runtime. Downloaded once; not per-instance.
service_runtime_root() { printf '%s/runtime/current' "${1%/}"; }

# service_health_url <port> — the gateway health endpoint (behind the sigil
# namespace, ADR 0014 — a bare /api/v1/health resolves as a workspace slug). It
# is on the loopback listener, which always serves TLS from the loopback CA, so
# the caller sources loopback_curl.sh for loopback_origin.
service_health_url() { printf '%s/~/api/v1/health' "$(loopback_origin "$1")"; }

# ── port candidates (pure) ───────────────────────────────────────────────────

# service_port_candidates <base> [count] — print <count> ascending ports from
# <base> (default 64), one per line. The effectful auto-pick walks these.
service_port_candidates() {
    local base="$1" count="${2:-64}" i=0
    while [ "$i" -lt "$count" ]; do
        printf '%s\n' "$((base + i))"
        i=$((i + 1))
    done
}

# ── network.toml (machine-global bind config, ADR 0014) ─────────────────────

# service_is_bind_value <s> — true iff <s> is a valid --bind value: `all`,
# `loopback`, or a literal IP (IPv4 dotted quad / IPv6). Mirrors the gateway's
# parse_bind_value contract (crates/lucidos-gateway/src/net_config.rs), which
# falls back to loopback on anything unparseable — the installer refuses those
# up front instead of registering a silently-loopback service the user
# believes is exposed.
service_is_bind_value() {
    local LC_ALL=C s="$1"
    case "$s" in
        all|loopback) return 0 ;;
        '') return 1 ;;
        *:*)
            # IPv6-ish (hex, colons, dots for v4-mapped forms).
            case "$s" in *[!0-9a-fA-F:.]*) return 1 ;; *) return 0 ;; esac
            ;;
        *)
            # IPv4 dotted quad, each octet 0..255.
            local IFS=. o n=0
            for o in $s; do
                case "$o" in ''|*[!0-9]*) return 1 ;; esac
                [ "$o" -le 255 ] || return 1
                n=$((n + 1))
            done
            [ "$n" -eq 4 ]
            ;;
    esac
}

# service_network_toml_path <home> — the machine-global file BOTH the gateway
# and every directly-launched engine read at boot
# (crates/lucidos-gateway/src/net_config.rs::network_toml_path). Deliberately
# keyed on $HOME, NOT the install prefix — it is machine-global by design, and
# it is the SAME knob the picker's Settings → Network access edits, so a later
# UI change keeps working (unlike baking bind env into the unit, which would
# permanently shadow the file: env > file in the resolution order).
# It is a private entry (ADR 0645), resolved by storage_root.sh, which every
# caller sources beside this file.
service_network_toml_path() { lucidos_private_entry_in "${1%/}/.lucidos" network.toml; }

# service_network_toml_bind <contents> — extract the current [gateway] bind
# value ("" when absent). Tolerant single-line parse, used for the
# changed-value warning.
service_network_toml_bind() {
    printf '%s\n' "$1" | sed -n 's/^[[:space:]]*bind[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' | head -1
}

# service_network_toml_external_entries <contents> — the `<port> = "<origin>"`
# lines of the [external_address] table, one per gateway port (ADR 0550). The
# file is machine-global and two gateways can share a machine, hence the key.
service_network_toml_external_entries() {
    printf '%s\n' "$1" | awk '
        /^[[:space:]]*\[/ { in_table = ($0 ~ /^[[:space:]]*\[external_address\][[:space:]]*$/); next }
        in_table && /^[[:space:]]*[0-9]+[[:space:]]*=[[:space:]]*"[^"]*"/ {
            sub(/^[[:space:]]+/, ""); print
        }'
}

# service_network_toml_external_address <contents> <port> — the origin stored
# for the gateway on <port> ("" when absent).
service_network_toml_external_address() {
    service_network_toml_external_entries "$1" \
        | sed -n "s/^$2[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p" | head -1
}

# service_is_external_address <value> — a shape pre-check for --external-address:
# http(s), a host, an optional port, and nothing after. The gateway's
# net_config::valid_external_address is the authority, and ignores (with a log
# line) a stored value it refuses. This only stops an obvious typo at install.
service_is_external_address() {
    local LC_ALL=C s="$1" authority host port=""
    case "$s" in
        https://*) authority="${s#https://}" ;;
        http://*) authority="${s#http://}" ;;
        *) return 1 ;;
    esac
    case "$authority" in
        '' | *[/?#@\"\\[:space:]]*) return 1 ;;
    esac
    case "$authority" in
        \[*\]) host="$authority" ;;
        \[*\]:*) host="${authority%%]*}]"; port="${authority##*]:}" ;;
        *:*) host="${authority%%:*}"; port="${authority#*:}" ;;
        *) host="$authority" ;;
    esac
    case "$authority" in
        *:) return 1 ;;
    esac
    case "$port" in *[!0-9]*) return 1 ;; esac
    [ -z "$port" ] || { [ "$port" -ge 1 ] && [ "$port" -le 65535 ]; } || return 1
    host=$(printf '%s' "$host" | tr '[:upper:]' '[:lower:]')
    # A URL parser reads 127.1, 0x7f.1 or 2130706433 as an IPv4 address, so
    # a numeric host must be a plain dotted quad for the checks below to hold.
    local octet='(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
    case "${host##*.}" in
        '' | *[!0-9]*) case "${host##*.}" in 0x*) return 1 ;; esac ;;
        *) [[ "$host" =~ ^$octet\.$octet\.$octet\.$octet$ ]] || return 1 ;;
    esac
    # Loopback reaches this machine alone, so it is no address for a phone.
    # Neither is a link-local or unspecified one (net_config refuses all three).
    # No VPN hands out an IPv4-mapped IPv6 address, so none passes.
    case "$host" in
        '' | localhost | *.localhost | 127.* | '[::1]') return 1 ;;
        169.254.* | 0.0.0.0 | '[::]' | '[fe8'?:* | '[fe9'?:* | '[fea'?:* | '[feb'?:*) return 1 ;;
        '[::ffff:'*) return 1 ;;
    esac
    return 0
}

# service_render_network_toml <bind> [<entries>] — the full network.toml
# content, in the shape the gateway's net_config::render_network_toml writes.
# <entries> holds the [external_address] lines, as
# service_network_toml_external_entries prints them. Both writers regenerate
# the whole file, so keeping the two alike avoids churn when ownership
# alternates. A legacy [engine] table is dropped (ADR 0826).
service_render_network_toml() {
    local bind="$1" entries="${2:-}" table=""
    [ -z "$entries" ] || table="
[external_address]
$entries"
    cat <<EOF
# Lucidos machine-level network bind configuration.
# Read at process start by the gateway. Every engine binds loopback.
# Environment variables override this file. A bind change takes effect
# only after a gateway restart (a live socket cannot re-bind).
#
# [gateway].bind   "loopback" (default, most secure) | "all" (LAN +
#                  tailnet) | a literal IP to bind exactly, e.g. your
#                  Tailscale 100.x address.
# [external_address]  optional, per gateway port: the origin other
#                  devices reach that gateway at, such as
#                  5252 = "https://lucidos.example.com". It goes in
#                  the pairing QR, and is read live (no restart).

[gateway]
bind = "$bind"
EOF
    [ -z "$table" ] || printf '%s\n' "$table"
}

# ── env contract (single source of truth, shared with the foreground launcher) ─

# service_runtime_program <runtime-root>: the binary the service RUNS. The
# gateway is the program itself rather than an env var, so it is the one staged
# resource service_runtime_env_pairs cannot name. Both launch paths (the
# foreground exec and the unit's gateway_bin) go through here, which is what
# lets scripts/lib/resource_contract.sh derive the launcher's whole resource
# surface instead of restating any of it.
service_runtime_program() {
    printf '%s/lucidos-gateway\n' "${1%/}"
}

# service_runtime_cli <runtime-root> — the `lucidos` CLI beside the gateway.
service_runtime_cli() {
    printf '%s/lucidos\n' "${1%/}"
}

# service_runtime_env_pairs <runtime-root> <data> <port> — the canonical
# NAME=VALUE env the gateway runs with, identical to
# crates/lucidos-app/src/desktop.rs::spawn_gateway but resolved against the SHARED
# <runtime-root> + the per-instance <data> + <port>. One per line.
service_runtime_env_pairs() {
    local root="${1%/}" data="${2%/}" port="$3"
    printf 'LUCIDOS_API_PORT=%s\n' "$port"
    printf 'LUCIDOS_GATEWAY_DATA=%s\n' "$data"
    printf 'LUCIDOS_GATEWAY_PG_BACKEND=embedded\n'
    printf 'LUCIDOS_PG_BIN_DIR=%s/postgres/bin\n' "$root"
    printf 'LUCIDOS_PG_LIB_DIR=%s/postgres/lib\n' "$root"
    printf 'LUCIDOS_ENGINE_BIN=%s/lucidos-engine\n' "$root"
    printf 'LUCIDOS_CLI_BIN=%s\n' "$(service_runtime_cli "$root")"
    printf 'LUCIDOS_STATIC_DIR=%s/frontend\n' "$root"
    printf 'LUCIDOS_SDK_DIR=%s/sdk\n' "$root"
    printf 'LUCIDOS_SYSTEM_KNOWHOW_DIR=%s/system-knowhow\n' "$root"
    printf 'LUCIDOS_SYSTEM_WIDGETS_DIR=%s/system-widgets\n' "$root"
    printf 'FASTEMBED_CACHE_DIR=%s/fastembed\n' "$data"
    printf 'LUCIDOS_BOOT_WITHOUT_PROVIDER=1\n'
    printf 'LUCIDOS_PACKAGED=1\n'
}

# service_tls_env_pairs <cert-path> <key-path> — the OPT-IN TLS env pairs
# (install.sh --tls-cert/--tls-key). The gateway serves TLS iff BOTH
# LUCIDOS_TLS_CERT and LUCIDOS_TLS_KEY point at non-empty files (ADR 0014); it
# already strips them from spawned engines (gateway terminates TLS). https is
# what gives a NON-localhost device a secure context — service worker, PWA
# install, and web push all require one, so a remote phone/laptop needs this
# (plus the Settings → Access → Network access bind) to get notifications.
service_tls_env_pairs() {
    printf 'LUCIDOS_TLS_CERT=%s\n' "$1"
    printf 'LUCIDOS_TLS_KEY=%s\n' "$2"
}

# ── manager detection + compose decision (pure) ──────────────────────────────

# service_decide_manager <uname-s> <has-launchctl 0|1> <has-systemd-user 0|1> —
# the PURE decision the effectful service_detect_manager wraps.
service_decide_manager() {
    local os="$1" has_launchctl="$2" has_systemd_user="$3"
    case "$os" in
        Darwin) [ "$has_launchctl" = "1" ] && { printf 'launchd'; return 0; } ;;
        Linux)  [ "$has_systemd_user" = "1" ] && { printf 'systemd-user'; return 0; } ;;
    esac
    printf 'none'
}

# service_compose_decision <no-service> <manager> — service vs foreground. A
# non-empty <no-service> (--no-service) or a `none` manager (graceful degrade)
# both choose foreground; otherwise register the service.
service_compose_decision() {
    local no_service="$1" manager="$2"
    if [ -n "$no_service" ]; then printf 'foreground'; return 0; fi
    if [ "$manager" = "none" ]; then printf 'foreground'; return 0; fi
    printf 'service'
}

# ── launchctl command-arg builders (pure) ────────────────────────────────────

# service_launchd_domain <uid> — gui/<uid> (the per-user launchd domain).
service_launchd_domain() { printf 'gui/%s' "$1"; }

# service_launchd_target <uid> <label> — gui/<uid>/<label> (the job target).
service_launchd_target() { printf 'gui/%s/%s' "$1" "$2"; }

# service_launchd_timeout: seconds to wait for a booted-out job to actually leave
# the domain (see service_launchd_wait_gone). LUCIDOS_LAUNCHD_TIMEOUT overrides it.
#
# 30s is headroom, not the expected wait. launchd escalates SIGTERM to SIGKILL
# only after the job's ExitTimeOut, whose documented default is 20s, and the
# gateway always takes that path because it ignores SIGTERM. Measured teardown on
# macOS 26 is ~5s, so the normal case returns long before this; the ceiling is
# sized so a slow or loaded machine cannot be misreported as a stuck job.
service_launchd_timeout() { printf '%s' "${LUCIDOS_LAUNCHD_TIMEOUT:-30}"; }

# ── plist / unit templating (pure) ───────────────────────────────────────────

# service_xml_escape <string> — minimal XML escaping for plist values.
# Bash 5.2 reads an unquoted `&` in a replacement as the matched text, and 3.2
# keeps a quoted one's quotes inside "${...}". A quoted variable in an unquoted
# assignment is literal in both.
service_xml_escape() {
    local s="$1" amp='&amp;' lt='&lt;' gt='&gt;'
    s=${s//&/"$amp"}
    s=${s//</"$lt"}
    s=${s//>/"$gt"}
    printf '%s' "$s"
}

# service_systemd_escape_env <NAME=VALUE line> — escape one env line for a
# quoted systemd `Environment="…"` assignment so the value round-trips
# byte-identical through systemd's unit parser: `%` doubles to `%%` (else it is
# expanded as a unit specifier — an API key containing `%` would reach the
# gateway silently mangled), and `\`/`"` get C-style backslash escapes (else
# they terminate/corrupt the quoted string). The launchd twin is
# service_xml_escape. Env NAMES are plain identifiers, so escaping the whole
# line uniformly is safe.
service_systemd_escape_env() {
    local s="$1"
    s="${s//\\/\\\\}"
    s="${s//\"/\\\"}"
    s="${s//%/%%}"
    printf '%s' "$s"
}

# service_unit_env_value <manager> <unit-contents> <NAME>: the value the unit
# sets for NAME, "" when it sets none or in a form no renderer here writes.
# Reads back what service_launchd_plist or service_systemd_unit wrote, undoing
# their escapes, so a value round-trips byte-identical. Decoding runs in awk
# because bash 5.2 reads `&` in a ${s//pattern/replacement} as the match. The
# Rust twin is unit_env_value in crates/lucidos-installs, tested against this.
service_unit_env_value() {
    local manager="$1" contents="$2" name="$3"
    case "$manager" in
        launchd)
            printf '%s\n' "$contents" | awk -v k="<key>$name</key>" '
                { line = $0; gsub(/^[[:space:]]+|[[:space:]]+$/, "", line) }
                found {
                    if (line !~ /^<string>.*<\/string>$/) exit
                    sub(/^<string>/, "", line); sub(/<\/string>$/, "", line)
                    gsub(/&lt;/, "<", line); gsub(/&gt;/, ">", line); gsub(/&amp;/, "\\&", line)
                    print line; exit
                }
                line == k { found = 1 }'
            ;;
        systemd-user)
            printf '%s\n' "$contents" | awk -v p="Environment=\"$name=" '
                index($0, p) == 1 {
                    s = substr($0, length(p) + 1); out = ""
                    if (!sub(/"$/, "", s)) exit
                    for (i = 1; i <= length(s); i++) {
                        c = substr(s, i, 1)
                        if (c == "\"") exit
                        if ((c == "\\" || c == "%") && i < length(s)) { i++; c = substr(s, i, 1) }
                        out = out c
                    }
                    print out; exit
                }'
            ;;
    esac
}

# service_launchd_plist <label> <gateway-bin> <workdir> <out-log> <err-log> <env-block>
# Render the LaunchAgent plist: RunAtLoad + KeepAlive (always-on), ProgramArguments
# = ONLY the gateway binary (the service supervises the gateway, which spawns the
# engines), EnvironmentVariables = the env-block (newline NAME=VALUE pairs), and
# stdout/stderr log paths. Pure string output.
service_launchd_plist() {
    local label="$1" gateway_bin="$2" workdir="$3" out_log="$4" err_log="$5" env_block="$6"
    local env_xml
    env_xml="$(
        while IFS= read -r line; do
            [ -z "$line" ] && continue
            printf '        <key>%s</key>\n        <string>%s</string>\n' \
                "${line%%=*}" "$(service_xml_escape "${line#*=}")"
        done <<EOF
$env_block
EOF
    )"
    cat <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$label</string>
    <key>ProgramArguments</key>
    <array>
        <string>$(service_xml_escape "$gateway_bin")</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
$env_xml
    </dict>
    <key>WorkingDirectory</key>
    <string>$(service_xml_escape "$workdir")</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>$(service_xml_escape "$out_log")</string>
    <key>StandardErrorPath</key>
    <string>$(service_xml_escape "$err_log")</string>
</dict>
</plist>
EOF
}

# service_systemd_unit <gateway-bin> <workdir> <env-block> — render the systemd
# --user unit. ExecStart = ONLY the gateway binary; Environment= from the env
# block; Restart=always (always-on, KeepAlive parity); KillSignal=SIGUSR1 +
# KillMode=process so `stop`/`restart` stop the gateway gracefully and LEAVE the
# engines + embedded Postgres for the relaunched gateway to re-adopt (engine
# statelessness). WantedBy=default.target so `enable` starts it at login.
service_systemd_unit() {
    local gateway_bin="$1" workdir="$2" env_block="$3" env_lines
    env_lines="$(
        while IFS= read -r line; do
            [ -z "$line" ] && continue
            printf 'Environment="%s"\n' "$(service_systemd_escape_env "$line")"
        done <<EOF
$env_block
EOF
    )"
    # ExecStart is a quoted word (survives spaces) with the same escapes as the
    # env lines; WorkingDirectory is a bare to-end-of-line value, so only `%`
    # (specifier expansion) needs doubling there.
    local exec_quoted workdir_esc
    exec_quoted="\"$(service_systemd_escape_env "$gateway_bin")\""
    workdir_esc="${workdir//%/%%}"
    cat <<EOF
[Unit]
Description=Lucidos workspace gateway (always-on)
After=network.target

[Service]
Type=simple
ExecStart=$exec_quoted
WorkingDirectory=$workdir_esc
$env_lines
Restart=always
RestartSec=2
KillSignal=SIGUSR1
KillMode=process
TimeoutStopSec=20

[Install]
WantedBy=default.target
EOF
}

# ── uninstall ────────────────────────────────────────────────────────────────

service_runtime_has_workspace_storage() {
    [ -x "$1" ] && [ "$("$1" --build-id --workspace-storage 2>/dev/null)" = workspace-storage ]
}

service_install_has_managed_workspaces() {
    local marker="${1%/}/managed-workspaces"
    [ -e "$marker" ] || [ -L "$marker" ]
}

service_purge_install_data() {
    local data="${1%/}" gateway
    gateway="$(service_runtime_program "$2")"
    if ! service_runtime_has_workspace_storage "$gateway"; then
        printf 'Cannot verify workspace ownership: need a compatible gateway at %s\n' "$gateway" >&2
        printf 'Upgrade this instance, then retry --purge. Uninstall without --purge keeps your data.\n' >&2
        return 1
    fi
    "$gateway" --purge-install-data "$data"
}

# ── the OTHER install vehicle (pure) ─────────────────────────────────────────
#
# A machine can carry the macOS .app as well as install.sh instances, and
# neither uninstaller can remove the other. Saying nothing is what turned one
# tester's afternoon into a day: they uninstalled the DMG, reinstalled the
# newest one, and the old install.sh gateway kept answering on 5252.
#
# So this half REPORTS the bundle and never touches it. Its Rust twin is
# `lucidos_installs::leftovers_report`, which the app's own uninstall prints for
# the mirror case. The four literals below are the same constants that crate
# declares, and `service_test.sh` greps them out of it to keep the two in step.

# service_bundle_identifier: the .app's bundle id, which also names its support
# data dir. Mirrors BUNDLE_IDENTIFIER in crates/lucidos-installs/src/lib.rs.
service_bundle_identifier() { printf 'com.lucidos.app'; }

# service_bundle_name: the .app's on-disk name.
service_bundle_name() { printf 'Lucidos.app'; }

# service_desktop_agent_labels: the two launchd jobs the .app installs, the
# always-on service and the login agent that brings the client back.
service_desktop_agent_labels() {
    printf '%s\n' 'com.lucidos.engine' 'com.lucidos.client'
}

# service_desktop_default_port: the port the .app takes when nothing has
# overridden it. The *stable gateway port*: paired devices and the Tauri
# capability URL pattern key on it, so the app cannot step off it the way a
# brand-new instance here can. crates/lucidos-gateway/src/value_pins_tests.rs
# pins it to DEFAULT_GATEWAY_PORT.
service_desktop_default_port() { printf '5252'; }

# service_desktop_app_paths <home> [system-applications-dir]: every path the
# macOS .app owns, one per line, whether or not it exists. Both bundle
# locations, both LaunchAgent plists, and the support-data dir. Pure; the caller
# probes. The second argument mirrors `ScanRoots.application_dirs` on the Rust
# side and exists for the same reason: a test cannot move /Applications.
service_desktop_app_paths() {
    local home="${1%/}" apps="${2:-/Applications}" label
    printf '%s\n' "${apps%/}/$(service_bundle_name)"
    printf '%s\n' "$home/Applications/$(service_bundle_name)"
    while IFS= read -r label; do
        printf '%s\n' "$home/Library/LaunchAgents/$label.plist"
    done <<EOF
$(service_desktop_agent_labels)
EOF
    printf '%s\n' "$home/Library/Application Support/$(service_bundle_identifier)"
}

# service_desktop_app_report <path>...: the lines an uninstaller prints for a
# macOS .app it found and cannot remove. Nothing in, nothing out, so a caller
# passing the filtered set gets silence when there is nothing to say.
service_desktop_app_report() {
    [ "$#" -gt 0 ] || return 0
    printf '%s\n' 'The macOS Lucidos app is also installed, and this uninstaller cannot remove it:'
    printf '  %s\n' "$@"
    printf '%s\n' 'Remove it from the app itself: open Lucidos, then the Lucidos menu, then'
    printf '%s\n' 'Uninstall Lucidos.'
}

# ════════════════════════════════════════════════════════════════════════════
# EFFECTFUL wrappers — the launchctl/systemctl/curl/kill/pg_ctl side effects +
# port probing + instance listing. The unit tests NEVER call anything below this
# line (they run offline).
# ════════════════════════════════════════════════════════════════════════════

# service_detect_manager — probe the host → launchd | systemd-user | none (via
# the pure service_decide_manager). systemd --user needs a reachable user
# systemd/D-Bus session; `systemctl --user show-environment` is the cheap probe.
# service_desktop_app_present <home> [system-applications-dir]: which of the
# .app-owned paths actually exist, one per line. The single effectful half of
# the bundle report, so the wording above stays offline-testable. Empty output
# means no bundle install.
service_desktop_app_present() {
    local path
    while IFS= read -r path; do
        if [ -e "$path" ]; then printf '%s\n' "$path"; fi
    done <<EOF
$(service_desktop_app_paths "$1" "${2:-/Applications}")
EOF
    return 0
}

# service_desktop_app_port <home>: the port the macOS .app is configured for,
# from its persisted config/engine-port, else the stable default. Mirrors
# `resolve_engine_port` in crates/lucidos-app/src/desktop.rs, minus the env
# override, which belongs to a running process rather than to an install.
service_desktop_app_port() {
    local home="${1%/}" cfg value
    cfg="$home/Library/Application Support/$(service_bundle_identifier)/config/engine-port"
    # The -f guard, not just `2>/dev/null` on `tr`: a missing input file is the
    # SHELL's redirect error, which tr's own stderr redirect never sees.
    value=""
    if [ -f "$cfg" ]; then value="$(tr -d '[:space:]' < "$cfg" 2>/dev/null || true)"; fi
    if service_is_port_number "$value"; then
        printf '%s' "$value"
    else
        service_desktop_default_port
    fi
}

service_detect_manager() {
    local os has_launchctl=0 has_systemd_user=0
    os="$(uname -s)"
    command -v launchctl >/dev/null 2>&1 && has_launchctl=1
    if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
        has_systemd_user=1
    fi
    service_decide_manager "$os" "$has_launchctl" "$has_systemd_user"
}

# service_port_in_use <port> — true if something is LISTENing on the port. Prefers
# lsof (authoritative for LISTEN on macOS + Linux); falls back to a bash /dev/tcp
# loopback connect (a successful connect ⇒ in use). Best-effort — on neither, it
# reports free.
service_port_in_use() {
    local port="$1"
    if command -v lsof >/dev/null 2>&1; then
        lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1
        return $?
    fi
    ( exec 3<>"/dev/tcp/127.0.0.1/$port" ) >/dev/null 2>&1
}

# ── the unit as the record of an instance's folders (ADR 0959) ──────────────
#
# An instance's data folder and prefix are wherever its unit says. The folder is
# often <prefix>/<slug>, but LUCIDOS_GATEWAY_DATA puts it anywhere, and only the
# unit remembers. Units are per user, so they can belong to several prefixes.

# service_same_dir <a> <b>: true if both name one folder, through links too.
service_same_dir() {
    [ -n "$1" ] && [ -n "$2" ] || return 1
    [ "${1%/}" = "${2%/}" ] || [ "$1" -ef "$2" ]
}

# service_unit_files <home> [xdg-config-home]: every installer unit of this
# user, one "<manager> <slug> <path>" per line.
service_unit_files() {
    local file slug
    for file in "${1%/}/Library/LaunchAgents/com.lucidos.gateway."*.plist; do
        slug="${file##*/com.lucidos.gateway.}"; slug="${slug%.plist}"
        if [ -f "$file" ] && service_is_instance_name "$slug"; then printf 'launchd %s %s\n' "$slug" "$file"; fi
    done
    for file in "$(dirname "$(service_systemd_unit_path "$1" x "${2:-}")")/lucidos-gateway-"*.service; do
        slug="${file##*/lucidos-gateway-}"; slug="${slug%.service}"
        if [ -f "$file" ] && service_is_instance_name "$slug"; then printf 'systemd-user %s %s\n' "$slug" "$file"; fi
    done
}

# service_read_unit <manager> <path>: read a unit's folders into
#   SERVICE_UNIT_DATA, SERVICE_UNIT_PREFIX   "" when the unit names none
#   SERVICE_UNIT_DATA_BAD, SERVICE_UNIT_PREFIX_BAD   why a named one is unusable
# Each BAD is a phrase that follows the unit's path in a message.
# shellcheck disable=SC2034 # out-params, read by install.sh and uninstall.sh
service_read_unit() {
    local manager="$1" path="$2" contents engine tail=/runtime/current/lucidos-engine
    SERVICE_UNIT_FILE="$path"
    SERVICE_UNIT_DATA="" SERVICE_UNIT_PREFIX="" SERVICE_UNIT_DATA_BAD="" SERVICE_UNIT_PREFIX_BAD=""
    if ! contents="$(cat "$path" 2>/dev/null)"; then
        SERVICE_UNIT_DATA_BAD="cannot be read"; SERVICE_UNIT_PREFIX_BAD="cannot be read"
        return 0
    fi
    SERVICE_UNIT_DATA="$(service_unit_env_value "$manager" "$contents" LUCIDOS_GATEWAY_DATA)"
    engine="$(service_unit_env_value "$manager" "$contents" LUCIDOS_ENGINE_BIN)"
    case "$SERVICE_UNIT_DATA" in
        /*) SERVICE_UNIT_DATA="$(service_absolute_path "$SERVICE_UNIT_DATA")" ;;
        '') case "$contents" in *LUCIDOS_GATEWAY_DATA*)
            SERVICE_UNIT_DATA_BAD="sets LUCIDOS_GATEWAY_DATA in a form this script cannot read" ;; esac ;;
        *)
            SERVICE_UNIT_DATA_BAD="names its data folder by a relative path ($SERVICE_UNIT_DATA)"
            SERVICE_UNIT_DATA="" ;;
    esac
    case "$engine" in
        /*"$tail") SERVICE_UNIT_PREFIX="$(service_absolute_path "${engine%"$tail"}")" ;;
        '') case "$contents" in *LUCIDOS_ENGINE_BIN*)
            SERVICE_UNIT_PREFIX_BAD="sets LUCIDOS_ENGINE_BIN in a form this script cannot read" ;; esac ;;
        /*) SERVICE_UNIT_PREFIX_BAD="sets LUCIDOS_ENGINE_BIN to a path that is not in an install's runtime ($engine)" ;;
        *) SERVICE_UNIT_PREFIX_BAD="names its runtime by a relative path in LUCIDOS_ENGINE_BIN ($engine)" ;;
    esac
}

# service_read_instance_unit <home> <xdg-config-home> <slug>: service_read_unit
# for the instance's unit. False when it has none.
service_read_instance_unit() {
    local manager slug path
    while read -r manager slug path; do
        if [ "$slug" = "$3" ] && [ -n "$path" ]; then
            service_read_unit "$manager" "$path"
            return 0
        fi
    done <<EOF
$(service_unit_files "$1" "$2")
EOF
    return 1
}

# service_unit_belongs <prefix> <slug>: true if the unit last read belongs to
# <prefix>. It runs from that prefix's runtime, or its data folder is the
# prefix's own <slug>.
service_unit_belongs() {
    service_same_dir "$SERVICE_UNIT_PREFIX" "$1" \
        || service_same_dir "$SERVICE_UNIT_DATA" "$(service_instance_data_dir "$1" "$2")"
}

# service_folder_owner <home> <xdg-config-home> <data> <slug>: the first instance
# other than <slug> whose service uses <data>, "" when none does. A unit whose
# folder is unreadable counts when its text holds the path.
service_folder_owner() {
    local manager slug path
    while read -r manager slug path; do
        [ -n "$path" ] && [ "$slug" != "$4" ] || continue
        service_read_unit "$manager" "$path"
        if service_same_dir "$SERVICE_UNIT_DATA" "$3" \
            || { [ -n "$SERVICE_UNIT_DATA_BAD" ] && grep -qF -- "$3" "$path" 2>/dev/null; }; then
            printf '%s' "$slug"
            return 0
        fi
    done <<EOF
$(service_unit_files "$1" "$2")
EOF
}

# service_list_instance_names <prefix> [<home> [<xdg-config-home>]]: the slug of
# every instance of <prefix>, one per line. An instance is a subfolder with a
# `port` marker. With <home>, it is also a unit that belongs to the prefix, and
# a subfolder that is another instance's data folder is left out.
service_list_instance_names() {
    local prefix="${1%/}" home="${2:-}" xdg="${3:-}" entry base seen=" " manager slug path
    if [ -d "$prefix" ]; then
        for entry in "$prefix"/*/; do
            [ -d "$entry" ] || continue
            [ -f "${entry}port" ] || continue
            base="$(basename "$entry")"
            [ -z "$home" ] || [ -z "$(service_folder_owner "$home" "$xdg" "${entry%/}" "$base")" ] || continue
            seen="$seen$base "
            printf '%s\n' "$base"
        done
    fi
    [ -n "$home" ] || return 0
    while read -r manager slug path; do
        [ -n "$path" ] || continue
        case "$seen" in *" $slug "*) continue ;; esac
        service_read_unit "$manager" "$path"
        if service_unit_belongs "$prefix" "$slug"; then
            seen="$seen$slug "
            printf '%s\n' "$slug"
        fi
    done <<EOF
$(service_unit_files "$home" "$xdg")
EOF
}

# service_write_file <path> <content> [mode]: create the parent dir and write
# the content at <mode>. Mode 600 is used when the content carries provider
# secrets. The content goes into a temp file that mktemp creates at 0600, and
# only a file already at <mode> is renamed into place. Writing <path> directly
# exposes the secret until the chmod, and a umask cannot help when a re-run
# truncates an existing 0644 file.
service_write_file() {
    local path="$1" content="$2" mode="${3:-644}" dir tmp
    dir="$(dirname "$path")"
    mkdir -p "$dir" || return 1
    tmp="$(mktemp "$dir/.$(basename "$path").XXXXXX")" || return 1
    if printf '%s\n' "$content" > "$tmp" && chmod "$mode" "$tmp" && mv -f "$tmp" "$path"; then
        return 0
    fi
    rm -f "$tmp"
    return 1
}

# service_launchd_is_loaded <uid> <label> — true if the job is bootstrapped.
service_launchd_is_loaded() {
    launchctl print "$(service_launchd_target "$1" "$2")" >/dev/null 2>&1
}

# service_launchd_domain_reachable <uid>: true if this shell can inspect the
# per-user launchd domain at all.
#
# `service_launchd_is_loaded` cannot tell "the job is not bootstrapped" from
# "this shell cannot see the domain": both make `launchctl print` exit non-zero.
# A shell with no console session (headless, logged out, admin over ssh) gets
# the second. Reading that as "nothing is loaded" made uninstall.sh report a
# live KeepAlive gateway as stopped, then purge the instance data dir underneath
# it. Ask about the DOMAIN to tell the two apart. The systemd half already draws
# this distinction, with its `show-environment` bus probe.
service_launchd_domain_reachable() {
    launchctl print "$(service_launchd_domain "$1")" >/dev/null 2>&1
}

# ── the async-bootout rule, which the two wrappers below both depend on ──────
#
# `launchctl bootout` IS ASYNCHRONOUS, AND ITS EXIT CODE IS NOT AN ANSWER. It
# returns 0 the moment launchd ACCEPTS the request, not when the job is gone.
# launchd then SIGTERMs the job and, because the gateway deliberately IGNORES
# SIGTERM (it stops on SIGUSR1: crates/lucidos-gateway/src/server.rs
# install_shutdown, and the KillSignal note in this file's header), has to wait
# out ExitTimeOut and SIGKILL it. For that entire window `launchctl print
# gui/<uid>/<label>` keeps succeeding. Measured on macOS 26: bootout returns 0
# and the job stays visible for ~5s.
#
# So NEITHER wrapper may act on launchctl's exit code. Both decide by OBSERVING
# the domain, via service_launchd_wait_gone. Do not "simplify" that away: each
# call site had a real, shipped bug caused by trusting the exit code, described
# where it happened.
#
# The `launchctl load` family is a second trap in the same area: it prints
# "Load failed: 5: Input/output error" and exits 0, so its status is no evidence
# either. Only the observed state is.
#
# All of this is Darwin-only by construction (nothing else has launchctl), which
# is why the fractional `sleep` below is safe. systemd needs no equivalent:
# `systemctl --user disable --now` blocks until the unit has actually stopped.

# service_launchd_wait_gone <uid> <label> [timeout-secs]: block until the job has
# genuinely left the domain. 0 = gone, non-zero = still there at the deadline.
service_launchd_wait_gone() {
    local uid="$1" label="$2" timeout="${3:-$(service_launchd_timeout)}" deadline
    deadline=$(( $(date +%s) + timeout ))
    while service_launchd_is_loaded "$uid" "$label"; do
        [ "$(date +%s)" -ge "$deadline" ] && return 1
        sleep 0.2
    done
    return 0
}

# service_launchd_load <uid> <plist> <label> — (re)load + (re)start the agent,
# idempotently: fully unload an existing job first so a rewritten plist takes
# effect, then bootstrap (legacy `load -w` fallback) and kickstart. Returns
# non-zero if the job is not loaded afterwards, or if an old job would not go.
#
# The unload has to COMPLETE before the bootstrap. Bootstrapping into a domain
# that still holds the dying job is refused with "Bootstrap failed: 5: Input/
# output error"; `load -w` then also fails while exiting 0, `kickstart` returns
# 37, and is_loaded still sees the OLD job. This function therefore used to
# report success on a re-run over a running instance and, seconds later, leave no
# job in the domain at all: an upgrade or a --port change silently unregistered
# the service until the next login. Reproduced deterministically on macOS 26.
service_launchd_load() {
    local uid="$1" plist="$2" label="$3" domain target
    domain="$(service_launchd_domain "$uid")"
    target="$(service_launchd_target "$uid" "$label")"
    service_launchd_unload "$uid" "$label" || return 1
    launchctl bootstrap "$domain" "$plist" >/dev/null 2>&1 \
        || launchctl load -w "$plist" >/dev/null 2>&1 || true
    launchctl kickstart -k "$target" >/dev/null 2>&1 || true
    service_launchd_is_loaded "$uid" "$label"
}

# service_launchd_unload <uid> <label> [timeout-secs]: bootout the agent (legacy
# `remove` fallback) and WAIT until it has actually left the domain. A not-loaded
# job is success. Returns non-zero, with a diagnosis in SERVICE_LAUNCHD_ERR, if
# the job is STILL bootstrapped at the deadline.
#
# Returning 0 straight after the bootout is what made `uninstall.sh` report
# "Stopped launchd agent" over a job that was still loaded, which install-smoke's
# front-door rung 7 catches. It also hid the case that actually hurts: when a
# bootout is REFUSED, the agent carries KeepAlive, so the user who just
# uninstalled keeps a gateway respawning until they log out. Both readings looked
# identical from the exit code; only the wait can tell them apart.
service_launchd_unload() {
    local uid="$1" label="$2" timeout="${3:-$(service_launchd_timeout)}" target out=""
    target="$(service_launchd_target "$uid" "$label")"
    SERVICE_LAUNCHD_ERR=""
    service_launchd_is_loaded "$uid" "$label" || return 0
    # Keep launchctl's stderr. It is the only thing that distinguishes "refused"
    # from "accepted but slow", and discarding it is what made this invisible.
    out="$(launchctl bootout "$target" 2>&1)" \
        || out="$out${out:+; }launchctl remove: $(launchctl remove "$label" 2>&1)"
    service_launchd_wait_gone "$uid" "$label" "$timeout" && return 0
    # shellcheck disable=SC2034 # out-param: read by uninstall.sh remove_instance + install.sh register_launchd
    SERVICE_LAUNCHD_ERR="still bootstrapped at $target after ${timeout}s${out:+ (launchctl said: $out)}"
    return 1
}

# service_systemd_is_active <unit> — true if the unit is running.
service_systemd_is_active() {
    systemctl --user is-active --quiet "$1"
}

# service_systemd_load <unit-path> <unit-name> — reload, enable (start at login),
# and restart (start-if-stopped, reload-if-running → idempotent). Returns non-zero
# if the (re)start fails.
service_systemd_load() {
    local unit_name="$2"
    systemctl --user daemon-reload >/dev/null 2>&1 || true
    systemctl --user enable "$unit_name" >/dev/null 2>&1 || true
    systemctl --user restart "$unit_name" >/dev/null 2>&1 || return 1
    return 0
}

# service_systemd_stop <unit-name> — stop the unit, keeping it enabled. Returns
# non-zero if it is still active afterwards.
service_systemd_stop() {
    systemctl --user stop "$1" >/dev/null 2>&1 || true
    ! service_systemd_is_active "$1"
}

# service_systemd_unload <unit-name> — disable + stop the unit, then reload.
service_systemd_unload() {
    systemctl --user disable --now "$1" >/dev/null 2>&1 || true
    systemctl --user daemon-reload >/dev/null 2>&1 || true
    return 0
}

# service_health_wait <port> <timeout-secs> [interval-secs] — poll the
# gateway health URL until it answers 200 or the deadline passes. Needs curl and
# loopback_curl.sh. It trusts only the loopback CA, so a squatter on the port
# never reads as healthy, and the plaintext 301 never reaches curl.
service_health_wait() {
    local port="$1" timeout="${2:-120}" interval="${3:-1}" url deadline now
    url="$(service_health_url "$port")"
    deadline=$(( $(date +%s) + timeout ))
    while :; do
        if loopback_curl -fsS -o /dev/null --max-time 3 "$url" 2>/dev/null; then
            return 0
        fi
        now="$(date +%s)"
        [ "$now" -ge "$deadline" ] && return 1
        sleep "$interval"
    done
}

# service_write_network_toml <home> <bind> [<port> <external_address>] —
# regenerate the machine-global network.toml. An empty <bind> keeps the stored
# one (else loopback). With <port>, the gateway on that port gets
# <external_address>, and "" clears it. Every other gateway's entry always
# stays. Whole-file regenerate + atomic tmp/rename,
# exactly like the gateway's own writer (net_config::update_network_toml).
#
# A running gateway can write the file at the same moment, so the whole
# read-modify-write holds its lock, SERVICE_NETWORK_TOML_LOCK. Without perl it
# writes unlocked, since an install must not fail for want of a lock.
SERVICE_NETWORK_TOML_LOCK=network.toml.lock
service_write_network_toml() {
    local path
    path="$(service_network_toml_path "$1")"
    (umask 077 && mkdir -p "$(dirname "$path")") || return 1
    (
        exec 9>>"$(dirname "$path")/$SERVICE_NETWORK_TOML_LOCK" || exit 1
        if command -v perl >/dev/null 2>&1; then
            perl -MFcntl=:flock -e 'open(my $fh, ">&=", 9) or exit 2; flock($fh, LOCK_EX) or exit 2' || exit 1
        fi
        _service_write_network_toml_locked "$path" "$2" "${3:-}" "${4:-}"
    )
}

_service_write_network_toml_locked() {
    local path="$1" bind="$2" port="$3" external="$4" existing="" entries tmp
    [ -f "$path" ] && existing="$(cat "$path" 2>/dev/null || true)"
    [ -n "$bind" ] || bind="$(service_network_toml_bind "$existing")"
    [ -n "$bind" ] || bind=loopback
    entries="$(service_network_toml_external_entries "$existing")"
    if [ -n "$port" ]; then
        entries="$(printf '%s\n' "$entries" | grep -v "^${port}[[:space:]]*=" || true)"
        [ -z "$external" ] || entries="$(printf '%s\n%s = "%s"' "$entries" "$port" "$external")"
        entries="$(printf '%s\n' "$entries" | sed '/^$/d' | sort -n)"
    fi
    tmp="$(mktemp "$path.XXXXXX")" || return 1
    service_render_network_toml "$bind" "$entries" > "$tmp" || { rm -f "$tmp"; return 1; }
    mv "$tmp" "$path"
}

# _service_engine_live_pid <workspace> — the engine's pid to signal: printed only
# while it holds <workspace>/.lucidos/engine.lock (ADR 0438) and still runs
# lucidos-engine. uninstall.sh inlines this file, and an inlined lib cannot
# source flock.sh. service_test.sh checks it answers as flock.sh's owner check does.
# Returns 2, printing nothing, when perl is missing.
#
# No lock file means no lock-aware engine ever ran there, and the program check
# alone decides. Temporary measure: docs/temporary-measures.md § "Pre-lock
# engine pidfile fallback".
_service_engine_live_pid() {
    local lock="$1/.lucidos/engine.lock" pid argv0
    pid="$(tr -d '[:space:]' < "$1/.lucidos/engine.pid" 2>/dev/null || true)"
    case "$pid" in '' | *[!0-9]*) return 0 ;; esac
    [ "$pid" -gt 1 ] || return 0
    if [ -e "$lock" ]; then
        command -v perl >/dev/null 2>&1 || return 2
        perl -MFcntl=:flock -e '
            open(my $fh, "<", $ARGV[0]) or exit 0;
            exit 0 if flock($fh, LOCK_SH | LOCK_NB);
            exit($!{EWOULDBLOCK} ? 1 : 0);
        ' "$lock" && return 0
    fi
    argv0="$(ps -o command= -p "$pid" 2>/dev/null)" || return 0
    argv0="${argv0%% *}"
    if [ "${argv0##*/}" = lucidos-engine ]; then echo "$pid"; fi
}

# service_engine_exit_timeout — seconds a signalled engine gets to exit, as the
# desktop teardown gives it (LAUNCHD_EXIT_TIMEOUT in desktop.rs).
service_engine_exit_timeout() { printf '%s' 20; }

# _service_wait_engines_gone <secs> <pid>... — wait for signalled engines to exit.
# A draining engine still writes its teardown events, so Postgres must outlive
# it. A gateway started next would also adopt one still answering. At the
# deadline, a pid that still runs lucidos-engine gets SIGKILL.
_service_wait_engines_gone() {
    local secs="$1" deadline pid argv0
    shift
    deadline=$(( $(date +%s) + secs ))
    for pid in "$@"; do
        while kill -0 "$pid" 2>/dev/null && [ "$(date +%s)" -lt "$deadline" ]; do
            sleep 0.2
        done
        kill -0 "$pid" 2>/dev/null || continue
        argv0="$(ps -o command= -p "$pid" 2>/dev/null)" || continue
        argv0="${argv0%% *}"
        if [ "${argv0##*/}" = lucidos-engine ]; then
            echo "WARNING: engine pid $pid did not exit within ${secs}s; force-killing it." >&2
            kill -KILL "$pid" >/dev/null 2>&1 || true
        fi
    done
}

# service_stop_embedded_runtime <data> <runtime-root> [engine-exit-secs] —
# best-effort graceful stop of what the gateway spawned (mirrors
# crates/lucidos-app/src/desktop.rs shutdown order). SIGUSR1 each workspace
# engine (engines ignore SIGTERM) and wait for it to exit. Then `pg_ctl -m fast
# stop` the embedded cluster at <data>/pgdata with the bundled binaries + libpath.
# No-op for anything missing. Call this AFTER the gateway is unregistered, so it
# can't respawn the engines. uninstall.sh and an install over a running instance
# both use it.
service_stop_embedded_runtime() {
    local data="${1%/}" root="${2%/}" exit_secs="${3:-$(service_engine_exit_timeout)}"
    local workspaces="$data/workspaces" pgdata="$data/pgdata"
    local pidfile ws pid rc pg_bin pg_lib gateway signalled=""

    if service_install_has_managed_workspaces "$data"; then
        gateway="$(service_runtime_program "$root")"
        if ! service_runtime_has_workspace_storage "$gateway"; then
            printf 'Cannot verify managed engines: need a compatible gateway at %s\n' "$gateway" >&2
            return 1
        fi
        "$gateway" --stop-managed-engines "$data" || return 1
    fi
    if [ -d "$workspaces" ]; then
        for pidfile in "$workspaces"/*/.lucidos/engine.pid; do
            [ -f "$pidfile" ] || continue
            ws="${pidfile%/.lucidos/engine.pid}"
            rc=0
            pid="$(_service_engine_live_pid "$ws")" || rc=$?
            if [ "$rc" -eq 2 ]; then
                echo "WARNING: perl is not installed, so the engine of $ws could not be verified and was not signalled." >&2
                continue
            fi
            if [ -n "$pid" ]; then
                kill -USR1 "$pid" >/dev/null 2>&1 || true
                signalled="$signalled $pid"
            fi
        done
    fi
    # shellcheck disable=SC2086 # one word per pid
    _service_wait_engines_gone "$exit_secs" $signalled

    pg_bin="$root/postgres/bin"
    pg_lib="$root/postgres/lib"
    if [ -f "$pgdata/PG_VERSION" ] && [ -x "$pg_bin/pg_ctl" ]; then
        DYLD_LIBRARY_PATH="$pg_lib" LD_LIBRARY_PATH="$pg_lib" \
            "$pg_bin/pg_ctl" -D "$pgdata" -m fast -w stop >/dev/null 2>&1 || true
    fi
    return 0
}
# <<< inlined from scripts/lib/service.sh

# ── checksum verification (download / from-tarball; OS-aware, fail-closed) ────
ensure_checksum_tool() {
    have shasum || have sha256sum || die "Need 'shasum' (macOS) or 'sha256sum' (Linux) for mandatory checksum verification. Install one and re-run."
}

# compute_sha256 <file> — print the lowercase hex SHA-256 of <file>. Non-zero if
# no tool is available.
compute_sha256() {
    if have shasum; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif have sha256sum; then
        sha256sum "$1" | awk '{print $1}'
    else
        return 2
    fi
}

# verify_checksum_against_sidecar <file> <sidecar> — recompute sha256(<file>) and
# compare it to the hex in <sidecar> (its first whitespace-separated field). This
# is filename-independent (works even if the tarball was renamed) and OS-aware.
# Returns non-zero on a mismatch or when no hashing tool is available.
verify_checksum_against_sidecar() {
    local file="$1" sidecar="$2" want got
    want="$(awk '{print $1; exit}' "$sidecar" 2>/dev/null || true)"
    [ -n "$want" ] || return 2
    got="$(compute_sha256 "$file")" || return 2
    [ "$got" = "$want" ]
}

# ── release signature (download / from-tarball; ADR 0889) ────────────────────
# The first release whose SHA256SUMS must carry a valid signature. Never raise
# it: signed releases below it would install on the checksum alone. Empty turns
# the check off, for a fork that does not sign. A plain assignment on purpose:
# no variable or flag may turn the check off or change the trusted keys.
LUCIDOS_FIRST_SIGNED_VERSION="0.68.2"

# release_signing_keys: the public keys this installer trusts, as PEM. They are
# the only trust root, so they live here, where a reader reads them.
# SECURITY.md lists their fingerprints (release_key_fingerprint).
release_signing_keys() {
    cat <<'LUCIDOS_RELEASE_KEYS'
-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE/fV7/MxAldHt5SAIGMUhldVRk6E5
ZkWc2XAPpNaKWFfFkUpDzmpAqdxWRY1vpnYZLBzipTxSv44ubcz9nUyZ2A==
-----END PUBLIC KEY-----
-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEn5WSkzL/NI79/BMdlYkrBZLWzxgm
zNXVUOIvHJMZBPvzVposjzm4NGIZoRzwbKIm40ywjjkQYJmUY4yxj4wSUQ==
-----END PUBLIC KEY-----
LUCIDOS_RELEASE_KEYS
}

# release_signature_mode <version>: required, predates or off.
release_signature_mode() {
    if [ -z "$LUCIDOS_FIRST_SIGNED_VERSION" ]; then
        printf 'off'
    elif install_version_lt "$1" "$LUCIDOS_FIRST_SIGNED_VERSION"; then
        printf 'predates'
    else
        printf 'required'
    fi
}

warn_no_openssl() {
    warn "openssl not found: skipping the signature check."
    warn "Install openssl (apt install openssl, dnf install openssl) to verify release signatures."
}

# custom_source_hint: what to fix when a custom base URL fails the signature
# check. Empty for the default source and for a local tarball.
custom_source_hint() {
    [ -n "$LUCIDOS_RELEASE_BASE_URL" ] && [ -z "$LUCIDOS_FROM_TARBALL" ] || return 0
    printf '\n%s\n%s\n%s' \
        "       These files came from a custom base URL." \
        "       A mirror must copy $RELEASE_SUMS_NAME and $RELEASE_SUMS_SIG_NAME unchanged." \
        "       A fork bakes its own keys: see SECURITY.md, \"Mirrors and forks\"."
}

# verify_signed_manifest <tarball> <name> <sums> <sig> <sums-source> <sig-source>:
# die unless <sums> is signed by a baked key and gives <tarball>'s hash for
# <name>. The sources name where the two files came from, for the error.
verify_signed_manifest() {
    local tarball="$1" name="$2" sums="$3" sig="$4" keys fp want got
    step "Verifying signature"
    keys="$(mktemp)" || die "Could not create a temporary file"
    release_signing_keys > "$keys"
    fp="$(release_signature_verify "$keys" "$sums" "$sig")" || fp=""
    rm -f "$keys"
    [ -n "$fp" ] || die "Signature verification FAILED for $RELEASE_SUMS_NAME. Refusing to install.
       manifest:  $5
       signature: $6
       No Lucidos release key this installer trusts signed it. Use
       --from-tarball <path> for a local artifact you trust.$(custom_source_hint)"
    want="$(release_sums_lookup "$sums" "$name")" \
        || die "The signed $RELEASE_SUMS_NAME has no single line for $name. Refusing to install."
    got="$(compute_sha256 "$tarball")" || die "Could not hash $tarball"
    [ "$got" = "$want" ] \
        || die "$name does not match its line in the signed $RELEASE_SUMS_NAME. Refusing to install."
    ok "Signature verified (key $fp)"
}

# Provenance markers written for an extracted runtime dir. A signed release
# installed without openssl carries .checksum-only inside the runtime dir. A
# signature-verified runtime carries a random 128-bit hex token in both
# <runtime>/.signature-verified and a per-token sibling file
# <prefix>/runtime/.<stem>.signature-verified.<token>. Keying the sibling path
# by token lets each run publish proof before activation without colliding with
# concurrent installs or losing rollback safety.
RUNTIME_CHECKSUM_ONLY_MARK=".checksum-only"
RUNTIME_SIGNATURE_VERIFIED_MARK=".signature-verified"

# runtime_signature_token_valid <token>: zero when token is 32 lowercase hex chars.
runtime_signature_token_valid() {
    [ "${#1}" -eq 32 ] || return 1
    case "$1" in
        *[!0123456789abcdef]*) return 1 ;;
    esac
}

# runtime_signature_sibling_mark <runtime-dir> <token>: prints the sibling proof
# path in <prefix>/runtime/.<stem>.signature-verified.<token>.
runtime_signature_sibling_mark() {
    printf '%s/.%s%s.%s' "$(dirname "$1")" "$(basename "$1")" "$RUNTIME_SIGNATURE_VERIFIED_MARK" "$2"
}

# runtime_read_signature_token <runtime-dir>: prints the validated 32-char
# lowercase hex token from <runtime-dir>/.signature-verified, or fails.
runtime_read_signature_token() {
    local inner="$1/$RUNTIME_SIGNATURE_VERIFIED_MARK" tok
    [ -f "$inner" ] && [ ! -L "$inner" ] || return 1
    tok="$(cat "$inner" 2>/dev/null)" || return 1
    runtime_signature_token_valid "$tok" || return 1
    printf '%s' "$tok"
}

# runtime_is_signature_verified <runtime-dir>: zero when the runtime has no
# .checksum-only marker and holds a matching 32-char lowercase hex token in
# both its inner marker and per-token sibling proof file.
runtime_is_signature_verified() {
    local dir="$1" inner_tok sibling sibling_tok
    if [ -e "$dir/$RUNTIME_CHECKSUM_ONLY_MARK" ] || [ -L "$dir/$RUNTIME_CHECKSUM_ONLY_MARK" ]; then
        return 1
    fi
    inner_tok="$(runtime_read_signature_token "$dir")" || return 1
    sibling="$(runtime_signature_sibling_mark "$dir" "$inner_tok")"
    [ -f "$sibling" ] && [ ! -L "$sibling" ] || return 1
    sibling_tok="$(cat "$sibling" 2>/dev/null)" || return 1
    [ "$inner_tok" = "$sibling_tok" ]
}

# runtime_awaits_signature <runtime-dir> [version]: zero when this host has
# openssl and the existing runtime lacks valid proof of signature verification.
runtime_awaits_signature() {
    have openssl || return 1
    if [ -e "$1/$RUNTIME_CHECKSUM_ONLY_MARK" ] || [ -L "$1/$RUNTIME_CHECKSUM_ONLY_MARK" ]; then
        return 0
    fi
    [ -n "${2:-}" ] \
        && [ "$(release_signature_mode "$2")" = "required" ] \
        && ! runtime_is_signature_verified "$1"
}

# rm_writable <path>...: restore owner write bits before deleting so a
# read-only extracted directory cannot block cleanup, without chmod'ing symlinks.
rm_writable() {
    local p
    for p in "$@"; do
        if [ ! -L "$p" ] && [ -e "$p" ]; then
            chmod -R u+w "$p" 2>/dev/null || true
        fi
    done
    rm -rf "$@"
}

# verify_release_signature <tarball> <stem> <version> <base-url> <tmp>: the
# download path's signature step. It runs after the mandatory checksum, which
# it never replaces. A missing or bad file fails closed, because the network
# can cause it. A missing openssl only warns, because the network cannot.
verify_release_signature() {
    local tarball="$1" stem="$2" version="$3" base_url="$4" tmp="$5" sums_url sig_url
    case "$(release_signature_mode "$version")" in
        off) return 0 ;;
        predates)
            warn "Lucidos $version predates release signing: checksum only."
            return 0 ;;
    esac
    sums_url="$(release_sums_url "$base_url")"
    sig_url="$(release_sums_sig_url "$base_url")"
    if ! curl -fSL -o "$tmp/$RELEASE_SUMS_NAME" "$sums_url" 2>/dev/null \
        || ! curl -fSL -o "$tmp/$RELEASE_SUMS_SIG_NAME" "$sig_url" 2>/dev/null; then
        die "Could NOT fetch the signed checksum manifest for Lucidos $version:
       $sums_url
       $sig_url
       Every release from $LUCIDOS_FIRST_SIGNED_VERSION on carries both. Refusing to
       install. Use --from-tarball <path> for a local artifact you trust.$(custom_source_hint)"
    fi
    if ! have openssl; then
        warn_no_openssl
        warn "The sha256 checksum was still verified."
        : > "$tmp/$RUNTIME_CHECKSUM_ONLY_MARK"
        return 0
    fi
    verify_signed_manifest "$tarball" "$stem.tar.gz" "$tmp/$RELEASE_SUMS_NAME" \
        "$tmp/$RELEASE_SUMS_SIG_NAME" "$sums_url" "$sig_url"
    : > "$tmp/$RUNTIME_SIGNATURE_VERIFIED_MARK"
}

# ── runtime extraction + activation (download / from-tarball) ────────────────
# extract_tarball <tarball> <stem> [provenance]: extract the headless tarball into
# $LUCIDOS_PREFIX/runtime/. Its sole top-level dir IS <stem>, so it lands at
# $LUCIDOS_PREFIX/runtime/<stem>. Idempotent: a present runtime is left alone
# unless LUCIDOS_FORCE is set. Prints the runtime dir on stdout.
extract_tarball() {
    local tarball="$1" stem="$2" provenance="${3:-}"
    # `:?` because --prefix accepts an empty argument, and every rm -rf
    # below is derived from this path.
    local runtime_parent="${LUCIDOS_PREFIX:?}/runtime"
    local runtime_dir="$runtime_parent/$stem"

    if [ -x "$runtime_dir/lucidos-gateway" ] && [ -z "$LUCIDOS_FORCE" ]; then
        if [ "$provenance" != "signature-verified" ] \
            || runtime_is_signature_verified "$runtime_dir"; then
            ok "Runtime already installed at $runtime_dir (use --force to re-extract)." >&2
            printf '%s\n' "$runtime_dir"
            return 0
        fi
    fi

    step "Extracting runtime → $runtime_dir" >&2
    ensure_storage_root "$LUCIDOS_PREFIX" || die "Could not make $LUCIDOS_PREFIX owner-only"
    mkdir -p "$runtime_parent" || die "Could not create $runtime_parent"

    # Extract beside the live tree and swap, never delete then extract. This
    # runtime is SHARED: every registered instance's service runs
    # `<prefix>/runtime/current/<binary>` and `current` points here, so a
    # `--force` re-install used to remove those binaries for the whole duration
    # of the untar. A KeepAlive respawn inside that window fails on a missing
    # file, and every other instance loses its on-disk image.
    # Both names carry this shell's pid, so they are unique to this run and need
    # no pre-clean. Do NOT add a `.staging-$stem.*` sweep here to reclaim a
    # killed run's leftovers: that glob is scoped to the stem, not the pid, so a
    # second concurrent install deletes THIS run's `.previous-` rollback copy.
    # The restore below is then skipped, and the shared runtime is left missing,
    # which is the outcome this whole staging dance exists to prevent.
    local staging="$runtime_parent/.staging-$stem.$$"
    local previous="$runtime_parent/.previous-$stem.$$"
    local staging_sibling="$staging/.sibling-signature-verified"
    local mark token="" sibling_mark="" prev_token="" prev_sibling=""
    mkdir -p "$staging" || die "Could not create $staging"
    tar -xzf "$tarball" -C "$staging" || {
        rm_writable "$staging"
        die "Failed to extract $tarball into $staging"
    }
    [ -d "$staging/$stem" ] && [ ! -L "$staging/$stem" ] && [ -x "$staging/$stem/lucidos-gateway" ] || {
        rm_writable "$staging"
        die "Extracted runtime is missing the gateway binary at $stem/lucidos-gateway. The tarball is not a valid Lucidos runtime."
    }
    # Strip any provenance marker packed inside the tarball, then write only
    # the marker earned by this run. Ensure the unpacked root is writable so a
    # read-only archive root cannot block marker removal or fail silently inside $().
    chmod u+w "$staging/$stem" 2>/dev/null || true
    for mark in "$RUNTIME_CHECKSUM_ONLY_MARK" "$RUNTIME_SIGNATURE_VERIFIED_MARK"; do
        if [ -e "$staging/$stem/$mark" ] || [ -L "$staging/$stem/$mark" ]; then
            rm_writable "$staging/$stem/$mark" || {
                rm_writable "$staging"
                die "Could not strip provenance marker $mark from $stem."
            }
            if [ -e "$staging/$stem/$mark" ] || [ -L "$staging/$stem/$mark" ]; then
                rm_writable "$staging"
                die "Could not strip provenance marker $mark from $stem."
            fi
        fi
    done
    case "$provenance" in
        checksum-only)
            : > "$staging/$stem/$RUNTIME_CHECKSUM_ONLY_MARK" || {
                rm_writable "$staging"
                die "Could not mark $stem for signature verification on a later install."
            } ;;
        signature-verified)
            token="$(openssl rand -hex 16 2>/dev/null)" || token=""
            if ! runtime_signature_token_valid "$token"; then
                rm_writable "$staging"
                die "Could not generate signature provenance token for $stem."
            fi
            sibling_mark="$(runtime_signature_sibling_mark "$runtime_dir" "$token")"
            if ! printf '%s\n' "$token" > "$staging/$stem/$RUNTIME_SIGNATURE_VERIFIED_MARK" \
                || ! printf '%s\n' "$token" > "$staging_sibling" \
                || ! mv "$staging_sibling" "$sibling_mark"; then
                rm_writable "$staging"
                die "Could not record signature verification for $stem."
            fi ;;
        "") ;;
        *)
            rm_writable "$staging"
            die "Unknown runtime provenance '$provenance'." ;;
    esac
    if [ -e "$runtime_dir" ] && ! mv "$runtime_dir" "$previous"; then
        [ -n "$sibling_mark" ] && rm_writable "$sibling_mark"
        rm_writable "$staging"
        die "Could not move the existing runtime aside at $runtime_dir"
    fi
    if ! mv "$staging/$stem" "$runtime_dir"; then
        # Put the old runtime back: a failed re-install must not leave the
        # shared path missing for the instances still pointing at it.
        [ -e "$previous" ] && mv "$previous" "$runtime_dir"
        [ -n "$sibling_mark" ] && rm_writable "$sibling_mark"
        rm_writable "$staging"
        die "Could not activate the extracted runtime at $runtime_dir"
    fi
    if [ -d "$previous" ] && [ ! -L "$previous" ]; then
        prev_token="$(runtime_read_signature_token "$previous" 2>/dev/null || true)"
        if [ -n "$prev_token" ] && [ "$prev_token" != "$token" ]; then
            prev_sibling="$(runtime_signature_sibling_mark "$runtime_dir" "$prev_token")"
            rm_writable "$prev_sibling" || true
        fi
    fi
    rm_writable "$staging" "$previous"
    ok "Extracted $stem" >&2
    printf '%s\n' "$runtime_dir"
}

# link_current <runtime-dir> — (re)point $LUCIDOS_PREFIX/runtime/current at the
# active runtime, a stable path for step 4's service files. `ln -sfn` replaces an
# existing symlink atomically on both BSD (macOS) and GNU (Linux) ln.
link_current() {
    local runtime_dir="$1" link="$LUCIDOS_PREFIX/runtime/current"
    ln -sfn "$runtime_dir" "$link" 2>/dev/null || ln -sf "$runtime_dir" "$link" 2>/dev/null || true
}

# settle_folders: decide the instance's prefix and data folder, before anything
# is downloaded, because the prefix is where the runtime extracts. A value this
# run names wins, then the one in the instance's unit, then the default. So a
# bare re-run, or the update command in Settings, keeps a custom folder. Refuses
# a folder another instance's service uses: two gateways would share a cluster.
LEFT_DATA=""
settle_folders() {
    local owner own_folder="" data prefix="" xdg="${XDG_CONFIG_HOME:-}" default_prefix="$LUCIDOS_PREFIX"
    if service_is_instance_name "$LUCIDOS_INSTANCE" \
        && service_read_instance_unit "$HOME" "$xdg" "$LUCIDOS_INSTANCE"; then
        if [ -n "$SERVICE_UNIT_DATA_BAD" ] && [ -z "$LUCIDOS_GATEWAY_DATA" ]; then
            die "$SERVICE_UNIT_FILE $SERVICE_UNIT_DATA_BAD.
       Re-run with LUCIDOS_GATEWAY_DATA=<folder> naming the folder this instance's data is in."
        fi
        if [ -n "$SERVICE_UNIT_PREFIX_BAD" ] && [ -z "$LUCIDOS_PREFIX_EXPLICIT" ]; then
            die "$SERVICE_UNIT_FILE $SERVICE_UNIT_PREFIX_BAD.
       Re-run with --prefix <folder> naming the folder that holds its runtime/."
        fi
        own_folder="$SERVICE_UNIT_DATA" prefix="$SERVICE_UNIT_PREFIX"
    fi
    if [ -z "$LUCIDOS_PREFIX_EXPLICIT" ] && [ -n "$prefix" ]; then LUCIDOS_PREFIX="$prefix"; fi
    data="${LUCIDOS_GATEWAY_DATA:-$own_folder}"
    # `:?` because --prefix accepts an empty argument.
    [ -n "$data" ] || data="$(service_instance_data_dir "${LUCIDOS_PREFIX:?}" "$LUCIDOS_INSTANCE")"

    # Before the name check: an older Settings card guesses the name from the
    # folder, and the guess need not be a valid one.
    owner="$(service_folder_owner "$HOME" "$xdg" "$data" "$LUCIDOS_INSTANCE")"
    if [ -n "$owner" ] && service_same_dir "$own_folder" "$data"; then
        die "The services of '$LUCIDOS_INSTANCE' and '$owner' both use $data.
       Nothing was changed. Remove one of them first, which keeps the data:
         curl -fsSL $LUCIDOS_INSTALL_URL | sh -s -- --uninstall --name $owner$(owner_prefix_flag "$owner")
       Then run this command again."
    elif [ -n "$owner" ]; then
        die "The data folder $data belongs to instance '$owner'. Nothing was changed.
       To update that instance, run:
         curl -fsSL $LUCIDOS_INSTALL_URL | sh -s -- --name $owner
       To install a second instance, give it another folder."
    fi
    service_is_instance_name "$LUCIDOS_INSTANCE" \
        || die "--name must be a slug of lowercase letters/digits/dashes and not a reserved name (got '$LUCIDOS_INSTANCE')."

    if [ -z "$LUCIDOS_GATEWAY_DATA" ] && [ -n "$own_folder" ] \
        && ! service_same_dir "$own_folder" "$(service_instance_data_dir "$LUCIDOS_PREFIX" "$LUCIDOS_INSTANCE")"; then
        info "Keeping the data folder $data"
    fi
    if ! service_same_dir "$LUCIDOS_PREFIX" "$default_prefix"; then
        info "Keeping the install prefix $LUCIDOS_PREFIX"
    fi
    if [ -n "$own_folder" ] && ! service_same_dir "$own_folder" "$data"; then LEFT_DATA="$own_folder"; fi
    LUCIDOS_GATEWAY_DATA="$data"
}

# owner_prefix_flag <slug>: " --prefix <dir>" for the prefix that instance's unit
# runs from, for a command the user pastes.
owner_prefix_flag() {
    service_read_instance_unit "$HOME" "${XDG_CONFIG_HOME:-}" "$1" || return 0
    [ -z "$SERVICE_UNIT_PREFIX" ] || printf ' --prefix %q' "$SERVICE_UNIT_PREFIX"
}

# ── download install (default mode) ─────────────────────────────────────────
run_download_install() {
    have curl || die "curl is required for the download path. Install curl, or use --dev to build from source."
    have tar  || die "tar is required."
    ensure_checksum_tool

    local triple version base_url stem url sha_url tmp runtime_dir recheck="" provenance=""
    triple="$(stage_runtime_host_triple)" \
        || die "Unsupported platform $(uname -s)/$(uname -m). Lucidos publishes macOS (arm64/x86_64) and Linux (x86_64/aarch64) tarballs."
    version="$(install_resolve_version "$LUCIDOS_VERSION" "$(installer_self_dir)/RELEASE" "$LUCIDOS_DEFAULT_VERSION")"
    if [ -n "$LUCIDOS_RELEASE_BASE_URL" ]; then
        base_url="$LUCIDOS_RELEASE_BASE_URL"
    else
        base_url="$(install_default_base_url "$version")"
    fi
    stem="$(headless_tarball_stem "$version" "$triple")"
    url="$(install_tarball_url "$base_url" "$version" "$triple")"
    sha_url="$(install_checksum_url "$base_url" "$version" "$triple")"
    runtime_dir="$(install_runtime_dir "$LUCIDOS_PREFIX" "$version" "$triple")"

    step "Installing Lucidos $version ($triple)"
    info "prefix:  $LUCIDOS_PREFIX"
    info "runtime: $runtime_dir"

    if [ -x "$runtime_dir/lucidos-gateway" ] && [ -z "$LUCIDOS_FORCE" ]; then
        if runtime_awaits_signature "$runtime_dir" "$version"; then
            info "This runtime was installed without a signature check. Downloading it again to verify."
            recheck=1
        else
            ok "Runtime already installed (use --force to re-download)."
            link_current "$runtime_dir"
            finish_install "$runtime_dir"
            return 0
        fi
    fi

    tmp="$(mktemp -d)"
    step "Downloading $stem.tar.gz"
    info "$url"
    if ! curl -fSL -o "$tmp/$stem.tar.gz" "$url" 2>/dev/null; then
        rm -rf "$tmp"
        download_failed "$url"
    fi
    # Checksum is MANDATORY on the download path — fail closed if the sidecar is
    # missing OR the hash does not match.
    if ! curl -fSL -o "$tmp/$stem.tar.gz.sha256" "$sha_url" 2>/dev/null; then
        rm -rf "$tmp"
        die "Downloaded the tarball but could NOT fetch its checksum sidecar:
       $sha_url
       Checksum verification is mandatory on the download path; aborting. Use
       --from-tarball <path> for a local artifact you trust, or --dev to build."
    fi
    step "Verifying checksum"
    if ! verify_checksum_against_sidecar "$tmp/$stem.tar.gz" "$tmp/$stem.tar.gz.sha256"; then
        rm -rf "$tmp"
        die "Checksum verification FAILED for $stem.tar.gz — refusing to install a corrupt or tampered download."
    fi
    ok "Checksum verified"
    # A subshell, so its die still reaches the cleanup below.
    if ! (verify_release_signature "$tmp/$stem.tar.gz" "$stem" "$version" "$base_url" "$tmp"); then
        rm -rf "$tmp"
        exit 1
    fi

    # A re-check replaces the unverified tree, so it extracts as --force does.
    if [ -f "$tmp/$RUNTIME_SIGNATURE_VERIFIED_MARK" ]; then
        provenance="signature-verified"
    elif [ -f "$tmp/$RUNTIME_CHECKSUM_ONLY_MARK" ]; then
        provenance="checksum-only"
    fi
    runtime_dir="$(LUCIDOS_FORCE="${recheck:-$LUCIDOS_FORCE}" extract_tarball "$tmp/$stem.tar.gz" "$stem" "$provenance")"
    rm -rf "$tmp"
    link_current "$runtime_dir"
    finish_install "$runtime_dir"
}

download_failed() {
    local url="$1"
    die "Download failed: $url

       Likely causes:
         • No tarball was published for this platform. The published triples are
           macOS arm64/x86_64 and Linux x86_64/aarch64. A release is held as a
           draft until all four are attached, so this means it was published
           deliberately incomplete or the asset was removed.
         • The network / a proxy blocked github.com.

       Working alternatives:
         • Install the previous release (or retry in a few minutes):
             curl -fsSL $LUCIDOS_INSTALL_URL | sh -s -- --version <older-version>
         • Build from source:
             curl -fsSL $LUCIDOS_INSTALL_URL | sh -s -- --dev
         • Install a tarball you built with scripts/build-headless.sh:
             ./install.sh --from-tarball /path/to/lucidos-<version>-<triple>.tar.gz

       Or point LUCIDOS_RELEASE_BASE_URL / LUCIDOS_VERSION at a published artifact."
}

# ── local tarball install (--from-tarball) ──────────────────────────────────
run_from_tarball_install() {
    local tarball="$LUCIDOS_FROM_TARBALL" stem runtime_dir sidecar sums sig verified recheck="" provenance=""
    have tar || die "tar is required."
    [ -f "$tarball" ] || die "--from-tarball: file not found: $tarball"

    # The tarball's sole top-level dir IS the stem (lucidos-<version>-<triple>).
    # `head -1` closes the pipe early; on a large tarball that SIGPIPEs `tar`
    # (exit 141), which under `set -euo pipefail` would abort the whole installer.
    # `|| true` keeps the captured first line while swallowing that signal — the
    # empty-check below still catches a genuinely unreadable tarball.
    stem="$(tar -tzf "$tarball" 2>/dev/null | head -1 | sed 's,/.*,,')" || true
    [ -n "$stem" ] || die "--from-tarball: '$tarball' is not a readable gzip tarball."
    case "$stem" in
        lucidos-*) ;;
        *) die "--from-tarball: top-level dir '$stem' is not a lucidos-<version>-<triple> runtime tree." ;;
    esac

    runtime_dir="$LUCIDOS_PREFIX/runtime/$stem"
    step "Installing Lucidos from $tarball"
    info "prefix:  $LUCIDOS_PREFIX"
    info "runtime: $runtime_dir"

    # Verify the adjacent sidecar and signed manifest when present, failing
    # closed on a mismatch. Warn when nothing was checked: the user pointed at
    # this local artifact explicitly.
    sidecar="$tarball.sha256"
    sums="$(dirname "$tarball")/$RELEASE_SUMS_NAME"
    sig="$(dirname "$tarball")/$RELEASE_SUMS_SIG_NAME"
    verified=""
    if [ -f "$sidecar" ]; then
        ensure_checksum_tool
        step "Verifying checksum"
        if ! verify_checksum_against_sidecar "$tarball" "$sidecar"; then
            die "Checksum verification FAILED for $tarball (sidecar $sidecar) — refusing to install."
        fi
        ok "Checksum verified"
        verified=1
    fi
    if [ -n "$LUCIDOS_FIRST_SIGNED_VERSION" ] && { [ -f "$sums" ] || [ -f "$sig" ]; }; then
        [ -f "$sums" ] && [ -f "$sig" ] \
            || die "--from-tarball: found only one of $sums and $sig. Keep both beside the tarball, or neither."
        if have openssl; then
            ensure_checksum_tool
            verify_signed_manifest "$tarball" "$stem.tar.gz" "$sums" "$sig" "$sums" "$sig"
            verified=1
            provenance="signature-verified"
            if [ -x "$runtime_dir/lucidos-gateway" ] && [ -z "$LUCIDOS_FORCE" ] \
                && ! runtime_is_signature_verified "$runtime_dir"; then
                info "This runtime was installed without a signature check. Replacing it with the verified tarball."
                recheck=1
            fi
        else
            warn_no_openssl
            provenance="checksum-only"
        fi
    elif [ "$(release_signature_mode "$(install_stem_version "$stem")")" = required ]; then
        warn "The release signature was NOT checked: no $RELEASE_SUMS_NAME and $RELEASE_SUMS_SIG_NAME beside the tarball."
        warn "Download both from the release to check it. A tarball you built yourself has neither."
    fi
    if [ -z "$verified" ]; then
        warn "No checksum sidecar ($sidecar) next to the tarball — installing WITHOUT verification."
    fi

    runtime_dir="$(LUCIDOS_FORCE="${recheck:-$LUCIDOS_FORCE}" extract_tarball "$tarball" "$stem" "$provenance")"
    link_current "$runtime_dir"
    finish_install "$runtime_dir"
}

# ── post-extract validation (download / from-tarball) ────────────────────────
# verify_runtime_executes <runtime-dir> — run the extracted gateway once
# (`--build-id` prints the baked id and exits before any runtime/port/PG touch)
# to prove the prebuilt binaries actually execute on THIS machine. Catches, at
# install time instead of as an opaque service crash-loop later: a glibc older
# than the tarball's build floor ("version 'GLIBC_2.xx' not found"), a wrong-arch
# tarball, and a missing dynamic loader.
verify_runtime_executes() {
    local runtime_dir="$1" out libc=""
    if out="$("$runtime_dir/lucidos-gateway" --build-id 2>&1)"; then
        ok "Runtime binaries execute on this machine (gateway build $out)"
        return 0
    fi
    libc="$( (ldd --version 2>/dev/null || true) | head -1)"
    die "The installed runtime binaries do not run on this machine:
       \$ $runtime_dir/lucidos-gateway --build-id
       ${out:-<no output>}
${libc:+       This system reports: $libc
}       Lucidos Linux tarballs are built against glibc 2.35 (the Ubuntu 22.04
       floor): Ubuntu 22.04+, Debian 12+, Fedora 36+, RHEL/Rocky/Alma 10+.
       RHEL 9 and its rebuilds are BELOW it (EL9 pins glibc 2.34 for its whole
       lifecycle). Upgrade the OS, or build from source instead:
         curl -fsSL $LUCIDOS_INSTALL_URL | sh -s -- --dev"
}

# preflight_runtime_deps — warn (never fail) about host deps the RUNTIME needs
# that a minimal server image most often lacks: `git` (the engine shells out for
# every git operation — coding-agent threads, repository features) and a system
# CA bundle (rustls reads the system store for outbound TLS: LLM providers, the
# embedding-model download, web push). The install itself proceeds either way.
preflight_runtime_deps() {
    have git || warn "git not found on PATH — coding-agent threads and repository features will not work until you install git."
    if [ "$(uname -s)" = "Linux" ] && ! system_ca_bundle_present; then
        warn "No system CA bundle found — outbound TLS (LLM providers, the memory-model download, web push) will fail. Install your distro's ca-certificates package."
    fi
    return 0
}

# system_ca_bundle_present — true if any CA bundle rustls-native-certs reads
# exists (the candidate list lives in install_common.sh — one source of truth),
# or the user points at one explicitly via SSL_CERT_FILE.
system_ca_bundle_present() {
    local ca
    [ -n "${SSL_CERT_FILE:-}" ] && [ -f "$SSL_CERT_FILE" ] && return 0
    while IFS= read -r ca; do
        [ -f "$ca" ] && return 0
    done <<EOF
$(install_ca_bundle_candidates)
EOF
    return 1
}

# ── launch / register the extracted runtime ──────────────────────────────────
# finish_install <runtime-dir> — the post-extract step. Validates the runtime
# executes here, warns about missing host runtime deps, then resolves the
# instance (slug → data dir; port). With --no-launch, just print how to start.
# Otherwise decide between registering a user SERVICE (the default — always-on,
# survives terminal-close + reboot) and a FOREGROUND launch (--no-service, or
# graceful degrade when no service manager is available).
finish_install() {
    local runtime_dir="$1" manager decision
    validate_remote_access_flags
    macos_clt_preflight
    verify_runtime_executes "$runtime_dir"
    preflight_runtime_deps

    if [ -n "$LUCIDOS_NO_LAUNCH" ]; then
        # No port probing on --no-launch.
        # --bind / --tls-* are validated above but applied only on a real
        # launch/register — --no-launch must not touch machine-global config.
        record_this_install
        print_installed "$runtime_dir"
        return 0
    fi

    manager="$(service_detect_manager)"
    decision="$(service_compose_decision "$LUCIDOS_NO_SERVICE" "$manager")"
    # Before the machine-global writes, so a refused read-back changes nothing.
    if [ "$decision" = "service" ]; then keep_service_env "$manager"; fi
    apply_bind_config
    resolve_instance
    record_this_install
    apply_external_address_config
    report_coexisting_app
    trust_local_certificate "$runtime_dir"

    if [ "$decision" = "service" ]; then
        register_service "$runtime_dir" "$manager"
    else
        if [ -n "$LUCIDOS_NO_SERVICE" ]; then
            info "Service registration skipped (--no-service) — launching in the foreground."
        elif [ "$manager" = "none" ]; then
            warn "No supported user service manager (launchd / systemd --user) detected — launching in the foreground instead."
            info "Re-run on a machine with launchd (macOS) or systemd --user (Linux) to install the always-on service."
        fi
        launch_runtime "$runtime_dir"
    fi
}

# record_this_install: name this prefix and data dir to the agent sandbox. Warn,
# never die: the gateway writes the same record each time it starts.
record_this_install() {
    lucidos_record_install "$LUCIDOS_PREFIX" "$LUCIDOS_GATEWAY_DATA" \
        || warn "Could not record this install. Agents can write its runtime until its gateway starts."
}

# install_has_gui_session: true when this login is a desktop session, which
# has browsers to trust the certificate for and can show macOS's password
# prompt. macOS asks launchd for the session type: Aqua is the logged-in
# desktop, and an SSH login gets another. Linux names a display server.
install_has_gui_session() {
    case "$(uname -s)" in
        Darwin) [ "$(launchctl managername 2>/dev/null)" = "Aqua" ] ;;
        *) [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ] ;;
    esac
}

# trust_local_certificate <runtime-dir>: trust the loopback CA, so this user's
# browsers open https://localhost without a warning. The CLI makes the CA when
# no gateway has yet. Warn, never die: the gateway serves either way, and the
# printed command repeats the step.
trust_local_certificate() {
    local cli
    cli="$(service_runtime_cli "$1")"
    if ! install_has_gui_session; then
        info "To open Lucidos in a browser on this computer, trust its local certificate first:"
        info "  $cli tls trust"
        return 0
    fi
    step "Trusting the local certificate for https://localhost"
    if [ "$(uname -s)" = "Darwin" ]; then
        info "macOS asks for your password to add it to your login keychain."
    fi
    if "$cli" tls trust; then
        ok "Browsers on this computer trust https://localhost:$LUCIDOS_PORT"
    else
        warn "Could not trust the local certificate. Browsers will warn on https://localhost until you run:"
        warn "  $cli tls trust"
    fi
}

# report_coexisting_app: say so when the macOS .app is installed too.
#
# The two coexist fine on two ports, and this is an info line rather than a
# warning for exactly that reason. What it prevents is the silent version of
# the same machine: the app expects port 5252 and cannot step off it, so an
# instance that took 5252 first leaves the app driving THIS gateway with
# nothing in either product saying so. Settings, System, Overview lists both.
report_coexisting_app() {
    # PRESENCE only, never the paths: the report below names none of them, so
    # the whole question is whether the helper printed anything at all. It used
    # to read the lines into an array over a process substitution, which broke
    # the advertised one-liner on every Mac. macOS /bin/sh IS bash 3.2, so the
    # re-exec guard at the top of this file deliberately does not fire, and
    # bash 3.2 as sh rejects `< <(…)` while PARSING. The script died having run
    # nothing at all. Everything a piped install reaches must stay inside the
    # bash-3.2 posix subset; install_test.sh scans for the constructs that
    # leave it.
    [ -n "$(service_desktop_app_present "$HOME")" ] || return 0
    local app_port; app_port="$(service_desktop_app_port "$HOME")"
    info "The macOS Lucidos app is installed on this machine as well."
    if [ "$app_port" = "$LUCIDOS_PORT" ]; then
        warn "This instance is on port $LUCIDOS_PORT, which is also the app's port. Only one can
       answer it, and whichever starts first wins. Give this instance another
       port with --port, or remove one of the two installs."
    else
        info "  It uses port $app_port; this instance uses $LUCIDOS_PORT, so the two coexist."
    fi
}

# ── remote access (--bind / --tls-cert / --tls-key) ──────────────────────────
# validate_remote_access_flags — fail fast on a half-configured/unreadable TLS
# pair (validate_tls_config, below with the other TLS helpers) or a bind value
# the gateway would silently degrade to loopback (net_config::parse_bind_value
# warns + falls back — the installer refuses instead, because a user passing
# --bind believes they exposed it).
validate_remote_access_flags() {
    validate_tls_config
    if [ -n "$LUCIDOS_BIND" ]; then
        service_is_bind_value "$LUCIDOS_BIND" \
            || die "--bind must be 'all', 'loopback', or a literal IP address (got '$LUCIDOS_BIND')."
    fi
    if [ -n "$INSTALL_EXTERNAL_ADDRESS" ]; then
        service_is_external_address "$INSTALL_EXTERNAL_ADDRESS" \
            || die "--external-address must be an origin other devices can open, such as https://lucidos.example.com or http://10.8.0.2:$LUCIDOS_PORT, with no path (got '$INSTALL_EXTERNAL_ADDRESS')."
    fi
}

# apply_bind_config — write --bind into the machine-global ~/.lucidos/
# network.toml (the SAME durable knob the picker's Settings → Network access
# edits — never unit env, which would permanently shadow the file since env
# beats it in the resolution order). Machine-global on purpose: warn when
# changing an existing different value, since every gateway on this machine
# picks it up at its next restart.
apply_bind_config() {
    [ -n "$LUCIDOS_BIND" ] || return 0
    local path existing="" old
    path="$(service_network_toml_path "$HOME")"
    ensure_storage_root "$(dirname "$path")" || die "Could not make $(dirname "$path") owner-only"
    if [ -f "$path" ]; then
        existing="$(cat "$path" 2>/dev/null || true)"
        old="$(service_network_toml_bind "$existing")"
        if [ -n "$old" ] && [ "$old" != "$LUCIDOS_BIND" ]; then
            warn "Updating machine-global $path bind: '$old' → '$LUCIDOS_BIND' (every Lucidos gateway on this machine picks it up at its next restart)."
        fi
    fi
    service_write_network_toml "$HOME" "$LUCIDOS_BIND" || die "Could not write $path"
    ok "Gateway network bind set to '$LUCIDOS_BIND' ($path)"
}

# apply_external_address_config — write --external-address into the same
# network.toml, as this instance's entry (keyed by its resolved port, so it runs
# after resolve_instance). The gateway reads it live and puts it in the pairing
# QR (ADR 0550). It cannot probe yet, since no gateway runs: the hint says how
# to check it once one does.
apply_external_address_config() {
    [ -n "$INSTALL_EXTERNAL_ADDRESS" ] || return 0
    local path
    path="$(service_network_toml_path "$HOME")"
    ensure_storage_root "$(dirname "$path")" || die "Could not make $(dirname "$path") owner-only"
    service_write_network_toml "$HOME" "" "$LUCIDOS_PORT" "$INSTALL_EXTERNAL_ADDRESS" || die "Could not write $path"
    ok "External address for port $LUCIDOS_PORT set to '$INSTALL_EXTERNAL_ADDRESS' ($path)"
    info "Check that it reaches this gateway with: lucidos external-address set --port $LUCIDOS_PORT $INSTALL_EXTERNAL_ADDRESS"
}

# print_remote_access_hints — how to reach this instance from other devices,
# scheme- and bind-aware. Push notifications (and the PWA) need a SECURE
# origin: https or localhost — plain http://<host> can't register them, so the
# hints lead with the two zero-config secure paths.
print_remote_access_hints() {
    local scheme; scheme="$(wide_url_scheme)"
    printf '\n'
    if [ -n "$LUCIDOS_BIND" ] && [ "$LUCIDOS_BIND" != "loopback" ]; then
        printf '  Remote:   bound to %s — open %s://<this-host>:%s/ from your devices.\n' "$LUCIDOS_BIND" "$scheme" "$LUCIDOS_PORT"
        if [ "$scheme" = "http" ]; then
            printf '            %sNote:%s browsers grant push notifications + PWA install only on a\n' "$C_YELLOW" "$C_RESET"
            printf '            secure origin (https or localhost) — use tailscale serve, or re-run\n'
            printf '            with --tls-cert/--tls-key for full remote function.\n'
        fi
    else
        printf '  Remote:   listens on localhost only (secure default). To use it from other devices:\n'
        printf '    Settings → Access → Remote gateways   # in Lucidos on your other computer\n'
        printf '    tailscale serve --bg %s              # trusted HTTPS on your tailnet\n' "$LUCIDOS_PORT"
        printf '    re-run with --bind all [--tls-cert <crt> --tls-key <key>]\n'
    fi
}

# resolve_instance: resolve LUCIDOS_PORT, the mutable port property of instance
# $LUCIDOS_INSTANCE. settle_folders has set its data dir. Idempotent: an existing instance with no pinned port reuses
# its recorded port; a pinned --port sets/changes it (fail-closed if a foreigner
# holds it); a brand-new instance auto-picks the first free port from the default.
resolve_instance() {
    local data portfile want="$LUCIDOS_PORT" p picked=""
    data="$LUCIDOS_GATEWAY_DATA"
    portfile="$(service_instance_port_file "$data")"

    if [ -n "$LUCIDOS_PORT_EXPLICIT" ]; then
        service_is_port_number "$want" || die "--port must be a number 1..65535 (got '$want')."
        # Setting/changing this instance's port. OK if free, or if WE already hold
        # it (this instance's recorded port == want); else a foreigner has it.
        if service_port_in_use "$want" && ! port_is_ours "$portfile" "$want"; then
            die "Port $want is already in use by another process (the Lucidos .app, a dev
       gateway, or something else) and is not this instance's port. Choose a free
       --port, or use --no-service."
        fi
        LUCIDOS_PORT="$want"
    elif [ -f "$portfile" ]; then
        # Existing instance, no pinned port → keep the port it already uses.
        LUCIDOS_PORT="$(tr -d '[:space:]' < "$portfile" 2>/dev/null || true)"
        service_is_port_number "$LUCIDOS_PORT" || LUCIDOS_PORT="$want"
    else
        # Brand-new instance → first free port from the default upward.
        while IFS= read -r p; do
            if ! service_port_in_use "$p"; then picked="$p"; break; fi
        done <<EOF
$(service_port_candidates "$want" 64)
EOF
        [ -n "$picked" ] || die "Could not find a free port in $want..$((want+63)). Pass --port explicitly."
        [ "$picked" = "$want" ] || warn "Port $want is in use — selected free port $picked for instance '$LUCIDOS_INSTANCE'."
        LUCIDOS_PORT="$picked"
    fi
}

# port_is_ours <portfile> <port> — true if this instance already records <port>
# as its own (so a re-register on the same port isn't a foreign collision).
port_is_ours() {
    local portfile="$1" port="$2"
    [ -f "$portfile" ] && [ "$(tr -d '[:space:]' < "$portfile" 2>/dev/null || true)" = "$port" ]
}

# record_instance_port <data>: mark this instance as INSTALLED by recording its
# current port at <data>/port. That marker is the whole of instance discovery.
# service_list_instance_names lists exactly the <prefix>/*/ dirs carrying one, so
# it is what makes an instance visible to `uninstall.sh --list` and removable by
# `--all` / `--all --purge`, and what makes a bare re-run reuse this port.
#
# BOTH launch shapes must write it. Registering a service and launching in the
# foreground are two ways to finish the same install, and an install that leaves
# a data dir behind has to be uninstallable either way. Only the ORDERING differs
# between the two call sites, and each has its own reason: see them.
record_instance_port() {
    printf '%s\n' "$LUCIDOS_PORT" > "$(service_instance_port_file "$1")" 2>/dev/null || true
}

# launch_runtime <runtime-dir> — run the bundled gateway in the FOREGROUND with
# the same env crates/lucidos-app/src/desktop.rs::spawn_gateway sets (sourced from
# the shared service_runtime_env_pairs — one source of truth). Uses the SHARED
# runtime; the gateway provisions the embedded Postgres cluster and spawns the
# engine; its with_pg_libpath sets LD_LIBRARY_PATH/DYLD_LIBRARY_PATH from
# LUCIDOS_PG_LIB_DIR for every PG subprocess, so we only point the PG dirs.
launch_runtime() {
    local runtime_dir="$1" data="$LUCIDOS_GATEWAY_DATA" pair
    ensure_storage_root "$data" || die "Could not make the gateway data dir $data owner-only"
    mkdir -p "$data/fastembed" || die "Could not create the gateway data dir $data"

    # Record the instance port BEFORE the exec below, which never returns. The
    # service path writes the same marker AFTER its unit, deliberately; here
    # there is no registration that can fail, and the data dir already exists, so
    # the only place left to write it is before we hand the process over.
    # Without this a degraded/foreground install was invisible to
    # `uninstall.sh --list` and unremovable by `--all --purge`, which returns
    # early when no instance carries a marker: the data dir AND the shared
    # runtime survived a full purge.
    record_instance_port "$data"

    # Make supplied provider creds visible to the gateway (engines inherit them).
    [ -n "$OPENAI_API_KEY" ]    && export OPENAI_API_KEY
    [ -n "$VERTEX_PROJECT_ID" ] && export VERTEX_PROJECT_ID
    [ -n "$VERTEX_REGION" ]     && export VERTEX_REGION

    print_running "$runtime_dir"

    # Give the gateway a writable CWD (it caches the embedding model under
    # FASTEMBED_CACHE_DIR and writes its registry under LUCIDOS_GATEWAY_DATA).
    cd "$data"
    local -a envargs=()
    while IFS= read -r pair; do
        [ -n "$pair" ] && envargs+=("$pair")
    done <<EOF
$(append_tls_env "$(service_runtime_env_pairs "$runtime_dir" "$data" "$LUCIDOS_PORT")")
EOF
    exec env "${envargs[@]}" "$(service_runtime_program "$runtime_dir")"
}

# ── service registration (default) ───────────────────────────────────────────
# register_service <runtime-dir> <manager> — write + load the user service unit
# for instance $LUCIDOS_INSTANCE (launchd LaunchAgent on macOS, systemd --user
# unit on Linux), then health-check it. The service points at the SHARED
# <prefix>/runtime/current symlink, so a later install just re-links current and
# every instance's unit keeps working.
register_service() {
    local runtime_dir="$1" manager="$2"
    local data="$LUCIDOS_GATEWAY_DATA" prefix="$LUCIDOS_PREFIX" slug="$LUCIDOS_INSTANCE"
    ensure_storage_root "$data" || die "Could not make the instance data dir $data owner-only"
    mkdir -p "$data/fastembed" "$(service_log_dir "$data")" \
        || die "Could not create the instance data/log dirs at $data"

    local runtime_root gateway_bin env_block mode
    runtime_root="$(service_runtime_root "$prefix")"
    gateway_bin="$(service_runtime_program "$runtime_root")"
    env_block="$(service_runtime_env_pairs "$runtime_root" "$data" "$LUCIDOS_PORT")"
    env_block="$(append_tls_env "$env_block")"
    env_block="$(append_provider_creds "$env_block")"
    # Bake provider secrets only at mode 600 (the always-on service must carry
    # them); with none supplied the gateway boots into the no-provider onboarding
    # state, exactly like the .app, and the unit stays world-readable (644).
    if [ -n "$OPENAI_API_KEY" ] || [ -n "$VERTEX_PROJECT_ID" ] || [ -n "$VERTEX_REGION" ]; then
        mode=600
    else
        mode=644
    fi

    stop_running_instance "$manager" "$slug" "$data" "$runtime_root"
    if [ -n "$LEFT_DATA" ]; then
        info "Moving this instance to $data. Its old folder stays at $LEFT_DATA"
        service_stop_embedded_runtime "$LEFT_DATA" "$runtime_root"
    fi
    step "Registering instance '$slug' as a user service ($manager, port $LUCIDOS_PORT)"
    case "$manager" in
        launchd)      register_launchd "$gateway_bin" "$data" "$env_block" "$mode" "$slug" ;;
        systemd-user) register_systemd "$gateway_bin" "$data" "$env_block" "$mode" "$slug" ;;
        *) die "register_service: unknown manager '$manager'" ;;
    esac
    # Record the instance's current port (marks it for listing; a bare re-run
    # reuses it). Written after the unit so a failed registration leaves no marker.
    record_instance_port "$data"

    if have curl; then
        step "Waiting for the gateway to come up"
        if service_health_wait "$LUCIDOS_PORT" "$LUCIDOS_HEALTH_TIMEOUT" 1; then
            ok "Gateway healthy on port $LUCIDOS_PORT"
        else
            die "The service was registered but the gateway did not answer
       $(local_url) within ${LUCIDOS_HEALTH_TIMEOUT}s. It will keep retrying
       (KeepAlive / Restart=always). Check the logs:
$(service_log_hint "$manager" "$data" "$slug")
       then re-open the URL, or run $(uninstall_hint "$slug") to remove it."
        fi
    else
        info "curl not found — skipping the post-register health check."
    fi
    print_service_running "$runtime_dir" "$manager"
}

# stop_running_instance <manager> <slug> <data> <runtime-root> — before the new
# unit loads, stop the instance's service if it runs, then the engines and
# embedded Postgres it spawned. A gateway stop alone, by this script or by hand,
# leaves both running. The new gateway would adopt engines that still hold the
# old DATABASE_URL (ADR 0452). A first install has nothing to stop.
stop_running_instance() {
    local manager="$1" slug="$2" data="$3" runtime_root="$4" uid label unit_name
    case "$manager" in
        launchd)
            uid="$(id -u)"
            label="$(service_launchd_label "$slug")"
            if service_launchd_is_loaded "$uid" "$label"; then
                service_launchd_unload "$uid" "$label" \
                    || die "launchctl could not stop the running service ($label)${SERVICE_LAUNCHD_ERR:+: $SERVICE_LAUNCHD_ERR}"
            fi
            ;;
        systemd-user)
            unit_name="$(service_systemd_unit_name "$slug")"
            if service_systemd_is_active "$unit_name"; then
                service_systemd_stop "$unit_name" \
                    || die "systemctl --user could not stop the running $unit_name. Check: systemctl --user status $unit_name"
            fi
            ;;
    esac
    step "Stopping any engines and embedded Postgres left from a previous run"
    service_stop_embedded_runtime "$data" "$runtime_root"
}

# append_provider_creds <env-block> — append any supplied provider creds to the
# canonical env block so the always-on service boots configured. Ends with printf
# (returns 0) so an absent cred can't trip `set -e` on the command substitution.
append_provider_creds() {
    local block="$1"
    [ -n "$OPENAI_API_KEY" ]    && block="$block
OPENAI_API_KEY=$OPENAI_API_KEY"
    [ -n "$VERTEX_PROJECT_ID" ] && block="$block
VERTEX_PROJECT_ID=$VERTEX_PROJECT_ID"
    [ -n "$VERTEX_REGION" ]     && block="$block
VERTEX_REGION=$VERTEX_REGION"
    printf '%s' "$block"
}

# ── opt-in TLS (--tls-cert/--tls-key) ────────────────────────────────────────
# The packaged gateway serves plain http by default, which is a secure context
# ONLY on localhost — a phone/laptop reaching the instance over the network gets
# no service worker, no PWA install, and no web push. Supplying a cert + key
# (e.g. from `tailscale cert`, mkcert, or a real CA) makes the gateway serve
# https so remote devices get the full experience. Remote reachability itself is
# separate: the gateway binds loopback-only until changed via --bind (which
# writes the machine-global network.toml) or Settings → Access → Network access.

# tls_enabled — true iff both TLS paths were supplied (validated below).
tls_enabled() { [ -n "$LUCIDOS_TLS_CERT" ] && [ -n "$LUCIDOS_TLS_KEY" ]; }

# validate_tls_config — both-or-neither, and both files must exist AND be
# readable. Fail closed: a half-configured TLS gateway would refuse every
# connection far less legibly.
validate_tls_config() {
    [ -n "$LUCIDOS_TLS_CERT$LUCIDOS_TLS_KEY" ] || return 0
    [ -z "$LUCIDOS_NO_TLS" ] || die "--no-tls cannot be combined with --tls-cert or --tls-key."
    tls_enabled || die "--tls-cert and --tls-key must be supplied together (got only one)."
    [ -f "$LUCIDOS_TLS_CERT" ] || die "--tls-cert: file not found: $LUCIDOS_TLS_CERT"
    [ -f "$LUCIDOS_TLS_KEY" ]  || die "--tls-key: file not found: $LUCIDOS_TLS_KEY"
    [ -r "$LUCIDOS_TLS_CERT" ] || die "--tls-cert: file not readable: $LUCIDOS_TLS_CERT"
    [ -r "$LUCIDOS_TLS_KEY" ]  || die "--tls-key: file not readable: $LUCIDOS_TLS_KEY"
}

# wide_url_scheme — what a wide listener serves: https when TLS is configured,
# else http. Loopback always serves https, from the loopback CA (local_url).
wide_url_scheme() { if tls_enabled; then printf 'https'; else printf 'http'; fi; }

# local_url — the address this machine's browsers open.
local_url() { printf 'https://localhost:%s/' "$LUCIDOS_PORT"; }

# append_tls_env <env-block> — append the TLS pairs when configured (mirrors
# append_provider_creds; ends with printf so `set -e` is safe).
append_tls_env() {
    local block="$1"
    if tls_enabled; then
        block="$block
$(service_tls_env_pairs "$LUCIDOS_TLS_CERT" "$LUCIDOS_TLS_KEY")"
    fi
    printf '%s' "$block"
}

# keep_service_env <manager> — before a re-run rewrites the instance's unit,
# take the TLS pair and provider creds this run did not supply from the unit it
# replaces. The unit is the one record of them, and the update command in
# Settings passes only --name and --prefix. A flag or env value still wins.
# --no-tls drops the pair, and --no-provider-keys drops the creds.
keep_service_env() {
    local manager="$1" unit contents names="" name value
    case "$manager" in
        launchd)      unit="$(service_launchd_plist_path "$HOME" "$LUCIDOS_INSTANCE")" ;;
        systemd-user) unit="$(service_systemd_unit_path "$HOME" "$LUCIDOS_INSTANCE" "${XDG_CONFIG_HOME:-}")" ;;
        *) return 0 ;;
    esac
    [ -f "$unit" ] || return 0
    contents="$(cat "$unit")" || die "Could not read the current service unit at $unit"

    [ -n "$LUCIDOS_NO_TLS$LUCIDOS_TLS_CERT$LUCIDOS_TLS_KEY" ] || names="LUCIDOS_TLS_CERT LUCIDOS_TLS_KEY"
    [ -n "$LUCIDOS_NO_PROVIDER_KEYS" ] || names="$names OPENAI_API_KEY VERTEX_PROJECT_ID VERTEX_REGION"
    for name in $names; do
        [ -z "${!name}" ] || continue
        value="$(service_unit_env_value "$manager" "$contents" "$name")"
        # A unit that names the variable but yields no value was edited into a
        # form the reader cannot parse. Dropping the value would be silent.
        case "$value:$contents" in
            :*"$name"*) die "$unit sets $name in a form this installer cannot read.
       Re-run with the value you want the service to have, or with --no-tls
       (for the TLS pair) or --no-provider-keys (for provider keys) to drop it." ;;
        esac
        printf -v "$name" '%s' "$value"
    done

    case "$names" in LUCIDOS_TLS_CERT*) ;; *) return 0 ;; esac
    if tls_enabled; then
        if ! service_is_absolute_path "$LUCIDOS_TLS_CERT" || ! service_is_absolute_path "$LUCIDOS_TLS_KEY"; then
            die "$unit names its TLS pair by relative path ($LUCIDOS_TLS_CERT, $LUCIDOS_TLS_KEY),
       so the service cannot find it. Re-run with --tls-cert and --tls-key naming
       the files, or with --no-tls to serve plain http."
        fi
        [ -r "$LUCIDOS_TLS_CERT" ] && [ -r "$LUCIDOS_TLS_KEY" ] \
            || die "The service serves https with $LUCIDOS_TLS_CERT and $LUCIDOS_TLS_KEY,
       but one of them is gone or unreadable. Re-run with --tls-cert and --tls-key
       naming the current files, or with --no-tls to serve plain http."
        info "Keeping the service's TLS pair ($LUCIDOS_TLS_CERT)."
    else
        LUCIDOS_TLS_CERT="" LUCIDOS_TLS_KEY=""
    fi
}

# ── macOS Command Line Tools preflight (download / from-tarball paths) ───────
# Chat works without CLT, but coding agents / Apply / run_python shell out to
# git and python3, whose /usr/bin shims error until CLT is installed. Warn —
# never die — so a fresh Mac gets the hint at install time instead of a cryptic
# failure on first use. (--dev has its own toolchain bootstrap and never runs
# this.)
macos_clt_preflight() {
    [ "$(uname -s)" = "Darwin" ] || return 0
    xcode-select -p >/dev/null 2>&1 && return 0
    warn "Xcode Command Line Tools not detected — chat will work, but coding agents,"
    warn "git operations, and Python scripts will fail until they are installed."
    info "Install them with:  xcode-select --install"
}

# register_launchd <gateway-bin> <data> <env-block> <mode> <slug> — write the
# LaunchAgent plist and (re)load it idempotently.
register_launchd() {
    local gateway_bin="$1" data="$2" env_block="$3" mode="$4" slug="$5"
    local label plist out_log err_log content uid
    label="$(service_launchd_label "$slug")"
    plist="$(service_launchd_plist_path "$HOME" "$slug")"
    out_log="$(service_log_dir "$data")/gateway.out.log"
    err_log="$(service_log_dir "$data")/gateway.err.log"
    content="$(service_launchd_plist "$label" "$gateway_bin" "$data" "$out_log" "$err_log" "$env_block")"
    service_write_file "$plist" "$content" "$mode" \
        || die "Could not write the LaunchAgent plist at $plist"
    info "plist: $plist"
    uid="$(id -u)"
    # A re-run over a running instance must fully unload the old job first, so
    # this can now fail because the OLD agent would not leave the domain. That is
    # reported rather than papered over: bootstrapping on top of it would leave
    # the previous plist running while claiming the new one had loaded.
    service_launchd_load "$uid" "$plist" "$label" \
        || die "launchctl could not load the service ($label)${SERVICE_LAUNCHD_ERR:+: $SERVICE_LAUNCHD_ERR}.
       Try: launchctl bootout gui/$uid/$label ; launchctl bootstrap gui/$uid \"$plist\""
    ok "LaunchAgent $label loaded (RunAtLoad + KeepAlive)"
}

# register_systemd <gateway-bin> <data> <env-block> <mode> <slug> — write the
# systemd --user unit, enable + start it, and enable user lingering (best-effort)
# so it survives logout/reboot.
register_systemd() {
    local gateway_bin="$1" data="$2" env_block="$3" mode="$4" slug="$5"
    local unit_name unit_path content
    unit_name="$(service_systemd_unit_name "$slug")"
    unit_path="$(service_systemd_unit_path "$HOME" "$slug" "${XDG_CONFIG_HOME:-}")"
    content="$(service_systemd_unit "$gateway_bin" "$data" "$env_block")"
    service_write_file "$unit_path" "$content" "$mode" \
        || die "Could not write the systemd unit at $unit_path"
    info "unit: $unit_path"
    service_systemd_load "$unit_path" "$unit_name" \
        || die "systemctl --user could not start $unit_name. Check: systemctl --user status $unit_name"
    ok "systemd unit $unit_name enabled + started"
    # Survive logout/reboot. May require privileges; announce + best-effort, never
    # fail the install over it.
    # A container or a cron shell may leave USER unset, and set -u is on.
    local user="${USER:-$(id -un)}"
    if loginctl enable-linger "$user" >/dev/null 2>&1; then
        ok "Enabled user lingering (the service runs across logout/reboot)"
    else
        warn "Could not enable user lingering — the service may stop on logout."
        info "To make it survive logout/reboot, run:  sudo loginctl enable-linger $user"
    fi
}

# service_log_hint <manager> <data> <slug> — where to look when a service won't
# come up.
service_log_hint() {
    case "$1" in
        launchd)      printf '         %s/gateway.err.log' "$(service_log_dir "$2")" ;;
        systemd-user) printf '         journalctl --user -u %s -e' "$(service_systemd_unit_name "$3")" ;;
    esac
}

print_running() {
    local runtime_dir="$1"
    printf '\n%s========================================%s\n' "$C_GREEN" "$C_RESET"
    printf '%s  Starting Lucidos 🚀%s\n' "$C_BOLD" "$C_RESET"
    printf '========================================\n'
    printf '  %sOpen:%s     %s%s%s\n' "$C_BOLD" "$C_RESET" "$C_BOLD$C_BLUE" "$(local_url)" "$C_RESET"
    printf '  Instance: %s  (port %s)\n' "$LUCIDOS_INSTANCE" "$LUCIDOS_PORT"
    printf '  Runtime:  %s\n' "$runtime_dir"
    printf '  Data:     %s\n' "$LUCIDOS_GATEWAY_DATA"
    print_remote_access_hints
    printf '\n'
    printf '  The gateway runs in the FOREGROUND below — press Ctrl-C to stop.\n'
    printf '  To run it as an always-on background service instead, re-run without\n'
    printf '  --no-service (needs launchd on macOS or systemd --user on Linux).\n'
    printf '%s========================================%s\n\n' "$C_GREEN" "$C_RESET"
}

print_service_running() {
    local runtime_dir="$1" manager="$2" slug="$LUCIDOS_INSTANCE"
    printf '\n%s========================================%s\n' "$C_GREEN" "$C_RESET"
    printf '%s  Lucidos is running as a service 🚀%s\n' "$C_BOLD" "$C_RESET"
    printf '========================================\n'
    printf '  %sOpen:%s     %s%s%s\n' "$C_BOLD" "$C_RESET" "$C_BOLD$C_BLUE" "$(local_url)" "$C_RESET"
    printf '  Instance: %s%s%s  (port %s)\n' "$C_BOLD" "$slug" "$C_RESET" "$LUCIDOS_PORT"
    printf '  Runtime:  %s  (shared)\n' "$runtime_dir"
    printf '  Data:     %s\n' "$LUCIDOS_GATEWAY_DATA"
    case "$manager" in
        launchd)
            printf '  Service:  launchd agent %s%s%s\n' "$C_BOLD" "$(service_launchd_label "$slug")" "$C_RESET"
            printf '            %s\n' "$(service_launchd_plist_path "$HOME" "$slug")"
            printf '  Logs:     %s/gateway.{out,err}.log\n' "$(service_log_dir "$LUCIDOS_GATEWAY_DATA")"
            ;;
        systemd-user)
            printf '  Service:  systemd --user unit %s%s%s\n' "$C_BOLD" "$(service_systemd_unit_name "$slug")" "$C_RESET"
            printf '            %s\n' "$(service_systemd_unit_path "$HOME" "$slug" "${XDG_CONFIG_HOME:-}")"
            printf '  Logs:     journalctl --user -u %s -f\n' "$(service_systemd_unit_name "$slug")"
            ;;
    esac
    print_remote_access_hints
    printf '\n'
    printf '  It runs in the background now and starts at login.\n'
    printf '  Stop + remove it:  %s\n' "$(uninstall_hint "$slug")"
    printf '                     (add --purge to also delete data; it prompts for nothing)\n'
    printf '  Change its port:   re-run with --name %s --port <new-port>\n' "$slug"
    printf '%s========================================%s\n\n' "$C_GREEN" "$C_RESET"
}

print_installed() {
    local runtime_dir="$1" pair
    printf '\n%s========================================%s\n' "$C_GREEN" "$C_RESET"
    printf '%s  Lucidos installed ✓%s\n' "$C_BOLD" "$C_RESET"
    printf '========================================\n'
    printf '  Instance: %s\n' "$LUCIDOS_INSTANCE"
    printf '  Runtime:  %s  (shared)\n' "$runtime_dir"
    printf '  Data:     %s\n' "$LUCIDOS_GATEWAY_DATA"
    printf '\n'
    printf '  Re-run the installer without --no-launch to start it — by default it\n'
    printf '  registers an always-on user service (launchd / systemd --user); add\n'
    printf '  --no-service to run it in the foreground instead. Or launch directly:\n'
    # The same env contract the foreground launch execs, never a restated copy.
    # %q keeps a path with a space or a quote pasteable.
    while IFS= read -r pair; do
        [ -n "$pair" ] && printf '    %s=%q \\\n' "${pair%%=*}" "${pair#*=}"
    done <<EOF
$(append_tls_env "$(service_runtime_env_pairs "$runtime_dir" "$LUCIDOS_GATEWAY_DATA" "$LUCIDOS_PORT")")
EOF
    printf '    %q\n' "$(service_runtime_program "$runtime_dir")"
    printf '  Then open: %s%s%s\n' "$C_BLUE" "$(local_url)" "$C_RESET"
    printf '  First trust its local certificate:  %s tls trust\n' "$(service_runtime_cli "$runtime_dir")"
    printf '%s========================================%s\n\n' "$C_GREEN" "$C_RESET"
}

# uninstall_hint <slug>: the command that actually removes <slug> ON THIS RUN.
# `./uninstall.sh` is only real when install.sh ran from a checkout. The default
# audience pipes the installer (`curl … | sh`), and the runtime tarball lays down
# no uninstaller, so printing the `./` form to them names a file they do not have
# anywhere on disk. Branch on the same self-dir probe dispatch_uninstall uses.
uninstall_hint() {
    local slug="$1" self_dir
    self_dir="$(installer_self_dir)"
    if [ -n "$self_dir" ] && [ -f "$self_dir/uninstall.sh" ]; then
        printf './uninstall.sh --name %s' "$slug"
    else
        printf 'uninstall.sh --name %s  (download it from %s)' \
            "$slug" "${LUCIDOS_REPO_URL%.git}"
    fi
}

# ── uninstall / list dispatch (--uninstall / --list) ─────────────────────────
# install.sh --uninstall / --list are thin front doors for uninstall.sh (so the
# uninstall + listing orchestration lives in ONE place). They exec the sibling
# uninstall.sh from a checkout, else fetch it from the same ref as the installer.
# The instance is forwarded as --name; --port is forwarded only when pinned (so a
# bare --uninstall lets uninstall.sh resolve the sole/selected instance).
dispatch_uninstall() {
    local self_dir url payload
    local -a fwd=(--prefix "$LUCIDOS_PREFIX")
    # Uninstall is slug-keyed (the port is not the identity), so --port is not
    # forwarded — instances are addressed by --name / --all.
    [ -n "$LUCIDOS_LIST" ]     && fwd+=(--list)
    [ -n "$LUCIDOS_ALL" ]      && fwd+=(--all)
    [ -n "$LUCIDOS_INSTANCE_EXPLICIT" ] && fwd+=(--name "$LUCIDOS_INSTANCE")
    [ -n "$LUCIDOS_PURGE" ]    && fwd+=(--purge)
    self_dir="$(installer_self_dir)"
    if [ -n "$self_dir" ] && [ -f "$self_dir/uninstall.sh" ]; then
        exec bash "$self_dir/uninstall.sh" "${fwd[@]}"
    fi
    url="${LUCIDOS_UNINSTALL_URL:-${LUCIDOS_INSTALL_URL%/install.sh}/uninstall.sh}"
    step "Fetching the uninstaller"
    info "$url"
    payload="$(curl -fsSL "$url")" || die "Could not fetch the uninstaller from $url"
    [ -n "$payload" ] || die "Fetched uninstaller from $url is empty."
    # Shebang sniff before the payload reaches bash, for the same reason the re-exec
    # guard sniffs: `curl -fsSL` plus a non-empty test cannot see
    # a SOFT-404, and this line hands unknown remote content straight to bash.
    # It was not hypothetical: the front door once served install.sh but NOT
    # uninstall.sh, so <origin>/uninstall.sh returned
    # the landing page at status 200 and a piped `install.sh --uninstall`
    # executed that HTML. Fail loud and name the
    # fallback instead. Drop this only if you also want a hijacked or
    # misconfigured origin to reach `exec`.
    case "$payload" in
        '#!'*) : ;;
        *) die "$url did not return a shell script.
       The origin likely served its 404/SPA fallback page with a 200 status.
       Run the uninstaller directly from a checkout of the repo instead:
         ./uninstall.sh ${fwd[*]}" ;;
    esac
    # On stdin, like the re-exec guard: one argument is capped at 128 KiB.
    exec bash -s -- "${fwd[@]}" <<<"$payload"
}

# ════════════════════════════════════════════════════════════════════════════
# ── SOURCE BUILD (--dev / --source) — preserved legacy behavior ─────────────
# ════════════════════════════════════════════════════════════════════════════
# This branch reproduces the original installer exactly: it bootstraps the
# toolchain (Rust, Node, Docker, cmake), clones/updates the repo, configures the
# provider into <workspace>/data/.env, and builds + launches from source via
# scripts/run.sh. It is for contributors / from-source installs.

# ── platform detection (source build) ───────────────────────────────────────
OS=""; ARCH=""
detect_platform() {
    local uname_s uname_m
    uname_s="$(uname -s)"
    uname_m="$(uname -m)"
    case "$uname_s" in
        Darwin) OS="macos" ;;
        Linux)  OS="linux" ;;
        *) die "Unsupported OS: $uname_s. Lucidos installs on macOS and Linux." ;;
    esac
    case "$uname_m" in
        x86_64|amd64) ARCH="x86_64" ;;
        arm64|aarch64) ARCH="arm64" ;;
        *) die "Unsupported architecture: $uname_m (need x86_64 or arm64)." ;;
    esac
    step "Detected $OS / $ARCH"
}

# ── linux package-manager abstraction ───────────────────────────────────────
PKG=""           # apt|dnf|yum|pacman|zypper
SUDO=""          # "sudo" when not root and sudo exists
detect_pkg_mgr() {
    if [ "$(id -u)" -ne 0 ]; then
        if have sudo; then SUDO="sudo"; else SUDO=""; fi
    fi
    for c in apt-get dnf yum pacman zypper; do
        if have "$c"; then PKG="$c"; break; fi
    done
}

pkg_install() {
    # Best-effort install of one or more distro packages. Args = package names.
    [ -n "$PKG" ] || { warn "No supported package manager found; install manually: $*"; return 1; }
    case "$PKG" in
        apt-get) $SUDO apt-get update -y && $SUDO apt-get install -y "$@" ;;
        dnf)     $SUDO dnf install -y "$@" ;;
        yum)     $SUDO yum install -y "$@" ;;
        pacman)  $SUDO pacman -Sy --noconfirm "$@" ;;
        zypper)  $SUDO zypper install -y "$@" ;;
    esac
}

# ── base tools (curl, git) ──────────────────────────────────────────────────
ensure_base_tools() {
    step "Checking base tools (curl, git)"
    if ! have curl; then
        if [ "$OS" = "linux" ]; then pkg_install curl || true; fi
        have curl || die "curl is required but could not be installed. Install curl and re-run."
    fi
    if ! have git; then
        if [ "$OS" = "macos" ]; then
            # Triggers the Xcode Command Line Tools install (provides git + a C toolchain).
            warn "git not found — triggering Xcode Command Line Tools install (a GUI dialog may appear)."
            xcode-select --install 2>/dev/null || true
            die "Re-run this installer once the Command Line Tools finish installing."
        else
            pkg_install git || true
        fi
        have git || die "git is required but could not be installed. Install git and re-run."
    fi
    ok "curl and git present"
}

# ── homebrew (macOS) ────────────────────────────────────────────────────────
ensure_brew() {
    if have brew; then return 0; fi
    step "Installing Homebrew (package manager for macOS)"
    NONINTERACTIVE=1 /bin/bash -c \
        "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
    # Put brew on PATH for the rest of this run (Apple Silicon vs Intel prefix).
    if [ -x /opt/homebrew/bin/brew ]; then eval "$(/opt/homebrew/bin/brew shellenv)"; fi
    if [ -x /usr/local/bin/brew ]; then eval "$(/usr/local/bin/brew shellenv)"; fi
    have brew || die "Homebrew installed but 'brew' is not on PATH. Open a new shell and re-run."
}

brew_install() {
    # Install a formula if its command isn't already present. $1=cmd $2=formula
    local cmd="$1" formula="${2:-$1}"
    if have "$cmd"; then return 0; fi
    info "brew install $formula"
    brew install "$formula"
}

# ── rust toolchain ──────────────────────────────────────────────────────────
ensure_rust() {
    if have cargo; then ok "Rust toolchain present ($(cargo --version 2>/dev/null || echo cargo))"; return 0; fi
    step "Installing Rust toolchain (rustup)"
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path
    # shellcheck disable=SC1091
    [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
    have cargo || die "Rust installed but 'cargo' is not on PATH. Open a new shell and re-run."
    ok "Rust toolchain installed"
}

# ── node ────────────────────────────────────────────────────────────────────
ensure_node() {
    if have node && have npm; then ok "Node.js present ($(node --version 2>/dev/null))"; return 0; fi
    step "Installing Node.js"
    if [ "$OS" = "macos" ]; then
        brew_install node
    else
        pkg_install nodejs npm || pkg_install nodejs || true
    fi
    have node || die "Node.js is required but could not be installed automatically. Install Node 18+ and re-run."
    # Warn (don't fail) on an old major — the frontend build wants a modern Node.
    local major
    major="$(node -p 'process.versions.node.split(".")[0]' 2>/dev/null || echo 0)"
    if [ "$major" -lt 18 ] 2>/dev/null; then
        warn "Node $(node --version) is older than v18; the frontend build may fail. Consider nvm or NodeSource for a newer Node."
    fi
    ok "Node.js installed"
}

# ── build dependencies (cmake and sccache) ───────────────────────────────────
ensure_build_deps() {
    step "Checking native build dependencies"
    if [ "$OS" = "macos" ]; then
        brew_install cmake
        brew_install sccache
        have jq || brew_install jq || true
    else
        # A C/C++ toolchain + cmake + openssl headers are needed to build the
        # engine's native crates.
        case "$PKG" in
            apt-get) pkg_install build-essential cmake pkg-config libssl-dev jq || true ;;
            dnf|yum) pkg_install gcc gcc-c++ make cmake pkgconfig openssl-devel jq || true ;;
            pacman)  pkg_install base-devel cmake pkgconf openssl jq || true ;;
            zypper)  pkg_install -t pattern devel_basis 2>/dev/null || true; pkg_install cmake pkg-config libopenssl-devel jq || true ;;
            *) warn "Install a C toolchain, cmake, pkg-config and OpenSSL dev headers manually." ;;
        esac
        # Install the wrapper separately so an unavailable cache package does
        # not prevent the native build dependencies from being installed.
        if ! have sccache; then
            pkg_install sccache || warn "Install sccache manually and re-run (for example: cargo install sccache --locked)."
        fi
    fi
    have cmake || die "cmake is required to build the engine but is not installed. Install cmake and re-run."
    have sccache || die "sccache is required by .cargo/config.toml. Install sccache (for example: cargo install sccache --locked) and re-run."
    ok "Native build dependencies present"
}

# Source development uses PostgreSQL 18 in Docker. Client tools run on the
# host and must be at least that major; older pg_dump cannot dump that server.
ensure_postgres_client() {
    [ "$OS" = "linux" ] || return 0
    step "Checking PostgreSQL client tools (18 or newer)"
    local tool major clients_ok=1
    for tool in pg_dump pg_restore; do
        major="$("$tool" --version 2>/dev/null | sed -n 's/.*PostgreSQL) \([0-9][0-9]*\).*/\1/p' || true)"
        if ! have "$tool" || [ "${major:-0}" -lt 18 ]; then clients_ok=0; fi
    done
    if [ "$clients_ok" -eq 0 ]; then
        case "$PKG" in
            apt-get) pkg_install postgresql-client-18 || true ;;
            dnf|yum) pkg_install postgresql18 || true ;;
            pacman) pkg_install postgresql-libs || true ;;
            zypper) pkg_install postgresql18 || true ;;
            *) warn "No supported package manager found. Install PostgreSQL client tools 18 or newer manually." ;;
        esac
    fi
    for tool in pg_dump pg_restore; do
        major="$("$tool" --version 2>/dev/null | sed -n 's/.*PostgreSQL) \([0-9][0-9]*\).*/\1/p' || true)"
        if ! have "$tool" || [ "${major:-0}" -lt 18 ]; then
            die "$tool 18 or newer is required for the PostgreSQL 18 server. Install postgresql-client-18 on Debian/Ubuntu (enable the official PostgreSQL apt repository if unavailable), or equivalent client tools for your distro, and put them on PATH."
        fi
    done
    ok "PostgreSQL client tools present"
}

# .cargo/config.toml sets `rustc-wrapper = "sccache"`. If sccache is not on
# PATH, cargo would fail with `process didn't exit successfully: sccache`.
# Export RUSTC_WRAPPER="" to override the config and do a plain (uncached)
# build. When sccache IS present we leave it alone so rebuilds stay cached.
ensure_sccache_or_disable() {
    if have sccache; then
        ok "sccache present — Rust builds will be cached"
    else
        export RUSTC_WRAPPER=""
        info "sccache not found — building without the compile cache (RUSTC_WRAPPER disabled)."
    fi
}

# ── docker ──────────────────────────────────────────────────────────────────
ensure_docker_installed() {
    if have docker; then return 0; fi
    step "Installing Docker (runs PostgreSQL + pgvector)"
    if [ "$OS" = "macos" ]; then
        brew install --cask docker || die "Could not install Docker Desktop via Homebrew. Install it from https://www.docker.com/products/docker-desktop and re-run."
        info "Launching Docker Desktop…"
        open -a Docker || true
    else
        # Docker's official convenience script supports the major distros.
        if [ -n "$PKG" ]; then
            info "Installing Docker Engine via get.docker.com (requires sudo)…"
            curl -fsSL https://get.docker.com | $SUDO sh || \
                die "Docker install failed. Install Docker Engine manually: https://docs.docker.com/engine/install/ then re-run."
        else
            die "Docker is required but no package manager was found. Install Docker manually: https://docs.docker.com/engine/install/"
        fi
    fi
    have docker || die "Docker installed but 'docker' is not on PATH. Open a new shell (or restart) and re-run."
}

ensure_docker_running() {
    step "Verifying the Docker daemon is running"
    if docker info >/dev/null 2>&1; then ok "Docker daemon is running"; return 0; fi

    if [ "$OS" = "macos" ]; then
        info "Waiting for Docker Desktop to start (up to 120s)…"
        open -a Docker >/dev/null 2>&1 || true
        for _ in $(seq 1 120); do
            if docker info >/dev/null 2>&1; then ok "Docker daemon is running"; return 0; fi
            printf '.'; sleep 1
        done
        printf '\n'
        die "Docker Desktop did not become ready. Open Docker Desktop, finish first-run setup (accept terms), wait for the whale icon to settle, then re-run this installer."
    fi

    # Linux: try to start the service.
    if have systemctl; then
        info "Starting the docker service (requires sudo)…"
        $SUDO systemctl enable --now docker >/dev/null 2>&1 || true
    fi
    if docker info >/dev/null 2>&1; then ok "Docker daemon is running"; return 0; fi

    # Still failing — most often a permissions issue (user not in the docker group).
    if $SUDO docker info >/dev/null 2>&1; then
        warn "Docker works with sudo but not as your user — you are not in the 'docker' group."
        info "Adding you to the docker group (requires sudo)…"
        $SUDO usermod -aG docker "${USER:-$(id -un)}" 2>/dev/null || true
        die "Log out and back in (or run: newgrp docker) so the group change takes effect, then re-run this installer. Lucidos must use Docker without sudo."
    fi
    die "The Docker daemon is not running. Start it (e.g. 'sudo systemctl start docker') and re-run."
}

# ── repo ────────────────────────────────────────────────────────────────────
FRESH_CLONE=""   # 1 once this run cloned the repository
fetch_repo() {
    # If the installer is being run from inside an existing checkout, use it.
    local self_dir=""
    if [ -n "${BASH_SOURCE:-}" ] && [ -f "${BASH_SOURCE[0]:-}" ]; then
        self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    fi
    if [ -n "$self_dir" ] && [ -f "$self_dir/scripts/web-dev.sh" ] && [ -d "$self_dir/.git" ]; then
        LUCIDOS_HOME="$self_dir"
        step "Using existing checkout at $LUCIDOS_HOME"
        return 0
    fi

    if [ -d "$LUCIDOS_HOME/.git" ]; then
        step "Updating existing checkout at $LUCIDOS_HOME"
        git -C "$LUCIDOS_HOME" fetch --tags --prune origin || warn "git fetch failed; using the existing checkout as-is."
        if [ -n "$LUCIDOS_REF" ]; then
            git -C "$LUCIDOS_HOME" checkout "$LUCIDOS_REF" || die "Could not checkout ref '$LUCIDOS_REF'."
            git -C "$LUCIDOS_HOME" pull --ff-only 2>/dev/null || true
        else
            git -C "$LUCIDOS_HOME" pull --ff-only 2>/dev/null || warn "Could not fast-forward; using the existing checkout as-is."
        fi
    else
        if [ -e "$LUCIDOS_HOME" ] && [ -n "$(ls -A "$LUCIDOS_HOME" 2>/dev/null || true)" ]; then
            die "$LUCIDOS_HOME exists and is not a Lucidos checkout. Set LUCIDOS_HOME to an empty/new path and re-run."
        fi
        step "Cloning Lucidos into $LUCIDOS_HOME"
        git clone "$LUCIDOS_REPO_URL" "$LUCIDOS_HOME" || die "git clone failed from $LUCIDOS_REPO_URL"
        if [ -n "$LUCIDOS_REF" ]; then
            git -C "$LUCIDOS_HOME" checkout "$LUCIDOS_REF" || die "Could not checkout ref '$LUCIDOS_REF'."
        fi
        FRESH_CLONE=1
    fi
    ok "Repository ready at $LUCIDOS_HOME"
}

# ── provider configuration (source build) ───────────────────────────────────
PROVIDER_MODE="mock"   # mock|openai|vertex|existing
configure_provider() {
    step "Configuring the LLM provider"
    ensure_storage_root "$LUCIDOS_WORKSPACE" || die "Could not make $LUCIDOS_WORKSPACE owner-only"
    mkdir -p "$LUCIDOS_WORKSPACE/data"
    local env_file="$LUCIDOS_WORKSPACE/data/.env"

    local block=""
    if [ -n "$OPENAI_API_KEY" ]; then
        PROVIDER_MODE="openai"
        block="OPENAI_API_KEY=$OPENAI_API_KEY"
        ok "Using OpenAI (OPENAI_API_KEY supplied) — persisted to data/.env"
    elif [ -n "$VERTEX_PROJECT_ID" ]; then
        PROVIDER_MODE="vertex"
        block="VERTEX_PROJECT_ID=$VERTEX_PROJECT_ID"
        [ -n "$VERTEX_REGION" ] && block="$block
VERTEX_REGION=$VERTEX_REGION"
        ok "Using Vertex AI (VERTEX_PROJECT_ID=$VERTEX_PROJECT_ID) — persisted to data/.env"
        info "Vertex also needs Google credentials (e.g. 'gcloud auth application-default login')."
    elif [ -f "$env_file" ] && grep -qE '^[[:space:]]*(OPENAI_API_KEY|VERTEX_PROJECT_ID|ANTHROPIC_API_KEY)=' "$env_file"; then
        # No creds supplied this run, but data/.env already configures a provider.
        # Leave it untouched — a re-run must never de-configure the workspace.
        PROVIDER_MODE="existing"
        ok "Found an existing provider in data/.env — keeping it."
    else
        PROVIDER_MODE="mock"
        warn "No provider credentials supplied — booting in 'mock' mode so the UI comes up."
        info "Chat will return stub responses until you configure a provider in Settings → Providers,"
        info "then restart:  cd $LUCIDOS_HOME && ./scripts/stop.sh -w $LUCIDOS_WORKSPACE && ./scripts/run.sh -w $LUCIDOS_WORKSPACE"
    fi

    # Only rewrite data/.env when we have a fresh managed block to install. Strip
    # any prior managed block first so re-runs don't duplicate it. When no creds
    # are supplied we never touch the file, so an existing config survives.
    # The new file is built in a temp file that mktemp creates at 0600, then
    # renamed over data/.env, so the key never sits in a readable file.
    if [ -n "$block" ]; then
        local tmp
        tmp="$(mktemp "$env_file.XXXXXX")" || die "Could not create a temp file beside $env_file"
        if ! { { [ ! -f "$env_file" ] || awk '
                    /^# >>> lucidos install\.sh \(managed\) >>>$/ { skip=1; next }
                    /^# <<< lucidos install\.sh \(managed\) <<<$/ { skip=0; next }
                    !skip { print }
                ' "$env_file"; } > "$tmp" \
                && printf '# >>> lucidos install.sh (managed) >>>\n%s\n# <<< lucidos install.sh (managed) <<<\n' \
                    "$block" >> "$tmp" \
                && chmod 600 "$tmp" && mv -f "$tmp" "$env_file"; }; then
            rm -f "$tmp"
            die "Could not write $env_file"
        fi
    fi

    # data/.env holds secrets — keep it private whenever it exists (covers the
    # re-run-in-mock-mode case where we wrote no block this time).
    if [ -f "$env_file" ]; then chmod 600 "$env_file" || die "Could not make $env_file owner-only"; fi
}

# ── launch (source build) ───────────────────────────────────────────────────
launch() {
    step "Starting Lucidos (PostgreSQL + engine + frontend)"
    printf '\n%s%sFirst run builds the engine from source (a release build by default). This can\ntake 10–20+ minutes on a clean machine. Subsequent runs reuse the build and\nstart in seconds. Set LUCIDOS_DEBUG_BUILD=1 for a faster (debug) build.%s\n\n' \
        "$C_DIM" "$C_BOLD" "$C_RESET"

    # scripts/run.sh is the user-facing launcher: it brings up the same stack as
    # the developer script (scripts/web-dev.sh) but defaults to a release engine
    # build and a one-shot frontend build (no rebuild-on-change watcher left
    # running). LUCIDOS_DEBUG_BUILD (set in the environment) flows through to it
    # to opt into a faster debug build instead.
    #
    # In mock mode, pass LUCIDOS_MODEL=mock for THIS launch only (not persisted),
    # so the stack comes up without credentials. Once a real provider is
    # configured a plain restart picks it up.
    cd "$LUCIDOS_HOME"
    set -- -w "$LUCIDOS_WORKSPACE" --exit-after-ready
    # No agent has seen a clone this run made, so its source needs no question.
    # Existing checkouts require explicit consent. Older refs lack --yes.
    if [ -n "$FRESH_CLONE$SOURCE_YES" ] &&
        ./scripts/run.sh --help 2>/dev/null | grep -e --yes >/dev/null; then
        set -- "$@" --yes
    fi
    if [ "$PROVIDER_MODE" = "mock" ]; then
        LUCIDOS_MODEL=mock ./scripts/run.sh "$@" \
            || die "scripts/run.sh failed. Check the output above and the engine log under $LUCIDOS_WORKSPACE/.lucidos/engine.log"
    else
        ./scripts/run.sh "$@" \
            || die "scripts/run.sh failed. Check the output above and the engine log under $LUCIDOS_WORKSPACE/.lucidos/engine.log"
    fi
}

# ── final banner (source build) ─────────────────────────────────────────────
print_done() {
    # Resolve the user-facing URL from the workspace ports file the dev script wrote.
    local ports_file="$LUCIDOS_WORKSPACE/.lucidos/ports"
    local url="the URL scripts/run.sh printed above" proto="" port=""
    if [ -f "$ports_file" ]; then
        port="$(awk -F= '/^VITE_PORT=/{print $2}' "$ports_file" | tail -1)"
        proto="$(awk -F= '/^PROTO=/{print $2}' "$ports_file" | tail -1)"
        [ -n "$proto" ] || proto="http"
        [ -z "$port" ] || url="$proto://localhost:$port"
    fi

    printf '\n%s========================================%s\n' "$C_GREEN" "$C_RESET"
    printf '%s  Lucidos is running 🎉%s\n' "$C_BOLD" "$C_RESET"
    printf '========================================\n'
    printf '  %sOpen:%s       %s%s%s\n' "$C_BOLD" "$C_RESET" "$C_BOLD$C_BLUE" "$url" "$C_RESET"
    printf '  Workspace:  %s\n' "$LUCIDOS_WORKSPACE"
    printf '  Repo:       %s\n' "$LUCIDOS_HOME"
    if [ "$PROVIDER_MODE" = "mock" ]; then
        printf '  Provider:   %smock%s — configure a real one in Settings → Providers, then restart\n' "$C_YELLOW" "$C_RESET"
    elif [ "$PROVIDER_MODE" = "existing" ]; then
        printf '  Provider:   configured (data/.env)\n'
    else
        printf '  Provider:   %s\n' "$PROVIDER_MODE"
    fi
    printf '\n'
    printf '  Stop:    cd %s && ./scripts/stop.sh -w %s\n' "$LUCIDOS_HOME" "$LUCIDOS_WORKSPACE"
    printf '  Restart: cd %s && ./scripts/run.sh -w %s\n' "$LUCIDOS_HOME" "$LUCIDOS_WORKSPACE"
    printf '  Logs:    tail -f %s/.lucidos/engine.log\n' "$LUCIDOS_WORKSPACE"
    printf '%s========================================%s\n\n' "$C_GREEN" "$C_RESET"
}

run_dev_install() {
    step "Source build (--dev): bootstrapping toolchain and building from source"
    detect_platform
    [ "$OS" = "linux" ] && detect_pkg_mgr

    if [ -n "$LUCIDOS_SKIP_DEPS" ]; then
        warn "LUCIDOS_SKIP_DEPS set — skipping dependency bootstrap (assuming Rust, Node, Docker, cmake are present)."
        for t in git cargo node npm docker cmake; do
            have "$t" || die "Required tool '$t' is missing and LUCIDOS_SKIP_DEPS is set. Install it or unset LUCIDOS_SKIP_DEPS."
        done
    else
        # macOS: install Homebrew first — its Command Line Tools provide git and
        # a C compiler that the git/build checks below depend on.
        [ "$OS" = "macos" ] && ensure_brew
        ensure_base_tools
        ensure_rust
        ensure_node
        ensure_build_deps
        ensure_postgres_client
        ensure_docker_installed
    fi

    ensure_sccache_or_disable
    ensure_docker_running
    fetch_repo
    configure_provider
    launch
    print_done
}

# ── help ────────────────────────────────────────────────────────────────────
usage() {
    cat <<EOF
Lucidos installer

Usage:
  curl -fsSL <url>/install.sh | sh                 # download + run as a service (default)
  ./install.sh                                     # download + run (from a checkout)
  ./install.sh --no-service                        # download + run in the foreground
  ./install.sh --dev                               # build from source instead
  ./install.sh --from-tarball <path>               # install a local tarball
  ./install.sh --uninstall [--purge]               # stop + remove the service

Modes:
  (default)             download the prebuilt headless tarball for your platform,
                        verify its sha256 and the release's signed SHA256SUMS,
                        extract it, and register the bundled gateway as an
                        always-on USER service (launchd LaunchAgent on macOS,
                        systemd --user unit on Linux) so it survives
                        terminal-close + reboot and restarts on failure.
  --no-service          after extract, run the gateway in the FOREGROUND instead
                        of registering a service (Ctrl-C to stop). Also the
                        automatic fallback when no user service manager is present.
  --dev, --source       build from source: bootstrap toolchain (Rust/Node/Docker/
                        cmake), clone the repo, compile, and launch via run.sh.
                        ALWAYS foreground — --dev never registers a service.
  --yes                 with --dev, trust and build the checkout as it is without asking.
  --from-tarball PATH   install a LOCAL tarball (offline; e.g. one produced by
                        scripts/build-headless.sh); registers the service too
                        (unless --no-service).
  --uninstall           stop + unregister an instance and remove its plist/unit
                        (delegates to uninstall.sh). Keeps your data unless --purge.
                        When piped, it fetches uninstall.sh from the same origin
                        as this script.
  --list                list installed instances + their ports (delegates to
                        uninstall.sh).

Multiple gateways (instances): each --name <slug> is an independent gateway that
shares the one downloaded runtime but has its own data dir (<prefix>/<slug>/),
service id (com.lucidos.gateway.<slug>), and port. The PORT is a mutable property
— re-run with --name <slug> --port <new> to move an instance to a new port. So a
terminal install coexists with a dev gateway and the packaged .app.

Flags:
  --name SLUG           instance name (default: 'default'). Lowercase letters/
                        digits/dashes; 'gateway'/'runtime'/'current'/'logs' are reserved.
  --version V           version to download (default: RELEASE when run from a
                        checkout, else $LUCIDOS_DEFAULT_VERSION)
  --base-url URL        base URL holding lucidos-<version>-<triple>.tar.gz + .sha256,
                        and the release's SHA256SUMS + SHA256SUMS.sig
                        (default: the GitHub Releases path for v<version>)
  --prefix DIR          install prefix (default: \$HOME/.lucidos). The SHARED runtime
                        extracts to <prefix>/runtime/lucidos-<version>-<triple>/.
                        A re-run without it keeps the service's prefix. Naming
                        another one moves the runtime, never the data.
  --port P              the instance's gateway port (default: $LUCIDOS_PORT; auto-picks a
                        free port for a NEW instance if it's taken). Pinning it sets/
                        changes this instance's port.
  --bind B              gateway network bind: all | loopback | <IP>. Written to the
                        machine-global network.toml (the same knob the
                        picker's Settings → Network access edits). Default: loopback
                        only — use tailscale serve or a remote gateway for remote access.
  --external-address URL
                        the origin other devices reach this gateway at, through a
                        route you run: a reverse proxy, a VPN or a company name.
                        Scheme, host and optional port, no path. Written to
                        the machine-global network.toml, and put in every pairing QR ahead
                        of the tailnet. The same value as Settings → Access and
                        'lucidos external-address'. LUCIDOS_EXTERNAL_ADDRESS in the
                        gateway's environment overrides it and locks the setting.
  --tls-cert PATH       serve https instead of http (requires --tls-key). A remote
                        device (phone/laptop) only gets a secure context — service
                        worker, PWA install, web push notifications — over https;
                        plain http limits those to localhost. Works with certs from
                        'tailscale cert', mkcert, or a real CA. Remote reachability
                        itself is separate: --bind (or Settings → Access → Network
                        access; the gateway binds loopback-only by default). A
                        re-run without TLS flags keeps the pair the service has.
  --tls-key PATH        the private key for --tls-cert (both-or-neither).
  --no-tls              drop the service's TLS pair and serve plain http again.
  --no-provider-keys    drop the provider keys baked into the service. Keys this
                        run supplies are still baked.
  --force              re-download / re-extract the runtime even if already installed
  --no-launch           install but do not start (or register) the gateway
  --no-service          run in the foreground instead of registering a service
  --uninstall           stop + remove an instance (see Modes); with --all, every instance
  --list                list installed instances + ports
  --all                 with --uninstall: act on every instance
  --purge               with --uninstall: also delete the instance data (with --all,
                        also the shared runtime). IRREVERSIBLE, no confirmation:
                        the data dir holds the embedded PostgreSQL cluster (every
                        thread, message, memory and setting of every workspace)
                        and any picker-created workspace directory under it.
                        A bare --uninstall is not a dry run either: it stops the
                        gateway and removes its service, keeping only your data.
                        --list is the one command that changes nothing.
  -h, --help            this help

Environment variables:
  LUCIDOS_VERSION            same as --version
  LUCIDOS_RELEASE_BASE_URL   same as --base-url
  LUCIDOS_PREFIX             same as --prefix
  LUCIDOS_INSTANCE           same as --name
  LUCIDOS_PORT               same as --port
  LUCIDOS_FORCE=1            same as --force
  LUCIDOS_NO_LAUNCH=1        same as --no-launch
  LUCIDOS_NO_SERVICE=1       same as --no-service
  LUCIDOS_FROM_SOURCE=1      same as --dev
  LUCIDOS_GATEWAY_DATA       the instance's data folder (default: <prefix>/<slug>).
                             A re-run without it keeps the service's folder
  LUCIDOS_BIND               same as --bind
  LUCIDOS_TLS_CERT           same as --tls-cert
  LUCIDOS_TLS_KEY            same as --tls-key
  LUCIDOS_NO_TLS=1           same as --no-tls
  LUCIDOS_NO_PROVIDER_KEYS=1 same as --no-provider-keys
  OPENAI_API_KEY             provider: GPT via OpenAI (exported / baked into the service;
                             a re-run without it keeps the service's value,
                             unless --no-provider-keys)
  VERTEX_PROJECT_ID          provider: Claude/Gemini via Vertex AI
  VERTEX_REGION              optional Vertex region
  --dev-only: LUCIDOS_REPO_URL, LUCIDOS_REF, LUCIDOS_HOME (clone dir),
              LUCIDOS_WORKSPACE, LUCIDOS_DEBUG_BUILD, LUCIDOS_SKIP_DEPS

Service: launchd agent com.lucidos.gateway.<slug> (~/Library/LaunchAgents/) or
systemd --user unit lucidos-gateway-<slug>.service (~/.config/systemd/user/). Logs:
<prefix>/<slug>/logs/ (launchd) or 'journalctl --user -u lucidos-gateway-<slug>'.
Stop + remove with ./uninstall.sh --name <slug> (or ./install.sh --uninstall);
add --purge to also delete data. Both are repo scripts and the runtime lays down
no copy, so a piped install needs uninstall.sh downloaded from the repository.

NOTE: every published GitHub Release carries the per-platform tarballs: CI
attaches them while the release is still a draft, and it is published only once
all four are on it. If a download 404s anyway, use --version <older-version> or
fall back to --dev / --from-tarball <path>.
EOF
}

# ── argument parsing ────────────────────────────────────────────────────────
parse_args() {
    SOURCE_YES=""  # Never take source consent from the environment.
    while [ $# -gt 0 ]; do
        case "$1" in
            --dev|--source)   LUCIDOS_FROM_SOURCE=1; shift ;;
            --yes)            SOURCE_YES=1; shift ;;
            --from-tarball)   [ $# -ge 2 ] || die "--from-tarball requires a path argument"; LUCIDOS_FROM_TARBALL="$2"; shift 2 ;;
            --version)        [ $# -ge 2 ] || die "--version requires an argument";  LUCIDOS_VERSION="$2"; shift 2 ;;
            --base-url)       [ $# -ge 2 ] || die "--base-url requires an argument"; LUCIDOS_RELEASE_BASE_URL="$2"; shift 2 ;;
            --prefix)         [ $# -ge 2 ] || die "--prefix requires an argument";   LUCIDOS_PREFIX="$2"; LUCIDOS_PREFIX_EXPLICIT=1; shift 2 ;;
            --name)           [ $# -ge 2 ] || die "--name requires an argument";     LUCIDOS_INSTANCE="$2"; LUCIDOS_INSTANCE_EXPLICIT=1; shift 2 ;;
            --port)           [ $# -ge 2 ] || die "--port requires an argument";     LUCIDOS_PORT="$2"; LUCIDOS_PORT_EXPLICIT=1; shift 2 ;;
            --bind)           [ $# -ge 2 ] || die "--bind requires an argument";     LUCIDOS_BIND="$2"; shift 2 ;;
            --external-address) [ $# -ge 2 ] || die "--external-address requires an argument"; INSTALL_EXTERNAL_ADDRESS="$2"; shift 2 ;;
            --tls-cert)       [ $# -ge 2 ] || die "--tls-cert requires a path argument"; LUCIDOS_TLS_CERT="$2"; shift 2 ;;
            --tls-key)        [ $# -ge 2 ] || die "--tls-key requires a path argument";  LUCIDOS_TLS_KEY="$2"; shift 2 ;;
            --no-tls)         LUCIDOS_NO_TLS=1; shift ;;
            --no-provider-keys) LUCIDOS_NO_PROVIDER_KEYS=1; shift ;;
            --force)          LUCIDOS_FORCE=1; shift ;;
            --no-launch)      LUCIDOS_NO_LAUNCH=1; shift ;;
            --no-service)     LUCIDOS_NO_SERVICE=1; shift ;;
            --uninstall)      LUCIDOS_UNINSTALL=1; shift ;;
            --list)           LUCIDOS_LIST=1; shift ;;
            --all)            LUCIDOS_ALL=1; shift ;;
            --purge)          LUCIDOS_PURGE=1; shift ;;
            -h|--help)        usage; exit 0 ;;
            *) die "unknown argument: $1  (run 'install.sh --help' for usage)" ;;
        esac
    done
    # These go into the unit, and the service runs in another folder. An unset
    # LUCIDOS_GATEWAY_DATA stays empty: settle_folders resolves it.
    LUCIDOS_PREFIX="$(service_absolute_path "$LUCIDOS_PREFIX")"
    LUCIDOS_GATEWAY_DATA="$(service_absolute_path "$LUCIDOS_GATEWAY_DATA")"
    LUCIDOS_TLS_CERT="$(service_absolute_path "$LUCIDOS_TLS_CERT")"
    LUCIDOS_TLS_KEY="$(service_absolute_path "$LUCIDOS_TLS_KEY")"
}

# ── main ────────────────────────────────────────────────────────────────────
main() {
    parse_args "$@"

    printf '%s%sLucidos installer%s\n' "$C_BOLD" "$C_BLUE" "$C_RESET"

    if [ -n "$LUCIDOS_LIST" ]; then
        dispatch_uninstall   # execs uninstall.sh --list — does not return
    elif [ -n "$LUCIDOS_UNINSTALL" ]; then
        printf '%smode=uninstall prefix=%s purge=%s%s\n\n' \
            "$C_DIM" "$LUCIDOS_PREFIX" "${LUCIDOS_PURGE:+yes}" "$C_RESET"
        dispatch_uninstall   # execs uninstall.sh — does not return
    elif [ -n "$LUCIDOS_FROM_SOURCE" ]; then
        printf '%smode=source repo=%s ref=%s home=%s workspace=%s%s\n\n' \
            "$C_DIM" "$LUCIDOS_REPO_URL" "${LUCIDOS_REF:-<default>}" "$LUCIDOS_HOME" "$LUCIDOS_WORKSPACE" "$C_RESET"
        run_dev_install
    elif [ -n "$LUCIDOS_FROM_TARBALL" ]; then
        settle_folders
        printf '%smode=from-tarball tarball=%s prefix=%s%s\n\n' \
            "$C_DIM" "$LUCIDOS_FROM_TARBALL" "$LUCIDOS_PREFIX" "$C_RESET"
        run_from_tarball_install
    else
        settle_folders
        printf '%smode=download prefix=%s%s\n\n' "$C_DIM" "$LUCIDOS_PREFIX" "$C_RESET"
        run_download_install
    fi
}

main "$@"
