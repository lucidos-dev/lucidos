#!/usr/bin/env bash
#
# Run the lucidos-engine test suite against a DEDICATED, disposable Postgres
# (pgvector) container, so `make test` works whether or not any workspace
# engine happens to be running.
#
# The engine's integration tests (`setup_test_db` in src/test_support.rs) read
# TEST_DATABASE_URL and CREATE/DROP throwaway `lucidos_test_*` databases on it.
# This script provisions that database and exports the URL. Without it the tests
# fall back to a hardcoded localhost:5432 that only exists if a workspace PG
# happens to be up — the fragile setup that made ~470 tests "fail" the moment
# every workspace container exited.
#
# Why a DEDICATED container (`lucidos-pg-test`), not a workspace's PG:
#   - tests CREATE/DROP databases; pointing them at a dev workspace's
#     PG would mutate that instance and couple test runs to a running workspace.
#   - isolation is by name + port + image; nothing else touches this container.
#
# This script NEVER broad-kills. (The previous test-engine.sh was deleted for
# `pkill -f cognos-engine`, which killed unrelated processes — see AGENTS.md
# "Never kill broadly".) It only ever touches its own `lucidos-pg-test`
# container by exact name.
#
# Cleanup: tests DROP their throwaway `lucidos_test_*` database in
# teardown_test_db, but a PANICKING test exits first and leaks its database.
# An EXIT trap (`sweep_orphan_test_dbs`) drops every leftover `lucidos_test_*`
# DB after the run, so mem/disk inside the container is reclaimed after every
# invocation regardless of how individual tests ended. Each test database is a
# clone of a migrated `lucidos_template_*` database, one per migration set,
# which the sweep keeps. setup_test_db builds and retires those itself.
#
# Usage:
#   ./scripts/test-engine.sh                  # all engine library + integration suites
#   ./scripts/test-engine.sh --engine        # orchestration library + integration tests
#   ./scripts/test-engine.sh --core          # core library + integration tests
#   ./scripts/test-engine.sh --agents        # agent API library + integration tests
#   ./scripts/test-engine.sh --package <name> # only the named packages (repeatable)
#                                             # with a suite flag, adds to that suite
#   ./scripts/test-engine.sh --package-targets # include executable and doc tests too
#   ./scripts/test-engine.sh --full           # full library and executable package suites
#   ./scripts/test-engine.sh --fresh          # recreate the test DB container first
#   ./scripts/test-engine.sh -- <cargo args>  # everything after -- is appended to
#                                             # the `cargo test` invocation verbatim.
#                                             # To filter by test name (one or many)
#                                             # or pass harness flags, include a second
#                                             # -- so they reach the test binary:
#                                             #   -- -- migration_tests
#                                             #   -- -- mymod another_mod --test-threads=4
#
# Env:
#   LUCIDOS_TEST_PG_PORT         host port for the test container (default 5510)
#   LUCIDOS_TEST_DATABASE_URL    an external Postgres with pgvector instead of the
#                                container: a macOS CI runner has no Docker. No
#                                container is touched, and the sweep runs there.
#   LUCIDOS_TEST_RUN_LIMIT_SECS  stop a test run that outlives this, compile excluded
#                                (default RUN_LIMIT_DEFAULT_SECS below). A hung
#                                test then exits 124 and frees its build slot.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"

# The workspaces' image and user: PG_IMAGE and PG_USER.
# shellcheck source=scripts/lib/workspace_constants.sh
source "$SCRIPT_DIR/lib/workspace_constants.sh"
# shellcheck source=scripts/lib/pg_client_version.sh
source "$SCRIPT_DIR/lib/pg_client_version.sh"
# shellcheck source=scripts/lib/pg_ready.sh
source "$SCRIPT_DIR/lib/pg_ready.sh"
# shellcheck source=scripts/lib/test_tmpdir.sh
source "$SCRIPT_DIR/lib/test_tmpdir.sh"
# A fixed password, unlike the shared cluster's minted one: this container holds
# only throwaway test databases, and it listens on loopback alone.
TEST_PG_PASSWORD="lucidos"
PG_CONTAINER="lucidos-pg-test"
PG_PORT="${LUCIDOS_TEST_PG_PORT:-5510}"  # apart from the shared workspace Postgres on purpose

FULL=0
PACKAGE_TARGETS=0
TESTS_ONLY=0
SUITE=
FRESH=0
PASSTHRU=()
EXTRA_PACKAGES=()
while [ $# -gt 0 ]; do
    case "$1" in
        --core) SUITE=core; shift ;;
        --upper) SUITE=upper; shift ;;
        --engine) SUITE=engine; shift ;;
        --agents) SUITE=agents; shift ;;
        --full)  FULL=1; shift ;;
        --package-targets) PACKAGE_TARGETS=1; shift ;;
        --tests-only) TESTS_ONLY=1; shift ;;
        --package) EXTRA_PACKAGES+=("${2:?--package needs a package name}"); shift 2 ;;
        --fresh) FRESH=1; shift ;;
        --)      shift; PASSTHRU=("$@"); break ;;
        *)       PASSTHRU+=("$1"); shift ;;
    esac
done
if [ -z "$SUITE" ]; then
    SUITE=all
    [ -z "${EXTRA_PACKAGES[0]:-}" ] || SUITE=packages
fi

EXTERNAL_URL="${LUCIDOS_TEST_DATABASE_URL:-}"
if [ -z "$EXTERNAL_URL" ] && ! docker_error="$({ docker info >/dev/null; } 2>&1)"; then
    echo "ERROR: Docker did not answer. It said:" >&2
    echo "$docker_error" >&2
    exit 1
fi

# One statement on the test server's postgres database, tuples only.
test_psql() { # <sql>
    if [ -n "$EXTERNAL_URL" ]; then
        psql "$EXTERNAL_URL" -X -q -tAc "$1"
    else
        docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d postgres -tAc "$1"
    fi
}

# The container holds only throwaway databases, so it skips paying for crash
# safety: a crash loses nothing anyone keeps. All three settings reload without
# a restart, so a container made before them gets them through ALTER SYSTEM,
# and tests running against it keep going.
NO_DURABILITY_SETTINGS="fsync synchronous_commit full_page_writes"
NO_DURABILITY_FLAGS=()
for setting in $NO_DURABILITY_SETTINGS; do
    NO_DURABILITY_FLAGS+=(-c "$setting=off")
done

drop_durability() {
    local setting changed=0
    for setting in $NO_DURABILITY_SETTINGS; do
        if [ "$(test_psql "SHOW $setting")" != "off" ]; then
            test_psql "ALTER SYSTEM SET $setting = off" >/dev/null
            changed=1
        fi
    done
    if [ "$changed" = "1" ]; then
        test_psql "SELECT pg_reload_conf()" >/dev/null
        echo "[test-db] turned off $NO_DURABILITY_SETTINGS on $PG_CONTAINER"
    fi
}

ensure_test_pg() {
    if [ "$FRESH" = "1" ]; then
        echo "[test-db] --fresh: removing existing $PG_CONTAINER"
        docker rm -f "$PG_CONTAINER" >/dev/null 2>&1 || true
    fi

    # A container made before it was bound to loopback still listens on every
    # interface with a public password. It holds only throwaway databases, so
    # it is recreated rather than reused.
    local host_ip
    host_ip="$(docker inspect \
        --format '{{(index (index .HostConfig.PortBindings "5432/tcp") 0).HostIp}}' \
        "$PG_CONTAINER" 2>/dev/null || true)"
    if docker inspect "$PG_CONTAINER" >/dev/null 2>&1 && [ "$host_ip" != "127.0.0.1" ]; then
        echo "[test-db] recreating $PG_CONTAINER on loopback (it listened on '${host_ip:-all interfaces}')"
        docker rm -f "$PG_CONTAINER" >/dev/null 2>&1 || true
    fi

    if docker inspect "$PG_CONTAINER" >/dev/null 2>&1; then
        local status
        status="$(docker inspect --format '{{.State.Status}}' "$PG_CONTAINER" 2>/dev/null || echo "")"
        if [ "$status" != "running" ]; then
            echo "[test-db] starting existing $PG_CONTAINER"
            docker start "$PG_CONTAINER" >/dev/null
        else
            echo "[test-db] reusing running $PG_CONTAINER"
        fi
        # The container may have been created with a different host port; read
        # back the real one so TEST_DATABASE_URL always matches reality.
        PG_PORT="$(docker inspect \
            --format '{{(index (index .NetworkSettings.Ports "5432/tcp") 0).HostPort}}' \
            "$PG_CONTAINER" 2>/dev/null || echo "$PG_PORT")"
    else
        # Best-effort preflight: only meaningful where lsof exists. Guard the
        # `command -v` so a missing lsof (minimal CI images) doesn't make the
        # bare `lsof` exit-127 read as "port free" — in that case we skip the
        # check and let `docker run -p` surface its own bind error.
        if command -v lsof >/dev/null 2>&1 && lsof -ti :"$PG_PORT" -sTCP:LISTEN >/dev/null 2>&1; then
            echo "ERROR: test PG port $PG_PORT is in use by another process." >&2
            echo "       Set LUCIDOS_TEST_PG_PORT to a free port and retry." >&2
            exit 1
        fi
        echo "[test-db] creating $PG_CONTAINER on port $PG_PORT ($PG_IMAGE)"
        # max_connections raised so full-parallel test runs (one ~5-conn pool per
        # test thread) never exhaust the server.
        docker run -d \
            --name "$PG_CONTAINER" \
            -e POSTGRES_USER="$PG_USER" \
            -e POSTGRES_PASSWORD="$TEST_PG_PASSWORD" \
            -e POSTGRES_DB=lucidos \
            -p "127.0.0.1:$PG_PORT:5432" \
            "$PG_IMAGE" \
            postgres -c max_connections=500 "${NO_DURABILITY_FLAGS[@]}" >/dev/null
    fi

    echo -n "[test-db] waiting for Postgres"
    if wait_pg_ready "$PG_CONTAINER" "$PG_USER" 30; then
        echo " ready"
        drop_durability
        return 0
    fi
    echo ""
    echo "ERROR: test Postgres did not become ready in 30s" >&2
    docker logs --tail 30 "$PG_CONTAINER" >&2 || true
    exit 1
}

# Drop leaked throwaway test databases. Each test does
# `CREATE DATABASE lucidos_test_<uuid>` in setup_test_db and is supposed to DROP
# it in teardown_test_db — but teardown is a plain call at the END of the test
# body, so any test that PANICS (an assertion failure) exits before teardown
# runs and leaks its database forever. Left unswept they pile up inside the
# container across runs (disk + idle backends). Sweeping reclaims that mem/disk
# after every invocation, regardless of how individual tests ended.
#
# Concurrency-safe: `lucidos-pg-test` is a single machine-global container
# (fixed name + port) shared by every worktree and CC session, so another
# session may be running its tests against it right now. We therefore (a) target
# ONLY databases with zero live connections — a leaked DB's process has exited
# so it has none, while an in-use DB from a concurrent run still has backends —
# and (b) never pg_terminate_backend, so we can't sever a live run's
# connections. A DROP that races a fresh connection simply errors and is skipped.
sweep_orphan_test_dbs() {
    local dbs
    dbs="$(test_psql "SELECT d.datname FROM pg_database d
         WHERE d.datname LIKE 'lucidos_test_%'
           AND NOT EXISTS (
             SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname
           )" 2>/dev/null || true)"
    [ -z "$dbs" ] && return 0
    local count=0 db
    while IFS= read -r db; do
        [ -z "$db" ] && continue
        # DROP DATABASE cannot run inside a transaction block, so it gets its own
        # psql -c (a multi-statement -c string is wrapped in one implicit tx).
        if test_psql "DROP DATABASE IF EXISTS \"$db\"" >/dev/null 2>&1; then
            count=$((count + 1))
        fi
    done <<< "$dbs"
    [ "$count" -gt 0 ] && echo "[test-db] swept $count orphaned lucidos_test_* database(s)"
    return 0
}

if [ -n "$EXTERNAL_URL" ]; then
    export TEST_DATABASE_URL="$EXTERNAL_URL"
else
    ensure_test_pg
    export TEST_DATABASE_URL="postgres://$PG_USER:$TEST_PG_PASSWORD@localhost:$PG_PORT/postgres"
    echo "[test-db] TEST_DATABASE_URL=$TEST_DATABASE_URL"
fi

# The preflight tests dump through the host's pg_dump, which refuses a server
# newer than itself. Say so here rather than as three failed tests.
SERVER_VERSION="$(test_psql 'SHOW server_version')"
CLIENT_VERSION="$(pg_dump --version 2>/dev/null || true)"
if ! pg_client_covers_server "$CLIENT_VERSION" "$SERVER_VERSION"; then
    echo "ERROR: the host pg_dump (${CLIENT_VERSION:-not found}) is older than the test server ($SERVER_VERSION)." >&2
    echo "       Install a PostgreSQL client of the server's major version and put it on PATH." >&2
    exit 1
fi

# Reclaim leaked test databases and temporary private storage on exit,
# including SIGINT/SIGTERM. Registered after ensure_test_pg so the container
# exists when the trap fires.
TEST_PRIVATE_DIR=""
cleanup_test_env() {
    if [ -n "$TEST_PRIVATE_DIR" ]; then
        rm -rf "$TEST_PRIVATE_DIR"
    fi
    remove_test_tmpdir
    sweep_orphan_test_dbs
}
trap cleanup_test_env EXIT
pick_test_tmpdir

# Scope LUCIDOS_PRIVATE_DIR to the test process so tests never hit a confined
# ~/.lucidos/private while the build-slot broker keeps the caller's environment.
# Test threads get the stack the engine's runtime workers get (WORKER_THREAD_STACK_SIZE
# in crates/lucidos-events/src/engine_runtime.rs, pinned by a test there), not the 2 MiB
# default. Landing tests drive the same deep futures as production, and a Linux debug
# build overflowed the default.
TEST_ENV=(env "RUST_MIN_STACK=${RUST_MIN_STACK:-16777216}"
    "TMPDIR=$TEST_TMPDIR" "TMP=$TEST_TMPDIR" "TEMP=$TEST_TMPDIR")
if [ -z "${LUCIDOS_PRIVATE_DIR:-}" ]; then
    TEST_PRIVATE_DIR="$(mktemp -d "${TEST_TMPDIR%/}/lucidos-test-private.XXXXXX")"
    TEST_ENV+=("LUCIDOS_PRIVATE_DIR=$TEST_PRIVATE_DIR")
fi

cd "$PROJECT_DIR"

# Run the suite under a *build slot* (ADR 0070). The wait wraps the cargo call
# only, so Postgres is provisioned and the container is healthy before this
# process starts occupying a slot. Degrades to a plain run without the
# `lucidos` binary, and passes straight through when an outer wrapper (a `make
# test` that already took one) marked the process tree as holding.
SLOT="$PROJECT_DIR/scripts/with-build-slot.sh"
# shellcheck source=scripts/lib/build_slot_lease.sh
source "$SCRIPT_DIR/lib/build_slot_lease.sh"
# Inside the slot, so the time spent waiting for one never counts. The limit
# guards the test run only: the build above it finishes first, because compile
# time swings 2x on a loaded runner and a hung test is what the limit names.
# The default is about 3x the slowest full run seen on a busy host (ADR 0391).
RUN_LIMIT_DEFAULT_SECS=2700
LIMIT=("$PROJECT_DIR/scripts/with-run-limit.sh" "${LUCIDOS_TEST_RUN_LIMIT_SECS:-$RUN_LIMIT_DEFAULT_SECS}")

# Safe array expansion: under `set -u`, "${arr[@]}" on an empty array is an
# "unbound variable" error in bash 3.2 (macOS default). The +-form expands to
# nothing when empty and to the quoted elements otherwise.
case "$FULL:$SUITE" in
    1:*) list="$(python3 "$SCRIPT_DIR/lib/crate_guardrails.py" engine-packages)" ;;
    0:all | 0:upper)
        list="$(python3 "$SCRIPT_DIR/lib/crate_guardrails.py" engine-packages --libraries)" ;;
    0:core) list=lucidos-core ;;
    0:engine) list=lucidos-engine ;;
    0:agents) list=lucidos-api ;;
    0:packages) list= ;;
esac
PACKAGES=()
for pkg in $list; do
    if [ "$FULL:$SUITE:$pkg" != "0:upper:lucidos-core" ]; then
        PACKAGES+=(-p "$pkg")
    fi
done
for pkg in ${EXTRA_PACKAGES[@]+"${EXTRA_PACKAGES[@]}"}; do
    if [[ ! "$pkg" =~ ^lucidos-[a-z0-9-]+$ ]]; then
        echo "invalid engine package: $pkg" >&2
        exit 2
    fi
    PACKAGES+=(-p "$pkg")
done
if [ "${#PACKAGES[@]}" -eq 0 ]; then
    echo "no engine packages selected" >&2
    exit 2
fi
TEST_ARGS=(--no-fail-fast --lib --tests)
if [ "$TESTS_ONLY" = 1 ]; then
    TEST_ARGS=(--no-fail-fast --tests)
elif [ "$FULL" = 1 ] || [ "$PACKAGE_TARGETS" = 1 ]; then
    TEST_ARGS=(--no-fail-fast)
fi
echo "[test] cargo test --locked ${PACKAGES[*]} ${TEST_ARGS[*]-}"
run_engine_tests() {
    "$SLOT" --label "engine test build" -- \
        cargo test --locked --no-run "${PACKAGES[@]}" ${TEST_ARGS[@]+"${TEST_ARGS[@]}"} ${PASSTHRU[@]+"${PASSTHRU[@]}"} || return $?
    "$SLOT" --label "engine tests" -- "${LIMIT[@]}" "engine tests" -- \
        ${TEST_ENV[@]+"${TEST_ENV[@]}"} cargo test --locked "${PACKAGES[@]}" ${TEST_ARGS[@]+"${TEST_ARGS[@]}"} ${PASSTHRU[@]+"${PASSTHRU[@]}"}
}
build_slot_leased "engine tests" run_engine_tests
