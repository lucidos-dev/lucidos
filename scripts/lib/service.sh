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
