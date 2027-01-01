#!/usr/bin/env bash
#
# uninstall.sh: removes Lucidos instances that install.sh set up.
#
#   curl -fsSL https://lucidos.dev/uninstall.sh | sh   # flags go after `sh -s --`
#
#   ./uninstall.sh                  # remove the sole instance (or list if several)
#   ./uninstall.sh --name test      # remove a named instance
#   ./uninstall.sh --all            # remove every instance
#   ./uninstall.sh --list           # list instances + ports (no changes)
#   ./uninstall.sh --name test --purge   # also delete that instance's data
#   ./uninstall.sh --all --purge         # also delete every instance's data + the shared runtime
#
# What it does, in plain terms:
#
# - Stops the instance's per-user service (launchd LaunchAgent or
#   `systemd --user` unit), then the engines and embedded PostgreSQL it ran.
# - Removes the service's plist or unit file.
# - Keeps your data: it prints exactly what it left in ~/.lucidos. Data is
#   deleted only with --purge.
# - Privileges: never calls sudo.
# - Network: it only talks to the local gateway. A run piped into a shell that
#   is not bash re-fetches this same file once, to run it under bash. No other
#   code is fetched: every helper is inline below, marked with the scripts/lib
#   file it came from. No telemetry is sent.
#
# --purge is IRREVERSIBLE and prompts for nothing. It removes the embedded
# PostgreSQL cluster and the instance's verified managed workspace folders.
# Adopted folders and peer installations are not purge targets. A compatible
# installed gateway must verify ownership, even for legacy directories.
# --all --purge drops the shared runtime only after every instance purges.
#
# Instances are SLUG-KEYED (see scripts/lib/service.sh): each is `<prefix>/<slug>/`
# with a slug-suffixed service id; the runtime at `<prefix>/runtime` is SHARED. It
# cleans BOTH launchd and systemd artifacts that exist, so it works regardless of
# which manager registered the service. `install.sh --uninstall` delegates here.
#
# ── bash re-exec guard (POSIX sh → bash) ─────────────────────────────────────
LUCIDOS_UNINSTALL_SELF_URL="${LUCIDOS_UNINSTALL_SELF_URL:-https://raw.githubusercontent.com/lucidos-dev/lucidos/main/uninstall.sh}"
if [ -z "${BASH_VERSION:-}" ]; then
    if command -v bash >/dev/null 2>&1; then
        if [ -f "$0" ] && [ -r "$0" ]; then
            exec bash "$0" "$@"
        else
            _lucidos_payload="$(curl -fsSL "$LUCIDOS_UNINSTALL_SELF_URL")" || _lucidos_payload=""
            if [ -z "$_lucidos_payload" ]; then
                echo "ERROR: could not re-fetch the uninstaller from $LUCIDOS_UNINSTALL_SELF_URL to run it under bash." >&2
                echo "       Re-run explicitly under bash:  curl -fsSL $LUCIDOS_UNINSTALL_SELF_URL | bash" >&2
                exit 1
            fi
            # Shebang sniff before the payload reaches bash: a soft-404 origin returns its
            # landing page at status 200, so neither the curl nor the non-empty
            # test above can tell HTML from shell. Mirrors install.sh's guard.
            # POSIX sh only, like the rest of this block.
            case "$_lucidos_payload" in
                '#!'*) : ;;
                *)
                    echo "ERROR: $LUCIDOS_UNINSTALL_SELF_URL did not return a shell script." >&2
                    echo "       The origin likely served its 404/SPA fallback page with a 200 status." >&2
                    echo "       Download uninstall.sh from the repository and run it directly." >&2
                    exit 1 ;;
            esac
            # On stdin, never as a `bash -c` argument: Linux caps one at 128 KiB.
            exec bash -s -- "$@" <<LUCIDOS_PAYLOAD
$_lucidos_payload
LUCIDOS_PAYLOAD
        fi
    else
        echo "ERROR: this uninstaller requires bash, which was not found on PATH." >&2
        exit 1
    fi
fi

set -euo pipefail

# ── configuration (all overridable via environment) ─────────────────────────
LUCIDOS_PREFIX="${LUCIDOS_PREFIX:-$HOME/.lucidos}"            # install prefix used at install time
LUCIDOS_INSTANCE="${LUCIDOS_INSTANCE:-}"                     # target instance slug (--name); empty = the sole instance, or list if several
LUCIDOS_GATEWAY_DATA="${LUCIDOS_GATEWAY_DATA:-}"            # with --name: the instance's data folder; empty = the one in its unit, else <prefix>/<slug>
LUCIDOS_ALL="${LUCIDOS_ALL:-}"                              # set to 1 (or --all) to act on every instance
LUCIDOS_LIST="${LUCIDOS_LIST:-}"                            # set to 1 (or --list) to just list instances
LUCIDOS_PURGE="${LUCIDOS_PURGE:-}"                          # set to 1 (or --purge) to delete data (with --all, also the shared runtime)

# ── output helpers (match install.sh) ────────────────────────────────────────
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

# ── helper libraries, inlined ───────────────────────────────────────────────
# Everything this uninstaller runs is in this file: a piped run fetches no code.
# Each block is a copy of a lib install.sh also inlines, written by
# scripts/sync-installer-libs.sh. Edit the lib, never the block.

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

# uninstall_command <env-assignment> <flags>: a line the user can paste.
uninstall_command() {
    printf 'curl -fsSL %s | %ssh -s -- %s' "$LUCIDOS_UNINSTALL_SELF_URL" "${1:+$1 }" "$2"
}

# purge_command <slug> <data>: the command that purges a folder outside the
# prefix, which has to be named.
purge_command() {
    uninstall_command "LUCIDOS_GATEWAY_DATA=$(printf '%q' "$2")" \
        "--name $1 --prefix $(printf '%q' "$LUCIDOS_PREFIX") --purge"
}

is_custom_folder() {   # <slug> <data>
    ! service_same_dir "$2" "$(service_instance_data_dir "${LUCIDOS_PREFIX:?}" "$1")"
}

# locate_instance <slug>: where this run's instance <slug> is. Sets
#   INST_DATA      its data folder, "" when that is unknown
#   INST_PREFIX    the prefix whose runtime it uses
#   INST_NO_UNIT   non-empty: its folder has no service here. The unit of that
#                  name, if any, is another instance's and stays.
#   INST_SHARED    another instance whose service uses the same folder
#   INST_PROBLEM   why this run must not act on it, "" when it may
# The unit is the record. LUCIDOS_GATEWAY_DATA with --name picks a folder, and
# the unit goes with it only when it serves that folder.
locate_instance() {
    local slug="$1" xdg="${XDG_CONFIG_HOME:-}" home_data named="" has_unit=""
    # `:?` because --prefix accepts an empty argument, and --purge deletes the
    # folder derived from it.
    home_data="$(service_instance_data_dir "${LUCIDOS_PREFIX:?}" "$slug")"
    [ -z "$LUCIDOS_INSTANCE" ] || [ -n "$LUCIDOS_ALL" ] || named="$LUCIDOS_GATEWAY_DATA"
    INST_DATA="${named:-$home_data}" INST_PREFIX="$LUCIDOS_PREFIX" INST_NO_UNIT="" INST_SHARED="" INST_PROBLEM=""

    if service_read_instance_unit "$HOME" "$xdg" "$slug"; then
        has_unit=1
        if ! service_unit_belongs "$LUCIDOS_PREFIX" "$slug" && [ -n "$SERVICE_UNIT_DATA$SERVICE_UNIT_PREFIX" ]; then
            if [ -n "$SERVICE_UNIT_PREFIX_BAD" ]; then
                INST_PROBLEM="$SERVICE_UNIT_FILE $SERVICE_UNIT_PREFIX_BAD, so its install prefix is unknown.
       Re-run the installer with --name $slug --prefix <its prefix>, then uninstall."
            elif service_same_dir "$SERVICE_UNIT_DATA" "$INST_DATA" \
                || { [ -z "$named" ] && [ ! -f "$(service_instance_port_file "$home_data")" ]; }; then
                INST_PROBLEM="Instance '$slug' is installed under ${SERVICE_UNIT_PREFIX:-another prefix}, not $LUCIDOS_PREFIX. Run:
         $(uninstall_command '' "--name $slug --prefix $(printf '%q' "$SERVICE_UNIT_PREFIX")")"
            else
                INST_NO_UNIT=1
            fi
        elif [ -n "$SERVICE_UNIT_DATA_BAD" ]; then
            if [ -z "$named" ]; then
                INST_DATA=""
                INST_PROBLEM="$SERVICE_UNIT_FILE $SERVICE_UNIT_DATA_BAD.
       Name the folder this instance's data is in, with --name $slug:
         LUCIDOS_GATEWAY_DATA=<folder>"
            fi
        elif [ -z "$named" ]; then
            INST_DATA="${SERVICE_UNIT_DATA:-$home_data}"
        elif [ -n "$SERVICE_UNIT_DATA" ] && ! service_same_dir "$SERVICE_UNIT_DATA" "$named"; then
            INST_NO_UNIT=1
            # Without --purge there would be nothing to do, silently.
            [ -n "$LUCIDOS_PURGE" ] || INST_PROBLEM="LUCIDOS_GATEWAY_DATA is $named, but instance '$slug' uses $SERVICE_UNIT_DATA.
       Unset LUCIDOS_GATEWAY_DATA to uninstall that instance."
        fi
        [ -n "$INST_NO_UNIT" ] || INST_PREFIX="${SERVICE_UNIT_PREFIX:-$LUCIDOS_PREFIX}"
    fi
    [ -z "$INST_PROBLEM" ] || return 0

    INST_SHARED="$(service_folder_owner "$HOME" "$xdg" "$INST_DATA" "$slug")"
    if [ -n "$INST_SHARED" ] && { [ -z "$has_unit" ] || [ -n "$INST_NO_UNIT" ]; }; then
        INST_PROBLEM="The folder $INST_DATA belongs to instance '$INST_SHARED'. Use --name $INST_SHARED."
    fi
}

# check_targets: refuse the whole run, before its first change, when any target
# is one it must not act on.
check_targets() {
    local slug manager path custom="" removed=" "
    for slug in "${TARGETS[@]}"; do
        locate_instance "$slug"
        [ -z "$INST_PROBLEM" ] || die "$INST_PROBLEM
       Nothing was changed."
        [ -n "$LUCIDOS_PURGE" ] || continue
        [ -n "$INST_NO_UNIT" ] || removed="$removed$slug "
        [ -z "$INST_SHARED" ] || die "The services of '$slug' and '$INST_SHARED' both use $INST_DATA. Nothing was changed.
       Remove one of them without --purge first, then purge the other."
        if is_custom_folder "$slug" "$INST_DATA" && ! service_same_dir "$LUCIDOS_GATEWAY_DATA" "$INST_DATA"; then
            custom="$custom
         $(purge_command "$slug" "$INST_DATA")"
        fi
    done
    [ -z "$custom" ] || die "--purge deletes a data folder outside the prefix only when you name it.
       Nothing was changed. Check what the folder holds, then run:$custom"

    # The gateway refuses a purge while it cannot see a peer's folder. Say so
    # before the service is gone.
    [ -n "$LUCIDOS_PURGE" ] || return 0
    while read -r manager slug path; do
        [ -n "$path" ] || continue
        case "$removed" in *" $slug "*) continue ;; esac
        service_read_unit "$manager" "$path"
        [ -n "$SERVICE_UNIT_DATA" ] || die "$path ${SERVICE_UNIT_DATA_BAD:-names no data folder}.
       Its data could be in the folder to purge. Nothing was changed.
       Repair that unit: re-run the installer with --name $slug and LUCIDOS_GATEWAY_DATA=<its folder>."
    done <<EOF
$(service_unit_files "$HOME" "${XDG_CONFIG_HOME:-}")
EOF
}

# instance_status <slug> — a short "(launchd loaded)" / "(systemd active)" /
# "(stopped)" label for --list.
instance_status() {
    local slug="$1"
    if have launchctl; then
        if service_launchd_is_loaded "$(id -u)" "$(service_launchd_label "$slug")"; then
            printf '(launchd loaded)'; return 0
        fi
        # Same unknown-is-not-a-no rule remove_instance applies. A shell with no
        # console session cannot see gui/<uid>, and calling that "(stopped)" is
        # the reading a user takes before deciding to --purge.
        if ! service_launchd_domain_reachable "$(id -u)"; then
            printf '(unknown: launchd domain unreachable)'; return 0
        fi
    fi
    if have systemctl && systemctl --user show-environment >/dev/null 2>&1 \
        && service_systemd_is_active "$(service_systemd_unit_name "$slug")"; then
        printf '(systemd active)'; return 0
    fi
    printf '(stopped)'
}

# ── list ─────────────────────────────────────────────────────────────────────
do_list() {
    local slug port status any=0
    step "Installed Lucidos instances ($LUCIDOS_PREFIX)"
    while IFS= read -r slug; do
        [ -n "$slug" ] || continue
        any=1
        locate_instance "$slug"
        port="$(tr -d '[:space:]' < "$(service_instance_port_file "$INST_DATA")" 2>/dev/null || true)"
        if [ -n "$INST_NO_UNIT" ]; then status="(data only, no service)"; else status="$(instance_status "$slug")"; fi
        info "$(printf '%-16s port %-6s %s  %s' "$slug" "${port:-?}" "$status" "${INST_DATA:-(data folder unknown)}")"
        if [ -z "$INST_DATA" ]; then warn "$INST_PROBLEM"; fi
    done <<EOF
$(service_list_instance_names "$LUCIDOS_PREFIX" "$HOME" "${XDG_CONFIG_HOME:-}")
EOF
    [ "$any" = "1" ] || info "(none)"
    # A listing that names only this vehicle is what lets somebody conclude
    # Lucidos is not installed while an app bundle serves port 5252.
    report_desktop_app
}

# ── remove one instance ──────────────────────────────────────────────────────
remove_instance() {
    # service_stopped=0 means "a service we could NOT stop is still registered".
    # Both managers can reach that state (a launchd job that will not leave the
    # domain, an unreachable systemd user bus), and it gates the same two things
    # below: we do not kill engines a live gateway would just respawn, and we do
    # not purge data it is still writing to.
    local slug="$1" data runtime_root removed=0 service_stopped=1
    locate_instance "$slug"
    [ -z "$INST_PROBLEM" ] || die "$INST_PROBLEM"
    data="$INST_DATA"
    runtime_root="$(service_runtime_root "$INST_PREFIX")"
    step "Removing instance '$slug'"
    if [ -n "$INST_NO_UNIT" ]; then info "The service of that name uses another folder, so it stays. This is only the data in $data."; fi

    # launchd (macOS) — bootout + remove its plist, if present.
    if [ -z "$INST_NO_UNIT" ] && have launchctl; then
        local label plist uid
        label="$(service_launchd_label "$slug")"
        plist="$(service_launchd_plist_path "$HOME" "$slug")"
        uid="$(id -u)"
        if ! service_launchd_domain_reachable "$uid" && [ -f "$plist" ]; then
            # Unknown, never a "no". A shell with no console session cannot see
            # gui/<uid>, and `service_launchd_is_loaded` answers non-zero for
            # that exactly as it does for "not loaded". Taking the second
            # reading would report a live KeepAlive gateway as stopped and let
            # the purge below delete the data dir it is still writing to.
            warn "launchd domain gui/$uid is unreachable, so whether $label is running is unknown."
            info "If it is, stop it from a login session:  launchctl bootout gui/$uid/$label"
            service_stopped=0
        elif service_launchd_is_loaded "$uid" "$label"; then
            # service_launchd_unload only succeeds once the job has actually left
            # the domain, so this "Stopped" is a fact rather than a hope. On
            # failure it leaves the launchctl diagnosis in SERVICE_LAUNCHD_ERR;
            # say so, because the agent carries KeepAlive and a gateway that is
            # still bootstrapped will keep respawning until the user logs out.
            if service_launchd_unload "$uid" "$label"; then
                ok "Stopped launchd agent $label"
            else
                warn "launchd agent $label is ${SERVICE_LAUNCHD_ERR:-still loaded}"
                info "It carries KeepAlive, so it will keep restarting until you log out."
                info "Stop it by hand with:  launchctl bootout gui/$uid/$label"
                service_stopped=0
            fi
            removed=1
        fi
        if [ -f "$plist" ]; then
            if rm -f "$plist"; then ok "Removed $plist"; else warn "Could not remove $plist"; fi
            removed=1
        fi
    fi

    # systemd --user (Linux) — disable + remove its unit, if present. The unit
    # FILE is removed even when the user D-Bus session is unreachable (common
    # over bare ssh: no XDG_RUNTIME_DIR/bus) — otherwise an "uninstalled"
    # service resurrects at the next boot. Only the stop/disable calls need the
    # bus; they stay best-effort behind the probe.
    local bus_ok=0
    if [ -z "$INST_NO_UNIT" ] && have systemctl && systemctl --user show-environment >/dev/null 2>&1; then
        bus_ok=1
    fi
    local unit_name unit_path
    unit_name="$(service_systemd_unit_name "$slug")"
    unit_path="$(service_systemd_unit_path "$HOME" "$slug" "${XDG_CONFIG_HOME:-}")"
    if [ "$bus_ok" = "1" ]; then
        if service_systemd_is_active "$unit_name" || [ -f "$unit_path" ]; then
            # `service_systemd_unload` swallows systemctl's status and can only
            # return 0, so it is no evidence. Observe the unit afterwards, the
            # way the launchd half observes its domain: a unit that outlives
            # `disable --now` is still running, and the purge below must not
            # delete the data dir underneath it.
            service_systemd_unload "$unit_name"
            if service_systemd_is_active "$unit_name"; then
                warn "$unit_name is still active after disable --now."
                info "Stop it by hand with:  systemctl --user stop $unit_name"
                service_stopped=0
            else
                ok "Stopped + disabled $unit_name"
            fi
            removed=1
        fi
    elif [ -z "$INST_NO_UNIT" ] && [ -f "$unit_path" ]; then
        # Can't reach the user manager, so a running gateway can't be stopped
        # from here — and killing its engines would only make it respawn them.
        warn "systemd --user session unreachable — cannot stop a running $unit_name from this shell."
        info "If it is running, stop it from a login session:  systemctl --user stop $unit_name"
        service_stopped=0
    fi
    if [ -z "$INST_NO_UNIT" ] && [ -f "$unit_path" ]; then
        if rm -f "$unit_path"; then ok "Removed $unit_path"; else warn "Could not remove $unit_path"; fi
        [ "$bus_ok" = "1" ] && { systemctl --user daemon-reload >/dev/null 2>&1 || true; }
        removed=1
    fi

    if [ -n "$INST_SHARED" ]; then
        info "Left the engines and Postgres running: instance '$INST_SHARED' uses the same folder."
    elif [ "$service_stopped" = "1" ] && { [ "$removed" = "1" ] || service_install_has_managed_workspaces "$data"; }; then
        if service_stop_embedded_runtime "$data" "$runtime_root"; then
            ok "Stopped instance '$slug' embedded runtime"
        else
            warn "Could not confirm that instance '$slug' stopped."
            service_stopped=0
            [ -z "$LUCIDOS_PURGE" ] || PURGE_FAILED=1
        fi
    elif [ "$removed" = "1" ]; then
        # A service we could not stop is still registered, and it would respawn
        # anything we kill, so leave its processes alone. The removed plist/unit
        # file stops it from coming back after the next logout/reboot.
        info "Left the possibly-running gateway + engines alone; they stop at next logout/reboot."
    else
        info "Instance '$slug' had no registered service (nothing to stop)."
    fi

    # Data: keep unless --purge, and REFUSE the purge while a service we could
    # not stop is still registered. Its gateway is alive, so deleting the data
    # dir would race a live Postgres and the still-registered agent would just
    # re-create a half-state at the same path, which makes "purged" a lie. The
    # destructive half is the one to skip, so this fails safe and says how to
    # finish the job.
    [ "$service_stopped" = "1" ] || LIVE_SERVICE_LEFT=1
    local purge="$LUCIDOS_PURGE"
    if [ -n "$purge" ] && [ "$service_stopped" != "1" ]; then
        warn "NOT deleting the data for '$slug': its service has not been confirmed stopped."
        info "Stop it as described above, then run:"
        info "  $(purge_command "$slug" "$data")"
        purge=""
    fi
    if [ -n "$purge" ]; then
        if service_purge_install_data "$data" "$runtime_root"; then
            ok "Deleted the data for '$slug'"
            return 0
        fi
        warn "Purge of '$slug' did not complete. Kept its runtime so you can retry."
        PURGE_FAILED=1
    fi
    KEPT_DATA="$KEPT_DATA$data
"
    if [ -z "$INST_SHARED" ] && is_custom_folder "$slug" "$data"; then
        KEPT_CUSTOM="$KEPT_CUSTOM$(purge_command "$slug" "$data")
"
    fi
}

# ── resolve which instances to act on ────────────────────────────────────────
# Sets the TARGETS array (slugs). --all → every instance; --name → that one; bare
# → the sole instance, or a refusal listing the choices when several exist.
TARGETS=()
resolve_targets() {
    local -a all=()
    local slug
    while IFS= read -r slug; do
        [ -n "$slug" ] && all+=("$slug")
    done <<EOF
$(service_list_instance_names "$LUCIDOS_PREFIX" "$HOME" "${XDG_CONFIG_HOME:-}")
EOF

    if [ -n "$LUCIDOS_ALL" ]; then
        # Guard the empty case: under stock macOS bash 3.2 + `set -u`,
        # `TARGETS=("${all[@]}")` on an EMPTY array errors "all[@]: unbound
        # variable". `${#all[@]}` (count) is safe; only the value expansion is not.
        if [ "${#all[@]}" -gt 0 ]; then TARGETS=("${all[@]}"); fi
        return 0
    fi
    if [ -n "$LUCIDOS_INSTANCE" ]; then
        service_is_instance_name "$LUCIDOS_INSTANCE" \
            || die "--name must be a valid instance slug (got '$LUCIDOS_INSTANCE')."
        TARGETS=("$LUCIDOS_INSTANCE")
        return 0
    fi
    case "${#all[@]}" in
        0) TARGETS=() ;;
        1) TARGETS=("${all[0]}") ;;
        *) die "Several instances are installed: ${all[*]}.
       Pass --name <slug> to remove one, or --all to remove every instance.
       (Run with --list to see them + their ports.)" ;;
    esac
}

# ── the uninstall flow ───────────────────────────────────────────────────────
KEPT_DATA=""
KEPT_CUSTOM=""   # purge commands for the kept folders outside the prefix
PURGE_FAILED=""
# Set by remove_instance when it could not stop a still-registered service. That
# instance's gateway is alive, which makes two later steps unsafe or untrue: the
# SHARED runtime must not be deleted out from under a running process, and the
# closing banner must not claim a purge that was refused.
LIVE_SERVICE_LEFT=""
run_uninstall() {

    if [ -n "$LUCIDOS_LIST" ]; then
        do_list
        return 0
    fi

    resolve_targets
    if [ "${#TARGETS[@]}" -eq 0 ]; then
        info "No Lucidos instances are installed under $LUCIDOS_PREFIX (nothing to remove)."
        # The case where the report matters most: nothing of OURS is here, and
        # a bundle may still be answering. Silence reads as "Lucidos is gone".
        report_kept_runtime
        report_desktop_app
        return 0
    fi
    check_targets

    local slug
    for slug in "${TARGETS[@]}"; do
        remove_instance "$slug"
    done

    # --all --purge also removes the SHARED runtime, but only once nothing is
    # still running out of it: a gateway we could not stop is executing those
    # binaries, and launchd would try to respawn it from a path we just deleted.
    if [ -n "$LUCIDOS_ALL" ] && [ -n "$LUCIDOS_PURGE" ]; then
        # `:?` because --prefix accepts an empty argument, and this path is
        # rm -rf'd below.
        local runtime="${LUCIDOS_PREFIX:?}/runtime"
        if [ -n "$LIVE_SERVICE_LEFT" ] || [ -n "$PURGE_FAILED" ]; then
            warn "NOT deleting the shared runtime $runtime: some data could not be purged."
        elif runtime_has_a_service; then
            warn "NOT deleting the shared runtime $runtime: instance '$RUNTIME_USER' may still run from it."
        elif [ -e "$runtime" ]; then
            forget_local_certificate "$runtime/current"
            if rm -rf "$runtime"; then
                ok "Deleted the shared runtime $runtime"
                lucidos_forget_install "$LUCIDOS_PREFIX" \
                    || warn "Could not remove the install record of $LUCIDOS_PREFIX"
            else
                warn "Could not delete $runtime"
                PURGE_FAILED=1
            fi
        fi
    fi

    print_summary
    [ -z "$PURGE_FAILED" ]
}

# runtime_has_a_service: true if a unit still runs from this prefix, or may.
# Names it in RUNTIME_USER.
runtime_has_a_service() {
    local manager path
    while read -r manager RUNTIME_USER path; do
        [ -n "$path" ] || continue
        service_read_unit "$manager" "$path"
        if [ -n "$SERVICE_UNIT_PREFIX_BAD" ] || service_same_dir "$SERVICE_UNIT_PREFIX" "$LUCIDOS_PREFIX"; then
            return 0
        fi
    done <<EOF
$(service_unit_files "$HOME" "${XDG_CONFIG_HOME:-}")
EOF
    return 1
}

# report_kept_runtime: a full purge that found no instance keeps the runtime.
# Nothing records a data folder kept outside the prefix once its unit is gone,
# and purging that folder needs this runtime.
report_kept_runtime() {
    local runtime="${LUCIDOS_PREFIX:?}/runtime" cli
    [ -n "$LUCIDOS_ALL" ] && [ -n "$LUCIDOS_PURGE" ] && [ -e "$runtime" ] || return 0
    cli="$(service_runtime_cli "$runtime/current")"
    warn "Kept the shared runtime $runtime. Purging a data folder outside the prefix needs it."
    info "If you kept no such folder, remove the runtime and its local certificate:"
    [ ! -x "$cli" ] || info "  $(printf '%q' "$cli") tls forget"
    info "  rm -rf $(printf '%q' "$runtime")"
}

# forget_local_certificate <runtime-root>: remove the loopback CA and its trust,
# through the runtime's own CLI, before the runtime goes. The CA is per user, so
# it stays while the macOS .app is installed, or while any gateway still runs
# after this prefix's services stopped: another prefix or a source checkout
# serves with it. Warn, never die, like every other step after the services
# stopped.
forget_local_certificate() {
    local cli
    cli="$(service_runtime_cli "$1")"
    [ -x "$cli" ] || return 0
    if [ -n "$(service_desktop_app_present "$HOME")" ]; then
        info "Kept the local certificate: the Lucidos app on this Mac still uses it."
        return 0
    fi
    if another_gateway_may_run; then
        info "Kept the local certificate: another Lucidos gateway for this user may still use it."
        info "Once no gateway runs, remove it with: $cli tls forget"
        return 0
    fi
    if "$cli" tls forget; then
        ok "Removed the local certificate and its trust"
        info "Another Lucidos install for this user makes a new one at its next start. Run its 'lucidos tls trust' then."
    else
        warn "Could not remove the local certificate. Run: $cli tls forget"
    fi
}

# another_gateway_may_run: true while a lucidos-gateway process of this user
# runs. Also true when pgrep is missing or fails, since an unknown keeps the CA.
another_gateway_may_run() {
    have pgrep || return 0
    pgrep -x -u "$(id -u)" lucidos-gateway >/dev/null 2>&1
    [ $? -ne 1 ]
}

# The macOS .app, if this machine also has one. It is a DIFFERENT install with
# its own gateway, its own data and its own launch agents, and nothing here can
# remove it. An uninstaller that finishes silently over a second engine is how
# a tester came to reinstall the newest DMG three times while an old install.sh
# gateway kept answering. Report it; never touch it.
report_desktop_app() {
    local line
    local -a found=()
    # An ARRAY, never word-splitting: one of these paths is
    # "Library/Application Support/...", which a split would report as two
    # directories that do not exist. Unlike install.sh's sibling check, the
    # report below prints the paths, so the contents are genuinely needed here.
    #
    # A HERE-DOC feeds the loop, the same idiom service_desktop_app_present
    # itself uses. macOS /bin/sh IS bash 3.2, so the re-exec guard at the top of
    # this file deliberately does not fire, and bash 3.2 as sh rejects both
    # `mapfile` and the `< <(…)` this used to be. A pipe is no answer either: it
    # would run the loop in a subshell and throw the array away. Command
    # substitution drops trailing newlines, so an absent bundle arrives as one
    # blank line, which the -n guard is there to absorb.
    while IFS= read -r line; do
        if [ -n "$line" ]; then found+=("$line"); fi
    done <<EOF
$(service_desktop_app_present "$HOME")
EOF
    [ "${#found[@]}" -gt 0 ] || return 0
    printf '\n'
    service_desktop_app_report "${found[@]}" | while IFS= read -r line; do
        warn "$line"
    done
}

print_summary() {
    if [ -n "$KEPT_DATA" ]; then
        printf '\n'
        if [ -n "$LUCIDOS_PURGE" ]; then
            info "Did NOT delete this data in full:"
        else
            info "Left your data in place (re-run with --purge to delete it):"
        fi
        printf '%s' "$KEPT_DATA" | while IFS= read -r d; do
            [ -n "$d" ] && info "  $d"
        done
        [ -n "$LUCIDOS_ALL" ] && info "  $LUCIDOS_PREFIX/runtime  (shared runtime)"
    fi
    if [ -n "$KEPT_CUSTOM" ]; then
        printf '\n'
        warn "Nothing remembers a data folder outside the prefix now. To reinstall over it,"
        warn "run the installer with the same LUCIDOS_GATEWAY_DATA=<folder>. To delete it,"
        warn "run this before any '--all --purge', which removes the runtime it needs:"
        printf '%s' "$KEPT_CUSTOM" | while IFS= read -r d; do info "  $d"; done
    fi
    report_desktop_app
    printf '\n%s========================================%s\n' "$C_GREEN" "$C_RESET"
    if [ -n "$LUCIDOS_PURGE" ] && [ -z "$KEPT_DATA" ] && [ -z "$PURGE_FAILED" ]; then
        printf '%s  Lucidos uninstalled + purged ✓%s\n' "$C_BOLD" "$C_RESET"
    elif [ -n "$LUCIDOS_PURGE" ]; then
        printf '%s  Lucidos service removed; some data kept%s\n' "$C_BOLD" "$C_RESET"
    else
        printf '%s  Lucidos service removed ✓%s\n' "$C_BOLD" "$C_RESET"
    fi
    printf '%s========================================%s\n\n' "$C_GREEN" "$C_RESET"
}

# ── help ─────────────────────────────────────────────────────────────────────
usage() {
    cat <<EOF
Lucidos uninstaller

Usage:
  ./uninstall.sh                  remove the sole instance (or list if several); KEEP data
  ./uninstall.sh --name SLUG      remove a named instance
  ./uninstall.sh --all            remove every instance
  ./uninstall.sh --list           list instances + ports (no changes)
  ./uninstall.sh --name SLUG --purge   also delete that instance's data
  ./uninstall.sh --all --purge         also delete all data + the shared runtime
  curl -fsSL <url>/uninstall.sh | sh

Instances are slug-keyed: each lives at <prefix>/<slug>/ with a service id
com.lucidos.gateway.<slug> (launchd) / lucidos-gateway-<slug>.service (systemd);
the runtime at <prefix>/runtime is SHARED. This stops + removes the service,
gracefully stops the engines + embedded Postgres, and — unless --purge — leaves
your data on disk and prints where it is.

Flags:
  --name SLUG    target instance (default: the sole instance, else refuse + list)
  --all          act on every instance
  --list         list installed instances + ports, then exit
  --prefix DIR   install prefix (default: \$HOME/.lucidos)
  --purge        also delete the instance data (with --all, also the shared runtime)
  -h, --help     this help

--purge is IRREVERSIBLE and asks for no confirmation. It removes the instance's
PostgreSQL cluster (threads, memory and settings) and its verified managed
workspace folders. Managed folders usually live in ~/.lucidos/workspaces/;
legacy folders may still live under the instance's data directory. Purge does
not delete adopted folders or another install's workspace files. Upgrade the
installed runtime first if it cannot verify ownership. A bare run still stops
and removes the service but keeps your data. Use --list to inspect without changes.
A data folder outside the prefix is deleted only when LUCIDOS_GATEWAY_DATA names
it. Without that, --purge changes nothing and prints the command to run.

Environment variables:
  LUCIDOS_PREFIX         same as --prefix
  LUCIDOS_INSTANCE       same as --name
  LUCIDOS_GATEWAY_DATA   with --name: the instance's data folder. Needed only to
                         purge a folder outside the prefix, or one whose service
                         is already gone
  LUCIDOS_ALL=1          same as --all
  LUCIDOS_PURGE=1        same as --purge
EOF
}

# ── argument parsing ────────────────────────────────────────────────────────
parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --name)     [ $# -ge 2 ] || die "--name requires an argument"; LUCIDOS_INSTANCE="$2"; shift 2 ;;
            --prefix)   [ $# -ge 2 ] || die "--prefix requires an argument"; LUCIDOS_PREFIX="$2"; shift 2 ;;
            --all)      LUCIDOS_ALL=1; shift ;;
            --list)     LUCIDOS_LIST=1; shift ;;
            --purge)    LUCIDOS_PURGE=1; shift ;;
            -h|--help)  usage; exit 0 ;;
            *) die "unknown argument: $1  (run 'uninstall.sh --help' for usage)" ;;
        esac
    done
    LUCIDOS_PREFIX="$(service_absolute_path "$LUCIDOS_PREFIX")"
    LUCIDOS_GATEWAY_DATA="$(service_absolute_path "$LUCIDOS_GATEWAY_DATA")"
}

# ── main ────────────────────────────────────────────────────────────────────
main() {
    parse_args "$@"
    printf '%s%sLucidos uninstaller%s\n' "$C_BOLD" "$C_BLUE" "$C_RESET"
    printf '%smode=uninstall prefix=%s name=%s all=%s purge=%s%s\n\n' \
        "$C_DIM" "$LUCIDOS_PREFIX" "${LUCIDOS_INSTANCE:-<auto>}" "${LUCIDOS_ALL:+yes}" "${LUCIDOS_PURGE:+yes}" "$C_RESET"
    run_uninstall
}

main "$@"
