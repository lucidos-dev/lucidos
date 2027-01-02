#!/usr/bin/env bash
# Tests for scripts/lib/service.sh + install.sh/uninstall.sh service wiring (step 4
# of docs/plans/2026-06-30-installer-step4-service-mode.md). SLUG-KEYED instances.
# Two halves, same offline style as install_test.sh / stage_runtime_test.sh:
#   • PURE helpers — sourced + asserted directly (identity, validation, paths, env
#     pairs, plist/unit templating, manager DECISION, compose decision, command-arg
#     builders, port candidates, uninstall paths) + an offline FS test of
#     service_list_instance_names. No launchctl/systemd/network.
#   • INTEGRATION — install.sh / uninstall.sh invoked as subprocesses that NEVER
#     touch real launchd/systemd: foreground paths (--no-service, faked no-manager
#     degrade), a register-wiring test with a FAKE launchctl + a 1s health timeout,
#     and uninstall (--list / --name / --all / --purge) with fake managers. All
#     network-free, and all data pinned into temp dirs (the suite runs inside a live
#     workspace whose ambient LUCIDOS_GATEWAY_DATA points at the REAL gateway dir).
#   • EFFECTFUL launchd wrappers, the one place this suite calls an effectful
#     helper directly, still only ever reaching the stateful fake launchctl below.
#     Their contract is a TIMING one (bootout is async), so nothing pure can pin
#     it. See make_fakebin and the section near the uninstall tests.
# Run: ./scripts/lib/service_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
INSTALL="$PROJECT_DIR/install.sh"
UNINSTALL="$PROJECT_DIR/uninstall.sh"

# Sandbox every remote-access env-as-flag input: install.sh reads LUCIDOS_BIND
# as the --bind default, so an ambient value would flip the no-bind tests. The
# TLS twins (LUCIDOS_TLS_CERT/KEY) are pinned to EMPTY-exported just below.
unset LUCIDOS_BIND

# shellcheck source=scripts/lib/service.sh
source "$SCRIPT_DIR/service.sh"
# shellcheck source=scripts/lib/storage_root.sh
source "$SCRIPT_DIR/storage_root.sh"
# shellcheck source=scripts/lib/loopback_curl.sh
source "$SCRIPT_DIR/loopback_curl.sh"
# shellcheck source=scripts/lib/release_staging.sh
source "$SCRIPT_DIR/release_staging.sh"
# shellcheck source=scripts/lib/headless_tarball.sh
source "$SCRIPT_DIR/headless_tarball.sh"
# shellcheck source=scripts/lib/stage_runtime.sh
source "$SCRIPT_DIR/stage_runtime.sh"

# install.sh records each install in the private subtree. Never the real one here.
LUCIDOS_PRIVATE_DIR="$(mktemp -d)/private"
export LUCIDOS_PRIVATE_DIR

PASS=0
FAIL=0
fail() { echo "  FAIL: $*"; FAIL=$((FAIL+1)); }
pass() { echo "  ok:   $*"; PASS=$((PASS+1)); }
has()  { case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac; }

# Pin the ambient TLS env to empty for every install.sh subprocess below: the
# suite runs inside a live dev workspace whose engine carries LUCIDOS_TLS_CERT/
# LUCIDOS_TLS_KEY (dev serves https), and install.sh reads those env vars as the
# --tls-cert/--tls-key defaults — ambient leakage would silently flip the no-TLS
# tests to the TLS path. Explicit flags in the TLS tests override these.
export LUCIDOS_TLS_CERT='' LUCIDOS_TLS_KEY=''

VERSION="0.14.0"
TRIPLE="$(stage_runtime_host_triple)"
STEM="lucidos-$VERSION-$TRIPLE"
NAMES=(lucidos-engine lucidos-gateway lucidos frontend postgres sdk)

# A fake runtime tree; the "gateway" just prints + exits 0 so a FOREGROUND
# `exec gateway` returns cleanly (no real server, no hang).
new_resources() {
    local dir; dir="$(mktemp -d)"
    printf 'engine\n'  > "$dir/lucidos-engine"
    printf '#!/bin/sh\necho gateway\n' > "$dir/lucidos-gateway"
    printf 'cli\n'     > "$dir/lucidos"
    chmod +x "$dir/lucidos-engine" "$dir/lucidos-gateway" "$dir/lucidos"
    mkdir -p "$dir/frontend" && printf '<html>\n' > "$dir/frontend/index.html"
    mkdir -p "$dir/sdk"      && printf 'sdk\n'     > "$dir/sdk/sdk.js"
    mkdir -p "$dir/postgres/bin" "$dir/postgres/lib"
    printf 'postgres\n' > "$dir/postgres/bin/postgres"; chmod +x "$dir/postgres/bin/postgres"
    printf 'libpq\n'    > "$dir/postgres/lib/libpq.5"
    printf '%s' "$dir"
}
new_release_dir() {
    local res out
    res="$(new_resources)"; out="$(mktemp -d)"
    headless_tarball_emit "$res" "$out" "$VERSION" "$TRIPLE" "${NAMES[@]}" >/dev/null \
        || { echo "ERROR: could not build fake tarball" >&2; return 1; }
    rm -rf "$res"
    printf '%s' "$out"
}

# make_fakebin [uname-os] [initially-loaded] [linger]: a PATH dir with a STATEFUL
# fake launchctl, a fake systemctl (always fails, so the systemd --user branch is
# skipped on any host), and (optional) a uname shim.
#
# The launchctl fake MODELS launchd instead of returning a fixed exit code,
# because the bug class this suite has to catch is a TIMING one: the real
# `launchctl bootout` returns 0 as soon as launchd ACCEPTS the request, and the
# job stays visible to `launchctl print` until the teardown finishes (~5s for the
# gateway, which ignores SIGTERM, so launchd has to wait out ExitTimeOut and
# SIGKILL it). A fake whose `print` always answered the same way cannot tell a
# correct unload from one that reports success over a still-bootstrapped job,
# which is exactly how that shipped. So here: `bootstrap`/`load` load the job,
# `bootout`/`remove` schedule an ASYNC unload that only takes effect after
# <linger> further `print` calls, and `print` observes. State and an ordered call
# log are kept per LABEL under the fake's own dir.
#
#   $2  0 = every label starts out already bootstrapped, 1 = not bootstrapped.
#       Same meaning the old launchctl-print-rc parameter carried.
#   $3  how many further `print` calls a booted-out job stays visible for
#       (default 2, so every caller exercises the wait path), or `stuck` for a
#       job that never leaves the domain (launchd refused, or wedged).
make_fakebin() {
    local dir os init linger
    dir="$(mktemp -d)"; os="${1:-}"; init="${2:-1}"; linger="${3:-2}"
    if [ -n "$os" ]; then
        # shellcheck disable=SC2016 # $1 belongs to the GENERATED stub, so it must not expand here
        { printf '#!/bin/sh\n'
          printf '[ "$1" = "-s" ] && { echo %s; exit 0; }\n' "$os"
          printf 'echo %s\n' "$os"; } > "$dir/uname"
        chmod +x "$dir/uname"
    fi
    mkdir -p "$dir/state"
    if [ "$init" = "0" ]; then printf 'loaded\n' > "$dir/state/default"; else printf 'gone\n' > "$dir/state/default"; fi
    printf '%s\n' "$linger" > "$dir/state/linger"
    cat > "$dir/launchctl" <<'FAKE_LAUNCHCTL'
#!/bin/sh
# Stateful fake launchd. See make_fakebin in service_test.sh for the why.
S="$(dirname "$0")/state"
sub="$1"
# The label is the last argument in every form we care about:
#   print|bootout gui/<uid>/<label>   kickstart -k gui/<uid>/<label>
#   remove <label>                    bootstrap gui/<uid> <plist> | load -w <plist>
last=""
for a in "$@"; do last="$a"; done
case "$last" in
    *.plist) label="$(basename "$last" .plist)" ;;
    *)       label="${last##*/}" ;;
esac
st="$S/st.$label"; lg="$S/linger.$label"
[ -f "$st" ] || cp "$S/default" "$st"
log() { printf '%s\n' "$1" >> "$S/calls.$label.log"; }
case "$sub" in
    print)
        [ "$(cat "$st")" = "loaded" ] || { log "print:gone"; exit 1; }
        if [ -f "$lg" ]; then
            n="$(cat "$lg")"
            if [ "$n" -le 0 ]; then
                printf 'gone\n' > "$st"; rm -f "$lg"
                log "print:gone"; exit 1
            fi
            printf '%s\n' "$((n - 1))" > "$lg"
        fi
        log "print:loaded"; exit 0 ;;
    bootout|remove)
        log "$sub"
        [ "$(cat "$st")" = "loaded" ] || exit 3   # the real one: "Boot-out failed: 3: No such process"
        # Accepted, NOT completed: 0 now, still visible for <linger> more prints.
        if [ "$(cat "$S/linger")" != "stuck" ]; then cp "$S/linger" "$lg"; fi
        exit 0 ;;
    bootstrap|load)
        log "$sub"; printf 'loaded\n' > "$st"; rm -f "$lg"; exit 0 ;;
    *)
        log "$sub"; exit 0 ;;
esac
FAKE_LAUNCHCTL
    printf '#!/bin/sh\nexit 1\n' > "$dir/systemctl"
    chmod +x "$dir/launchctl" "$dir/systemctl"
    printf '%s' "$dir"
}

# fake_calls <fakebin-dir> <label>: the fake launchctl's ordered call log.
fake_calls() { cat "$1/state/calls.$2.log" 2>/dev/null || true; }

# fake_line <fakebin-dir> <label> <entry>: 1-based index of the FIRST <entry> in
# that log, or empty if it never appears. Lets a test assert ORDERING, which is
# the whole point when the defect is "acted before the job was actually gone".
fake_line() { fake_calls "$1" "$2" | grep -n -x -F "$3" | head -1 | cut -d: -f1; }

fake_purge_gateway() {
    local gateway
    gateway="$(service_runtime_program "${1:?}/runtime/current")"
    mkdir -p "$(dirname "$gateway")"
    cat > "$gateway" <<'FAKE_GATEWAY'
#!/bin/sh
case "$1" in
    --build-id) [ "$2" = --workspace-storage ] && printf 'workspace-storage\n' ;;
    --purge-install-data)
        fixture="$(cd "$(dirname "$0")/../.." && pwd -P)" || exit 1
        [ "$(cd "$(dirname "$2")" && pwd -P)" = "$fixture" ] || exit 1
        [ -f "$2/port" ] && rm -rf -- "$2" ;;
    *) exit 1 ;;
esac
FAKE_GATEWAY
    chmod +x "$gateway"
}

# ── PURE: identity (slug-suffixed) ────────────────────────────────────────────
echo "test: service identity is slug-suffixed (coexists; never collides with the .app's com.lucidos.engine)"
if [ "$(service_launchd_label default)" = "com.lucidos.gateway.default" ]; then pass "launchd label (default)"; else fail "label: $(service_launchd_label default)"; fi
if [ "$(service_launchd_label test)" = "com.lucidos.gateway.test" ]; then pass "launchd label (test)"; else fail "label: $(service_launchd_label test)"; fi
if [ "$(service_systemd_unit_name test)" = "lucidos-gateway-test.service" ]; then pass "systemd unit name"; else fail "unit: $(service_systemd_unit_name test)"; fi

# ── PURE: validation ──────────────────────────────────────────────────────────
echo ""
echo "test: service_is_instance_name accepts slugs, rejects junk + reserved names"
for ok_slug in default test ab-cd x1; do
    if service_is_instance_name "$ok_slug"; then pass "accepts '$ok_slug'"; else fail "rejected valid '$ok_slug'"; fi
done
for bad in "" "UP" "a b" "-x" "x-" "a_b" gateway runtime current logs; do
    if service_is_instance_name "$bad"; then fail "accepted invalid '$bad'"; else pass "rejects '$bad'"; fi
done
echo ""
echo "test: service_is_port_number bounds"
for ok_p in 1 5252 65535; do if service_is_port_number "$ok_p"; then pass "accepts $ok_p"; else fail "rejected $ok_p"; fi; done
for bad_p in 0 65536 "" abc 52x; do if service_is_port_number "$bad_p"; then fail "accepted $bad_p"; else pass "rejects '$bad_p'"; fi; done

# ── PURE: paths ───────────────────────────────────────────────────────────────
echo ""
echo "test: path resolution (data dir, port file, plist, unit, logs, runtime root, health URL)"
if [ "$(service_instance_data_dir /opt/x test)" = "/opt/x/test" ]; then pass "data dir = <prefix>/<slug>"; else fail "data dir: $(service_instance_data_dir /opt/x test)"; fi
if [ "$(service_instance_port_file /opt/x/test)" = "/opt/x/test/port" ]; then pass "port file = <data>/port"; else fail "port file: $(service_instance_port_file /opt/x/test)"; fi
got="$(service_launchd_plist_path /Users/me test)"
if [ "$got" = "/Users/me/Library/LaunchAgents/com.lucidos.gateway.test.plist" ]; then pass "plist path = $got"; else fail "plist path: $got"; fi
got="$(service_systemd_unit_path /home/u test)"
if [ "$got" = "/home/u/.config/systemd/user/lucidos-gateway-test.service" ]; then pass "unit path (default XDG) = $got"; else fail "unit path: $got"; fi
got="$(service_systemd_unit_path /home/u test /home/u/.xdg)"
if [ "$got" = "/home/u/.xdg/systemd/user/lucidos-gateway-test.service" ]; then pass "unit path honors XDG_CONFIG_HOME"; else fail "unit path XDG: $got"; fi
if [ "$(service_log_dir /opt/x/test)" = "/opt/x/test/logs" ]; then pass "log dir = <data>/logs"; else fail "log dir: $(service_log_dir /opt/x/test)"; fi
if [ "$(service_runtime_root /opt/x)" = "/opt/x/runtime/current" ]; then pass "runtime root = shared current symlink"; else fail "runtime root: $(service_runtime_root /opt/x)"; fi
if [ "$(service_health_url 5252)" = "https://127.0.0.1:5252/~/api/v1/health" ]; then pass "health url (loopback TLS, sigil namespace)"; else fail "health url: $(service_health_url 5252)"; fi

# ── service_absolute_path: every path a unit holds goes through it ───────────
echo ""
echo "test: service_absolute_path makes a path absolute, with no . or .. left"
ABS="$(cd "$(mktemp -d)" && pwd -P)"
mkdir -p "$ABS/work" "$ABS/real/deep"; ln -s "$ABS/real/deep" "$ABS/link"
abs_case() {   # <input> <want> <label>
    local got; got="$(cd "$ABS/work" && service_absolute_path "$1")"
    if [ "$got" = "$2" ]; then pass "$3"; else fail "$3: '$1' gave '$got' (want '$2')"; fi
}
abs_case "" "" "an empty value stays empty"
abs_case /opt/x /opt/x "an absolute path is unchanged"
abs_case / / "the root is unchanged"
abs_case /opt//x/./y/ /opt/x/y "extra slashes and dots go"
abs_case host.crt "$ABS/work/host.crt" "a relative path starts at the current folder"
abs_case . "$ABS/work" "a dot is the current folder"
abs_case ../host.crt "$ABS/host.crt" ".. climbs from the current folder"
abs_case "$ABS/link/../f" "$ABS/real/f" ".. behind a symlink climbs from its target"
abs_case "$ABS/none/../f" "$ABS/f" ".. behind a missing folder climbs by name"
abs_case ../../../../../../../../../../../../f /f ".. stops at the root"
abs_case "a b/%c&d" "$ABS/work/a b/%c&d" "spaces and special characters survive"
rm -rf "$ABS"

# ── PURE: bind-value validation + network.toml render/parse round-trip ────────
echo ""
echo "test: service_is_bind_value accepts all/loopback/IPs, rejects junk"
for ok_b in all loopback 0.0.0.0 192.168.1.7 100.64.0.1 :: ::1 fd7a:115c:a1e0::1; do
    if service_is_bind_value "$ok_b"; then pass "accepts '$ok_b'"; else fail "rejected valid '$ok_b'"; fi
done
for bad_b in "" lan yes 256.1.1.1 1.2.3 "192.168.1.7 evil" "all;rm"; do
    if service_is_bind_value "$bad_b"; then fail "accepted invalid '$bad_b'"; else pass "rejects '$bad_b'"; fi
done

echo ""
echo "test: network.toml render mirrors the gateway writer; bind parses back out"
NT="$(service_render_network_toml all)"
if has "$NT" '[gateway]' && has "$NT" 'bind = "all"'; then pass "render carries [gateway] bind"; else fail "render: $NT"; fi
if has "$NT" '[engine]'; then fail "render still carries the retired [engine] table: $NT"; else pass "render drops the retired [engine] table"; fi
if [ "$(service_network_toml_bind "$NT")" = "all" ]; then pass "bind parses back out"; else fail "bind parse: $(service_network_toml_bind "$NT")"; fi
NT2="$(service_render_network_toml 100.64.0.1)"
if [ "$(service_network_toml_bind "$NT2")" = "100.64.0.1" ]; then pass "IP bind round-trips"; else fail "IP bind: $(service_network_toml_bind "$NT2")"; fi

# ── OFFLINE FS: service_write_network_toml drops a legacy [engine] table ──
echo ""
echo "test: service_write_network_toml writes fresh + drops a legacy [engine] table"
NTH="$(mktemp -d)"
service_write_network_toml "$NTH" all || fail "fresh network.toml write failed"
if [ "$(service_network_toml_bind "$(cat "$NTH/.lucidos/private/network.toml")")" = "all" ]; then pass "fresh write records bind=all"; else fail "fresh write: $(cat "$NTH/.lucidos/private/network.toml" 2>/dev/null)"; fi
printf '[gateway]\nbind = "loopback"\n\n[engine]\ninherit = false\n' > "$NTH/.lucidos/private/network.toml"
service_write_network_toml "$NTH" 192.168.1.7 || fail "rewrite failed"
NTC="$(cat "$NTH/.lucidos/private/network.toml")"
if [ "$(service_network_toml_bind "$NTC")" = "192.168.1.7" ]; then pass "rewrite updates bind"; else fail "rewrite bind: $NTC"; fi
if has "$NTC" '[engine]'; then fail "rewrite kept the retired [engine] table: $NTC"; else pass "rewrite drops the retired [engine] table"; fi
rm -rf "$NTH"

# ── external address (ADR 0550): shape pre-check, render, preserve, clear ────
echo ""
echo "test: service_is_external_address accepts an origin and nothing more"
for ok_e in https://lucidos.example.com http://10.8.0.2:5252 "http://[2001:db8::2]:5252" https://mymac.example-tailnet.test; do
    if service_is_external_address "$ok_e"; then pass "accepts '$ok_e'"; else fail "rejected valid '$ok_e'"; fi
done
for bad_e in "" lucidos.example.com ftp://x https://x/ https://x/lucidos "https://x?a=1" https://u@x http://x: http://x:0 http://x:99999 \
    http://127.0.0.1:5252 http://localhost:5252 https://app.localhost "http://[::1]:5252" 'https://x"y' \
    http://169.254.169.254 http://0.0.0.0:5252 "http://[fe80::1]:5252" "http://[::]:5252" \
    http://127.1:5252 http://0:5252 http://2130706433 http://0x7f.1 http://010.0.0.1 http://169.254.43518 \
    "http://[::ffff:127.0.0.1]:5252" "http://[FE80::1]:5252" http://LOCALHOST:5252; do
    if service_is_external_address "$bad_e"; then fail "accepted invalid '$bad_e'"; else pass "rejects '$bad_e'"; fi
done

echo ""
echo "test: service_write_network_toml sets, keeps and clears one gateway's external address"
NTE="$(mktemp -d)"
service_write_network_toml "$NTE" all 5252 https://lucidos.example.com || fail "write with external address failed"
NTEC="$(cat "$NTE/.lucidos/private/network.toml")"
if [ "$(service_network_toml_external_address "$NTEC" 5252)" = "https://lucidos.example.com" ]; then pass "external address written for 5252"; else fail "external write: $NTEC"; fi
if [ -z "$(service_network_toml_external_address "$NTEC" 5251)" ]; then pass "another port has none"; else fail "leaked to 5251: $NTEC"; fi
service_write_network_toml "$NTE" 192.168.1.7 || fail "bind-only rewrite failed"
NTEC="$(cat "$NTE/.lucidos/private/network.toml")"
if [ "$(service_network_toml_external_address "$NTEC" 5252)" = "https://lucidos.example.com" ]; then pass "a bind rewrite keeps the external address"; else fail "bind rewrite lost it: $NTEC"; fi
service_write_network_toml "$NTE" "" 5251 http://10.8.0.2:5251 || fail "second gateway's write failed"
NTEC="$(cat "$NTE/.lucidos/private/network.toml")"
if [ "$(service_network_toml_bind "$NTEC")" = "192.168.1.7" ]; then pass "an empty bind keeps the stored bind"; else fail "empty bind: $NTEC"; fi
if [ "$(service_network_toml_external_address "$NTEC" 5251)" = "http://10.8.0.2:5251" ] \
    && [ "$(service_network_toml_external_address "$NTEC" 5252)" = "https://lucidos.example.com" ]; then
    pass "two gateways keep one entry each"; else fail "two entries: $NTEC"; fi
service_write_network_toml "$NTE" "" 5252 https://other.example.com || fail "replace failed"
NTEC="$(cat "$NTE/.lucidos/private/network.toml")"
if [ "$(service_network_toml_external_entries "$NTEC" | grep -c '^5252')" = "1" ] \
    && [ "$(service_network_toml_external_address "$NTEC" 5252)" = "https://other.example.com" ]; then
    pass "a write replaces, never duplicates"; else fail "replace: $NTEC"; fi
service_write_network_toml "$NTE" "" 5252 "" || fail "clearing rewrite failed"
service_write_network_toml "$NTE" "" 5251 "" || fail "clearing rewrite failed"
NTEC="$(cat "$NTE/.lucidos/private/network.toml")"
if [ -z "$(service_network_toml_external_entries "$NTEC")" ] && ! has "$NTEC" '
[external_address]'; then pass "\"\" clears, and an empty table is not written"; else fail "clear: $NTEC"; fi
rm -rf "$NTE"

echo ""
echo "test: concurrent service_write_network_toml calls keep every gateway's entry"
NTL="$(mktemp -d)"
for lport in 5301 5302 5303 5304 5305 5306; do
    service_write_network_toml "$NTL" "" "$lport" "https://gw$lport.example.com" &
done
wait
NTLC="$(cat "$NTL/.lucidos/private/network.toml")"
if [ "$(service_network_toml_external_entries "$NTLC" | grep -c '^53')" = "6" ]; then
    pass "six racing writers leave six entries"; else fail "lost an entry: $NTLC"; fi
if [ -z "$(find "$NTL/.lucidos/private" -name 'network.toml.?*' ! -name "$SERVICE_NETWORK_TOML_LOCK")" ]; then
    pass "no temp file is left behind"; else fail "leftover temp: $(ls -a "$NTL/.lucidos/private")"; fi
rm -rf "$NTL"
if grep -q "NETWORK_TOML_LOCK: &str = \"$SERVICE_NETWORK_TOML_LOCK\"" "$SCRIPT_DIR/../../crates/lucidos-home/src/private.rs"; then
    pass "the shell and the gateway take the same lock"; else fail "lock name differs from lucidos_home::private::NETWORK_TOML_LOCK"; fi
NTO="$(mktemp -d)"
mkdir -p "$NTO/.lucidos"
service_render_network_toml all > "$NTO/.lucidos/network.toml"
service_write_network_toml "$NTO" 192.168.1.7 || fail "write over an older copy failed"
if [ "$(service_network_toml_bind "$(cat "$NTO/.lucidos/network.toml")")" = "192.168.1.7" ] \
    && [ ! -e "$NTO/.lucidos/private/network.toml" ]; then
    pass "an older release's copy stays the one written"
else
    fail "a second network.toml appeared: $(ls -a "$NTO/.lucidos" "$NTO/.lucidos/private" 2>&1)"
fi
rm -rf "$NTO"
NTF="$(mktemp -d)"
service_write_network_toml "$NTF" "" || fail "fresh write with no bind failed"
if [ "$(service_network_toml_bind "$(cat "$NTF/.lucidos/private/network.toml")")" = "loopback" ]; then pass "no bind anywhere writes loopback"; else fail "fresh empty bind: $(cat "$NTF/.lucidos/private/network.toml")"; fi
rm -rf "$NTF"

# ── PURE: env contract (matches spawn_gateway; shared runtime + per-instance data) ─
echo ""
echo "test: service_runtime_env_pairs matches the spawn_gateway env contract"
env_block="$(service_runtime_env_pairs /opt/x/runtime/current /opt/x/test 5252)"
check_env() { if has "$env_block" "$1"; then pass "env has $1"; else fail "env missing $1: $env_block"; fi; }
check_env "LUCIDOS_API_PORT=5252"
check_env "LUCIDOS_GATEWAY_DATA=/opt/x/test"
check_env "LUCIDOS_GATEWAY_PG_BACKEND=embedded"
check_env "LUCIDOS_PG_BIN_DIR=/opt/x/runtime/current/postgres/bin"
check_env "LUCIDOS_PG_LIB_DIR=/opt/x/runtime/current/postgres/lib"
check_env "LUCIDOS_ENGINE_BIN=/opt/x/runtime/current/lucidos-engine"
check_env "LUCIDOS_CLI_BIN=/opt/x/runtime/current/lucidos"
check_env "LUCIDOS_STATIC_DIR=/opt/x/runtime/current/frontend"
check_env "LUCIDOS_SDK_DIR=/opt/x/runtime/current/sdk"
check_env "LUCIDOS_SYSTEM_KNOWHOW_DIR=/opt/x/runtime/current/system-knowhow"
check_env "LUCIDOS_SYSTEM_WIDGETS_DIR=/opt/x/runtime/current/system-widgets"
check_env "FASTEMBED_CACHE_DIR=/opt/x/test/fastembed"
check_env "LUCIDOS_BOOT_WITHOUT_PROVIDER=1"
check_env "LUCIDOS_PACKAGED=1"
# The gateway hydrates the login-shell env only when LUCIDOS_PACKAGED=1 and
# SHLVL is absent (ADR 0326). A unit that set SHLVL would silently disable it,
# and one that pinned PATH would outrank the service manager's floor.
if printf '%s\n' "$env_block" | grep -qE '^(SHLVL|PATH)='; then
    fail "service env must not set SHLVL or PATH: $env_block"
else
    pass "service env leaves SHLVL and PATH to the service manager"
fi
# TLS is OPT-IN: the base contract must NOT carry TLS vars (packaged posture is
# plain http; install.sh appends service_tls_env_pairs only when both flags are
# supplied).
if has "$env_block" "LUCIDOS_TLS_CERT"; then fail "base env must not carry LUCIDOS_TLS_CERT"; else pass "base env has no TLS vars (opt-in only)"; fi
echo ""
echo "test: service_tls_env_pairs renders the opt-in TLS pairs"
tls_block="$(service_tls_env_pairs /p/certs/host.crt /p/certs/host.key)"
if has "$tls_block" "LUCIDOS_TLS_CERT=/p/certs/host.crt"; then pass "TLS cert pair"; else fail "TLS cert pair: $tls_block"; fi
if has "$tls_block" "LUCIDOS_TLS_KEY=/p/certs/host.key"; then pass "TLS key pair"; else fail "TLS key pair: $tls_block"; fi

# ── PURE: manager DECISION + compose decision ─────────────────────────────────
echo ""
echo "test: service_decide_manager across faked (os, launchctl, systemd-user)"
if [ "$(service_decide_manager Darwin 1 0)" = "launchd" ]; then pass "macOS + launchctl → launchd"; else fail "Darwin 1 0"; fi
if [ "$(service_decide_manager Darwin 0 0)" = "none" ]; then pass "macOS w/o launchctl → none"; else fail "Darwin 0 0"; fi
if [ "$(service_decide_manager Linux 0 1)" = "systemd-user" ]; then pass "Linux + systemd --user → systemd-user"; else fail "Linux 0 1"; fi
if [ "$(service_decide_manager Linux 0 0)" = "none" ]; then pass "Linux w/o systemd --user → none"; else fail "Linux 0 0"; fi
if [ "$(service_decide_manager PlanNine 1 1)" = "none" ]; then pass "unknown OS → none"; else fail "PlanNine 1 1"; fi
echo ""
echo "test: service_compose_decision (default service; --no-service + no-manager degrade)"
if [ "$(service_compose_decision "" launchd)" = "service" ]; then pass "default + launchd → service"; else fail "'' launchd"; fi
if [ "$(service_compose_decision 1 launchd)" = "foreground" ]; then pass "--no-service → foreground"; else fail "1 launchd"; fi
if [ "$(service_compose_decision "" none)" = "foreground" ]; then pass "no manager → foreground (degrade)"; else fail "'' none"; fi

# ── PURE: command-arg builders, xml escape, port candidates ──────────────────
echo ""
echo "test: launchctl domain/target builders + xml escape + port candidates"
if [ "$(service_launchd_domain 501)" = "gui/501" ]; then pass "domain = gui/<uid>"; else fail "domain"; fi
if [ "$(service_launchd_target 501 com.lucidos.gateway.test)" = "gui/501/com.lucidos.gateway.test" ]; then pass "target = gui/<uid>/<label>"; else fail "target"; fi
if [ "$(service_xml_escape '/a&b/<x>')" = "/a&amp;b/&lt;x&gt;" ]; then pass "xml escape"; else fail "xml escape"; fi
if [ "$(service_launchd_timeout)" = "30" ]; then pass "unload timeout defaults to 30s"; else fail "timeout default: $(service_launchd_timeout)"; fi
if [ "$(LUCIDOS_LAUNCHD_TIMEOUT=7 service_launchd_timeout)" = "7" ]; then pass "LUCIDOS_LAUNCHD_TIMEOUT overrides it"; else fail "timeout override ignored"; fi
if [ "$(LUCIDOS_LAUNCHD_TIMEOUT='' service_launchd_timeout)" = "30" ]; then pass "an empty override falls back to the default"; else fail "empty override not defaulted"; fi
cand="$(service_port_candidates 5252 3)"
if [ "$cand" = "$(printf '5252\n5253\n5254')" ]; then pass "port candidates ascend from base"; else fail "candidates: $cand"; fi

# ── PURE: launchd plist content ──────────────────────────────────────────────
echo ""
echo "test: launchd plist embeds the gateway-only ProgramArguments, env, KeepAlive, logs"
PL="$(service_launchd_plist com.lucidos.gateway.test /p/runtime/current/lucidos-gateway /p/test /p/test/logs/gateway.out.log /p/test/logs/gateway.err.log "$env_block")"
if has "$PL" "<string>com.lucidos.gateway.test</string>"; then pass "plist has the slug-suffixed label"; else fail "plist label missing"; fi
if has "$PL" "<string>/p/runtime/current/lucidos-gateway</string>"; then pass "ProgramArguments = the shared gateway binary"; else fail "plist gateway path missing"; fi
n="$(printf '%s\n' "$PL" | awk '/<key>ProgramArguments<\/key>/{f=1;next} f&&/<\/array>/{f=0} f&&/<string>/{c++} END{print c+0}')"
if [ "$n" = "1" ]; then pass "ProgramArguments has exactly one entry (gateway only, not per-engine)"; else fail "ProgramArguments entries: $n"; fi
if has "$PL" "<key>RunAtLoad</key>"; then pass "RunAtLoad present"; else fail "RunAtLoad missing"; fi
if has "$PL" "<key>KeepAlive</key>"; then pass "KeepAlive present"; else fail "KeepAlive missing"; fi
if has "$PL" "<key>LUCIDOS_API_PORT</key>" && has "$PL" "<string>5252</string>"; then pass "env var rendered as key/string"; else fail "env var not rendered"; fi
if has "$PL" "<string>/p/test/logs/gateway.out.log</string>"; then pass "StandardOutPath in the instance log dir"; else fail "out log missing"; fi
if has "$PL" "<string>/p/test</string>"; then pass "WorkingDirectory = the instance data dir"; else fail "workdir missing"; fi

# ── PURE: systemd unit content ───────────────────────────────────────────────
echo ""
echo "test: systemd unit embeds ExecStart (gateway only), Environment, SIGUSR1, WantedBy"
UNIT="$(service_systemd_unit /p/runtime/current/lucidos-gateway /p/test "$env_block")"
if has "$UNIT" 'ExecStart="/p/runtime/current/lucidos-gateway"'; then pass "ExecStart = the shared gateway (quoted word)"; else fail "ExecStart wrong"; fi
n="$(printf '%s\n' "$UNIT" | grep -c '^ExecStart=')"
if [ "$n" = "1" ]; then pass "exactly one ExecStart (gateway only)"; else fail "ExecStart count: $n"; fi
if has "$UNIT" 'Environment="LUCIDOS_API_PORT=5252"'; then pass "Environment= rendered"; else fail "Environment missing"; fi
if has "$UNIT" "WorkingDirectory=/p/test"; then pass "WorkingDirectory = the instance data dir"; else fail "WorkingDirectory missing"; fi
if has "$UNIT" "Restart=always"; then pass "Restart=always (KeepAlive parity)"; else fail "Restart missing"; fi
if has "$UNIT" "KillSignal=SIGUSR1"; then pass "KillSignal=SIGUSR1 (gateway ignores SIGTERM)"; else fail "KillSignal missing"; fi
if has "$UNIT" "KillMode=process"; then pass "KillMode=process (leave engines+PG for re-adoption)"; else fail "KillMode missing"; fi
if has "$UNIT" "WantedBy=default.target"; then pass "WantedBy=default.target (starts at login)"; else fail "WantedBy missing"; fi

# ── PURE: systemd escaping — env values round-trip through the unit parser ────
echo ""
echo "test: service_systemd_escape_env doubles % and backslash-escapes quotes/backslashes"
if [ "$(service_systemd_escape_env 'KEY=ab%cd')" = 'KEY=ab%%cd' ]; then pass "% doubled (specifier expansion defused)"; else fail "%: $(service_systemd_escape_env 'KEY=ab%cd')"; fi
if [ "$(service_systemd_escape_env 'KEY=a"b')" = 'KEY=a\"b' ]; then
    pass "quote escaped"
else
    fail "quote: $(service_systemd_escape_env 'KEY=a"b')"
fi
if [ "$(service_systemd_escape_env 'KEY=a\b')" = 'KEY=a\\b' ]; then pass "backslash escaped"; else fail "backslash: $(service_systemd_escape_env 'KEY=a\b')"; fi
if [ "$(service_systemd_escape_env 'KEY=plain')" = 'KEY=plain' ]; then pass "plain value untouched"; else fail "plain: $(service_systemd_escape_env 'KEY=plain')"; fi
echo ""
echo "test: systemd unit escapes hostile env values, ExecStart, and WorkingDirectory"
HOSTILE_ENV='OPENAI_API_KEY=sk-10%off"then\some'
UNIT2="$(service_systemd_unit '/p/50% full/lucidos-gateway' '/p/50% full/test' "$HOSTILE_ENV")"
if has "$UNIT2" 'Environment="OPENAI_API_KEY=sk-10%%off\"then\\some"'; then pass "hostile env value escaped in Environment="; else fail "hostile env: $UNIT2"; fi
if has "$UNIT2" 'ExecStart="/p/50%% full/lucidos-gateway"'; then pass "ExecStart %-escaped + quoted"; else fail "ExecStart escape: $UNIT2"; fi
if has "$UNIT2" 'WorkingDirectory=/p/50%% full/test'; then pass "WorkingDirectory %-escaped"; else fail "workdir escape: $UNIT2"; fi

echo ""
echo "test: the shell recognizes the native managed workspace marker"
marker="$(grep 'const INSTALL_MARKER:' "$PROJECT_DIR/crates/lucidos-gateway-storage/src/workspace_storage.rs" | cut -d '"' -f2)"
marker_test="$(mktemp -d)"
if [ -n "$marker" ] && touch "$marker_test/$marker" && service_install_has_managed_workspaces "$marker_test"; then
    pass "managed install marker agrees with the gateway"
else
    fail "expected shell recognition of the gateway marker '$marker'"
fi
rm -rf "$marker_test"

# ── OFFLINE FS: service_list_instance_names lists slugs (port marker), skips runtime ─
echo ""
echo "test: service_list_instance_names lists instances (port marker), skips the shared runtime"
LP="$(mktemp -d)"
mkdir -p "$LP/default" "$LP/test" "$LP/runtime" "$LP/nomarker"
: > "$LP/default/port"; : > "$LP/test/port"   # only these are registered instances
listing="$(service_list_instance_names "$LP" | sort | tr '\n' ' ')"
if [ "$listing" = "default test " ]; then pass "lists default + test, skips runtime + markerless dirs"; else fail "listing: '$listing'"; fi
rm -rf "$LP"

# ── PURE: effectful wrappers exist (side effects isolated in thin wrappers) ───
echo ""
echo "test: effectful wrappers are defined"
for fn in service_detect_manager service_port_in_use service_list_instance_names service_write_file \
          service_launchd_load service_launchd_unload service_launchd_wait_gone \
          service_systemd_load service_systemd_stop service_systemd_unload \
          service_health_wait service_stop_embedded_runtime; do
    if type "$fn" >/dev/null 2>&1; then pass "$fn defined"; else fail "$fn missing"; fi
done

# ── OFFLINE FS: service_write_file never exposes a secret, even for a moment ──
# A plist or unit written at mode 600 carries a provider API key. The key must
# never sit in a group- or other-readable file, so the chmod and mv fakes
# below look for an exposed copy at both steps. A re-run over an existing 0644
# file is the case a umask alone would miss.
echo ""
echo "test: service_write_file never leaves a secret group or other readable"
mode_of() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }
SWF_SECRET='OPENAI_API_KEY=sk-swf-test'
SWF_LEAKS=""
swf_scan() {
    local f
    for f in "$1"/* "$1"/.[!.]*; do
        [ -f "$f" ] || continue
        grep -qF "$SWF_SECRET" "$f" || continue
        case "$(mode_of "$f")" in *00) ;; *) SWF_LEAKS="$SWF_LEAKS $(basename "$f"):$(mode_of "$f")" ;; esac
    done
}
SWF_DIR="$(mktemp -d)"
SWF_PATH="$SWF_DIR/agents/ai.lucidos.test.plist"
for swf_case in fresh over-0644; do
    rm -rf "${SWF_DIR:?}/agents"; SWF_LEAKS=""
    if [ "$swf_case" = over-0644 ]; then
        mkdir -p "$SWF_DIR/agents"; printf 'old\n' > "$SWF_PATH"; chmod 644 "$SWF_PATH"
    fi
    # shellcheck disable=SC2329 # the fakes are called by service_write_file
    (
        umask 022
        chmod() { swf_scan "$SWF_DIR/agents"; command chmod "$@"; }
        mv() { swf_scan "$SWF_DIR/agents"; command mv "$@"; }
        service_write_file "$SWF_PATH" "$SWF_SECRET" 600 || exit 1
        swf_scan "$SWF_DIR/agents"
        [ -z "$SWF_LEAKS" ] || { echo "$SWF_LEAKS"; exit 2; }
    ); swf_rc=$?
    if [ $swf_rc -eq 0 ] && [ "$(mode_of "$SWF_PATH")" = 600 ] && grep -qF "$SWF_SECRET" "$SWF_PATH"; then
        pass "$swf_case: written at 600 with no readable copy at any step"
    else
        fail "$swf_case: rc=$swf_rc mode=$(mode_of "$SWF_PATH" 2>/dev/null)"
    fi
done

echo ""
echo "test: service_write_file fails when chmod fails, and writes nothing"
rm -rf "${SWF_DIR:?}/agents"
# shellcheck disable=SC2329 # the fake is called by service_write_file
( chmod() { return 1; }; service_write_file "$SWF_PATH" "$SWF_SECRET" 600 ); swf_rc=$?
if [ $swf_rc -ne 0 ]; then pass "a failed chmod returns non-zero"; else fail "a failed chmod was reported as success"; fi
if [ ! -e "$SWF_PATH" ] && [ -z "$(ls -A "$SWF_DIR/agents")" ]; then
    pass "nothing is left behind, temp file included"
else
    fail "left behind: $(ls -A "$SWF_DIR/agents")"
fi
rm -rf "$SWF_DIR"

# ── the stop waits for signalled engines before it stops Postgres ───────────
# Each pid is a reparented `sleep`, not this shell's child, so it is reaped when
# it exits, as a real engine is.
echo ""
echo "test: the stop waits for signalled engines to exit"
orphan_sleep() { ( sleep "$1" >/dev/null 2>&1 & echo $! ); }
WG_PID="$(orphan_sleep 1)"
WG_START="$(date +%s)"
_service_wait_engines_gone 10 "$WG_PID"
WG_SPENT=$(( $(date +%s) - WG_START ))
if ! kill -0 "$WG_PID" 2>/dev/null && [ "$WG_SPENT" -lt 5 ]; then
    pass "an engine that exits ends the wait (${WG_SPENT}s)"
else
    fail "the wait did not end with the engine (pid $WG_PID, ${WG_SPENT}s)"
fi
WG_PID="$(orphan_sleep 30)"
# shellcheck disable=SC2329 # called by _service_wait_engines_gone
( ps() { echo "/opt/lucidos/lucidos-engine"; }; _service_wait_engines_gone 1 "$WG_PID" 2>/dev/null )
sleep 0.3
if kill -0 "$WG_PID" 2>/dev/null; then
    fail "an engine past the deadline was not killed"
    kill -KILL "$WG_PID" 2>/dev/null
else
    pass "an engine past the deadline gets SIGKILL"
fi
WG_PID="$(orphan_sleep 30)"
# shellcheck disable=SC2329 # called by _service_wait_engines_gone
( ps() { echo "/bin/sleep 30"; }; _service_wait_engines_gone 1 "$WG_PID" )
if kill -0 "$WG_PID" 2>/dev/null; then
    pass "a pid now running another program is never killed"
    kill -KILL "$WG_PID" 2>/dev/null
else
    fail "the wait killed a pid that no longer runs the engine"
fi

# ── service.sh's engine pid check agrees with flock.sh's (ADR 0438) ──────────
# service.sh carries its own copy because uninstall.sh fetches it alone. This is
# the pin: both copies give the same answer for every lock state.
# shellcheck source=scripts/lib/flock.sh
source "$SCRIPT_DIR/flock.sh"
# shellcheck source=scripts/lib/flock_test_support.sh
source "$SCRIPT_DIR/flock_test_support.sh"
echo ""
echo "test: service.sh's engine pid check answers as flock.sh's does"
LK="$(mktemp -d)"
mkdir -p "$LK/data/workspaces/ws/.lucidos"
LKWS="$LK/data/workspaces/ws"
# With no lock file, both fall back to a live pid whose argv[0] is the engine.
echo "$$" >"$LKWS/.lucidos/engine.pid"
LK_SVC="$( ps() { echo "/opt/lucidos/lucidos-engine"; }; _service_engine_live_pid "$LKWS" )"
LK_SH="$( ps() { echo "/opt/lucidos/lucidos-engine"; }; engine_live_pid "$LKWS" )"
if [ "$LK_SVC" = "$$" ] && [ "$LK_SH" = "$$" ]; then pass "both keep a pre-lock engine's pidfile"; else fail "pre-lock: service='$LK_SVC' flock='$LK_SH'"; fi
LK_SVC="$( ps() { echo "/bin/bash x"; }; _service_engine_live_pid "$LKWS" )"
LK_SH="$( ps() { echo "/bin/bash x"; }; engine_live_pid "$LKWS" )"
if [ -z "$LK_SVC" ] && [ -z "$LK_SH" ]; then pass "neither trusts a pre-lock pid running another program"; else fail "pre-lock other program: service='$LK_SVC' flock='$LK_SH'"; fi
: >"$LKWS/.lucidos/engine.lock"
channel_open 6 "$LK/bystander.go"
( read -r _ <&6 ) &
BYSTANDER=$!
echo "$BYSTANDER" >"$LKWS/.lucidos/engine.pid"
if [ -z "$(_service_engine_live_pid "$LKWS")" ] && [ -z "$(engine_live_pid "$LKWS")" ]; then
    pass "a live pid with no lock held is trusted by neither"
else
    fail "an unlocked pid was trusted: service='$(_service_engine_live_pid "$LKWS")' flock='$(engine_live_pid "$LKWS")'"
fi
service_stop_embedded_runtime "$LK/data" "$LK/runtime"
if kill -0 "$BYSTANDER" 2>/dev/null; then pass "the stop signalled nothing"; else fail "the stop signalled an unlocked pid"; fi
if [ -f "$LKWS/.lucidos/engine.pid" ]; then pass "the stop left the pidfile to its owner"; else fail "the stop deleted engine.pid"; fi
echo go >&6
wait "$BYSTANDER" 2>/dev/null
channel_close 6
start_lock_holder "$LK" "$LKWS/.lucidos/engine.lock" ex "$LKWS/.lucidos/engine.pid"
# The holder is a perl process, so `ps` is stubbed to say what it runs.
LK_SVC="$( ps() { echo "/opt/lucidos/lucidos-engine"; }; _service_engine_live_pid "$LKWS" )"
LK_SH="$( ps() { echo "/opt/lucidos/lucidos-engine"; }; engine_pids_to_signal "$LKWS" )"
if [ "$LK_SVC" = "$HOLDER_PID" ] && [ "$LK_SH" = "$HOLDER_PID" ]; then
    pass "a held lock vouches for its pid in both"
else
    fail "held: service='$LK_SVC' flock='$LK_SH' holder=$HOLDER_PID"
fi
LK_SVC="$( ps() { echo "/bin/bash x"; }; _service_engine_live_pid "$LKWS" )"
LK_SH="$( ps() { echo "/bin/bash x"; }; engine_pids_to_signal "$LKWS" )"
if [ -z "$LK_SVC" ] && [ -z "$LK_SH" ]; then
    pass "neither signals a held pid that now runs another program"
else
    fail "held, other program: service='$LK_SVC' flock='$LK_SH'"
fi
# shellcheck disable=SC2329 # called by service_stop_embedded_runtime
# The holder is this shell's child, so it lingers as a zombie until the wait
# below reaps it. A short exit window keeps the stop from sitting it out.
( ps() { echo "/opt/lucidos/lucidos-engine"; }; service_stop_embedded_runtime "$LK/data" "$LK/runtime" 1 )
wait "$HOLDER_PID" 2>/dev/null
if kill -0 "$HOLDER_PID" 2>/dev/null; then
    fail "the engine holding the lock was not stopped"
    release_lock_holder "$HOLDER_PID" "$HOLDER_RELEASE"
else
    pass "the engine holding the lock got SIGUSR1"
fi
echo "not-a-pid" >"$LKWS/.lucidos/engine.pid"
if [ -z "$(_service_engine_live_pid "$LKWS")" ] && [ -z "$(engine_live_pid "$LKWS")" ]; then
    pass "garbage is no pid in either"
else
    fail "garbage read as a pid"
fi
rm -rf "$LK"

# ── INTEGRATION: --no-service → FOREGROUND launch (no registration) ──────────
echo ""
echo "test: --no-service runs in the foreground (no service registered)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
# Pin LUCIDOS_GATEWAY_DATA into the temp prefix — the suite runs inside a live
# workspace whose ambient LUCIDOS_GATEWAY_DATA points at the REAL gateway dir.
out="$(HOME="$FAKEHOME" LUCIDOS_NO_SERVICE=1 LUCIDOS_GATEWAY_DATA="$PREFIX/default" \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "FOREGROUND" && has "$out" "--no-service"; then
    pass "--no-service took the foreground branch (exec gateway returned 0)"
else
    fail "expected a foreground launch (rc=$rc): $out"
fi
if [ -z "$(ls "$FAKEHOME/Library/LaunchAgents/" 2>/dev/null)" ]; then pass "no launchd plist written under --no-service"; else fail "a plist was written under --no-service"; fi
# The FOREGROUND shape has to record the port marker too. That marker is the
# whole of instance discovery (service_list_instance_names keys on it), so
# without it a --no-service or degraded install is invisible to
# `uninstall.sh --list` and unremovable by `--all --purge`, which returns early
# with no targets and leaves the data dir AND the shared runtime on disk.
assert_foreground_marker() {   # <prefix> <label>
    local pfx="$1" label="$2" marker="$1/default/port" listed
    if [ -f "$marker" ] && grep -qE '^[0-9]+$' "$marker"; then
        pass "$label recorded the instance port marker ($(tr -d '\n' < "$marker"))"
    else
        fail "$label left no usable port marker at $marker"
    fi
    listed="$(service_list_instance_names "$pfx")"
    if [ "$listed" = "default" ]; then
        pass "$label install is discoverable (service_list_instance_names finds it)"
    else
        fail "$label: service_list_instance_names '$pfx' = '$listed' (expected 'default')"
    fi
}
assert_foreground_marker "$PREFIX" "--no-service"
rm -rf "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: no service manager → graceful degrade to FOREGROUND ──────────
echo ""
echo "test: no supported service manager degrades to a foreground launch"
FB="$(make_fakebin PlanNine)"   # uname → unknown OS ⇒ decide_manager = none on ANY host
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA="$PREFIX/default" \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "No supported user service manager" && has "$out" "FOREGROUND"; then
    pass "no-manager host degraded to foreground (no registration attempted)"
else
    fail "expected a no-manager degrade to foreground (rc=$rc): $out"
fi
if [ -z "$(ls "$FAKEHOME/Library/LaunchAgents/" 2>/dev/null)" ]; then pass "no plist written on the degrade path"; else fail "a plist was written on the degrade path"; fi
# The degrade path is the shape a container takes (install-smoke.yml's front-door
# job runs in a bare ubuntu:22.04 with no launchd and no systemd), and it is the
# one that used to leave nothing behind for the uninstaller to find.
assert_foreground_marker "$PREFIX" "the no-manager degrade"
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: register wiring (fake launchctl + fast health timeout) ───────
echo ""
echo "test: default install registers a slug-keyed launchd service (plist + port marker written)"
# uname→Darwin + a fake launchctl (reports loaded) forces the launchd register
# path on ANY host without touching real launchd. A 1s health timeout makes the
# (no real gateway) health wait fail fast; the plist + port marker are written
# before the health check, so we assert them despite the expected non-zero exit.
FB="$(make_fakebin Darwin 0)"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"; DATA="$PREFIX/reg"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA="$DATA" LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name reg --port 59231 2>&1)"; rc=$?
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.reg.plist"
if [ -f "$PLIST" ]; then pass "wrote the slug-keyed LaunchAgent plist"; else fail "no plist at $PLIST: $out"; fi
if [ -f "$PLIST" ]; then
    if has "$(cat "$PLIST")" "<string>$PREFIX/runtime/current/lucidos-gateway</string>"; then
        pass "plist ProgramArguments points at the SHARED runtime"
    else
        fail "plist not pointing at shared runtime"
    fi
    if has "$(cat "$PLIST")" "<string>59231</string>"; then pass "plist carries the chosen port 59231"; else fail "plist missing port"; fi
fi
if [ -f "$DATA/port" ] && [ "$(cat "$DATA/port")" = "59231" ]; then pass "recorded the instance port marker (59231)"; else fail "port marker missing/wrong"; fi
if has "$out" "did not answer"; then pass "health check failed loud when no gateway came up"; else fail "expected a loud health failure: $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME" "$REL"

# ── INTEGRATION: --tls-cert/--tls-key bake TLS into the service env (https) ───
echo ""
echo "test: --tls-cert/--tls-key are baked into the plist and flip the health probe to https"
FB="$(make_fakebin Darwin 0)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"; DATA="$PREFIX/tlsreg"
CERTS="$(mktemp -d)"; : > "$CERTS/host.crt"; : > "$CERTS/host.key"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA="$DATA" LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name tlsreg --port 59233 \
        --tls-cert "$CERTS/host.crt" --tls-key "$CERTS/host.key" 2>&1)"; rc=$?
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.tlsreg.plist"
if [ -f "$PLIST" ]; then
    if has "$(cat "$PLIST")" "<key>LUCIDOS_TLS_CERT</key>" && has "$(cat "$PLIST")" "<string>$CERTS/host.crt</string>"; then
        pass "plist carries LUCIDOS_TLS_CERT"
    else
        fail "plist missing TLS cert: $(cat "$PLIST")"
    fi
    if has "$(cat "$PLIST")" "<key>LUCIDOS_TLS_KEY</key>"; then pass "plist carries LUCIDOS_TLS_KEY"; else fail "plist missing TLS key"; fi
else
    fail "no plist at $PLIST: $out"
fi
if has "$out" "https://localhost:59233"; then pass "health failure message names the https URL"; else fail "expected an https health URL in: $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME" "$REL" "$CERTS"

# ── INTEGRATION: TLS flags are both-or-neither + files must exist ─────────────
echo ""
echo "test: TLS validation fails closed (one flag alone; missing files)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
out="$(HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch \
        --tls-cert /tmp/only-cert.pem 2>&1)"; rc=$?
if [ $rc -ne 0 ] && has "$out" "supplied together"; then
    pass "refused --tls-cert without --tls-key"
else
    fail "expected a both-or-neither refusal (rc=$rc): $out"
fi
out="$(HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --no-launch \
        --tls-cert /nonexistent/host.crt --tls-key /nonexistent/host.key 2>&1)"; rc=$?
if [ $rc -ne 0 ] && has "$out" "file not found"; then
    pass "refused a missing cert file"
else
    fail "expected a missing-file refusal (rc=$rc): $out"
fi
rm -rf "$REL" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: install.sh rejects a reserved --name (slug validation wired in) ─
echo ""
echo "test: install.sh refuses a reserved --name (finish_install gates on service_is_instance_name)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
# --no-launch isolates the check: finish_install validates the slug BEFORE the
# --no-launch short-circuit, so no service/foreground side effect is reached.
out="$(HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name gateway --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && has "$out" "reserved name"; then
    pass "install.sh refused the reserved slug 'gateway'"
else
    fail "expected a reserved-slug refusal (rc=$rc): $out"
fi
if [ -z "$(ls "$FAKEHOME/Library/LaunchAgents/" 2>/dev/null)" ]; then pass "nothing registered for a rejected slug"; else fail "a plist was written for a rejected slug"; fi
rm -rf "$REL" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: two instances installed via install.sh coexist ───────────────
echo ""
echo "test: two install.sh instances coexist (distinct data dirs + service ids + ports; ONE shared runtime)"
# uname→Darwin + a fake launchctl (reports loaded) forces the launchd register
# path on ANY host. A 1s health timeout makes each (no real gateway) health wait
# fail fast; the plist + port marker are written before the health check, so the
# coexistence artifacts are asserted despite the expected non-zero install exit.
FB="$(make_fakebin Darwin 0)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_HEALTH_TIMEOUT=1 \
    bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name alpha --port 59241 >/dev/null 2>&1 || true
# The second instance reuses the already-extracted runtime (idempotent extract).
PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_HEALTH_TIMEOUT=1 \
    bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name beta --port 59242 >/dev/null 2>&1 || true
PA="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.alpha.plist"
PB="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.beta.plist"
if [ -f "$PA" ] && [ -f "$PB" ]; then
    pass "distinct slug-suffixed plists (alpha + beta)"
else
    fail "missing a per-instance plist (alpha=$([ -f "$PA" ] && echo y || echo n) beta=$([ -f "$PB" ] && echo y || echo n))"
fi
if [ -d "$PREFIX/alpha" ] && [ -d "$PREFIX/beta" ]; then
    pass "distinct per-instance data dirs"
else
    fail "missing a per-instance data dir"
fi
pa="$(tr -d '[:space:]' < "$PREFIX/alpha/port" 2>/dev/null || true)"
pb="$(tr -d '[:space:]' < "$PREFIX/beta/port" 2>/dev/null || true)"
if [ "$pa" = "59241" ] && [ "$pb" = "59242" ] && [ "$pa" != "$pb" ]; then
    pass "distinct port markers (alpha=59241, beta=59242)"
else
    fail "port markers wrong (alpha='$pa' beta='$pb')"
fi
runtime_trees="$(find "$PREFIX/runtime" -maxdepth 1 -name 'lucidos-*' 2>/dev/null | wc -l | tr -d ' ')"
if [ -L "$PREFIX/runtime/current" ] && [ "$runtime_trees" = "1" ]; then
    pass "ONE shared runtime extracted (current symlink + single runtime tree)"
else
    fail "expected a single shared runtime (trees=$runtime_trees)"
fi
if has "$(cat "$PA")" "<string>$PREFIX/runtime/current/lucidos-gateway</string>" \
    && has "$(cat "$PB")" "<string>$PREFIX/runtime/current/lucidos-gateway</string>"; then
    pass "both instances' services point at the shared runtime gateway"
else
    fail "an instance plist does not point at the shared runtime"
fi
rm -rf "$FB" "$REL" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: remote-access flags (--bind; TLS × banner interplay) ─────────
# The TLS both-or-neither / missing-file refusals are covered above in "TLS
# validation fails closed" — these tests add --bind and the TLS install banner.
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
CERT="$(mktemp)"; KEY="$(mktemp)"; printf 'cert\n' > "$CERT"; printf 'key\n' > "$KEY"

echo ""
echo "test: an invalid --bind value is refused (gateway would silently fall back to loopback)"
out="$(HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --bind lan --no-launch 2>&1)"; rc=$?
if [ $rc -ne 0 ] && has "$out" "--bind must be"; then
    pass "invalid --bind refused"
else
    fail "expected a --bind refusal (rc=$rc): $out"
fi
if [ -e "$FAKEHOME/.lucidos/private/network.toml" ]; then fail "network.toml written despite refusal/--no-launch"; else pass "no network.toml side effect on refusal"; fi

echo ""
echo "test: a TLS install bakes the pair into the service env and probes https"
FB="$(make_fakebin Darwin 0)"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name tls --port 59251 \
        --tls-cert "$CERT" --tls-key "$KEY" 2>&1)"; rc=$?
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.tls.plist"
if [ -f "$PLIST" ] && has "$(cat "$PLIST")" "<key>LUCIDOS_TLS_CERT</key>" && has "$(cat "$PLIST")" "<key>LUCIDOS_TLS_KEY</key>"; then
    pass "TLS pair baked into the service env"
else
    fail "TLS env missing from the plist: $(cat "$PLIST" 2>/dev/null)"
fi
if has "$out" "https://localhost:59251"; then pass "health/banner URLs use https for a TLS install"; else fail "expected https URLs in output: $out"; fi
rm -rf "$FB"

echo ""
echo "test: --bind all writes the machine-global network.toml (the picker's knob, not unit env)"
FB="$(make_fakebin Darwin 0)"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name bnd --port 59252 --bind all 2>&1)"; rc=$?
NTF="$FAKEHOME/.lucidos/private/network.toml"
if [ -f "$NTF" ] && [ "$(service_network_toml_bind "$(cat "$NTF")")" = "all" ]; then
    pass "--bind all landed in ~/.lucidos/private/network.toml"
else
    fail "expected bind=all in $NTF: $(cat "$NTF" 2>/dev/null)"
fi
PLB="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.bnd.plist"
if [ -f "$PLB" ] && ! has "$(cat "$PLB")" "LUCIDOS_GATEWAY_BIND"; then
    pass "no bind env baked into the unit (network.toml stays authoritative)"
else
    fail "bind env leaked into the service unit: $(cat "$PLB" 2>/dev/null)"
fi
rm -rf "$FB" "$REL" "$PREFIX" "$FAKEHOME" "$CERT" "$KEY"

# ── EFFECTFUL: the launchd wrappers, against the stateful fake launchctl ─────
# The only tests in this file that call the effectful launchd wrappers, and they
# reach the fake above, never real launchd. They pin the ASYNC-BOOTOUT contract:
# `launchctl bootout` returns 0 while the job is still bootstrapped, so success
# has to be decided by OBSERVING the domain and never by trusting that exit code.
# Trusting it is what made `uninstall.sh` print "Stopped launchd agent" over a
# live KeepAlive job, which install-smoke's front-door rung 7 caught.
echo ""
echo "test: service_launchd_unload reports success ONLY once the job has left the domain"
FB="$(make_fakebin "" 0 3)"   # bootstrapped; a bootout lingers for 3 more prints
LBL="com.lucidos.gateway.wait0test"
OLDPATH="$PATH"; PATH="$FB:$PATH"
service_launchd_unload 501 "$LBL" 10; rc=$?
still_loaded=1; service_launchd_is_loaded 501 "$LBL" || still_loaded=0
PATH="$OLDPATH"
if [ $rc -eq 0 ]; then pass "unload succeeded for a job that does go away"; else fail "unload returned $rc"; fi
# THE regression pin. This is what failed before the wait existed: bootout's own
# 0 was taken as proof while print kept seeing the job for seconds afterwards.
if [ "$still_loaded" = "0" ]; then
    pass "the job was genuinely GONE when unload returned success"
else
    fail "unload reported success while $LBL was still bootstrapped"
fi
if has "$(fake_calls "$FB" "$LBL")" "bootout"; then pass "it did issue a bootout"; else fail "no bootout issued: $(fake_calls "$FB" "$LBL")"; fi
rm -rf "$FB"

echo ""
echo "test: a job that never leaves the domain is a reported FAILURE, not a swallowed one"
FB="$(make_fakebin "" 0 stuck)"
LBL="com.lucidos.gateway.wait1test"
OLDPATH="$PATH"; PATH="$FB:$PATH"
SERVICE_LAUNCHD_ERR=""
service_launchd_unload 501 "$LBL" 1; rc=$?
err="$SERVICE_LAUNCHD_ERR"
PATH="$OLDPATH"
if [ $rc -ne 0 ]; then pass "unload failed for a wedged job"; else fail "unload claimed success over a job that never left the domain"; fi
if has "$err" "$LBL"; then pass "SERVICE_LAUNCHD_ERR names the target ($err)"; else fail "no usable diagnosis: '$err'"; fi
rm -rf "$FB"

echo ""
echo "test: an already-unloaded job is success WITHOUT issuing a bootout"
FB="$(make_fakebin "" 1)"
LBL="com.lucidos.gateway.wait2test"
OLDPATH="$PATH"; PATH="$FB:$PATH"
service_launchd_unload 501 "$LBL" 10; rc=$?
PATH="$OLDPATH"
if [ $rc -eq 0 ]; then pass "a not-loaded job is a no-op success"; else fail "unload returned $rc for a job that was never loaded"; fi
if has "$(fake_calls "$FB" "$LBL")" "bootout"; then fail "it booted out a job that was not loaded"; else pass "no bootout issued"; fi
rm -rf "$FB"

echo ""
echo "test: service_launchd_load bootstraps only AFTER the old job has left the domain"
# The same async gap on the RELOAD path, where it fails harder: bootstrapping
# into a domain that still holds the dying job is refused ("Bootstrap failed: 5:
# Input/output error"), the `load -w` fallback prints its own failure while
# exiting 0, kickstart returns 37, and is_loaded still sees the OLD job. So a
# re-run over a running instance reported success and, once the old job finally
# died, left no service at all.
FB="$(make_fakebin "" 0 3)"
LBL="com.lucidos.gateway.reload0test"
PLDIR="$(mktemp -d)"; PL="$PLDIR/$LBL.plist"; printf 'x\n' > "$PL"
OLDPATH="$PATH"; PATH="$FB:$PATH"
service_launchd_load 501 "$PL" "$LBL"; rc=$?
PATH="$OLDPATH"
gone_at="$(fake_line "$FB" "$LBL" "print:gone")"
bs_at="$(fake_line "$FB" "$LBL" "bootstrap")"
if [ $rc -eq 0 ]; then pass "reload succeeded"; else fail "reload returned $rc"; fi
if [ -n "$gone_at" ] && [ -n "$bs_at" ] && [ "$gone_at" -lt "$bs_at" ]; then
    pass "the old job was observed GONE before the new plist was bootstrapped"
else
    fail "bootstrapped without waiting out the old job (gone@${gone_at:-never} bootstrap@${bs_at:-never}): $(fake_calls "$FB" "$LBL")"
fi
rm -rf "$FB" "$PLDIR"

echo ""
echo "test: uninstall.sh WARNS (never claims 'Stopped') when the agent will not leave the domain"
FB="$(make_fakebin "" 0 stuck)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"; printf 'x\n' > "$PLIST"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_LAUNCHD_TIMEOUT=1 \
        bash "$UNINSTALL" --prefix "$PREFIX" --name test 2>&1)"; rc=$?
if has "$out" "Stopped launchd agent"; then
    fail "claimed it stopped an agent that is still bootstrapped: $out"
else
    pass "did not claim it stopped a still-bootstrapped agent"
fi
if has "$out" "still bootstrapped"; then pass "warned about the agent it could not remove"; else fail "no warning about the stuck agent: $out"; fi
# The plist still goes (no resurrection at next login) and the run still succeeds.
if [ ! -e "$PLIST" ]; then pass "removed the plist anyway"; else fail "left the plist behind"; fi
if [ $rc -eq 0 ]; then pass "uninstall still exits 0"; else fail "uninstall exited $rc"; fi
# It must NOT claim it stopped a runtime that a live gateway would respawn.
if has "$out" "Stopped instance"; then fail "claimed it stopped the embedded runtime of a live gateway: $out"; else pass "left the possibly-running gateway + engines alone"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --purge is REFUSED while an agent we could not stop is still registered"
# Deleting the data dir under a live gateway races its Postgres, and the still
# registered KeepAlive agent re-creates a half-state at the same path, so
# "purged" would be a lie. The destructive half is the one to skip.
FB="$(make_fakebin "" 0 stuck)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"; printf 'x\n' > "$PLIST"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_LAUNCHD_TIMEOUT=1 \
        bash "$UNINSTALL" --prefix "$PREFIX" --name test --purge 2>&1)"; rc=$?
if [ -d "$PREFIX/test" ]; then pass "kept the data of a still-running instance"; else fail "purged the data out from under a live gateway: $out"; fi
if has "$out" "NOT deleting the data"; then pass "said so, and how to finish the job"; else fail "purge refusal was silent: $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --purge is REFUSED when the launchd DOMAIN cannot be read"
# The unknown-is-not-a-no half. A shell with no console session cannot see
# gui/<uid>, and `launchctl print` exits non-zero for that exactly as it does
# for "not loaded". Reading the second made --purge delete the cluster of a
# live KeepAlive gateway. The plist is still removed, so it cannot resurrect.
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"; printf 'x\n' > "$PLIST"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_LAUNCHD_TIMEOUT=1 \
        bash "$UNINSTALL" --prefix "$PREFIX" --name test --purge 2>&1)"
if [ -d "$PREFIX/test" ]; then pass "kept the data when the domain could not be read"; else fail "purged on an unreadable domain: $out"; fi
if has "$out" "unreachable"; then pass "named the unreachable domain"; else fail "refusal did not say why: $out"; fi
if [ ! -f "$PLIST" ]; then pass "still removed the plist, so it cannot resurrect"; else fail "left the plist behind: $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --list reports an unreadable launchd domain as unknown, never as stopped"
# --list is what a user reads before deciding to --purge, so it must not
# contradict remove_instance for the same instance in the same shell.
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
# No plist: `instance_status` never reads one. Discovery is the port marker, and
# the label it probes is derived from the slug.
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --list 2>&1)"
if has "$out" "unknown"; then pass "--list says unknown"; else fail "--list did not report unknown: $out"; fi
if has "$out" "(stopped)"; then fail "--list called an unreadable domain stopped: $out"; else pass "--list does not claim stopped"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --all --purge keeps the SHARED runtime and drops the purged banner when a gateway is live"
# The runtime holds the binaries the live gateway is executing, and launchd would
# try to respawn it from a path we just deleted. And a banner reading
# "uninstalled + purged" over data still on disk is the one thing it must not say.
FB="$(make_fakebin "" 0 stuck)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test" "$PREFIX/runtime/$STEM" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
printf 'x\n' > "$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' LUCIDOS_LAUNCHD_TIMEOUT=1 \
        bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
if [ -e "$PREFIX/runtime" ]; then pass "kept the shared runtime the live gateway is running from"; else fail "deleted the runtime under a live gateway: $out"; fi
if has "$out" "uninstalled + purged"; then fail "claimed a purge that did not happen: $out"; else pass "banner does not claim it purged"; fi
if has "$out" "Did NOT delete this data"; then pass "named the data it kept"; else fail "kept data was not reported: $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --purge still deletes when the agent DOES go away"
# The guard above must not become a blanket refusal: the normal path still purges.
FB="$(make_fakebin "" 0 2)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
fake_purge_gateway "$PREFIX"
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"; printf 'x\n' > "$PLIST"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$UNINSTALL" --prefix "$PREFIX" --name test --purge 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$PREFIX/test" ]; then pass "purged normally once the agent left the domain"; else fail "expected a normal purge (rc=$rc): $out"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: --all --purge drops this prefix's install record and keeps the others"
FB="$(make_fakebin "" 0 2)"; PREFIX="$(mktemp -d)"; OTHER="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
fake_purge_gateway "$PREFIX"
mkdir -p "$PREFIX/test" "$FAKEHOME/Library/LaunchAgents"; printf '5300\n' > "$PREFIX/test/port"
printf 'x\n' > "$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"
lucidos_record_install "$PREFIX" "$PREFIX/test"
lucidos_record_install "$OTHER" "$OTHER/test"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
records="$(cat "$LUCIDOS_PRIVATE_DIR"/installs/* 2>&1)"
if [ $rc -eq 0 ] && [ ! -e "$PREFIX/runtime" ] && ! has "$records" "$PREFIX/"; then pass "dropped the purged prefix's record"; else fail "record kept (rc=$rc): $records: $out"; fi
if has "$records" "$OTHER/test"; then pass "kept the other install's record"; else fail "lost the other record: $records"; fi
rm -rf "$FB" "$PREFIX" "$OTHER" "$FAKEHOME"

# ── INTEGRATION: uninstall --list ────────────────────────────────────────────
echo ""
echo "test: uninstall.sh --list shows installed instances + ports (fake managers, no real launchd)"
FB="$(make_fakebin "" 1)"   # launchctl print → not loaded; systemctl → unavailable
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/default" "$PREFIX/test" "$PREFIX/runtime"
printf '5252\n' > "$PREFIX/default/port"; printf '5300\n' > "$PREFIX/test/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --list 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "default" && has "$out" "5252" && has "$out" "test" && has "$out" "5300"; then
    pass "--list shows both instances + ports"
else
    fail "expected a listing of default+test (rc=$rc): $out"
fi
if has "$out" "runtime"; then fail "--list should not show the shared runtime as an instance"; else pass "--list skips the shared runtime"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: uninstall --help documents --purge + data-safety ────────────
echo ""
echo "test: uninstall.sh --help documents --name/--all/--purge and the data-safe default"
out="$(bash "$UNINSTALL" --help 2>&1)"
for tok in --name --all --list --purge "KEEP data"; do
    if has "$out" "$tok"; then pass "uninstall --help documents '$tok'"; else fail "uninstall --help missing '$tok'"; fi
done

# ── INTEGRATION: uninstall --name (no --purge) keeps data ────────────────────
echo ""
echo "test: uninstall.sh --name (no --purge) keeps the instance data, reports it"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test"; printf '5300\n' > "$PREFIX/test/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --name test 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ -d "$PREFIX/test" ] && has "$out" "Left your data in place"; then
    pass "no-purge uninstall kept the instance data + reported it"
else
    fail "expected a data-safe no-purge uninstall (rc=$rc, kept=$([ -d "$PREFIX/test" ] && echo y || echo n)): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: uninstall --name --purge removes that instance's data ───────
echo ""
echo "test: uninstall.sh --name --purge removes the instance (plist + data) but not siblings"
FB="$(make_fakebin "" 0)"   # launchctl print → loaded, so the bootout + plist-removal path runs
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test" "$PREFIX/default" "$FAKEHOME/Library/LaunchAgents"
fake_purge_gateway "$PREFIX"
printf '5300\n' > "$PREFIX/test/port"; printf '5252\n' > "$PREFIX/default/port"
PLIST="$FAKEHOME/Library/LaunchAgents/com.lucidos.gateway.test.plist"; printf 'x\n' > "$PLIST"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --name test --purge 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$PREFIX/test" ] && [ ! -e "$PLIST" ] && [ -d "$PREFIX/default" ]; then
    pass "--name --purge removed test (data + plist), left default + runtime intact"
else
    fail "expected only 'test' removed (rc=$rc, test=$([ -e "$PREFIX/test" ] && echo y||echo n), default=$([ -d "$PREFIX/default" ] && echo y||echo n)): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo "test: a managed purge keeps the registry and runtime if ownership cannot be verified"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test/config" "$PREFIX/runtime/current" "$FAKEHOME/.lucidos/workspaces/demo"
printf '5300\n' > "$PREFIX/test/port"
printf '{"workspaces": []}\n' > "$PREFIX/test/config/workspaces.json"
: > "$PREFIX/test/managed-workspaces"
gateway="$(service_runtime_program "$PREFIX/runtime/current")"
cat > "$gateway" <<'FAKE_GATEWAY'
#!/bin/sh
case "$1" in
    --build-id) printf 'workspace-storage\n' ;;
    --purge-install-data) printf '%s\n' "$2" > "$HOME/purge-attempt"; return_code=1 ;;
esac
exit "${return_code:-0}"
FAKE_GATEWAY
chmod +x "$gateway"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
if [ "$rc" -ne 0 ] && [ "$(cat "$FAKEHOME/purge-attempt" 2>/dev/null)" = "$PREFIX/test" ] \
    && [ -f "$PREFIX/test/config/workspaces.json" ] && [ -x "$gateway" ] \
    && [ -d "$FAKEHOME/.lucidos/workspaces/demo" ] && ! has "$out" "uninstalled + purged"; then
    pass "native refusal kept the registry, workspace and runtime"
else
    fail "expected a failed managed purge that retained data (rc=$rc): $out"
fi
rm -f "$gateway"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
if [ "$rc" -ne 0 ] && [ -f "$PREFIX/test/config/workspaces.json" ] && ! has "$out" "uninstalled + purged"; then
    pass "a marked install never falls back to legacy deletion"
else
    fail "expected refusal without a compatible runtime (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo "test: legacy purge refuses without an ownership verifier"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test/config" "$PREFIX/test/adopted" "$PREFIX/runtime/current"
printf '5300\n' > "$PREFIX/test/port"
printf '{"workspaces":[{"id":"adopted","dir":"%s"}]}\n' "$PREFIX/test/adopted" > "$PREFIX/test/config/workspaces.json"
printf 'user files\n' > "$PREFIX/test/adopted/keep.txt"
gateway="$(service_runtime_program "$PREFIX/runtime/current")"
printf '#!/bin/sh\nprintf "old-build-id\\n"\n' > "$gateway"
chmod +x "$gateway"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
if [ "$rc" -ne 0 ] && [ -f "$PREFIX/test/adopted/keep.txt" ] && [ -x "$gateway" ] \
    && has "$out" "compatible gateway" && ! has "$out" "uninstalled + purged"; then
    pass "legacy purge kept the adopted workspace and runtime"
else
    fail "legacy purge must refuse with no compatible gateway (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: uninstall --all --purge removes every instance + the runtime ─
echo ""
echo "test: uninstall.sh --all --purge removes every instance AND the shared runtime"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/default" "$PREFIX/test" "$PREFIX/runtime/$STEM"
fake_purge_gateway "$PREFIX"
printf '5252\n' > "$PREFIX/default/port"; printf '5300\n' > "$PREFIX/test/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$PREFIX/default" ] && [ ! -e "$PREFIX/test" ] && [ ! -e "$PREFIX/runtime" ]; then
    pass "--all --purge removed every instance + the shared runtime"
else
    fail "expected a full purge (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: uninstall.sh --all --purge forgets the local certificate, unless the .app or a gateway still uses it"
# The CLI is a stub that records its arguments outside the runtime the purge
# deletes, so no real keychain or NSS database is touched.
forget_fixture() {
    FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
    mkdir -p "$PREFIX/test" "$PREFIX/runtime/$STEM"; printf '5300\n' > "$PREFIX/test/port"
    ln -s "$PREFIX/runtime/$STEM" "$PREFIX/runtime/current"
    fake_purge_gateway "$PREFIX"
    printf '#!/bin/sh\necho "$*" >> "%s/ran"\n' "$FAKEHOME" > "$PREFIX/runtime/$STEM/lucidos"
    chmod +x "$PREFIX/runtime/$STEM/lucidos"
    # pgrep answers from the fixture, never the host's process table.
    fake_pgrep "${1:-1}"
}
# fake_pgrep <exit>: 0 finds a gateway, 1 finds none, 2 fails.
fake_pgrep() {
    printf '#!/bin/sh\nexit %s\n' "$1" > "$FB/pgrep"
    chmod +x "$FB/pgrep"
}
forget_fixture
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"
# This machine may legitimately have /Applications/Lucidos.app, which keeps it.
if [ -e /Applications/Lucidos.app ]; then
    pass "skipped: /Applications/Lucidos.app exists here and keeps the certificate"
elif [ "$(cat "$FAKEHOME/ran" 2>/dev/null)" = "tls forget" ]; then
    pass "the purge ran lucidos tls forget"
else
    fail "expected 'tls forget' before the runtime went: $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"
forget_fixture
mkdir -p "$FAKEHOME/Applications/Lucidos.app/Contents"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"
if [ ! -e "$FAKEHOME/ran" ] && has "$out" "Kept the local certificate"; then
    pass "a present .app keeps the local certificate"
else
    fail "forgot the certificate the .app still uses: $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"
for answer in 0 2; do
    forget_fixture "$answer"
    out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix "$PREFIX" --all --purge 2>&1)"
    if [ -e /Applications/Lucidos.app ]; then
        pass "skipped: /Applications/Lucidos.app exists here and keeps the certificate first"
    elif [ ! -e "$FAKEHOME/ran" ] && has "$out" "gateway for this user may still use it"; then
        pass "pgrep exit $answer keeps the local certificate"
    else
        fail "pgrep exit $answer forgot the certificate: $out"
    fi
    rm -rf "$FB" "$PREFIX" "$FAKEHOME"
done

# ── INTEGRATION: uninstall --all with ZERO instances (bash 3.2 empty-array) ──
echo ""
echo "test: uninstall.sh --all with no instances is a clean no-op (no empty-array crash)"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/runtime"   # only the shared runtime; NO instance dirs
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' /bin/bash "$UNINSTALL" --prefix "$PREFIX" --all 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "No Lucidos instances"; then
    pass "--all with zero instances is a clean no-op under stock /bin/bash"
else
    fail "expected a clean no-op (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: uninstall.sh takes a relative --prefix"
FB="$(make_fakebin "" 1)"; WORK="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$WORK/pfx/default"; printf '5252\n' > "$WORK/pfx/default/port"
out="$(cd "$WORK" && PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$UNINSTALL" --prefix pfx --name default 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "$WORK/pfx/default"; then
    pass "the kept folder is named by its full path"
else
    fail "expected $WORK/pfx/default in the summary (rc=$rc): $out"
fi
rm -rf "$FB" "$WORK" "$FAKEHOME"

# ── INTEGRATION: uninstall removes the systemd unit FILE without a user bus ───
echo ""
echo "test: uninstall.sh removes the systemd unit file even when the user bus is unreachable"
# The fake systemctl always exits 1 → `systemctl --user show-environment` fails,
# emulating a bare ssh session with no XDG_RUNTIME_DIR/bus. The unit FILE must
# still be removed (else the \"uninstalled\" service resurrects at next boot);
# the running stack is left alone (a bus-less shell can't stop the gateway, and
# killing its engines would only make it respawn them).
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/test"; printf '5300\n' > "$PREFIX/test/port"
UNITF="$FAKEHOME/.config/systemd/user/lucidos-gateway-test.service"
mkdir -p "$(dirname "$UNITF")"; printf '[Unit]\n' > "$UNITF"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" XDG_CONFIG_HOME='' LUCIDOS_GATEWAY_DATA='' \
        bash "$UNINSTALL" --prefix "$PREFIX" --name test 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$UNITF" ]; then
    pass "unit file removed despite the unreachable user bus"
else
    fail "expected the unit file gone (rc=$rc, present=$([ -e "$UNITF" ] && echo y || echo n)): $out"
fi
if has "$out" "session unreachable"; then pass "warned that a running service can't be stopped from here"; else fail "missing the unreachable-bus warning: $out"; fi
if [ -d "$PREFIX/test" ]; then pass "instance data kept (no --purge)"; else fail "data deleted without --purge"; fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── INTEGRATION: an instance whose folders only its unit records ─────────────
echo ""
echo "test: uninstall.sh finds an instance through its unit"
# Real rendered units under a fake HOME. The gateway fake purges any folder with
# a port file, and logs it, so a wrong target shows.
unit_fixture() {
    FB="$(make_fakebin "" 1)"; BOX="$(cd "$(mktemp -d)" && pwd -P)"
    FAKEHOME="$BOX/home"; PREFIX="$BOX/a"; OTHER="$BOX/b"
    mkdir -p "$FAKEHOME"
    fake_pgrep 1
    unit_runtime "$PREFIX"; unit_runtime "$OTHER"
}
unit_runtime() {   # <prefix>
    local gateway; gateway="$(service_runtime_program "$1/runtime/current")"
    mkdir -p "$(dirname "$gateway")"
    cat > "$gateway" <<'FAKE_GATEWAY'
#!/bin/sh
case "$1" in
    --build-id) printf 'workspace-storage\n' ;;
    --purge-install-data)
        [ -z "${FAKE_PURGE_FAILS:-}" ] || exit 1
        [ -f "$2/port" ] && rm -rf -- "$2" ;;
    *) exit 1 ;;
esac
FAKE_GATEWAY
    printf '#!/bin/sh\nexit 0\n' > "$(service_runtime_cli "$1/runtime/current")"
    chmod +x "$gateway" "$(service_runtime_cli "$1/runtime/current")"
}
unit_file() { service_launchd_plist_path "$FAKEHOME" "$1"; }
add_unit() {   # <slug> <prefix> <data> <port>
    mkdir -p "$3"; printf '%s\n' "$4" > "$3/port"
    service_write_file "$(unit_file "$1")" "$(service_launchd_plist "$(service_launchd_label "$1")" \
        "$(service_runtime_program "$2/runtime/current")" "$3" /dev/null /dev/null \
        "$(service_runtime_env_pairs "$2/runtime/current" "$3" "$4")")"
}
un() {   # <LUCIDOS_GATEWAY_DATA> <uninstall.sh args...>
    local data="$1"; shift
    # The real bus and launchd stay out of reach: the fakes answer for both.
    PATH="$FB:$PATH" HOME="$FAKEHOME" XDG_CONFIG_HOME='' LUCIDOS_PREFIX='' LUCIDOS_INSTANCE='' \
        LUCIDOS_GATEWAY_DATA="$data" bash "$UNINSTALL" "$@" 2>&1
}
expect() {   # <label> <output> <test args...>: one condition
    local label="$1" output="$2"; shift 2
    if "$@"; then pass "$label"; else fail "$label ($*): $output"; fi
}
hasnt() { ! has "$@"; }
gone() { [ ! -e "$1" ]; }
# launchd answers for its domain, as it does in a login session.
reachable() { printf 'loaded\n' > "$FB/state/st.$(id -u)"; }

unit_fixture; reachable
add_unit default "$PREFIX" "$BOX/mnt/my data" 5252
add_unit away "$OTHER" "$BOX/mnt/away" 5300
out="$(un '' --prefix "$PREFIX" --list)"
expect "--list shows the custom folder" "$out" has "$out" "$BOX/mnt/my data"
expect "--list shows its port" "$out" has "$out" 5252
expect "--list leaves out an instance of another prefix" "$out" hasnt "$out" "away"

before="$(cat "$(unit_file default)")"
for how in "--name default" "--all"; do
    # shellcheck disable=SC2086 # two words on purpose
    out="$(un '' --prefix "$PREFIX" $how --purge)"; rc=$?
    expect "$how --purge refuses a custom folder" "$out" [ "$rc" -ne 0 ]
    expect "$how --purge prints the exact command" "$out" has "$out" "LUCIDOS_GATEWAY_DATA=$(printf '%q' "$BOX/mnt/my data") sh -s -- --name default --prefix $PREFIX --purge"
    expect "$how --purge kept the folder" "$out" [ -f "$BOX/mnt/my data/port" ]
    expect "$how --purge kept the unit" "$out" [ "$(cat "$(unit_file default)" 2>/dev/null)" = "$before" ]
    expect "$how --purge kept the runtime" "$out" [ -d "$PREFIX/runtime" ]
done

out="$(un '' --prefix "$PREFIX" --name default)"; rc=$?
expect "a plain uninstall succeeds" "$out" [ "$rc" -eq 0 ]
expect "a plain uninstall removes the unit" "$out" gone "$(unit_file default)"
expect "it keeps the custom folder and names it" "$out" has "$out" "$BOX/mnt/my data"
expect "it says how to reuse or delete that folder" "$out" has "$out" "LUCIDOS_GATEWAY_DATA="
out="$(un '' --prefix "$PREFIX" --all --purge)"; rc=$?
expect "--all --purge with none left keeps the runtime" "$out" [ -d "$PREFIX/runtime" ]
expect "it names the runtime" "$out" has "$out" "$PREFIX/runtime"
expect "it claims no purge" "$out" hasnt "$out" "uninstalled + purged"
out="$(un "$BOX/mnt/my data" --prefix "$PREFIX" --name default --purge)"; rc=$?
expect "a kept custom folder can still be purged by name" "$out" gone "$BOX/mnt/my data"
expect "that purge succeeds" "$out" [ "$rc" -eq 0 ]
expect "the other prefix is untouched" "$out" [ -f "$(unit_file away)" ]
expect "and so is its data" "$out" [ -f "$BOX/mnt/away/port" ]
rm -rf "$FB" "$BOX"

echo ""
echo "test: a purge that names the custom folder deletes it"
unit_fixture; reachable
add_unit default "$PREFIX" "$BOX/mnt/data" 5252
out="$(FAKE_PURGE_FAILS=1 un "$BOX/mnt/data" --prefix "$PREFIX" --name default --purge)"; rc=$?
expect "a failed purge fails the run" "$out" [ "$rc" -ne 0 ]
out="$(un '' --prefix "$PREFIX" --all --purge)"
expect "after it, --all --purge keeps the runtime the folder needs" "$out" [ -d "$PREFIX/runtime" ]
add_unit default "$PREFIX" "$BOX/mnt/data" 5252
out="$(un "$BOX/mnt/data" --prefix "$PREFIX" --name default --purge)"; rc=$?
expect "the named folder is deleted" "$out" gone "$BOX/mnt/data"
expect "its unit is removed" "$out" gone "$(unit_file default)"
out="$(un '' --prefix "$PREFIX" --all --purge)"
expect "a finished purge still names the runtime" "$out" has "$out" "$PREFIX/runtime"
expect "and the certificate" "$out" has "$out" "tls forget"
rm -rf "$FB" "$BOX"

echo ""
echo "test: --all --purge stays inside its prefix"
unit_fixture; reachable
add_unit default "$PREFIX" "$PREFIX/default" 5252
add_unit away "$OTHER" "$OTHER/away" 5300
away="$(cat "$(unit_file away)")"
out="$(un '' --prefix "$PREFIX" --all --purge)"
expect "this prefix's instance and runtime are gone" "$out" gone "$PREFIX/runtime"
expect "the other unit is unchanged" "$out" [ "$(cat "$(unit_file away)")" = "$away" ]
expect "the other data is kept" "$out" [ -f "$OTHER/away/port" ]
expect "the other runtime is kept" "$out" [ -d "$OTHER/runtime" ]
rm -rf "$FB" "$BOX"
# The same name in both: the unit serves the other prefix, and the folder here
# is leftover data.
unit_fixture; reachable
add_unit default "$OTHER" "$OTHER/default" 5252
mkdir -p "$PREFIX/default"; printf '5252\n' > "$PREFIX/default/port"
unit="$(cat "$(unit_file default)")"
out="$(un '' --prefix "$PREFIX" --all --purge)"
expect "leftover data of the same name is purged" "$out" gone "$PREFIX/default"
expect "the unit of the other prefix is unchanged" "$out" [ "$(cat "$(unit_file default)" 2>/dev/null)" = "$unit" ]
expect "its data is kept" "$out" [ -f "$OTHER/default/port" ]
out="$(un '' --prefix "$PREFIX" --name default)"; rc=$?
expect "--name stops when the instance is elsewhere" "$out" [ "$rc" -ne 0 ]
expect "and prints the prefix to use" "$out" has "$out" "--prefix $OTHER"
out="$(un "$OTHER/default" --prefix "$PREFIX" --name default --purge)"; rc=$?
expect "naming a live folder of another prefix is refused" "$out" [ "$rc" -ne 0 ]
expect "and that folder is kept" "$out" [ -f "$OTHER/default/port" ]
unit_runtime "$PREFIX"
out="$(un "$BOX/kept" --prefix "$OTHER" --name default)"; rc=$?
expect "a plain uninstall naming another folder stops" "$out" [ "$rc" -ne 0 ]
expect "and says which folder the instance uses" "$out" has "$out" "$OTHER/default"
expect "and keeps its unit" "$out" [ -f "$(unit_file default)" ]
mkdir -p "$BOX/kept"; printf '5252\n' > "$BOX/kept/port"
out="$(un "$BOX/kept" --prefix "$PREFIX" --name default --purge)"
expect "LUCIDOS_GATEWAY_DATA purges a kept folder of the same name" "$out" gone "$BOX/kept"
expect "and leaves the unit of the other prefix" "$out" [ -f "$(unit_file default)" ]
rm -rf "$FB" "$BOX"

echo ""
echo "test: an instance whose runtime moved is removed from its old prefix"
for purge in "" --purge; do
    unit_fixture; reachable
    add_unit default "$OTHER" "$PREFIX/default" 5252
    # Only the moved runtime can purge.
    rm -f "$(service_runtime_program "$PREFIX/runtime/current")"
    # shellcheck disable=SC2086 # empty on purpose
    out="$(un '' --prefix "$PREFIX" --name default $purge)"; rc=$?
    expect "uninstall ${purge:-without --purge} succeeds" "$out" [ "$rc" -eq 0 ]
    expect "the unit is gone" "$out" gone "$(unit_file default)"
    if [ -n "$purge" ]; then
        expect "the data is gone" "$out" gone "$PREFIX/default"
    else
        expect "the data is kept" "$out" [ -f "$PREFIX/default/port" ]
    fi
    rm -rf "$FB" "$BOX"
done

echo ""
echo "test: a folder that another instance's service uses is never touched"
unit_fixture; reachable
add_unit default "$PREFIX" "$PREFIX/odd" 5252
out="$(un '' --prefix "$PREFIX" --list)"
expect "--list shows one instance, not two" "$out" hasnt "$out" "odd  "
out="$(un '' --prefix "$PREFIX" --name odd --purge)"; rc=$?
expect "--name odd is refused" "$out" [ "$rc" -ne 0 ]
expect "and names the owner" "$out" has "$out" "'default'"
expect "the folder is kept" "$out" [ -f "$PREFIX/odd/port" ]
# Two services on one folder: either can go, and the data waits for the last.
add_unit twin "$PREFIX" "$PREFIX/odd" 5252
out="$(un "$PREFIX/odd" --prefix "$PREFIX" --name twin --purge)"; rc=$?
expect "a purge of a shared folder is refused" "$out" [ "$rc" -ne 0 ]
expect "and keeps the folder" "$out" [ -f "$PREFIX/odd/port" ]
out="$(un '' --prefix "$PREFIX" --name twin)"; rc=$?
expect "a plain uninstall removes the extra service" "$out" gone "$(unit_file twin)"
expect "and leaves the other" "$out" [ -f "$(unit_file default)" ]
rm -rf "$FB" "$BOX"

echo ""
echo "test: a unit that cannot be read stops the run before any change"
unit_fixture; reachable
add_unit default "$PREFIX" "$BOX/mnt/data" 5252
UF="$(unit_file default)"
sed 's|<key>LUCIDOS_GATEWAY_DATA</key>|& <!-- edited -->|' "$UF" > "$UF.new"; mv "$UF.new" "$UF"
for args in "--name default" "--name default --purge" "--all --purge"; do
    # shellcheck disable=SC2086 # words on purpose
    out="$(un '' --prefix "$PREFIX" $args)"; rc=$?
    expect "$args stops" "$out" [ "$rc" -ne 0 ]
    expect "$args names the unit" "$out" has "$out" "$UF"
    expect "$args keeps the unit" "$out" [ -f "$UF" ]
done
add_unit good "$PREFIX" "$PREFIX/good" 5300
out="$(un '' --prefix "$PREFIX" --name good --purge)"; rc=$?
expect "a purge refuses beside an unreadable unit" "$out" [ "$rc" -ne 0 ]
expect "and changes nothing" "$out" [ -f "$PREFIX/good/port" ]
out="$(un "$BOX/mnt/data" --prefix "$PREFIX" --name default --purge)"; rc=$?
expect "LUCIDOS_GATEWAY_DATA gets past the refusal" "$out" gone "$BOX/mnt/data"
rm -rf "$FB" "$BOX"

# ── INTEGRATION: install.sh --uninstall delegates to uninstall.sh ─────────────
echo ""
echo "test: install.sh --uninstall --all --purge delegates to uninstall.sh"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
fake_purge_gateway "$PREFIX"
mkdir -p "$PREFIX/default"; printf '5252\n' > "$PREFIX/default/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' bash "$INSTALL" --uninstall --all --purge --prefix "$PREFIX" 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ ! -e "$PREFIX/default" ] && has "$out" "uninstalled + purged"; then
    pass "install.sh --uninstall routed through uninstall.sh and purged"
else
    fail "expected install.sh --uninstall to delegate + purge (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

# ── PURE: the OTHER install vehicle, and the Rust it must agree with ─────────
echo ""
echo "test: the macOS .app report names every path the bundle owns"
paths="$(service_desktop_app_paths /Users/me)"
for want in \
    "/Applications/Lucidos.app" \
    "/Users/me/Applications/Lucidos.app" \
    "/Users/me/Library/LaunchAgents/com.lucidos.engine.plist" \
    "/Users/me/Library/LaunchAgents/com.lucidos.client.plist" \
    "/Users/me/Library/Application Support/com.lucidos.app"; do
    if has "$paths" "$want"; then pass "names $want"; else fail "missing $want: $paths"; fi
done

echo ""
echo "test: the report says what it found and how to remove it, and says nothing about nothing"
rep="$(service_desktop_app_report "/Applications/Lucidos.app")"
if has "$rep" "cannot remove it" && has "$rep" "/Applications/Lucidos.app" \
   && has "$rep" "Uninstall Lucidos"; then
    pass "the report names the bundle and the menu item that removes it"
else
    fail "unexpected report: $rep"
fi
if [ -z "$(service_desktop_app_report)" ]; then
    pass "no bundle, no report"
else
    fail "a report with no paths must be empty"
fi

# The same layout is now encoded in three languages. This is the guard that
# stops a rename landing in one of them: the shell literals above are read out
# of the Rust crate that declares them, so a drift fails here rather than at a
# user whose uninstaller names an agent that no longer exists.
echo ""
echo "test: the shell's bundle paths match the constants lucidos-installs declares"
RUST_INSTALLS="$PROJECT_DIR/crates/lucidos-installs/src/lib.rs"
rust_const() {
    sed -n "s/^pub const $1: &str = \"\(.*\)\";\$/\1/p" "$RUST_INSTALLS"
}
if [ ! -f "$RUST_INSTALLS" ]; then
    fail "crates/lucidos-installs/src/lib.rs is gone; the shell report has no source of truth"
else
    for pair in \
        "BUNDLE_IDENTIFIER:$(service_bundle_identifier)" \
        "BUNDLE_NAME:$(service_bundle_name)"; do
        name="${pair%%:*}"; shell_value="${pair#*:}"
        rust_value="$(rust_const "$name")"
        if [ -n "$rust_value" ] && [ "$rust_value" = "$shell_value" ]; then
            pass "$name agrees ($shell_value)"
        else
            fail "$name: shell says '$shell_value', Rust says '${rust_value:-<not found>}'"
        fi
    done
    labels="$(service_desktop_agent_labels | tr '\n' ' ')"
    for name in SERVICE_AGENT_LABEL LOGIN_AGENT_LABEL; do
        rust_value="$(rust_const "$name")"
        if [ -n "$rust_value" ] && has "$labels" "$rust_value"; then
            pass "$name agrees ($rust_value)"
        else
            fail "$name: Rust says '${rust_value:-<not found>}', shell lists '$labels'"
        fi
    done
fi

# ── INTEGRATION: an uninstall that leaves a bundle behind says so ────────────
echo ""
echo "test: uninstall.sh reports a macOS .app it cannot remove"
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/default"; printf '5252\n' > "$PREFIX/default/port"
mkdir -p "$FAKEHOME/Applications/Lucidos.app/Contents"
mkdir -p "$FAKEHOME/Library/LaunchAgents"
printf '<plist/>\n' > "$FAKEHOME/Library/LaunchAgents/com.lucidos.engine.plist"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$UNINSTALL" --prefix "$PREFIX" --name default 2>&1)"; rc=$?
if [ $rc -eq 0 ] && has "$out" "cannot remove it" \
   && has "$out" "$FAKEHOME/Applications/Lucidos.app" \
   && has "$out" "com.lucidos.engine.plist"; then
    pass "the bundle and its launch agent are both named"
else
    fail "expected the bundle reported (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: uninstall.sh names only a bundle that is actually there"
# The machine running this may legitimately have /Applications/Lucidos.app, so
# the assertion is that the FAKE home's bundle is not invented. "Nothing at all
# means nothing reported" is pinned in-process just below, where both search
# roots can be empty.
FB="$(make_fakebin "" 1)"; PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"
mkdir -p "$PREFIX/default"; printf '5252\n' > "$PREFIX/default/port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA='' \
        bash "$UNINSTALL" --prefix "$PREFIX" --name default 2>&1)"; rc=$?
if [ $rc -eq 0 ] && ! has "$out" "$FAKEHOME/Applications/Lucidos.app"; then
    pass "a bundle that is not installed is not named"
else
    fail "expected no invented bundle (rc=$rc): $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME"

echo ""
echo "test: an empty machine produces no bundle report at all"
EMPTY_HOME="$(mktemp -d)"; EMPTY_APPS="$(mktemp -d)"
found="$(service_desktop_app_present "$EMPTY_HOME" "$EMPTY_APPS")"
if [ -z "$found" ]; then
    pass "nothing installed, nothing found"
else
    fail "expected no paths, got: $found"
fi
mkdir -p "$EMPTY_APPS/Lucidos.app"
found="$(service_desktop_app_present "$EMPTY_HOME" "$EMPTY_APPS")"
if [ "$found" = "$EMPTY_APPS/Lucidos.app" ]; then
    pass "a bundle in the system applications dir is found, and nothing else is"
else
    fail "expected only the bundle, got: $found"
fi
rm -rf "$EMPTY_HOME" "$EMPTY_APPS"

echo ""
echo "test: the .app's configured port is read, not assumed"
PORTHOME="$(mktemp -d)"
if [ "$(service_desktop_app_port "$PORTHOME")" = "5252" ]; then
    pass "no persisted port falls back to the stable default"
else
    fail "expected 5252, got $(service_desktop_app_port "$PORTHOME")"
fi
mkdir -p "$PORTHOME/Library/Application Support/com.lucidos.app/config"
printf '59240\n' > "$PORTHOME/Library/Application Support/com.lucidos.app/config/engine-port"
if [ "$(service_desktop_app_port "$PORTHOME")" = "59240" ]; then
    pass "a persisted engine-port wins"
else
    fail "expected 59240, got $(service_desktop_app_port "$PORTHOME")"
fi
printf 'nonsense\n' > "$PORTHOME/Library/Application Support/com.lucidos.app/config/engine-port"
if [ "$(service_desktop_app_port "$PORTHOME")" = "5252" ]; then
    pass "an unreadable engine-port falls back rather than reporting nonsense"
else
    fail "expected the default for an unreadable port file"
fi
rm -rf "$PORTHOME"

# ── INTEGRATION: install.sh says when it lands on the .app's own port ────────
echo ""
echo "test: install.sh warns when this instance takes the port the .app expects"
# The bundle is pinned at a FREE port, so the case is reachable on a machine
# that already runs the real app on 5252. install.sh's own fail-closed refusal
# covers a port genuinely in use; this covers an app that is installed but not
# running, where nothing used to say the two would collide at its next launch.
FB="$(make_fakebin Darwin 0)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"; DATA="$PREFIX/clash"
mkdir -p "$FAKEHOME/Applications/Lucidos.app/Contents"
mkdir -p "$FAKEHOME/Library/Application Support/com.lucidos.app/config"
printf '59241\n' > "$FAKEHOME/Library/Application Support/com.lucidos.app/config/engine-port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA="$DATA" LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name clash --port 59241 2>&1)"
if has "$out" "which is also the app's port"; then
    pass "warned about the shared port"
else
    fail "expected a shared-port warning: $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME" "$REL"

echo ""
echo "test: install.sh reports a coexisting .app on a different port as ordinary"
FB="$(make_fakebin Darwin 0)"
REL="$(new_release_dir)"; TARBALL="$REL/$STEM.tar.gz"
PREFIX="$(mktemp -d)"; FAKEHOME="$(mktemp -d)"; DATA="$PREFIX/coex"
mkdir -p "$FAKEHOME/Applications/Lucidos.app/Contents"
mkdir -p "$FAKEHOME/Library/Application Support/com.lucidos.app/config"
printf '59242\n' > "$FAKEHOME/Library/Application Support/com.lucidos.app/config/engine-port"
out="$(PATH="$FB:$PATH" HOME="$FAKEHOME" LUCIDOS_GATEWAY_DATA="$DATA" LUCIDOS_HEALTH_TIMEOUT=1 \
        bash "$INSTALL" --from-tarball "$TARBALL" --prefix "$PREFIX" --name coex --port 59243 2>&1)"
if has "$out" "so the two coexist" && ! has "$out" "which is also the app's port"; then
    pass "two ports, two installs, no warning"
else
    fail "expected a plain coexistence note: $out"
fi
rm -rf "$FB" "$PREFIX" "$FAKEHOME" "$REL"

echo ""
echo "service: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
