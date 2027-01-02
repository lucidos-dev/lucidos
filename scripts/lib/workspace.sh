#!/bin/bash
# Shared functions for Lucidos dev scripts (web-dev.sh, tauri-dev.sh).
# All functions operate on shared global variables set by earlier functions.
#
# Expected call order:
#   parse_dev_args "$@"
#   launch_from_source_store "$@"
#   resolve_workspace
#   allocate_ports "$WORKSPACE"   (from lib/ports.sh)
#   detect_tls
#   setup_postgres
#   kill_stale_processes
#   build_or_find_engine
#   swap_ports
#   start_engine
#   start_vite
#   show_banner "web"|"tauri"

# Globals set by sourcing script before sourcing this file:
#   PROJECT_DIR, FRONTEND_DIR
# Globals set by callers:
#   SCRIPT_NAME  — basename of the calling script (for usage messages)

# Sourced here rather than left to the caller: not every caller of
# `setup_postgres` goes through preflight.sh (decommission-legacy-postgres.sh and
# lib/e2e.sh don't), and the Docker-state vocabulary has to be available wherever
# a `docker` call is about to happen. Include-guarded, so a caller that already
# sourced it pays nothing.
WORKSPACE_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/docker.sh
source "$WORKSPACE_LIB_DIR/docker.sh"
# For `ports_file_set`, which detect_tls and swap_ports both write through, and
# for the flock helpers it sources. The entry scripts source this first anyway,
# so re-sourcing only redefines the same functions. What it buys is that a
# caller of workspace.sh alone still has them.
# shellcheck source=scripts/lib/ports.sh
source "$WORKSPACE_LIB_DIR/ports.sh"

# The agent run marker (ADR 0391). A coding agent's turn-end sweep reaps every
# process carrying its marker, so a daemon meant to outlive the launch is
# exec'd without it. The engine pins this name to its own constant in a test.
AGENT_RUN_ENV="LUCIDOS_AGENT_RUN"
# For `proc_env_value`, which `engine_gateway_port` reads a running engine's own
# environment with. Pure parsing, no host call, so sourcing it costs nothing.
# shellcheck source=scripts/lib/proc_env.sh
source "$WORKSPACE_LIB_DIR/proc_env.sh"
# The ports, names and paths this file shares with the Rust crates.
# shellcheck source=scripts/lib/workspace_constants.sh
source "$WORKSPACE_LIB_DIR/workspace_constants.sh"
# shellcheck source=scripts/lib/pg_secret.sh
source "$WORKSPACE_LIB_DIR/pg_secret.sh"
# shellcheck source=scripts/lib/storage_root.sh
source "$WORKSPACE_LIB_DIR/storage_root.sh"
# Every gateway call goes through loopback_curl, an engine call stays plain.
# shellcheck source=scripts/lib/loopback_curl.sh
source "$WORKSPACE_LIB_DIR/loopback_curl.sh"
# An engine build compiles a launch tree (ADR 0668).
# shellcheck source=scripts/lib/launch_tree.sh
source "$WORKSPACE_LIB_DIR/launch_tree.sh"
# The owner's stack builds and runs from a source store.
# shellcheck source=scripts/lib/source_store.sh
source "$WORKSPACE_LIB_DIR/source_store.sh"
# shellcheck source=scripts/lib/build_slot_lease.sh
source "$WORKSPACE_LIB_DIR/build_slot_lease.sh"

# ── path_is_in_cc_worktree ──────────────────────────────────────────────
# True (exit 0) when $1 lies inside a coding-agent worktree — one of the
# `<workspace>/.lucidos/worktrees/<thread>/` copies the engine creates per
# coding-agent thread.
#
# Deliberately a pure string test with no `stat`: the case this exists to catch
# is a stack still running out of an ORPHANED worktree (pruned from git's
# registry, directory possibly already gone), so requiring the path to exist
# would make the guard fail open exactly when it matters most.
path_is_in_cc_worktree() {
    case "$1" in
        */"$WORKTREES_SUBPATH"/*|*/"$WORKTREES_SUBPATH") return 0 ;;
        *) return 1 ;;
    esac
}

# ── assert_stack_not_worktree_pinned ────────────────────────────────────
# Refuse to launch a long-lived stack whose checkout is a coding-agent worktree.
# Takes the checkout dir (PROJECT_DIR); returns 0 when it's fine to proceed and
# exits non-zero with an actionable message otherwise.
#
# Why this is fatal rather than auto-corrected: re-pointing the invocation at
# "the real checkout" means GUESSING which clone is canonical (a machine can have
# several), and silently running different code than the operator invoked is the
# same class of surprise as the bug being prevented. So: refuse, and name the
# command to run instead.
#
# Why a worktree-rooted stack is broken (the 2026-07-26 incident): a worktree is
# a throwaway copy pinned to ONE commit, and it contains a full `scripts/` tree,
# so `PROJECT_DIR="$(dirname "$SCRIPT_DIR")"` silently resolves there. The stack
# then serves that commit's engine binary and `dist/` forever — the
# checkout-level `vite build --watch` republishes the REAL checkout's `dist/`,
# which this stack never reads, so every frontend-only Apply looks like it did
# nothing. Worse, the gateway inherits LUCIDOS_STATIC_DIR / LUCIDOS_ENGINE_BIN
# into every engine it spawns and can re-exec onto a worktree-built binary, so
# the pin survives restarts and re-establishes itself.
#
# `LUCIDOS_ALLOW_WORKTREE_STACK=1` opts out — set by the e2e harness
# (scripts/lib/e2e.sh), whose workspace is disposable and whose whole point is
# exercising the checkout it was invoked from. The opt-in is deliberately an
# explicit env var rather than a workspace-name check (`e2e-test`): a name test
# fails OPEN if the name ever changes, and is invisible at the call site.
#
# `$2` = scope. **`gateway` ignores the opt-out entirely**, and that asymmetry is
# the whole point: the danger is not "a worktree", it is a MACHINE-GLOBAL daemon
# rooted in one. `run_gateway_supervised` traps SIGHUP/SIGINT/SIGTERM and is
# `disown`ed precisely so the gateway outlives the launching shell, and a `-b`
# run STOPS the existing gateway and relaunches it from the invoking checkout
# ("Stopping existing gateway for rebuild"). So `web-dev.sh -w e2e-test -b` from a
# coding-agent worktree — which the CC instructions used to recommend — kills the
# user's gateway and replaces it with one pinned to a throwaway checkout, which
# then adopts every workspace and serves them all its frozen dist/. That IS the
# 2026-07-26 incident, and no opt-in should be able to buy it.
#
# The e2e harness is unaffected: `scripts/lib/e2e.sh` calls `start_engine`
# directly (direct-engine model, ADR 0014), so it only ever hits the `stack`
# scope, where the opt-out applies. Its own session gateway (ADR 0385) is
# refused from a worktree before it starts.
assert_stack_not_worktree_pinned() {
    local project_dir="$1"
    local scope="${2:-stack}"
    path_is_in_cc_worktree "$project_dir" || return 0
    if [ "$scope" != "gateway" ] && [ "${LUCIDOS_ALLOW_WORKTREE_STACK:-}" = "1" ]; then
        return 0
    fi

    # A linked worktree's `.git` is a FILE holding
    # `gitdir: <main>/.git/worktrees/<name>` — so when it's still readable we can
    # name the real checkout instead of making the operator work it out.
    local real=""
    if [ -f "$project_dir/.git" ]; then
        real="$(sed -n 's/^gitdir: //p' "$project_dir/.git" 2>/dev/null \
                | sed 's#/\.git/worktrees/.*##')"
    fi
    [ -n "$real" ] || real="<your lucidos checkout>"

    if [ "$scope" = "gateway" ]; then
        cat >&2 <<EOF

ERROR: refusing to start the machine-global gateway from a coding-agent worktree.

  checkout: $project_dir

The gateway is ONE daemon per machine, disowned and signal-trapped so it outlives
the shell that launched it — and \`-b\` stops the running one and relaunches it
from whatever checkout invoked it. Rooted in a worktree it would outlive this
session, adopt every workspace, and serve them all a dist/ frozen at this
worktree's commit, while inheriting these paths into every engine it spawns. That
is how a frontend Apply silently does nothing for hours.

LUCIDOS_ALLOW_WORKTREE_STACK does NOT apply here — no test is worth replacing the
user's gateway with a throwaway one.

Start it from the real checkout:

  cd $real
  ./scripts/web-dev.sh -w <workspace> -b

To exercise THIS worktree's code, run the e2e scripts — they build the engine and
boot their own gateway-less, session-scoped engine, so no start step is needed:

  ./scripts/e2e.sh                 # full API + browser
  ./scripts/e2e-api.sh             # one suite

For a deliberate gateway-less run of some OTHER workspace from here, both opt-ins
are required (LUCIDOS_NO_GATEWAY alone still hits the worktree guard):

  LUCIDOS_NO_GATEWAY=1 LUCIDOS_ALLOW_WORKTREE_STACK=1 ./scripts/web-dev.sh -w <workspace> -b

EOF
        return 1
    fi

    cat >&2 <<EOF

ERROR: refusing to start a Lucidos stack from a coding-agent worktree.

  checkout: $project_dir

A worktree is a throwaway copy pinned to one commit. A stack launched from one
serves that commit's engine binary and frontend dist/ forever — the shared
\`vite build --watch\` republishes the real checkout's dist/, which this stack
never reads, so every frontend Apply silently appears to do nothing.

Start it from the real checkout instead:

  cd $real
  ./scripts/web-dev.sh -w <workspace> -b

If this really is a disposable e2e / session-local stack, opt in explicitly:

  LUCIDOS_ALLOW_WORKTREE_STACK=1 <your command>

EOF
    return 1
}

# ── parse_dev_args ──────────────────────────────────────────────────────
# Parse -w, -b, -r, -h flags. Sets WORKSPACE, BUILD, RELEASE.
parse_dev_args() {
    WORKSPACE="${LUCIDOS_WORKSPACE:-}"
    BUILD=""
    RELEASE=""
    ENGINE_ONLY=""
    # Build-only mode: rebuild the on-disk engine binary in the background WITHOUT
    # killing or respawning the running engine. Used by the Apply-triggered
    # background rebuild that powers the "new version available" surface (the
    # engine spawns `web-dev.sh --engine-build`; the disruptive switch happens
    # separately, via the /restart control call). See
    # docs/plans/2026-07-01-new-engine-version-switch-flow.md.
    ENGINE_BUILD_ONLY=""
    ENGINE_BUILD_FRESH=""
    ENGINE_PUBLISH_TO=""
    ASSUME_YES=""
    # shellcheck disable=SC2034 # read by scripts/web-dev.sh after it calls this parser
    FOLLOW_LOG=""
    # shellcheck disable=SC2034 # read by scripts/web-dev.sh
    EXIT_AFTER_READY=""
    while [[ $# -gt 0 ]]; do
        # A directive cannot sit on an individual case branch, so it goes here:
        # FOLLOW_LOG is set below and read by scripts/web-dev.sh after this parser
        # returns. Every other variable this case assigns has an in-file reader.
        # shellcheck disable=SC2034
        case $1 in
            -w|--workspace) WORKSPACE="$2"; shift 2 ;;
            -b|--build) BUILD="1"; shift ;;
            -r|--release) RELEASE="1"; shift ;;
            -f|--follow) FOLLOW_LOG="1"; shift ;;
            --exit-after-ready) EXIT_AFTER_READY="1"; shift ;;
            --yes) ASSUME_YES="1"; shift ;;
            --built) shift ;;   # accepted for back-compat: the frontend is always built now
            --engine-only) ENGINE_ONLY="1"; BUILD="1"; shift ;;
            --engine-build) ENGINE_BUILD_ONLY="1"; BUILD="1"; shift ;;
            --publish-to)
                [ "$#" -ge 2 ] || { echo "ERROR: --publish-to needs a directory"; return 1; }
                ENGINE_PUBLISH_TO="$2"; shift 2 ;;
            --fresh) ENGINE_BUILD_FRESH=1; shift ;;
            -h|--help)
                echo "Usage: $SCRIPT_NAME -w <workspace> [OPTIONS]"
                echo ""
                echo "Options:"
                echo "  -w, --workspace DIR   Workspace directory or name (required)"
                echo "  -b, --build           Build engine + gateway before starting"
                echo "  -r, --release         Optimised build, cargo profile local-release (slower build, faster runtime)"
                echo "  -f, --follow          Tail the engine log after startup (default: exit after ready)"
                echo "  --exit-after-ready    Return after startup even without a terminal"
                echo "  --yes                 Trust and build the checkout as it is, without asking"
                echo "  --engine-only         Rebuild and restart only the engine (skip Vite, keep parent scripts)"
                echo "  -h, --help            Show this help"
                echo ""
                echo "The engine serves the built frontend (dist/) directly (ADR 0014);"
                echo "\`vite build --watch\` rebuilds it on change. There is no live dev server."
                echo ""
                echo "Examples:"
                echo "  $SCRIPT_NAME -w dev               # ~/workspaces/dev"
                echo "  $SCRIPT_NAME -w myws -b           # ~/workspaces/myws, build first"
                echo "  $SCRIPT_NAME -w dev -f             # start and tail the engine log"
                echo "  $SCRIPT_NAME -w /some/path -b -r  # absolute path, release build"
                exit 0
                ;;
            *) echo "Unknown option: $1"; exit 1 ;;
        esac
    done

    if [ -n "$ENGINE_PUBLISH_TO" ] && [ -z "$ENGINE_BUILD_ONLY$ENGINE_ONLY" ]; then
        echo "ERROR: --publish-to requires --engine-build or --engine-only"
        return 1
    fi
    if [ -n "$ENGINE_BUILD_FRESH" ] && [ -z "$ENGINE_BUILD_ONLY" ]; then
        echo "ERROR: --fresh requires --engine-build"
        return 1
    fi
    if [ -n "$ENGINE_PUBLISH_TO" ]; then
        configure_publish_target "$ENGINE_PUBLISH_TO" || return 1
    fi

    if [ -z "$WORKSPACE" ]; then
        echo "Error: No workspace specified."
        echo ""
        echo "Usage: $SCRIPT_NAME -w <workspace>"
        echo ""
        echo "Examples:"
        echo "  $SCRIPT_NAME -w dev"
        echo "  $SCRIPT_NAME -w ~/workspaces/myws"
        exit 1
    fi
}

# Only the launch directories of this script's own source tree are supported
# build destinations.
configure_publish_target() {
    local target="$1" suffix profile cargo_profile variant part path
    case "$target" in
        "$PROJECT_DIR/.launch/"*) suffix="${target#"$PROJECT_DIR/.launch/"}" ;;
        *) echo "ERROR: publish target must be inside $PROJECT_DIR/.launch"; return 1 ;;
    esac
    profile="${suffix%%/*}"
    variant="${suffix#*/}"
    cargo_profile="$(cargo_profile_for_launch_profile "$profile")" || return 1
    case "$variant" in
        plain) ENGINE_BUILD_FEATURES="" ;;
        e2e-test-hooks|real-embedder-tests) ENGINE_BUILD_FEATURES="$variant" ;;
        e2e-test-hooks_real-embedder-tests|real-embedder-tests_e2e-test-hooks)
            ENGINE_BUILD_FEATURES="${variant//_/ }" ;;
        *) echo "ERROR: unsupported launch variant: $variant"; return 1 ;;
    esac
    path="$PROJECT_DIR"
    for part in .launch "$profile" "$variant"; do
        path="$path/$part"
        if [ -L "$path" ]; then
            echo "ERROR: publish target must not traverse symlinks"
            return 1
        fi
    done
    ENGINE_CARGO_PROFILE="$cargo_profile"
    export ENGINE_BUILD_FEATURES ENGINE_CARGO_PROFILE
}

# ── resolve_workspace_path ──────────────────────────────────────────────
# Pure resolver: expand bare name → ~/workspaces/<name>, canonicalize.
# Reads & writes $WORKSPACE. Returns 1 on missing workspace. No side effects.
# Use from read-only scripts (stop, status, tail) so unresolvable names
# error loudly instead of being silently treated as "nothing to do".
resolve_workspace_path() {
    if [[ "$WORKSPACE" != */* ]]; then
        WORKSPACE="$HOME/workspaces/$WORKSPACE"
    fi
    if [ ! -d "$WORKSPACE" ]; then
        echo "Error: Workspace not found: $WORKSPACE" >&2
        return 1
    fi
    WORKSPACE="$(cd "$WORKSPACE" && pwd)"
}

# ── resolve_workspace ───────────────────────────────────────────────────
# Same name resolution as resolve_workspace_path, plus the side effects
# needed to *start* a workspace: creates the workspace dir + subdirs if
# missing, and sets ENGINE_LOG / PG_NAME.
# Use from start scripts (web-dev.sh, tauri-dev.sh, e2e). For stop / status
# / tail, use resolve_workspace_path instead.
resolve_workspace() {
    # Bare name (no /) → ~/workspaces/<name>
    if [[ "$WORKSPACE" != */* ]]; then
        WORKSPACE="$HOME/workspaces/$WORKSPACE"
    fi

    # Create if needed, then resolve to absolute path.
    if [ ! -d "$WORKSPACE" ]; then
        echo "Creating workspace: $WORKSPACE"
    fi
    ensure_storage_root "$WORKSPACE"
    WORKSPACE="$(cd "$WORKSPACE" && pwd)"

    # One-time rebrand migration. Old name spelled via variable so this block
    # survives future bulk renames.
    local _old="cognos"
    if [ -d "$WORKSPACE/.${_old}" ]; then
        # If a prior broken run created an empty .lucidos/ stub (mkdir -p ran
        # before the engine crashed on auth), it has only runtime files
        # (engine.pid/log/ports) and no subdirectories. Real workspace state
        # always contains subdirs (worktrees/, browser-profile/, exhaust/...).
        # Stash the stub aside (never delete) so the real .cognos/ data wins.
        if [ -d "$WORKSPACE/.lucidos" ]; then
            local subdir_count
            subdir_count=$(find "$WORKSPACE/.lucidos" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | wc -l | tr -d ' ')
            if [ "$subdir_count" = "0" ]; then
                local stash
                stash="$WORKSPACE/.lucidos.stale-$(date +%Y%m%d%H%M%S)"
                echo "Stashing stub $WORKSPACE/.lucidos → $(basename "$stash") so .${_old}/ migration can proceed"
                mv "$WORKSPACE/.lucidos" "$stash"
            else
                echo "ERROR: both $WORKSPACE/.${_old}/ and $WORKSPACE/.lucidos/ contain real state — manual merge required" >&2
                return 1
            fi
        fi
        echo "Migrating $WORKSPACE/.${_old} → $WORKSPACE/.lucidos (one-time rebrand)"
        mv "$WORKSPACE/.${_old}" "$WORKSPACE/.lucidos"
        # Each CC worktree's .git file points at <repo>/.git/worktrees/<id>/, and
        # that gitdir file points back at the worktree's path. The mv broke that
        # back-pointer; `git worktree repair` rewrites the gitdir file to the
        # new path. No-op if .lucidos/worktrees/ is empty.
        if [ -d "$WORKSPACE/.lucidos/worktrees" ]; then
            local wt
            for wt in "$WORKSPACE/.lucidos/worktrees"/*/; do
                [ -d "$wt" ] || continue
                git -C "$wt" worktree repair >/dev/null 2>&1 || true
            done
        fi
    fi
    if [ -f "$WORKSPACE/.${_old}-workspace" ] && [ ! -f "$WORKSPACE/.lucidos-workspace" ]; then
        mv "$WORKSPACE/.${_old}-workspace" "$WORKSPACE/.lucidos-workspace"
    fi
    # Repo-root marker (default-workspace pointer consumed by start.sh).
    local marker_dir=""
    if [ -n "$PROJECT_DIR" ]; then marker_dir="$(checkout_dir)" || return 1; fi
    if [ -n "$marker_dir" ] && [ -f "$marker_dir/.${_old}-workspace" ] && [ ! -f "$marker_dir/.lucidos-workspace" ]; then
        mv "$marker_dir/.${_old}-workspace" "$marker_dir/.lucidos-workspace"
    fi

    # Ensure workspace directories exist.
    # PGDATA is no longer a host directory. Steady state is one shared Docker
    # volume (`lucidos-pg-data-shared`) with one database per workspace; legacy
    # `lucidos-pg-data-$PG_NAME` volumes are migration sources only.
    mkdir -p "$WORKSPACE/artifacts"
    mkdir -p "$WORKSPACE/.lucidos"

    # Workspace-scoped state files
    # The build-watch is NOT workspace-scoped: it produces the SHARED
    # crates/lucidos-app/dist/ that every workspace of this checkout serves, so
    # it is a checkout-level singleton (start_frontend_built, below).
    ENGINE_LOG="$WORKSPACE/.lucidos/engine.log"

    # Compute a short name for the postgres container from workspace path
    PG_NAME=$(printf '%s' "$WORKSPACE" | cksum | awk '{print $1}')
}

# ── detect_tls ──────────────────────────────────────────────────────────
# Check for TLS certs. Checks .certs/ dir first, then falls back to
# LUCIDOS_TLS_CERT/KEY env vars (needed in worktrees where .certs/ is gitignored).
# Sets PROTO, exports LUCIDOS_TLS_CERT/KEY. Persists PROTO= to the ports
# file so the CLI and cross-workspace callers know the protocol. That is only
# a first guess: once an engine answers, adopt_engine_scheme or
# record_engine_scheme replace it with the scheme the engine serves.
detect_tls() {
    local cert_dir
    cert_dir="$(checkout_dir)/.certs"
    if [ -f "$cert_dir/cert.pem" ] && [ -f "$cert_dir/key.pem" ]; then
        export LUCIDOS_TLS_CERT="$cert_dir/cert.pem"
        export LUCIDOS_TLS_KEY="$cert_dir/key.pem"
        PROTO="https"
    elif [ -f "$LUCIDOS_TLS_CERT" ] && [ -f "$LUCIDOS_TLS_KEY" ]; then
        PROTO="https"
    else
        PROTO="http"
    fi
    # Set rather than appended, and whether or not the file exists yet. An
    # append stacked a duplicate on every launch, and the existence guard meant
    # a launch that reached here first recorded nothing at all. Key-preserving,
    # so the port and Postgres keys the other writers own survive
    # (ports_file_set in lib/ports.sh says why they need to).
    ports_file_set "$WORKSPACE/.lucidos/ports" "PROTO=$PROTO"
}

# ── serve_plain_loopback ────────────────────────────────────────────────
# A directly launched engine serves plain http on loopback, so it never holds
# the mkcert pair (decision 13, docs/plans/2026-11-19-desktop-window-https.md).
# The loopback client then trusts only the loopback CA.
serve_plain_loopback() {
    unset LUCIDOS_TLS_CERT LUCIDOS_TLS_KEY
    PROTO="http"
    ports_file_set "$WORKSPACE/.lucidos/ports" "PROTO=$PROTO"
}

# ── setup_postgres ──────────────────────────────────────────────────────
# Start/verify the ONE shared Docker Postgres cluster and ensure this
# workspace's database exists. Legacy per-workspace containers/volumes are kept
# intact; if present and this shared database has not been verified, they are
# dumped/restored into the shared cluster first.
shared_pg_container() { echo "${LUCIDOS_SHARED_PG_CONTAINER:-$SHARED_DOCKER_CONTAINER}"; }
shared_pg_volume()    { echo "${LUCIDOS_SHARED_PG_VOLUME:-$SHARED_DOCKER_VOLUME}"; }

# A native Postgres already listening on this loopback port replaces the Docker
# cluster. E2E GitHub mode sets it on macOS runners, which have no Docker.
external_pg_port() { echo "${LUCIDOS_EXTERNAL_PG_PORT:-}"; }

# The port the shared cluster answers on now. Prints nothing when unknown.
shared_pg_published_port() {
    if [ -n "$(external_pg_port)" ]; then
        external_pg_port
    else
        docker inspect --format='{{(index (index .NetworkSettings.Ports "5432/tcp") 0).HostPort}}' \
            "$(shared_pg_container)" 2>/dev/null || true
    fi
}

# shared_pg_psql <db> <psql args...>: psql against the shared cluster, wherever
# it runs. The one way the e2e path reaches Postgres.
shared_pg_psql() {
    local db="$1"; shift
    local port
    port="$(external_pg_port)"
    if [ -n "$port" ]; then
        PGPASSWORD="$(shared_pg_password)" psql -h 127.0.0.1 -p "$port" -U "$PG_USER" -d "$db" "$@"
    else
        docker exec "$(shared_pg_container)" psql -U "$PG_USER" -d "$db" "$@"
    fi
}

workspace_database_name() {
    local id
    id="$(workspace_slug)"
    echo "lucidos_$id"
}

# Carries the secret, so it goes only into a child's environment, never argv
# or a file another user can read.
workspace_database_url() {
    echo "postgres://$PG_USER:$(shared_pg_password)@localhost:$PG_PORT/$(workspace_database_name)"
}

_shared_pg_ident() {
    local name="$1"
    if [[ ! "$name" =~ ^[a-z0-9_-]+$ ]]; then
        echo "ERROR: invalid shared Postgres database name: $name" >&2
        return 1
    fi
    printf '"%s"' "$name"
}

_shared_pg_literal() {
    local value="$1"
    value=${value//\'/\'\'}
    printf "'%s'" "$value"
}

# The migration marker the engine and the gateway write
# (crates/lucidos-gateway-constants/src/database_marker.rs).
_database_marker() { echo "$WORKSPACE/.lucidos/database-migrated"; }

# Prints the cluster the migration marker records for database <db>. Prints
# nothing when there is no marker, or it holds a bare name or another database.
# Fails when the marker cannot be read, because it can still name a cluster.
_recorded_cluster() { # <db>
    local entry
    [ -f "$(_database_marker)" ] || return 0
    if ! entry="$(tr -d '[:space:]' < "$(_database_marker)")"; then
        echo "ERROR: cannot read $(_database_marker)" >&2
        return 1
    fi
    if [ "${entry#*/}" = "$1" ] && [ "$entry" != "$1" ]; then
        echo "${entry%%/*}"
    fi
}

# Records that <db> is in this cluster, as `record_database` does in
# crates/lucidos-gateway-storage/src/postgres.rs.
_record_cluster() { # <db>
    local cluster
    cluster="$(shared_pg_psql "$1" -tAc \
        "SELECT CASE WHEN to_regclass('_sqlx_migrations') IS NOT NULL THEN system_identifier::text ELSE '' END FROM pg_control_system()")" || return 1
    if [ -z "$cluster" ]; then
        rm -f "$(_database_marker)"
        return
    fi
    mkdir -p "$WORKSPACE/.lucidos" && echo "$cluster/$1" > "$(_database_marker)"
}

# setup_postgres [gateway]: pass `gateway` when the gateway starts the engine.
# It then opens the database a marker names, or explains why it did not.
setup_postgres() {
    local launcher="${1:-}"
    export LUCIDOS_WORKSPACE="$WORKSPACE"
    # A gateway names the container to each engine itself.
    unset LUCIDOS_DATABASE_CONTAINER

    if [ -n "$(external_pg_port)" ]; then
        PG_PORT="$(external_pg_port)"
        export PG_PORT LUCIDOS_PG_PORT="$PG_PORT"
        _wait_for_external_postgres || return 1
        _ensure_shared_workspace_database "$(workspace_database_name)" || return 1
        return 0
    fi
    export LUCIDOS_PG_PORT="$PG_PORT"

    # A damaged record says so here. Later calls hide what `docker` prints.
    with_saved_docker true || return 1
    # Re-probe rather than trust the launch preflight. Minutes of building can
    # sit between the two (and lib/e2e.sh reaches here without a preflight at
    # all), so a daemon that went away in between would otherwise surface as a
    # raw `docker inspect`/`docker run` failure with no cause named.
    report_docker_daemon_if_down || return 1

    if _legacy_postgres_exists; then
        _migrate_postgres_if_needed
        _migrate_postgres_volume_if_needed
    fi

    _ensure_shared_postgres_container || return 1
    if [ "$launcher" = gateway ]; then
        local recorded
        recorded="$(_recorded_cluster "$(workspace_database_name)")" || return 1
        [ -z "$recorded" ] || return 0
    else
        LUCIDOS_DATABASE_CONTAINER="$(shared_pg_container)"
        export LUCIDOS_DATABASE_CONTAINER
    fi
    _migrate_workspace_postgres_to_shared_if_needed || return 1
    _ensure_shared_workspace_database "$(workspace_database_name)" || return 1
}

_legacy_postgres_exists() {
    docker inspect "lucidos-pg-$PG_NAME" >/dev/null 2>&1 && return 0
    docker volume inspect "lucidos-pg-data-$PG_NAME" >/dev/null 2>&1 && return 0
    [ -f "$WORKSPACE/data/postgres/PG_VERSION" ] && return 0
    return 1
}

_pg_port_is_shared_or_free() {
    local port="$1"
    port_is_free "$port" && return 0
    local container
    container=$(docker ps --filter "publish=$port" --format "{{.Names}}" 2>/dev/null | head -1)
    [ -n "$container" ] && [ "$container" = "$(shared_pg_container)" ]
}

_ensure_shared_postgres_container() {
    local container volume need_start=""
    container="$(shared_pg_container)"
    volume="$(shared_pg_volume)"

    if docker inspect "$container" >/dev/null 2>&1; then
        local container_status
        container_status=$(docker inspect --format='{{.State.Status}}' "$container" 2>/dev/null || echo "")
        if [ "$container_status" != "running" ]; then
            echo "Starting shared PostgreSQL container $container (was $container_status)"
            docker start "$container" >/dev/null || return 1
        else
            local actual_volume expected_volume
            actual_volume=$(docker inspect --format='{{range .Mounts}}{{if eq .Destination "/var/lib/postgresql"}}{{.Name}}{{end}}{{end}}' "$container" 2>/dev/null || echo "")
            expected_volume="$volume"
            if [ "$actual_volume" != "$expected_volume" ]; then
                echo "ERROR: shared PostgreSQL container $container uses unexpected volume '${actual_volume:-bind mount or empty}' (expected $expected_volume)" >&2
                return 1
            fi
        fi
    else
        need_start="1"
    fi

    if [ -n "$need_start" ]; then
        local pg_steps=0
        while ! _pg_port_is_shared_or_free "$PG_PORT"; do
            local squatter
            squatter=$(docker ps --filter "publish=$PG_PORT" --format "{{.Names}}" 2>/dev/null | head -1)
            echo "[ports] shared PG port $PG_PORT occupied${squatter:+ by container $squatter}, trying $(( PG_PORT + 1 ))" >&2
            PG_PORT=$(( PG_PORT + 1 ))
            pg_steps=$(( pg_steps + 1 ))
            if [ "$pg_steps" -gt 1000 ]; then
                echo "ERROR: could not find a free shared PostgreSQL port near $(( PG_PORT - pg_steps ))" >&2
                return 1
            fi
        done
        export PG_PORT
        export LUCIDOS_PG_PORT="$PG_PORT"

        echo "Starting shared PostgreSQL (port $PG_PORT, container $container)"
        docker volume create "$volume" >/dev/null || return 1
        # The gateway starts this same cluster when no script got there first, so
        # image, user and sizing come from workspace_constants.sh. The
        # gateway's postgres.rs says why the shared memory and connection limits
        # are raised.
        # POSTGRES_PASSWORD is named without a value, so docker reads it from
        # the environment and the secret stays out of argv.
        local password
        password="$(shared_pg_password)" || return 1
        if ! POSTGRES_PASSWORD="$password" docker run -d \
            --name "$container" \
            --restart unless-stopped \
            --shm-size="$PG_SHM_SIZE" \
            -p "127.0.0.1:$PG_PORT:5432" \
            -e POSTGRES_USER="$PG_USER" \
            -e POSTGRES_PASSWORD \
            -e POSTGRES_DB=postgres \
            -v "$volume:/var/lib/postgresql" \
            --label "lucidos.shared-postgres=true" \
            "$PG_IMAGE" \
            postgres -c max_connections="$PG_MAX_CONNECTIONS" >/dev/null; then
            # A daemon that died between the probe above and this call is BY FAR
            # the most common reason this fails, and `docker run`'s own message
            # for it names a socket path rather than the condition. Name the
            # condition first when that is what happened.
            report_docker_daemon_if_down || true
            echo "ERROR: failed to start shared PostgreSQL container $container" >&2
            return 1
        fi
    fi

    local actual_pg_port
    actual_pg_port="$(shared_pg_published_port)"
    if [ -n "$actual_pg_port" ] && [ "$actual_pg_port" != "$PG_PORT" ]; then
        PG_PORT="$actual_pg_port"
        export PG_PORT
        export LUCIDOS_PG_PORT="$PG_PORT"
    fi

    # Readiness is NOT a single probe. On a FIRST run the image's entrypoint runs
    # initdb against a TEMPORARY server (listening on the unix socket only) and
    # then STOPS it before starting the real one. `pg_isready` answers yes during
    # that window, so a single success races the shutdown: the very next `psql`
    # gets "connection to server on socket ... failed: No such file or directory"
    # and the install dies. Seen on a clean Ubuntu CI runner pulling pg18 fresh.
    #
    # So require the probe to succeed CONSECUTIVELY, and probe over TCP (-h) the
    # way every real client connects — the temporary init server does not listen
    # on TCP at all, which is exactly what makes it distinguishable. A run that
    # briefly satisfies the probe and then drops resets the streak.
    # Probes five times a second, so a server that is already up costs well
    # under a second rather than three. Prints one dot a second.
    local ready_streak=0 ready_needed=3 tick
    echo -n "Waiting for shared PostgreSQL"
    for tick in $(seq 1 450); do
        if docker exec "$container" pg_isready -U lucidos -d postgres -h 127.0.0.1 -p 5432 >/dev/null 2>&1; then
            ready_streak=$((ready_streak + 1))
            if [ "$ready_streak" -ge "$ready_needed" ]; then
                echo " ready!"
                _set_shared_pg_password "$container"
                return $?
            fi
        elif [ "$ready_streak" -gt 0 ]; then
            # It answered, then stopped answering: that is the init server going
            # away. Start the count over rather than proceeding on a stale yes.
            ready_streak=0
        fi
        [ $((tick % 5)) -ne 0 ] || echo -n "."
        sleep 0.2
    done
    echo ""
    echo "ERROR: shared PostgreSQL did not become ready" >&2
    return 1
}

# Set the role's password to the minted secret, on every start. A cluster made
# before the secret existed still holds the old public password, and the image
# applies POSTGRES_PASSWORD only on first init. The statement goes in on stdin
# from the printf builtin, so the secret never reaches argv. The gateway does
# the same in `set_password_docker` (crates/lucidos-gateway-storage/src/postgres.rs).
_set_shared_pg_password() {
    local container="$1" password
    password="$(shared_pg_password)" || return 1
    printf 'ALTER ROLE %s PASSWORD %s;\n' "$(_shared_pg_ident "$PG_USER")" "$(_shared_pg_literal "$password")" \
        | docker exec -i "$container" psql -U "$PG_USER" -d postgres -X -q -v ON_ERROR_STOP=1 >/dev/null
}

_shared_database_exists() {
    local db="$1"
    shared_pg_psql postgres -tAc \
        "SELECT 1 FROM pg_database WHERE datname=$(_shared_pg_literal "$db")" 2>/dev/null | grep -qx 1
}

_create_shared_database() {
    local db="$1" ident
    ident="$(_shared_pg_ident "$db")" || return 1
    shared_pg_psql postgres -v ON_ERROR_STOP=1 -c \
        "CREATE DATABASE $ident OWNER lucidos" >/dev/null
}

_drop_shared_database() {
    local db="$1" ident lit
    ident="$(_shared_pg_ident "$db")" || return 1
    lit="$(_shared_pg_literal "$db")"
    shared_pg_psql postgres -c \
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=$lit AND pid <> pg_backend_pid()" >/dev/null 2>&1 || true
    shared_pg_psql postgres -c \
        "DROP DATABASE IF EXISTS $ident" >/dev/null
}

_verify_shared_pg_database() {
    local db="$1"
    shared_pg_psql "$db" -tAc "SELECT 1" 2>/dev/null | grep -qx 1
}

# The caller started the external server, so a short wait covers its startup.
_wait_for_external_postgres() {
    echo -n "Waiting for external PostgreSQL on port $(external_pg_port)"
    for _ in {1..30}; do
        if shared_pg_psql postgres -tAc "SELECT 1" >/dev/null 2>&1; then
            echo " ready!"
            return 0
        fi
        echo -n "."
        sleep 1
    done
    echo ""
    echo "ERROR: no PostgreSQL answered on LUCIDOS_EXTERNAL_PG_PORT=$(external_pg_port)" >&2
    return 1
}

_ensure_shared_workspace_database() {
    local db="$1"
    if _shared_database_exists "$db"; then
        _verify_shared_pg_database "$db" || return 1
        echo "PostgreSQL shared database ready: $db (port $PG_PORT)"
        return 0
    fi
    echo "Creating shared PostgreSQL database: $db"
    _create_shared_database "$db" || return 1
    _verify_shared_pg_database "$db" || return 1
}

_shared_pg_migration_marker() {
    echo "$WORKSPACE/.lucidos/shared-postgres-$(workspace_database_name).verified"
}

_legacy_pg_container() {
    echo "lucidos-pg-$PG_NAME"
}

_legacy_pg_volume() {
    echo "lucidos-pg-data-$PG_NAME"
}

_legacy_pg_volume_layout() {
    local volume="$1" old_ver
    if docker run --rm -v "$volume:/v:ro" pgvector/pgvector:pg18 \
        sh -c 'test -f /v/18/docker/PG_VERSION' >/dev/null 2>&1; then
        echo "parent:18"
        return 0
    fi
    old_ver=$(docker run --rm -v "$volume:/v:ro" pgvector/pgvector:pg18 \
        sh -c 'cat /v/PG_VERSION 2>/dev/null' | tr -d '[:space:]')
    if [[ "$old_ver" =~ ^[0-9]+$ ]]; then
        echo "root:$old_ver"
        return 0
    fi
    return 1
}

_start_legacy_postgres_from_volume() {
    local container volume layout image mount
    container="$(_legacy_pg_container)"
    volume="$(_legacy_pg_volume)"
    layout="$(_legacy_pg_volume_layout "$volume")" || {
        echo "ERROR: could not determine layout of legacy Postgres volume $volume; old data was not touched." >&2
        return 1
    }

    case "$layout" in
        parent:*)
            image="pgvector/pgvector:pg18"
            mount="/var/lib/postgresql"
            ;;
        root:*)
            image="pgvector/pgvector:pg${layout#root:}"
            mount="/var/lib/postgresql/data"
            ;;
        *)
            echo "ERROR: unsupported legacy Postgres volume layout '$layout'; old data was not touched." >&2
            return 1
            ;;
    esac

    echo "Recreating legacy PostgreSQL container $container from volume $volume for migration..."
    if ! docker run -d \
        --name "$container" \
        -v "$volume:$mount" \
        -e POSTGRES_USER=lucidos \
        -e POSTGRES_PASSWORD=lucidos \
        -e POSTGRES_DB=lucidos \
        --label "lucidos.legacy-postgres=true" \
        "$image" >/dev/null; then
        echo "ERROR: could not start legacy PostgreSQL container from $volume; old data was not touched." >&2
        return 1
    fi
}

_ensure_legacy_postgres_running() {
    local container
    container="$(_legacy_pg_container)"
    if ! docker inspect "$container" >/dev/null 2>&1; then
        if docker volume inspect "$(_legacy_pg_volume)" >/dev/null 2>&1; then
            _start_legacy_postgres_from_volume || return 1
            _migrate_postgres_if_needed || return 1
            container="$(_legacy_pg_container)"
        else
            return 1
        fi
    fi
    if [ "$(docker inspect --format='{{.State.Status}}' "$container" 2>/dev/null)" != "running" ]; then
        echo "Starting legacy PostgreSQL container $container for migration..."
        docker start "$container" >/dev/null || return 1
    fi
    echo -n "Waiting for legacy PostgreSQL"
    for _ in {1..120}; do
        if docker exec "$container" pg_isready -U lucidos -d lucidos >/dev/null 2>&1; then
            echo " ready!"
            return 0
        fi
        echo -n "."
        sleep 1
    done
    echo ""
    echo "ERROR: legacy PostgreSQL container $container did not become ready; old cluster left intact." >&2
    return 1
}

_legacy_pg_events_count() {
    local container
    container="$(_legacy_pg_container)"
    docker exec "$container" psql -U lucidos -d lucidos -tAc \
        "SELECT CASE WHEN to_regclass('public.events') IS NULL THEN 0 ELSE (SELECT count(*) FROM public.events) END" \
        2>/dev/null | tr -d '[:space:]'
}

_shared_pg_events_count() {
    local db="$1"
    docker exec "$(shared_pg_container)" psql -U lucidos -d "$db" -tAc \
        "SELECT CASE WHEN to_regclass('public.events') IS NULL THEN 0 ELSE (SELECT count(*) FROM public.events) END" \
        2>/dev/null | tr -d '[:space:]'
}

_write_shared_pg_migration_marker() {
    local db="$1" source="$2" marker
    marker="$(_shared_pg_migration_marker)"
    mkdir -p "$WORKSPACE/.lucidos"
    cat > "$marker" <<EOF
verified_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
database=$db
shared_container=$(shared_pg_container)
legacy_source=$source
EOF
}

_dump_legacy_postgres_to_file() {
    local dump="$1" container
    container="$(_legacy_pg_container)"
    docker exec "$container" rm -f /tmp/lucidos-shared-migrate.dump >/dev/null 2>&1 || true
    echo "Dumping legacy workspace database from $container ..."
    if ! docker exec "$container" pg_dump -U lucidos -d lucidos -Fc -f /tmp/lucidos-shared-migrate.dump; then
        echo "ERROR: pg_dump failed; old cluster left intact." >&2
        return 1
    fi
    if ! docker exec "$container" sh -c 'pg_restore -l /tmp/lucidos-shared-migrate.dump | grep -q .'; then
        echo "ERROR: dump archive verification failed; old cluster left intact." >&2
        return 1
    fi
    docker cp "$container:/tmp/lucidos-shared-migrate.dump" "$dump" >/dev/null || return 1
    docker exec "$container" rm -f /tmp/lucidos-shared-migrate.dump >/dev/null 2>&1 || true
}

_migrate_workspace_postgres_to_shared_if_needed() {
    local db marker container dump legacy_count shared_count
    db="$(workspace_database_name)"
    marker="$(_shared_pg_migration_marker)"
    container="$(_legacy_pg_container)"

    if ! _legacy_postgres_exists; then
        return 0
    fi

    # If the shared DB already exists, never overwrite it. Verify enough to make
    # decommission explicit and safe; if the legacy DB has more events, abort so
    # the user does not silently boot on an empty/newer target.
    if _shared_database_exists "$db"; then
        _verify_shared_pg_database "$db" || return 1
        if [ ! -f "$marker" ] && docker inspect "$container" >/dev/null 2>&1; then
            _ensure_legacy_postgres_running || return 1
            legacy_count="$(_legacy_pg_events_count)"
            shared_count="$(_shared_pg_events_count "$db")"
            if [ -n "$legacy_count" ] && [ -n "$shared_count" ] && [ "$legacy_count" -gt "$shared_count" ]; then
                echo "ERROR: shared database $db exists but has fewer events ($shared_count) than legacy $container ($legacy_count)." >&2
                echo "       Refusing to overwrite shared data. Old cluster left intact." >&2
                return 1
            fi
            _write_shared_pg_migration_marker "$db" "$container (pre-existing shared db)"
        fi
        return 0
    fi

    if ! docker inspect "$container" >/dev/null 2>&1 && \
       ! docker volume inspect "$(_legacy_pg_volume)" >/dev/null 2>&1; then
        return 0
    fi

    _ensure_legacy_postgres_running || return 1
    mkdir -p "$WORKSPACE/.lucidos"
    dump="$WORKSPACE/.lucidos/shared-postgres-$db.pending.dump"
    rm -f "$dump"

    echo ""
    echo "Migrating workspace PostgreSQL into shared cluster."
    echo "  Source: $container database lucidos"
    echo "  Target: $(shared_pg_container) database $db"
    _dump_legacy_postgres_to_file "$dump" || return 1

    echo "Creating shared database $db and restoring dump..."
    _create_shared_database "$db" || return 1
    if ! docker cp "$dump" "$(shared_pg_container):/tmp/lucidos-shared-restore.dump" >/dev/null; then
        _drop_shared_database "$db"
        echo "ERROR: could not copy dump into shared PostgreSQL container; old cluster left intact." >&2
        return 1
    fi
    if ! docker exec "$(shared_pg_container)" pg_restore -U lucidos --no-owner --no-privileges \
        --exit-on-error -d "$db" /tmp/lucidos-shared-restore.dump; then
        _drop_shared_database "$db"
        echo "ERROR: restore into shared PostgreSQL failed; old cluster left intact." >&2
        return 1
    fi
    docker exec "$(shared_pg_container)" rm -f /tmp/lucidos-shared-restore.dump >/dev/null 2>&1 || true
    if ! _verify_shared_pg_database "$db" || ! _record_cluster "$db"; then
        _drop_shared_database "$db"
        echo "ERROR: could not verify the restored database; old cluster left intact." >&2
        return 1
    fi
    _write_shared_pg_migration_marker "$db" "$container"

    local archived
    archived="$WORKSPACE/.lucidos/shared-postgres-$db.restored-$(date +%Y%m%d%H%M%S).dump"
    mv "$dump" "$archived" 2>/dev/null || true
    echo "Shared PostgreSQL migration verified. Legacy container/volume kept for rollback:"
    echo "  $container / lucidos-pg-data-$PG_NAME"
    echo "Decommission explicitly after checking the workspace:"
    echo "  ./scripts/decommission-legacy-postgres.sh -w $WORKSPACE"
    echo ""
}

# One-time rebrand migration: container named with the legacy prefix and
# role/db `cognos` → container with role/db `lucidos`.
#
# Three independent renames (role, database, container) probed and applied
# separately so any partial state from a prior failed run is recovered:
#   1. Locate the container under either old or new name; start it if stopped.
#   2. Probe via psql (pg_isready does not authenticate) to learn which login
#      works (lucidos or cognos) and whether the lucidos database exists.
#   3. Rename the role if needed, via a temporary superuser (postgres refuses
#      ALTER USER on the session user). The role rename pair (RENAME + WITH
#      PASSWORD) runs in a transaction so a partial failure cannot leave the
#      role with an invalid password hash.
#   4. Rename the database if needed (must be a separate, single statement —
#      ALTER DATABASE ... RENAME cannot run inside a transaction).
#   5. Ensure the container is named with the new prefix.
_migrate_postgres_if_needed() {
    local _old="cognos"
    local old_container="${_old}-pg-$PG_NAME"
    local new_container="lucidos-pg-$PG_NAME"
    local tmp_role="_lucidos_migrate"
    local tmp_pw="_tmp"
    local container=""

    if docker inspect "$new_container" >/dev/null 2>&1; then
        container="$new_container"
    elif docker inspect "$old_container" >/dev/null 2>&1; then
        container="$old_container"
    else
        return 0
    fi

    if [ "$(docker inspect --format='{{.State.Status}}' "$container" 2>/dev/null)" != "running" ]; then
        docker start "$container" >/dev/null
    fi

    echo -n "Probing postgres in $container"
    local probe_user=""
    local recovery_announced=false
    for _ in {1..180}; do
        if docker exec "$container" psql -U lucidos -d postgres -tAc "SELECT 1" >/dev/null 2>&1; then
            probe_user="lucidos"
            break
        fi
        if docker exec "$container" psql -U "$_old" -d postgres -tAc "SELECT 1" >/dev/null 2>&1; then
            probe_user="$_old"
            break
        fi
        if ! $recovery_announced && docker logs --tail 50 "$container" 2>&1 | grep -qE "database system was interrupted|the database system is starting up"; then
            echo -n " (crash recovery in progress, may take a few minutes)"
            recovery_announced=true
        fi
        echo -n "."
        sleep 1
    done
    if [ -z "$probe_user" ]; then
        echo " ERROR" >&2
        echo "ERROR: postgres in $container did not become ready" >&2
        return 1
    fi
    echo " ready (login=$probe_user)"

    local has_lucidos_db
    has_lucidos_db=$(docker exec "$container" psql -U "$probe_user" -d postgres -tAc \
        "SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname='lucidos')" 2>/dev/null | tr -d '[:space:]')

    # Fully migrated: role + db done. Just complete the container rename if
    # needed and clean up any temp role leaked from a prior failed run.
    if [ "$probe_user" = "lucidos" ] && [ "$has_lucidos_db" = "t" ]; then
        docker exec "$container" psql -U lucidos -d postgres -c \
            "DROP ROLE IF EXISTS $tmp_role" >/dev/null 2>&1 || true
        if [ "$container" = "$old_container" ]; then
            echo "Renaming container $old_container → $new_container"
            docker rename "$old_container" "$new_container"
        fi
        return 0
    fi

    echo "Migrating postgres role/db: ${_old} → lucidos (one-time rebrand)"

    # Step 1: rename the role if not yet done.
    if [ "$probe_user" = "$_old" ]; then
        if ! docker exec "$container" psql -U "$_old" -d postgres -c \
            "DROP ROLE IF EXISTS $tmp_role; CREATE ROLE $tmp_role WITH SUPERUSER LOGIN PASSWORD '$tmp_pw'" >/dev/null; then
            echo "ERROR: failed to create temp migration role" >&2
            return 1
        fi
        # RENAME invalidates any md5 password hash (it includes the username),
        # so RENAME and WITH PASSWORD must be atomic.
        if ! docker exec -e PGPASSWORD="$tmp_pw" "$container" psql -U "$tmp_role" -d postgres -v ON_ERROR_STOP=1 -c \
            "BEGIN; ALTER USER ${_old} RENAME TO lucidos; ALTER USER lucidos WITH PASSWORD 'lucidos'; COMMIT;"; then
            echo "ERROR: postgres role rename failed" >&2
            docker exec "$container" psql -U "$_old" -d postgres -c \
                "DROP ROLE IF EXISTS $tmp_role" >/dev/null 2>&1 || true
            return 1
        fi
        docker exec "$container" psql -U lucidos -d postgres -c \
            "DROP ROLE IF EXISTS $tmp_role" >/dev/null 2>&1 || \
            echo "WARN: temp migration role left in place (cleaned up on next run)" >&2
    fi

    # Step 2: rename the database if not yet done. Cannot run in a transaction.
    # web-dev.sh runs setup_postgres before kill_stale_processes, so a prior
    # engine may still hold connections to the old database — terminate them
    # first or the rename fails with "database is being accessed by other users".
    if [ "$has_lucidos_db" != "t" ]; then
        docker exec "$container" psql -U lucidos -d postgres -c \
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '${_old}' AND pid <> pg_backend_pid()" >/dev/null 2>&1 || true
        if ! docker exec "$container" psql -U lucidos -d postgres -c \
            "ALTER DATABASE ${_old} RENAME TO lucidos"; then
            echo "ERROR: postgres database rename failed" >&2
            return 1
        fi
    fi

    # Step 3: rename the container if not yet done.
    if [ "$container" = "$old_container" ]; then
        docker rename "$old_container" "$new_container"
    fi

    echo "Postgres role/db migrated: ${_old} → lucidos"
}

# One-time migration: workspaces created before the bind-mount → named-volume
# switch keep their PGDATA at <workspace>/data/postgres on the host. This copies
# the data into the new named volume so the running container can keep using
# the same database, then archives the host directory aside (never deleted).
#
# Idempotent: skipped if the named volume already exists or if there's no
# legacy bind-mount data to migrate.
_migrate_postgres_volume_if_needed() {
    local pg_data_dir="$WORKSPACE/data/postgres"
    local volume_name="lucidos-pg-data-$PG_NAME"
    local container="lucidos-pg-$PG_NAME"

    if docker volume inspect "$volume_name" >/dev/null 2>&1; then
        return 0
    fi
    if [ ! -f "$pg_data_dir/PG_VERSION" ]; then
        return 0
    fi

    echo ""
    echo "Migrating Postgres PGDATA from host bind mount to Docker named volume."
    echo "(One-time. Bind-mounted PGDATA crashes Docker Desktop's VM under sustained writes.)"
    echo "  Source:  $pg_data_dir"
    echo "  Target:  Docker volume $volume_name"

    # Release file locks before copy.
    if docker inspect "$container" >/dev/null 2>&1; then
        echo "Stopping container $container before migration..."
        docker rm -f "$container" >/dev/null 2>&1 || true
    fi

    if ! docker volume create "$volume_name" >/dev/null; then
        echo "ERROR: failed to create Docker volume $volume_name" >&2
        return 1
    fi

    # Run inside the postgres image so `chown postgres` resolves to the right
    # uid (999 in pgvector/pgvector:pg18; using the name keeps this correct if
    # the base image ever changes). Postgres refuses to start with PGDATA perms
    # other than 0700, and `cp -a` preserves the host's perms (often 0755 on
    # macOS bind mounts) — chmod here, not after the container starts.
    echo "Copying data into named volume..."
    if ! docker run --rm \
        -v "$pg_data_dir:/src:ro" \
        -v "$volume_name:/dst" \
        pgvector/pgvector:pg18 \
        sh -c 'cp -a /src/. /dst/ && chown -R postgres:postgres /dst && chmod 700 /dst'; then
        echo "ERROR: failed to copy PGDATA into volume $volume_name. Removing partial volume." >&2
        docker volume rm "$volume_name" >/dev/null 2>&1 || true
        return 1
    fi

    # Archive the old data dir aside (never delete — user can recover if anything
    # looks wrong after migration).
    local archive
    archive="$WORKSPACE/data/postgres.migrated-$(date +%Y%m%d%H%M%S)"
    if ! mv "$pg_data_dir" "$archive"; then
        echo "WARN: copied to volume but could not archive old dir at $pg_data_dir" >&2
    else
        echo "Old PGDATA preserved at: $archive"
        echo "(Safe to delete after verifying the engine starts and data looks correct.)"
        # The existing `data/postgres/` gitignore pattern is exact and does NOT
        # cover `data/postgres.migrated-*/`. Without this guard `git add .` (or
        # cpa) would happily commit the archived event store. Append once.
        local gi="$WORKSPACE/.gitignore"
        if [ -f "$gi" ] && ! grep -q '^data/postgres\.migrated-' "$gi" 2>/dev/null; then
            echo "data/postgres.migrated-*/" >> "$gi"
        fi
    fi
    echo ""
}

# ── _pid_in_list ────────────────────────────────────────────────────────
# True if pid $1 appears in the space-separated list $2.
_pid_in_list() {
    local needle="$1" hay="$2" p
    for p in $hay; do
        if [ "$p" = "$needle" ]; then return 0; fi
    done
    return 1
}

# ── _await_engine_port_released ─────────────────────────────────────────
# Poll until BOTH every pid in $2 has exited (kill -0 fails) AND port $1 is
# free (port_is_free), or $3 seconds elapse. Returns 0 if both conditions
# held before the deadline, 1 on timeout. Polls at 0.2s.
#
# Both conditions matter: a dead pid whose socket is still closing would let
# a port-only check return too early, and a freed port with the old process
# still alive means it could re-bind. SECONDS is integer wall-clock; the
# 0.2s poll keeps the loop responsive without busy-spinning.
_await_engine_port_released() {
    local port="$1"
    local pids="$2"
    local timeout_s="$3"
    local deadline=$(( SECONDS + timeout_s ))
    while (( SECONDS < deadline )); do
        local pid still_alive=""
        for pid in $pids; do
            if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
                still_alive=1
                break
            fi
        done
        if [ -z "$still_alive" ] && port_is_free "$port"; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

# ── wait_for_engine_shutdown ────────────────────────────────────────────
# Block until the old engine has fully released the engine port so the
# caller can build + launch the replacement without racing it onto an
# occupied socket (`Error: Os { code: 48, kind: AddrInUse }`, after which
# the replacement dies and the engine never recovers).
#
# The engine's graceful-shutdown budget is 10s (crates/lucidos-engine-bin/src/
# main.rs), and draining an in-flight Claude Code session uses most of it —
# the previous fixed `sleep 1` returned long before the port was free. Poll
# up to 15s (comfortably past the 10s budget). If the deadline passes with a
# lucidos-engine still bound, escalate to SIGKILL — a wedged shutdown must
# not block the rebuild forever — then give the kernel a moment to reclaim
# the socket. Keeps the SIGUSR1-first convention: SIGKILL is the last resort,
# only after a full graceful window.
#
# Args: $1 = engine port (VITE_PORT — the engine binds it after swap_ports),
#       $2 = space-separated pids that were sent SIGUSR1,
#       $3 = overall timeout in seconds (default 15).
wait_for_engine_shutdown() {
    local port="$1"
    local pids="$2"
    local timeout_s="${3:-15}"

    if _await_engine_port_released "$port" "$pids" "$timeout_s"; then
        return 0
    fi

    # Deadline passed. Force-kill a wedged engine still bound to the port.
    if port_is_free "$port"; then
        return 0
    fi
    local occupant occupant_cmd
    occupant=$(lsof -ti :"$port" -sTCP:LISTEN 2>/dev/null | head -1 || true)
    if [ -n "$occupant" ]; then
        occupant_cmd=$(ps -p "$occupant" -o comm= 2>/dev/null || true)
        if [[ "$occupant_cmd" == *lucidos-engine* ]]; then
            # Stop the engine's supervisor BEFORE the SIGKILL. engine_supervisor.sh
            # treats a SIGKILL'd engine (exit 137) as an unexpected death and
            # respawns it right back onto this port — re-creating the AddrInUse
            # we're clearing. In --engine-only (in-app) restarts the old
            # supervisor is NOT torn down (the stale-dev-script sweep is skipped),
            # so it would win the race. The supervisor is the engine's parent;
            # its SIGTERM handler checks shutdown_requested before the exit-code
            # branch, so it forwards a final SIGUSR1 and exits without respawning.
            # (The engine itself only ever gets SIGUSR1 then SIGKILL — never
            # SIGTERM — so the SIGUSR1-stop convention is preserved.) Skip pid 1
            # (orphaned engine: no supervisor to stop) and our own pid.
            local sup_pid
            sup_pid=$(ps -p "$occupant" -o ppid= 2>/dev/null | tr -d ' ' || true)
            if [ -n "$sup_pid" ] && [ "$sup_pid" != "1" ] && [ "$sup_pid" != "$$" ]; then
                kill -TERM "$sup_pid" 2>/dev/null || true
            fi
            echo "Engine did not release port $port within ${timeout_s}s — force-killing PID $occupant..." >&2
            kill -KILL "$occupant" 2>/dev/null || true
        fi
    fi
    # Brief grace for the kernel to reclaim the socket after SIGKILL.
    if _await_engine_port_released "$port" "" 3; then
        return 0
    fi
    echo "WARNING: port $port still occupied after force-kill — the replacement engine may fail to bind." >&2
    return 1
}

# ── select_stale_dev_script_pids ────────────────────────────────────────
# Print the PIDs of dev-script processes belonging to THIS workspace.
#
# CRITICAL: match the SCRIPT PATH token, never a substring of the whole
# command line. `pgrep -f '<name>\.sh.*$WORKSPACE'` matches the phrase
# ANYWHERE in a process's argv, and a coding agent carried the engine's thread
# history inside a roughly 22 KB `--append-system-prompt` argument. Any thread
# quoting a dev script and then this workspace path became a kill candidate,
# and the caller sends `pkill -P` plus a SIGTERM, so it takes the session's
# children with it. Same class as ADR 0025's webkit reaper.
#
# A shell script's argv[0] is the interpreter, so the script path is argv[1].
# Testing that ONE token keeps `bash -c '<text naming web-dev.sh>'` out of
# scope, because its argv[1] is `-c`. Only after that token matches is the
# workspace path looked for in the remaining arguments.

# ── _dev_script_list_processes ──────────────────────────────────────────
# The one process listing the selector below samples. A test overrides it to feed
# synthetic rows, exactly as `webkit_reaper.sh` does. Keep it a seam: every row
# it emits becomes a `pkill -P` plus a `kill`, so a test that reached the real
# `ps` would aim those at the host.
_dev_script_list_processes() {
    ps -Aww -o pid=,command= 2>/dev/null
}

select_stale_dev_script_pids() {
    local pid argv0 argv1 rest script
    _dev_script_list_processes | while read -r pid argv0 argv1 rest; do
        case "$pid" in ''|*[!0-9]*) continue ;; esac
        [ "$pid" -le 1 ] && continue
        [ "$pid" = "$$" ] && continue
        # argv[0] is the script when it was exec'd through its own shebang, and
        # the interpreter when it was invoked as `bash scripts/web-dev.sh`.
        script="$argv0"
        case "${argv0##*/}" in
            bash|sh|zsh|dash) script="$argv1" ;;
        esac
        case "${script##*/}" in
            dev.sh|web-dev.sh|tauri-dev.sh) ;;
            *) continue ;;
        esac
        case "$argv1 $rest" in
            *"$WORKSPACE"*) ;;
            *) continue ;;
        esac
        # The engine's own background build is never stale: this launch does
        # not replace it, and a SIGTERM fails the build the user is waiting on.
        # Matched as a whole token, so a path containing the text still counts.
        case " $argv1 $rest " in
            *" --engine-build "*) continue ;;
        esac
        # Backstop for a matcher that ever broadens again: never signal another
        # workspace's live engine or an ancestor of this process.
        if command -v is_protected_host_pid >/dev/null 2>&1 && is_protected_host_pid "$pid"; then
            continue
        fi
        printf '%s\n' "$pid"
    done
}

# ── kill_stale_processes ────────────────────────────────────────────────
# Kill stale dev script processes and old frontend for this workspace.
# With -b: also kills the engine (need fresh build). Without -b: leaves
# a healthy engine running so multiple clients can share it.
kill_stale_processes() {
    local self_pid=$$
    local killed=""
    # PIDs we sent SIGUSR1 to that must fully exit before the caller builds +
    # launches the replacement engine (see wait_for_engine_shutdown below).
    local engine_pids_to_reap=""

    # In --engine-only mode, skip killing parent dev scripts (they manage Vite/Tauri)
    if [ -z "$ENGINE_ONLY" ]; then
        # Kill stale dev script processes for THIS workspace (excluding ourselves)
        local stale_pid
        while IFS= read -r stale_pid; do
            if [ -z "$stale_pid" ]; then continue; fi
            if [ "$stale_pid" = "$self_pid" ]; then continue; fi
            echo "Killing stale dev script for this workspace (PID $stale_pid)..."
            pkill -P "$stale_pid" 2>/dev/null || true
            kill "$stale_pid" 2>/dev/null || true
            killed=1
        done < <(select_stale_dev_script_pids)
    fi

    # Gateway-mode --engine-only (ADR 0014): leave the shared gateway AND this
    # engine alone. The gateway is on the fixed GATEWAY_PORT and the engine on
    # ENGINE_PORT (VITE_PORT, network-bound — dev topology §4); killing either
    # here would force a full gateway restart (disrupting peers). Instead
    # start_gateway reuses the live shared gateway and asks it to respawn just
    # THIS workspace's engine onto the freshly-built binary — a targeted Apply
    # restart. A full `-b` launch (no --engine-only) falls through and reclaims
    # the ports, replacing both.
    local skip_engine_kill=""
    if [ -n "$ENGINE_ONLY" ] && [ -z "${LUCIDOS_NO_GATEWAY:-}" ]; then
        skip_engine_kill="1"
    fi

    # With -b: kill existing engine so we start the freshly built one.
    # Use SIGUSR1, not SIGTERM — the engine ignores SIGTERM to survive
    # accidental `xargs kill` from CC subprocess test scripts (see
    # main.rs shutdown_signal). SIGUSR1 is the legitimate stop signal.
    if [ -n "$BUILD" ] && [ -z "$skip_engine_kill" ]; then
        local old_pid
        for old_pid in $(engine_pids_to_signal "$WORKSPACE"); do
            echo "Stopping existing engine for rebuild (PID $old_pid)..."
            kill -USR1 "$old_pid" 2>/dev/null || true
            engine_pids_to_reap="${engine_pids_to_reap:+$engine_pids_to_reap }$old_pid"
            killed=1
        done

        # Full `-b` rebuild in gateway mode (not --engine-only Apply, which is
        # skip_engine_kill): also stop the ONE shared gateway so the freshly built
        # `lucidos-gateway` binary is used and a stale/unhealthy gateway can't
        # squat the fixed gateway port. SIGUSR1 = graceful stop leaving its
        # engines for re-adoption; the fresh gateway re-adopts every running peer
        # (so peers survive with only a brief proxy gap) and the launcher then
        # starts this workspace's engine (killed above). The gateway is its own
        # binary (ADR 0014) — a different process name than the engine, so the
        # orphan-port reclaim below must match it too. (CC's Apply uses
        # --engine-only and does NOT take this branch, so it never disrupts peers.)
        if [ -z "${LUCIDOS_NO_GATEWAY:-}" ] && [ -f "$(gateway_pidfile)" ]; then
            local gw_old
            gw_old="$(cat "$(gateway_pidfile)" 2>/dev/null || true)"
            if [ -n "$gw_old" ] && kill -0 "$gw_old" 2>/dev/null; then
                echo "Stopping existing gateway for rebuild (PID $gw_old)..."
                kill -USR1 "$gw_old" 2>/dev/null || true
                engine_pids_to_reap="${engine_pids_to_reap:+$engine_pids_to_reap }$gw_old"
                killed=1
            fi
            rm -f "$(gateway_pidfile)"
        fi

        # Kill any orphan still holding VITE_PORT (= ENGINE_PORT). In the ADR 0014
        # dev topology the ENGINE binds this port directly; in legacy mode it's
        # also the engine; on the first `-b` after the old gateway-on-the-user-
        # port topology it could be an old `lucidos-engine --gateway` — hence the
        # `lucidos-gateway` match too. (The gateway's own port, GATEWAY_PORT, is
        # reclaimed by the pidfile kill above + the start_gateway safety net.)
        # Skip pids already signaled above (still draining); only touch our binaries.
        if ! port_is_free "$VITE_PORT"; then
            local occupant occupant_cmd
            occupant=$(lsof -ti :"$VITE_PORT" -sTCP:LISTEN 2>/dev/null | head -1 || true)
            if [ -n "$occupant" ] && ! _pid_in_list "$occupant" "$engine_pids_to_reap"; then
                occupant_cmd=$(ps -p "$occupant" -o comm= 2>/dev/null || true)
                if [[ "$occupant_cmd" == *lucidos-engine* || "$occupant_cmd" == *lucidos-gateway* ]]; then
                    echo "Killing orphaned $occupant_cmd on port $VITE_PORT (PID $occupant)..."
                    kill -USR1 "$occupant" 2>/dev/null || true
                    engine_pids_to_reap="${engine_pids_to_reap:+$engine_pids_to_reap }$occupant"
                    killed=1
                fi
            fi
        fi
    fi

    # The build-watch is a checkout-level singleton shared across workspaces,
    # so a per-workspace restart never touches it. start_frontend_built reuses a
    # running one.

    # Wait for killed processes to release their ports before the caller
    # builds + launches the replacements. The engine needs an explicit wait:
    # its graceful-shutdown budget is 10s (main.rs) and draining an in-flight
    # Claude Code session uses most of it, so a fixed `sleep 1` raced the
    # rebuild onto a still-bound port (Error: AddrInUse, engine never
    # recovered). wait_for_engine_shutdown blocks until the engine is gone AND
    # the port is free. A frontend-only kill (Vite releases its port almost
    # instantly on SIGTERM) keeps the short fixed wait.
    if [ -n "$engine_pids_to_reap" ]; then
        # Best-effort: `|| true` so an unrecoverable port (the rare case where
        # even SIGKILL doesn't free it, where wait_for_engine_shutdown returns
        # non-zero after warning) doesn't abort the caller under `set -e`. We
        # still want to proceed to the rebuild + start_engine, which surfaces
        # any bind error itself rather than dying silently here.
        wait_for_engine_shutdown "$VITE_PORT" "$engine_pids_to_reap" || true
    elif [ -n "$killed" ]; then
        sleep 1
    fi
}

# ── select_dev_windows ──────────────────────────────────────────────────
# Print the PID of every dev window running <window_bin>, this checkout's
# published dev window binary.
#
# Selection is on argv[0] alone (ADR 0025). The launcher starts the window by
# its resolved path, and `run_dev_window` relaunches it by that path, so a window
# from another checkout, or a process that only mentions the path, never
# matches. A path holding a space is matched as a prefix ending in a space.
#
# Test seam: `_dev_window_ps_feed` prints `<pid> <args>` lines.
_dev_window_ps_feed() {
    ps -Ao pid=,args= 2>/dev/null || true
}

select_dev_windows() {
    local window_bin="$1" pid args
    while read -r pid args; do
        case "$args" in
            "$window_bin" | "$window_bin "*) printf '%s\n' "$pid" ;;
            *) ;;
        esac
    done < <(_dev_window_ps_feed)
}

# ── stop_dev_windows ────────────────────────────────────────────────────
# Stop this checkout's previous dev window, so a relaunch leaves one.
stop_dev_windows() {
    local window window_bin
    for window in $(for window_bin in "$@"; do select_dev_windows "$window_bin"; done | sort -u); do
        if command -v is_protected_host_pid >/dev/null 2>&1 && is_protected_host_pid "$window"; then
            continue
        fi
        echo "Stopping the previous dev window (PID $window)..."
        kill "$window" 2>/dev/null || true
    done
}

# ── dev_window_records_dir ──────────────────────────────────────────────
# Where the dev window of checkout $1 keeps its window records, never the
# packaged app's dir (ADR 0659). A no-gateway launch ($2 non-empty) gets its own
# dir: it records no workspace windows, so a shared dir would lose the
# gateway window's arrangement on its first save. Inside `.launch/`, so a
# `cargo clean` keeps them.
dev_window_records_dir() {
    local project_dir="$1" no_gateway="$2"
    if [ -n "$no_gateway" ]; then
        echo "$project_dir/.launch/dev-window-no-gateway"
    else
        echo "$project_dir/.launch/dev-window"
    fi
}

# ── run_dev_window ──────────────────────────────────────────────────────
# Run the dev window in the foreground until it exits for good, and return its
# exit status. A window that follows an engine switch writes the page it showed
# to LUCIDOS_DEV_WINDOW_RELAUNCH_FILE and exits, and this starts the binary now
# published at its path on that page.
#
# Every start gets the same records dir (LUCIDOS_DEV_WINDOW_RECORDS_DIR), where
# the window keeps its frames and open windows apart from the packaged app's.
# So a relaunch reopens the arrangement the previous start recorded.
#
# A relaunch must be a new process. A macOS app that execs itself in place is
# registered again with pid -1, so window managers such as Rectangle lose it.
run_dev_window() {
    local window_bin="$1" url="$2" records_dir="$3" relaunch_file status
    relaunch_file="$(mktemp "${TMPDIR:-/tmp}/lucidos-dev-window.XXXXXX")" || return 1
    while :; do
        : > "$relaunch_file"
        status=0
        LUCIDOS_DEV_WINDOW_URL="$url" LUCIDOS_DEV_WINDOW_RELAUNCH_FILE="$relaunch_file" \
            LUCIDOS_DEV_WINDOW_RECORDS_DIR="$records_dir" "$window_bin" || status=$?
        [ -s "$relaunch_file" ] || break
        url="$(cat "$relaunch_file")"
        echo "Relaunching the dev window on the new version at $url ..."
    done
    rm -f "$relaunch_file"
    return "$status"
}

# ── Published launch binaries (ADR 0022) ────────────────────────────────
# `target/<profile>/lucidos-engine` is ONE output path that EVERY cargo variant
# in the checkout uplifts to, and the last writer wins: a workspace-scope
# `cargo test`, an e2e `--features e2e-test-hooks` build, a build whose build.rs
# ran two commits ago. Launching from it means a workspace can run — and can
# read back via `current_exe --build-id` — a binary that is not the one its own
# build produced (the 2026-07-26 downgrade/toast loop; see
# docs/plans/2026-07-27-launch-binary-published-per-variant.md).
#
# So a completed build PUBLISHES its outputs into
# `.launch/<profile>/<variant>/`, and that is what every launch path uses.
# The directory is written only by completed builds of the same profile AND
# feature variant, so it can neither hold another configuration's binary nor be
# relinked mid-life by a co-located peer's build. Cargo keeps uplifting to
# `target/<profile>/lucidos-engine`; nothing launches from it any more.
#
# Staying inside the CHECKOUT is load-bearing; staying inside `target/` is NOT
# (ADR 0063, which is why the dir is `.launch/`). Two things depend on the
# location and both need only "somewhere under the repo root": the engine
# resolves the checkout by walking `current_exe()`'s ancestors for
# `scripts/web-dev.sh` (`crates/lucidos-store/src/paths.rs`), and ADR 0021's
# worktree refusal is a pure path test on `LUCIDOS_ENGINE_BIN`. A
# WORKSPACE-local staging dir would break the first and launder a worktree
# binary past the second, which is what ADR 0022 ruled out.

# Filesystem-safe component naming the cargo feature configuration the binaries
# were built with: `plain` for a default build, else the requested features.
# ENGINE_BUILD_FEATURES is the space-separated list the caller wants enabled on
# `lucidos-engine` (the e2e scripts set `e2e-test-hooks` so the engine compiles
# in the push-log stub and `GET /api/v1/_test/push-log`).
engine_build_variant_slug() {
    local features="${ENGINE_BUILD_FEATURES:-}" slug
    if [ -z "$features" ]; then
        echo "plain"
        return 0
    fi
    slug="$(printf '%s' "$features" | tr ' ,' '__' | tr -cd 'A-Za-z0-9_-')"
    # Nothing survived sanitizing (an exotic feature name): still give the build
    # its own directory rather than a nameless one that would collide with the
    # launch dir itself.
    [ -n "$slug" ] || slug="custom"
    echo "$slug"
}

# The cargo profile the build compiles with: ENGINE_CARGO_PROFILE when a caller
# names one (GitHub e2e builds use `e2e`), else `local-release` when the caller
# asked for a release build, else `debug`. Only shipped builds use `release`.
engine_build_profile() {
    if [ -n "${ENGINE_CARGO_PROFILE:-}" ]; then
        echo "$ENGINE_CARGO_PROFILE"
    elif [ -n "${RELEASE:-}" ]; then
        echo "local-release"
    else
        echo "debug"
    fi
}

# The launch profile names what a build is for, the cargo profile how it
# compiles. These two functions are inverses, so a launch dir holds builds of
# one cargo profile (ADR 0022). The shipped `release` profile has no launch dir.
launch_profile_for_cargo_profile() {
    case "$1" in
        local-release) echo "release" ;;
        debug|e2e) echo "$1" ;;
        *) echo "ERROR: cargo profile $1 has no launch dir" >&2; return 1 ;;
    esac
}

cargo_profile_for_launch_profile() {
    case "$1" in
        release) echo "local-release" ;;
        debug|e2e) echo "$1" ;;
        *) echo "ERROR: unsupported launch profile: $1" >&2; return 1 ;;
    esac
}

# Directory the launch binaries for a (cargo profile, variant) pair are
# published to.
#
# Deliberately NOT under `target/`, and that is the whole point of the directory
# (ADR 0022 originally put it at `target/<profile>/launch/<variant>`; ADR 0063
# amending that records why). `cargo clean` removes `target/` wholesale, and the
# launch dir is where the running system's `lucidos` CLI lives: the engine finds
# it by walking up from its own exe (`find_lucidos_cli_dir`), pins a copy into
# `<workspace>/.lucidos/cli` (ADR 0512), and prepends that to PATH for every
# spawned coding-agent session and trigger subprocess. So
# a single `cargo clean` used to take the CLI out from under a running engine.
# On 2026-08-13 the nightly orchestrator ran one inline, and for the next eight
# hours every trigger that shells out to `lucidos` died with "No such file or
# directory", while `run_coding_agent` could not spawn the child that would have
# rebuilt it, because that spawn needs the same missing CLI.
#
# What ADR 0022 actually requires of this path is that it stay inside the
# CHECKOUT, and a checkout-local dot-dir keeps both properties that depend on
# it: `paths::repo_root_above` is a pure ancestor walk for the
# `scripts/web-dev.sh` marker, so it resolves from any depth; and ADR 0021's
# worktree refusal is a substring test for `/.lucidos/worktrees/`, which a
# worktree's own `.launch/` still satisfies. A WORKSPACE-local dir would break
# both, which is what that ADR ruled out.
launch_bin_dir() {
    local cargo_profile="${1:-$(engine_build_profile)}"
    local variant="${2:-$(engine_build_variant_slug)}" profile
    profile="$(launch_profile_for_cargo_profile "$cargo_profile")" || return 1
    echo "$PROJECT_DIR/.launch/$profile/$variant"
}

# Publish one freshly built binary. Copies into the destination directory under
# a temp name, signs it THERE, and `mv -f`s it into place: a same-filesystem
# rename, so the path only ever holds a COMPLETE binary and a running process
# keeps its own inode. Any failure removes the temp file and leaves an
# already-published binary untouched — a build must never make the launch path
# missing or truncated (that would strand every co-located workspace behind "No
# engine binary found"). Returns non-zero when nothing was published.
#
# `$3 = sign` re-signs with the stable dev identity. It runs on the TEMP file,
# before the rename, and that ordering is load-bearing: `codesign --force`
# rewrites its target in place, so signing the already-published path would
# leave a peer spawning a half-rewritten binary — defeating the very atomicity
# this function exists for. The temp name is pid-unique and nothing launches
# from it, so it is the only mutable file in the whole publish. Signing a
# `*.tmp.<pid>` file is safe because `sign_engine_binary` passes an explicit
# `--identifier`, so the rebuild-stable Designated Requirement does not depend
# on the filename.
publish_launch_binary() {
    local src="$1" dst="$2" sign="${3:-}"
    [ -f "$src" ] || return 1
    mkdir -p "$(dirname "$dst")" || return 1
    local tmp="$dst.tmp.$$"
    # `cp -c` clones on APFS (near-free for a ~250 MB debug binary); plain `cp`
    # everywhere else. Never copy onto `$dst` directly — that would truncate a
    # binary a peer engine may be about to spawn.
    if ! { cp -c "$src" "$tmp" 2>/dev/null || cp "$src" "$tmp"; }; then
        rm -f "$tmp"
        return 1
    fi
    chmod +x "$tmp" 2>/dev/null || true
    # The mtime says when this file was published, not when cargo linked it. A
    # dev window compares it with its engine's start (ADR 0461).
    touch "$tmp" 2>/dev/null || true
    if [ "$sign" = "sign" ]; then
        if ! sign_engine_binary "$tmp"; then
            echo "ERROR: could not sign $dst" >&2
            rm -f "$tmp"
            return 1
        fi
    fi
    if ! mv -f "$tmp" "$dst"; then
        rm -f "$tmp"
        return 1
    fi
}

# Delete publish temps left behind by a build that was KILLED mid-publish.
#
# `publish_launch_binary` removes its own temp on every failure it can observe,
# but the engine SIGKILLs the whole build process group when an explicit Rebuild
# restarts a build (`engine_build::BuildProcessGroupGuard`), and no trap
# catches SIGKILL. A kill landing inside the copy/sign window therefore strands
# a `*.tmp.<pid>` that nothing ever collects, and a debug engine binary is
# ~250 MB of it. Nothing launches from a temp, so this is disk hygiene rather
# than correctness.
#
# Scoped by the PID IN THE NAME, not by age. A temp whose shell is still alive
# belongs to a publish in flight, and a human `web-dev.sh -b` is deliberately
# not coordinated by the engine's build lock, so deleting one would break that
# build's rename. A dead pid cannot be publishing anything. A recycled pid just
# means the temp survives until the next publish, which is the safe direction.
prune_dead_launch_temps() {
    local dest_dir="$1" tmp pid
    for tmp in "$dest_dir"/*.tmp.*; do
        # Unmatched glob comes through literally; a temp may also vanish under us.
        [ -f "$tmp" ] || continue
        pid="${tmp##*.tmp.}"
        case "$pid" in
            '' | *[!0-9]*) continue ;;
        esac
        # `if` rather than `&&`, so a dead pid is a plain false and never trips
        # the caller's errexit.
        if kill -0 "$pid" 2>/dev/null; then
            continue
        fi
        rm -f "$tmp"
    done
}

# Publish the engine + gateway + CLI from cargo's uplift dir into the launch
# dir. Returns non-zero when the engine or the gateway could not be published.
# The engine + gateway are signed on the way in (see publish_launch_binary);
# the CLI is not, matching what the dev launcher has always signed.
publish_launch_binaries() {
    local src_dir="$1" dest_dir="$2"
    local rc=0
    prune_dead_launch_temps "$dest_dir"
    local binary
    for binary in lucidos-engine lucidos-gateway; do
        if ! publish_launch_binary "$src_dir/$binary" "$dest_dir/$binary" sign; then
            echo "ERROR: could not publish $binary to $dest_dir" >&2
            rc=1
        fi
    done
    # The `lucidos` CLI must sit NEXT TO the engine: find_lucidos_cli_dir
    # (crates/lucidos-agent-runtime/src/runtime/lucidos_cli.rs) walks up from the
    # engine's exe dir looking for it, and the engine prepends that dir to PATH
    # for spawned coding-agent sessions. Non-fatal — the engine degrades to
    # skipping the lucidos-cli skill rather than failing to boot.
    publish_launch_binary "$src_dir/lucidos" "$dest_dir/lucidos" || true
    return $rc
}

# ── The dev window's launch binary (ADR 0461) ───────────────────────────
# tauri-dev.sh runs the desktop window from the launch dir, in a minimal macOS
# app bundle so Accessibility can identify it. The engine build publishes the
# window too, so one switch moves all three. A published window opts the
# checkout into building it. Worktrees and headless checkouts skip the app.
dev_window_bin() {
    if [ "$(uname -s)" = Darwin ]; then
        echo "$1/Lucidos Dev.app/Contents/MacOS/lucidos-app"
    else
        echo "$1/lucidos-app"
    fi
}

run_dev_window_cargo_build() {
    cargo_build_in_slot "dev window build" -p lucidos-app
}

# Write the macOS bundle around the window's binary: the sibling links and
# Info.plist. A no-op elsewhere. tauri-dev.sh calls it on every launch, so a
# plist fix reaches the window even when no build republishes the binary.
write_dev_window_bundle() { # <launch_dir>
    local contents sibling
    [ "$(uname -s)" = Darwin ] || return 0
    contents="$(dirname "$(dirname "$(dev_window_bin "$1")")")"
    mkdir -p "$contents/MacOS" || return 1
    # Keep the real binaries at their existing variant paths. Code looking
    # beside current_exe() sees the same engine, gateway and CLI.
    for sibling in lucidos-engine lucidos-gateway lucidos; do
        ln -sfn "../../../$sibling" "$contents/MacOS/$sibling" || return 1
    done
    local plist_tmp="$contents/Info.plist.tmp.$$"
    # Starts from the packaged Info.plist, so the window keeps its camera and
    # microphone usage strings. Without them WKWebView offers the page no
    # getUserMedia, and a call refuses to start. Read from the tree the binary
    # was built from, so the two describe the same source.
    local source_dir="${LAUNCH_SOURCE_DIR:-$WORKSPACE_LIB_DIR/../..}"
    if ! python3 -I - "$source_dir/crates/lucidos-app/Info.plist" "$plist_tmp" <<'PY'
import plistlib
import sys
with open(sys.argv[1], "rb") as f:
    info = plistlib.load(f)
info.update({
    "CFBundleIdentifier": "com.lucidos.dev-launcher",
    "CFBundleName": "Lucidos Dev",
    "CFBundleExecutable": "lucidos-app",
    "CFBundlePackageType": "APPL",
    "NSHighResolutionCapable": True,
})
with open(sys.argv[2], "wb") as f:
    plistlib.dump(info, f)
PY
    then
        rm -f "$plist_tmp"
        return 1
    fi
    if ! mv -f "$plist_tmp" "$contents/Info.plist"; then
        rm -f "$plist_tmp"
        return 1
    fi
}

# `run_dev_window` relaunches a NEW file at its path after the next switch,
# so a rebuild with identical bytes must leave the published file alone.
publish_dev_window_binary() {
    local src="$1" launch_dir="$2" dst
    [ -f "$src" ] || return 1
    dst="$(dev_window_bin "$launch_dir")"
    write_dev_window_bundle "$launch_dir" || return 1
    if cmp -s "$src" "$dst"; then
        return 0
    fi
    publish_launch_binary "$src" "$dst"
}

# Build and publish the dev window alone, for the first launch on a checkout.
# Every later build compiles it with the engine, in build_or_find_engine.
build_dev_window() {
    local launch_dir="$1"
    echo ""
    echo "Building the dev window..."
    select_launch_source
    run_launch_build build_and_publish_dev_window "$launch_dir"
}

build_and_publish_dev_window() { # <launch_dir>
    run_dev_window_cargo_build || return 1
    publish_dev_window_binary "$LAUNCH_UPLIFT_DIR/lucidos-app" "$1"
}

# Classify a published binary's baked build id against the checkout's current
# HEAD: `current`, `stale`, or `unknown`.
#
# `stale` means the binary does not serve the source on disk now. A build that
# snapshots commit N while an Apply moves main to N+1 publishes an N binary. It
# is stale only if N..N+1 touched a file that needs a restart: a CSS-only move
# keeps it current. `unknown` (no git, unreadable/empty id, a no-git
# `src-…` id) is deliberately NOT a mismatch: the same asymmetry the engine's
# direction guard uses, so an unresolvable id never costs a rebuild.
published_build_state() {
    local bin="$1"
    local head id commit
    # A store's next commit is its build target, which only the binary asks for.
    if [ -n "$(source_store_above "$PROJECT_DIR")" ]; then
        id="$("$bin" --build-id --source-state 2>/dev/null || true)"
        case "$id" in current | stale) echo "$id" ;; *) echo "unknown" ;; esac
        return 0
    fi
    head="$(git -C "$PROJECT_DIR" rev-parse --short HEAD 2>/dev/null || true)"
    [ -n "$head" ] || { echo "unknown"; return 0; }
    id="$("$bin" --build-id 2>/dev/null || true)"
    [ -n "$id" ] || { echo "unknown"; return 0; }
    # `<sha>` for a clean tree, `<sha>-<diffhash>` when engine source is dirty.
    commit="${id%%-*}"
    case "$commit" in
        "" | src*) echo "unknown"; return 0 ;;
    esac
    # Compare as prefixes in BOTH directions: the two sides can be abbreviated
    # to different lengths (git widens the short sha as the object count grows),
    # and a plain `=` would then report a false mismatch and rebuild forever.
    case "$head" in "$commit"*) echo "current"; return 0 ;; esac
    case "$commit" in "$head"*) echo "current"; return 0 ;; esac
    # HEAD moved. The binary still serves it unless a file that needs a restart
    # changed, and the binary answers that with the engine's own classifier. A
    # binary that predates the flag prints its id instead, which stays stale.
    if [ "$("$bin" --build-id --source-state 2>/dev/null || true)" = "current" ]; then
        echo "current"
        return 0
    fi
    echo "stale"
}

# The engine set's cargo invocation. lucidos-cli is built alongside the engine so the
# `lucidos` binary is published next to `lucidos-engine`; lucidos-gateway
# (ADR 0014) is the standalone front the dev launcher spawns.
#
# The e2e harness, a human `web-dev.sh -b`, and the engine's background
# rebuild all call this function. Launch builds usually hold a build-slot
# lease already. The wrapper can acquire a slot for this step when needed,
# or run unrestricted on a fresh checkout without a broker.
run_engine_cargo_build() {
    local feature_args=()
    if [ -n "${ENGINE_BUILD_FEATURES:-}" ]; then
        feature_args=(--features "$ENGINE_BUILD_FEATURES")
    fi
    [ -z "${LAUNCH_STORE:-}" ] || feature_args+=(-p lucidos-source-store)
    cargo_build_in_slot "engine build" \
        -p lucidos-engine-bin ${feature_args[@]+"${feature_args[@]}"} -p lucidos-gateway -p lucidos-cli -p lucidos-wire-codegen
}

# `cargo build --locked <args>` under a build slot, in the profile
# engine_build_profile picks. The label names the build in the slot's queue.
cargo_build_in_slot() {
    local label="$1" profile
    shift
    profile="$(engine_build_profile)"
    case "$profile" in
        debug) cargo_in_slot "$label" build --locked "$@" ;;
        *) cargo_in_slot "$label ($profile)" build --locked "$@" --profile "$profile" ;;
    esac
}

# Run `cargo <args>` in the source dir select_launch_source picked. Reuse
# an inherited slot or let the wrapper acquire one for this step. The first
# launch-tree call refreshes the tree after slot admission and forces
# CARGO_TARGET_DIR to keep the trees' build output separate.
cargo_in_slot() { # <label> <cargo args...>
    local label="$1" rc=0
    shift
    local slot="$PROJECT_DIR/scripts/with-build-slot.sh" checkout
    if [ -z "${LAUNCH_TREE:-}" ]; then
        "$slot" --label "$label" -- cargo "$@"
        return
    fi
    checkout="$(checkout_dir)" || return 1
    (
        _enter_store_build || exit 1
        # shellcheck disable=SC2016 # expanded by the inner bash
        CARGO_TARGET_DIR="$LAUNCH_TREE/target" "$slot" --label "$label" -- \
            bash -c 'source "$0" && launch_tree_exec_in "$@"' "$WORKSPACE_LIB_DIR/launch_tree.sh" \
            "$checkout" "$LAUNCH_TREE" "${LAUNCH_TREE_REFRESH:-}" cargo "$@"
    ) || rc=$?
    LAUNCH_TREE_REFRESH=""
    return "$rc"
}

# In a subshell: take the environment of a build in a source store, if this is one.
_enter_store_build() {
    [ -n "${LAUNCH_STORE:-}" ] || return 0
    protected_build_env "$LAUNCH_STORE" "$LAUNCH_TREE" || return 1
    # protected_cargo.sh names them when it asks for a relaunch.
    export WORKSPACE ENGINE_PUBLISH_TO
}

# Pick where a launch build compiles. Sets LAUNCH_TREE and LAUNCH_LOCK (empty
# for a live build) and LAUNCH_STORE (empty for a build in place). Exports
# LAUNCH_SOURCE_DIR and LAUNCH_UPLIFT_DIR for the steps that read the built
# source and binaries.
select_launch_source() {
    LAUNCH_TREE=""
    LAUNCH_LOCK=""
    LAUNCH_SOURCE_DIR="$PROJECT_DIR"
    LAUNCH_STORE="$(source_store_above "$PROJECT_DIR")"
    if [ -n "$LAUNCH_STORE" ]; then
        LAUNCH_TREE="$PROJECT_DIR"
        LAUNCH_LOCK="$LAUNCH_STORE/tree.lock"
    elif launch_tree_wanted "$PROJECT_DIR"; then
        LAUNCH_TREE="$(launch_tree_dir "$PROJECT_DIR")"
        LAUNCH_LOCK="$(launch_tree_lock_path "$PROJECT_DIR")"
        LAUNCH_SOURCE_DIR="$LAUNCH_TREE"
    fi
    LAUNCH_UPLIFT_DIR="$LAUNCH_SOURCE_DIR/target/$(engine_build_profile)"
    export LAUNCH_SOURCE_DIR LAUNCH_UPLIFT_DIR
}

# Run <cmd> with one build-slot lease for the whole body. A launch-tree
# build takes the tree lock first and keeps it through the body, so other
# builds of this checkout cannot rewrite the tree during cargo or publish.
run_launch_build() { # <cmd...>
    local profile label
    profile="$(engine_build_profile)" || return 1
    label="engine build ($profile)"
    if [ -z "$LAUNCH_TREE" ]; then
        build_slot_leased "$label" "$@"
        return
    fi
    launch_tree_locked "$LAUNCH_LOCK" _run_in_launch_tree "$label" "$@"
}

_run_in_launch_tree() { # <cmd...>
    if [ -n "$LAUNCH_STORE" ]; then
        LAUNCH_TREE_REFRESH="$(source_store_program "$LAUNCH_STORE")" || return 1
    else
        launch_tree_ensure "$PROJECT_DIR" "$LAUNCH_TREE" || return 1
        LAUNCH_TREE_REFRESH=snapshot
    fi
    build_slot_leased "$@"
}

# Compile every launch binary: the engine, gateway and CLI, then the dev window
# when <with_window> is set. All of it compiles before anything is published,
# so a failure leaves the previous version whole and a switch never finds a
# half-built one (ADR 0461).
run_launch_cargo_builds() {
    if [ -n "${ENGINE_BUILD_FRESH:-}" ]; then
        local profile
        profile="$(engine_build_profile)"
        [ "$profile" != debug ] || profile=dev
        cargo_in_slot "fresh engine build" \
            clean --profile "$profile" -p lucidos-engine -p lucidos-engine-bin -p lucidos-gateway -p lucidos-cli -p lucidos-wire-codegen || return 1
        ENGINE_BUILD_FRESH=""
    fi
    run_engine_cargo_build || return 1
    if [ -n "$1" ]; then
        run_dev_window_cargo_build || return 1
    fi
}

# A failed required publish must stop the build before the window advances.
publish_all_launch_binaries() {
    local uplift_dir="$1" launch_dir="$2" with_window="$3"
    publish_source_store_program "$uplift_dir" || return 1
    publish_launch_binaries "$uplift_dir" "$launch_dir" || return 1
    # After the engine: an engine started after the window's publish time must
    # already run this build, or the window would move ahead of it.
    if [ -n "$with_window" ]; then
        publish_dev_window_binary "$uplift_dir/lucidos-app" "$launch_dir" \
            || return 1
    fi
}

# Boot the built engine against a throwaway copy of this workspace's database
# (`lucidos-engine preflight`), so a binary that cannot boot is never published.
# Every later spawn, including a crash respawn, runs the published binary, so
# this is the only place a failure is cheap. Skipped when the workspace has no
# database, or when its marker names another cluster: the database here is then
# not the workspace's own. Skipped with a WARNING when Postgres does not answer, since the
# binary is then unchecked.
preflight_built_engine() {
    local engine="$1" ports_file="${WORKSPACE:-}/.lucidos/ports" port db found recorded cluster probe=0
    if [ -z "${WORKSPACE:-}" ] || [ ! -f "$ports_file" ]; then
        echo "Preflight skipped: no database is recorded for this workspace."
        return 0
    fi
    db="$(sed -n 's/^PG_DATABASE=//p' "$ports_file" | head -n 1)"
    if [ -z "$db" ]; then
        echo "Preflight skipped: no database is recorded for this workspace."
        return 0
    fi
    found="$(shared_pg_psql postgres -tAc \
        "SELECT 1 FROM pg_database WHERE datname=$(_shared_pg_literal "$db")" 2>/dev/null)" || probe=$?
    if [ "$probe" -ne 0 ]; then
        echo "WARNING: Preflight skipped: Postgres did not answer, so this engine is unchecked against $db."
        return 0
    fi
    # Not the port in the ports file: that can belong to another Docker.
    port="$(shared_pg_published_port)"
    if [ -z "$port" ]; then
        echo "WARNING: Preflight skipped: Postgres has no published port, so this engine is unchecked against $db."
        return 0
    fi
    if ! recorded="$(_recorded_cluster "$db")"; then
        echo "WARNING: Preflight skipped: the workspace's database marker is unreadable, so this engine is unchecked against $db."
        return 0
    fi
    if [ -n "$recorded" ]; then
        cluster="$(shared_pg_psql postgres -tAc \
            "SELECT system_identifier FROM pg_control_system()" 2>/dev/null)" || probe=$?
        if [ "$probe" -ne 0 ] || [ -z "$cluster" ]; then
            echo "WARNING: Preflight skipped: Postgres did not name its cluster, so this engine is unchecked against $db."
            return 0
        fi
        if [ "$cluster" != "$recorded" ]; then
            echo "Preflight skipped: this workspace's data is in another Docker."
            return 0
        fi
    fi
    if [ "$found" != 1 ]; then
        echo "Preflight skipped: the workspace database $db does not exist yet."
        return 0
    fi
    echo "Preflight: booting the built engine on a copy of $db..."
    # The URL carries the password, so it goes only into the child's environment.
    local output status=0
    output="$(DATABASE_URL="postgres://$PG_USER:$(shared_pg_password)@localhost:$port/$db" \
        LUCIDOS_WORKSPACE="$WORKSPACE" "$engine" preflight 2>&1)" || status=$?
    printf '%s\n' "$output"
    if [ "$status" -ne 0 ]; then
        # A line starting `ERROR:` is what the engine's build-failure toast shows.
        echo "ERROR: the built engine cannot boot on this workspace's data: $(
            printf '%s\n' "$output" | sed -n 's/^Error: //p' | tail -n 1)"
        echo "The previous engine binary stays published, so nothing restarts onto this build."
        return 1
    fi
}

# Publish the launch binaries only when the built engine passes the preflight,
# and only if the preflight tested the binary that gets published. The uplift
# path is shared, so another build can replace the binary while a copy of a big
# database restores.
publish_after_preflight() {
    local uplift_dir="$1" launch_dir="$2" with_window="$3"
    local engine="$uplift_dir/lucidos-engine" tested
    tested="$(cksum < "$engine" 2>/dev/null)"
    preflight_built_engine "$engine" || return 1
    if [ "$(cksum < "$engine" 2>/dev/null)" != "$tested" ]; then
        echo "ERROR: the built engine changed while the preflight ran, so it was not published. Build again."
        return 1
    fi
    if [ -n "${LAUNCH_STORE:-}" ]; then
        stage_launch_binaries "$uplift_dir" "$launch_dir" "$with_window"
    else
        publish_all_launch_binaries "$uplift_dir" "$launch_dir" "$with_window"
    fi
}

# Where a build in a source store leaves its binaries, until the frontend that
# fits them is there (release-staged-build.sh).
staged_build_dir() { echo "$1/staged"; }

# The caller holds the tree lock. The folder appears in one rename, so a reader
# never finds half a build.
stage_launch_binaries() { # <uplift_dir> <launch_dir> <with_window>
    local staged new binary
    staged="$(staged_build_dir "$2")"
    new="$staged.new"
    rm -rf "$new" || return 1
    mkdir -p "$new" || return 1
    for binary in lucidos-engine lucidos-gateway lucidos "$SOURCE_STORE_PROGRAM_NAME" ${3:+lucidos-app}; do
        publish_launch_binary "$1/$binary" "$new/$binary" || {
            echo "ERROR: could not stage $binary in $new" >&2
            return 1
        }
    done
    rm -rf "$staged" && mv "$new" "$staged"
}

# What build-store-frontend.sh answers when its commit needs a newer engine
# build. dev-build-watch.mjs and store_frontend.rs name the same status.
FRONTEND_WAITS_FOR_ENGINE=5

# Build the frontend of the staged engine, then publish both. A failed frontend
# leaves every published file as it was, and the old version keeps running.
release_with_frontend() { # <launch_dir>
    local rc
    echo "Building the frontend..."
    for _ in 1 2; do
        rc=0
        "$PROJECT_DIR/scripts/build-store-frontend.sh" || rc=$?
        [ "$rc" -ne "$FRONTEND_WAITS_FOR_ENGINE" ] || break
        [ "$rc" -eq 0 ] || {
            echo "ERROR: the frontend build failed, so the running version stays. See $LAUNCH_STORE/frontend-build.log"
            return 1
        }
        "$PROJECT_DIR/scripts/release-staged-build.sh" "$1" || rc=$?
        # The target moved on while the frontend built, so build it once more.
        [ "$rc" -eq 3 ] || return "$rc"
    done
    echo "ERROR: newer changes arrived during the build. Run the same command again."
    return 1
}

# Locate already-built binaries for the no-build path. Prefers the published
# launch dir. A source store has nothing else, since cargo's output there passed
# no preflight and has no fitting frontend. A checkout falls back to cargo's shared uplift path with a warning (a fresh
# checkout, or a hand-run `cargo build`, has no published dir yet). Profile
# order mirrors the historical behavior: a release or e2e request falls back to
# debug, a debug request reaches for nothing else. Sets ENGINE_BIN + GATEWAY_BIN as a
# pair so they can never come from different builds; returns non-zero when
# nothing is on disk.
locate_launch_binaries() {
    local variant
    variant="$(engine_build_variant_slug)"
    # `dirs` and `published` are parallel: entry i of `published` is "1" when
    # dirs[i] is a launch dir this script publishes to, "" when it is cargo's
    # shared uplift path. Tracked explicitly rather than pattern-matched out of
    # the path, because a glob over the directory NAME has to be kept in step
    # with `launch_bin_dir` by hand and silently stops matching when that moves.
    # It did: the discriminator was `*/launch/*`, which no longer matches now
    # that the published dir is `.launch/`, so every published launch would have
    # printed the "no published engine binary yet" warning.
    local -a dirs=() published=()
    local profile launch_dir store
    store="$(source_store_above "$PROJECT_DIR")"
    profile="$(engine_build_profile)"
    for profile in "$profile" debug; do
        launch_dir="$(launch_bin_dir "$profile" "$variant")" || return 1
        dirs+=("$launch_dir")
        published+=("1")
        [ -z "$store" ] || continue
        dirs+=("$PROJECT_DIR/target/$profile")
        published+=("")
    done

    local i dir
    for i in "${!dirs[@]}"; do
        dir="${dirs[$i]}"
        # BOTH must be there. A dir holding only the engine is a half-finished
        # build (its gateway publish failed, or someone ran `cargo build -p
        # lucidos-engine` alone); selecting it on the engine alone would pair a
        # fresh engine with a missing or older gateway, and the launch would die
        # later with a much less obvious error than "run with -b".
        { [ -f "$dir/lucidos-engine" ] && [ -f "$dir/lucidos-gateway" ]; } || continue
        ENGINE_BIN="$dir/lucidos-engine"
        GATEWAY_BIN="$dir/lucidos-gateway"
        if [ -z "${published[$i]}" ]; then
            echo "WARNING: no published engine binary yet. Launching from cargo's shared"
            echo "         uplift path $dir, which every build variant in this checkout"
            echo "         writes to. Run with -b to build and publish a pinned one."
        fi
        return 0
    done

    echo "No engine binary found. Run with -b to build."
    return 1
}

# Compile, check and publish every launch binary, then run the command
# ENGINE_BUILD_AFTER names, if any, on the same source. A run_launch_build body.
build_launch_binaries() { # <launch_dir> <with_window>
    run_launch_cargo_builds "$2" || return 1
    publish_after_preflight "$LAUNCH_UPLIFT_DIR" "$1" "$2" || return 1
    fill_codegen_cache_from_launch_tree
    [ -z "${ENGINE_BUILD_AFTER:-}" ] || "$ENGINE_BUILD_AFTER"
}

# Render the snapshot's generated files into the shared codegen cache, with the
# codegen binary built from that same snapshot. generate_build_outputs then
# syncs the live checkout from the cache. In a source store the frontend build
# reads that cache. A failure costs only that sync.
fill_codegen_cache_from_launch_tree() {
    [ -n "${LAUNCH_TREE:-}" ] || return 0
    (
        _enter_store_build || exit 1
        CARGO_TARGET_DIR="$LAUNCH_TREE/target" "$LAUNCH_TREE/scripts/codegen.sh" \
            --fill-cache --bin "$LAUNCH_UPLIFT_DIR/lucidos-codegen"
    ) && return 0
    echo "WARNING: codegen could not render the launch tree, so the generated files keep their current content."
}

# A build publishes the source it snapshot, never a second compile, so an Apply
# that lands mid-build is the next build's work. Say so when it needs a restart.
note_head_moved_past() { # <published engine>
    [ "$(published_build_state "$1")" = stale ] || return 0
    if [ -n "$(source_store_above "$PROJECT_DIR")" ]; then
        echo "WARNING: a newer commit arrived during the build,"
    else
        echo "WARNING: HEAD moved to $(git -C "$PROJECT_DIR" rev-parse --short HEAD) during the build,"
    fi
    echo "         which compiled $("$1" --build-id 2>/dev/null). The next build covers it."
}

# ── build_or_find_engine ────────────────────────────────────────────────
# Build engine (+ gateway + cli) if BUILD is set, otherwise find existing
# binaries. A build runs ENGINE_BUILD_AFTER before a launch tree can move. Sets ENGINE_BIN and GATEWAY_BIN to the PUBLISHED launch binaries
# (see "Published launch binaries" above).
build_or_find_engine() {
    if [ -z "${BUILD:-}" ]; then
        locate_launch_binaries || exit 1
        return 0
    fi

    local launch_dir with_window=""
    launch_dir="$(launch_bin_dir)" || return 1
    # A previous bare publish is only an opt-in marker for migration. Nothing
    # launches it: the new build publishes the bundle before the next launch.
    if [ -f "$(dev_window_bin "$launch_dir")" ] || [ -f "$launch_dir/lucidos-app" ]; then
        with_window=1
    fi

    # The build waits on cargo's own lock for any cargo holding target/. Never
    # signal it or delete its lock file: it may be another worktree's build
    # (ADR 0294).
    echo ""
    echo "Building engine..."
    select_launch_source
    # A caller in an `||` or `if` runs with errexit off, so a failed compile
    # must fail here, or the uplift fallback below serves a stale binary.
    run_launch_build build_launch_binaries "$launch_dir" "$with_window" || return 1
    if [ -n "$LAUNCH_STORE" ] && [ -n "${ENGINE_BUILD_ONLY:-}" ]; then
        # The engine that asked for this build waits for the frontend itself.
        return 0
    elif [ -n "$LAUNCH_STORE" ]; then
        release_with_frontend "$launch_dir" || return 1
    fi
    note_head_moved_past "$launch_dir/lucidos-engine"

    # The published pair is already signed with the stable dev identity — that
    # happens inside publish_launch_binaries, on the temp file, BEFORE the
    # rename, so no peer can catch a binary mid-`codesign`. Only the fallback
    # needs signing here, because it launches cargo's uplift path directly.
    if [ -x "$launch_dir/lucidos-engine" ] && [ -x "$launch_dir/lucidos-gateway" ]; then
        ENGINE_BIN="$launch_dir/lucidos-engine"
        GATEWAY_BIN="$launch_dir/lucidos-gateway"
    elif [ -n "$LAUNCH_TREE" ]; then
        # An engine finds its checkout above its own path, so one launched from
        # the launch tree would treat the tree as the checkout.
        echo "ERROR: could not publish the launch binaries to $launch_dir."
        return 1
    else
        echo "WARNING: could not publish the launch binaries to $launch_dir, so"
        echo "         falling back to cargo's shared uplift path $LAUNCH_UPLIFT_DIR."
        ENGINE_BIN="$LAUNCH_UPLIFT_DIR/lucidos-engine"
        GATEWAY_BIN="$LAUNCH_UPLIFT_DIR/lucidos-gateway"
        # Best-effort; no-op off macOS or until ./scripts/dev-codesign-setup.sh
        # has been run once. The Designated Requirement is identifier +
        # certificate leaf — no CDHash, no path — so macOS TCC grants persist
        # across rebuilds and across the published/uplift path split.
        sign_engine_binary "$ENGINE_BIN"
        sign_engine_binary "$GATEWAY_BIN"
    fi
}

# ── swap_ports ──────────────────────────────────────────────────────────
# Dev runtime topology (ADR 0014 §4 — "one engine serves both gateway-fronted
# and legacy-direct access, per request"):
#   • ENGINE_PORT  = VITE_PORT (LUCIDOS_ENGINE_PORT_BASE+offset, ports.sh),
#     the port the engine binds. Under the gateway it is LOOPBACK-ONLY, so it
#     answers on this machine alone and the gateway is the only network door
#     (ADR 0094). Legacy direct-engine mode
#     binds it network-wide, because there the engine IS the front. This stays
#     PER-WORKSPACE so multiple engines coexist.
#   • GATEWAY_PORT = a FIXED machine-global port (DEFAULT_DEV_GATEWAY_PORT;
#     override with LUCIDOS_DEV_GATEWAY_PORT). The packaged desktop app keeps
#     its own port, so dev + packaged coexist out of the box. NOT the
#     per-workspace API_PORT. There is ONE shared gateway per machine; it binds
#     this fixed port and serves `/<slug>/` (proxying to each engine) + the
#     picker at `/~/`. A fixed port is required because every workspace launch
#     reuses the SAME gateway (ADR 0014 §10) rather than starting its own.
# Both are reachable at once in dev; the engine serves the built dist/ directly
# via LUCIDOS_STATIC_DIR (no Vite in the serving path). Writes .lucidos/ports
# (the engine's direct port, so the CLI reaches the engine). Exports env vars.
swap_ports() {
    ENGINE_PORT="$VITE_PORT"
    GATEWAY_PORT="$(dev_gateway_port)"

    # The ports file records the engine's direct port — the CLI / cross-workspace
    # callers talk to the engine, not the gateway.
    #
    # Key-preserving, so the PROTO line detect_tls wrote survives. It used to
    # truncate and write PROTO back afterwards, which held only while both ran
    # in that order. Every reader falls back to https when the line is missing.
    # On a machine with no dev certs the engine then serves plain http, and each
    # caller fails at the TLS handshake with "record overflow".
    ports_file_set "$WORKSPACE/.lucidos/ports" \
        "API_PORT=$ENGINE_PORT" \
        "VITE_PORT=$ENGINE_PORT" \
        "PG_PORT=$PG_PORT" \
        "PG_DATABASE=$(workspace_database_name)"

    # LUCIDOS_API_PORT here is the ENGINE's port (the legacy/direct + tauri/e2e
    # paths spawn the engine on it). start_gateway overrides LUCIDOS_API_PORT to
    # GATEWAY_PORT for the gateway process itself.
    export LUCIDOS_API_PORT="$ENGINE_PORT"
    DATABASE_URL="$(workspace_database_url)"
    export DATABASE_URL
    export WORKSPACE_PATH="$WORKSPACE"
    # The engine (direct) and the gateway (picker) both serve the built dist/.
    # Guard at the choke point: every launch path funnels through here, so this
    # is where a worktree-pinned dist/ must be refused (the entry scripts also
    # assert earlier, for a cleaner failure before any work is done).
    assert_stack_not_worktree_pinned "$PROJECT_DIR" || exit 1
    # shellcheck disable=SC2153 # FRONTEND_DIR is a required input set by the sourcing script (see header)
    export LUCIDOS_STATIC_DIR="$FRONTEND_DIR/dist"
}

source "$(dirname "${BASH_SOURCE[0]}")/sleep.sh"
source "$(dirname "${BASH_SOURCE[0]}")/engine_supervisor.sh"
# Gateway gets its OWN supervisor (decoupled from the engine's) — a machine-global
# daemon that survives the launching shell / terminal (run_gateway_supervised).
source "$(dirname "${BASH_SOURCE[0]}")/gateway_supervisor.sh"
source "$(dirname "${BASH_SOURCE[0]}")/codesign.sh"

# ── enable_clamshell_prevention ────────────────────────────────────────
enable_clamshell_prevention() {
    [ "$(uname)" = "Darwin" ] || return 0   # macOS-only (pmset/clamshell); no-op on Linux/CI
    mkdir -p "$SLEEP_LOCK_DIR"
    cleanup_stale_sleep_locks

    local ws_hash
    ws_hash="$(hash_string "$WORKSPACE")"
    echo "$$" > "$SLEEP_LOCK_DIR/$ws_hash"

    ensure_sudoers_pmset

    if sudo -n pmset disablesleep 1 2>/dev/null; then
        return 0
    fi
    echo "WARNING: Could not disable clamshell sleep. Lid close will sleep the Mac."
    echo "  Fix: start any workspace from a terminal once to set up passwordless pmset."
}

# ── Network bind (dev) ───────────────────────────────────────────────────
# Every engine binds loopback (ADR 0826). Only the GATEWAY opts back into the
# network here: it authenticates every caller (ADR 0094), so it is the one
# process that may face one. The private entry network.toml owns the address
# when it exists. The shell only chooses between pinning a bind and deferring
# to the gateway's resolver.
network_toml_exists() {
    [ -f "$(lucidos_private_entry network.toml)" ]
}

# Bind for the dev gateway (start_gateway).
apply_dev_gateway_bind() {
    if network_toml_exists; then
        unset LUCIDOS_GATEWAY_BIND_ALL  # gateway resolver reads network.toml
    else
        export LUCIDOS_GATEWAY_BIND_ALL=1
    fi
}

# The scheme a live engine answers /api/v1/health on, or empty if none does.
#
# https first, then http, mirroring gateway_stop_status. Probing `$PROTO` alone
# is what broke tauri-dev: the gateway strips LUCIDOS_TLS_CERT from every engine
# it spawns (crates/lucidos-gateway/src/stack.rs), so on a machine with dev certs
# the live engine serves plain http while detect_tls picked https. The probe then
# read a healthy engine as dead and the caller spawned a second one onto the held
# port, which died with AddrInUse.
#
# Exits 0 even when neither scheme answers. That is an ordinary answer, and the
# caller assigns this into a variable under `set -e`, where a non-zero command
# substitution would take the whole launch down. An `if` with no `else` already
# yields 0; the trailing `return 0` states the contract so a later restructure
# into an `&&` chain cannot quietly drop it.
#
# Both probes take probe_engine_on_port's time budget, because every gateway
# launch runs this one too.
engine_health_scheme() { # <port>
    local port="$1" budget="${LUCIDOS_HEALTH_PROBE_TIMEOUT_S:-2}"
    if curl -fsk --max-time "$budget" "https://localhost:$port/api/v1/health" >/dev/null 2>&1; then
        printf 'https'
    elif curl -fs --max-time "$budget" "http://localhost:$port/api/v1/health" >/dev/null 2>&1; then
        printf 'http'
    fi
    return 0
}

# Take the scheme a reused engine actually serves. Every URL this launch goes on
# to build (the banner, the desktop window, the ports file every CLI caller
# reads) must name a door that answers, and the running engine is the authority
# on its own.
adopt_engine_scheme() { # <scheme>
    if [ "$1" = "$PROTO" ]; then
        return 0
    fi
    echo "Engine on port $ENGINE_PORT serves $1, not $PROTO. Adopting $1."
    PROTO="$1"
    ports_file_set "$WORKSPACE/.lucidos/ports" "PROTO=$PROTO"
}

# The gateway-mode twin of adopt_engine_scheme. The ports file's PROTO names the
# engine on API_PORT, which every CLI caller dials. Here $PROTO names the
# gateway's wide listeners instead, which the banner prints. The gateway keeps
# the mkcert pair for those and strips it from the engines it spawns (ADR 0096).
# Its loopback door is https from the loopback CA either way (loopback_curl.sh).
#
# So only the file follows the engine. A reused gateway and engine run neither
# adopt_engine_scheme nor the gateway's own ports publish, so nothing else
# corrects the scheme detect_tls derived from .certs/. No answer is no evidence,
# and then the file keeps what it has.
record_engine_scheme() {
    local live_scheme
    live_scheme="$(engine_health_scheme "$ENGINE_PORT")"
    if [ -z "$live_scheme" ] || [ "$live_scheme" = "$PROTO" ]; then
        return 0
    fi
    echo "Engine on port $ENGINE_PORT serves $live_scheme. Recording it in the ports file."
    ports_file_set "$WORKSPACE/.lucidos/ports" "PROTO=$live_scheme"
}

# How long start_engine lets a dying engine release the port before it calls the
# port lost. The engine's own graceful-shutdown budget (main.rs).
ENGINE_DRAIN_WAIT_S=10

# ── start_engine ────────────────────────────────────────────────────────
# The pid of the engine that owns this workspace, when this launch's supervisor
# started it. An engine from any earlier launch prints nothing.
engine_pid_of_this_launch() {
    local pid parent
    pid="$(engine_live_pid "$WORKSPACE")"
    [ -n "$pid" ] || return 0
    parent="$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')"
    [ "$parent" = "$ENGINE_SUPERVISOR_PID" ] && echo "$pid"
    return 0
}

# Run engine in background and wait for health. The engine holds
# the Mac awake itself while work runs (ADR 0366), so no caffeinate here.
# Reuses an existing healthy engine if one is already running for this workspace.
# Sets ENGINE_PID.
start_engine() {
    assert_stack_is_protected "$ENGINE_BIN" || exit 1
    # Direct-front launch (legacy no-gateway dev, e2e): the engine IS the
    # user-facing door on its own port, and it binds loopback (ADR 0826).

    # Adopt an engine already healthy on our port instead of spawning a second
    # one. The scheme is probed, never assumed (see engine_health_scheme).
    local live_scheme existing_pid
    live_scheme="$(engine_health_scheme "$ENGINE_PORT")"
    if [ -n "$live_scheme" ]; then
        existing_pid="$(engine_live_pid "$WORKSPACE")"
        if [ -n "$existing_pid" ]; then
            adopt_engine_scheme "$live_scheme"
            echo ""
            echo "Reusing existing engine (PID $existing_pid) on port $ENGINE_PORT"
            ENGINE_PID="$existing_pid"
            enable_clamshell_prevention
            return
        fi
    fi

    # Nothing to adopt, so the port has to come free or the spawn below cannot
    # bind. The supervisor would respawn it into a 90 second wall of dots ending
    # in a timeout that names no cause, so name the holder instead.
    #
    # Poll rather than sample once. Without `-b`, kill_stale_processes signals
    # the previous dev script's engine and never waits for it, so an
    # instantaneous check races a drain that the engine gets 10s to finish
    # (main.rs). ENGINE_DRAIN_WAIT_S matches that budget: anything still holding
    # the port afterwards is not ours to wait for.
    if ! _await_engine_port_released "$ENGINE_PORT" "" "$ENGINE_DRAIN_WAIT_S"; then
        local holder holder_cmd held_scheme
        holder="$(lsof -ti :"$ENGINE_PORT" -sTCP:LISTEN 2>/dev/null | head -1 || true)"
        holder_cmd="$(ps -p "$holder" -o comm= 2>/dev/null || true)"
        # Re-probe rather than reuse live_scheme. This branch is also reached
        # when the holder IS healthy and merely unclaimable, because no engine
        # owns this workspace, and a message that says nothing answers would
        # send the reader hunting the wrong fault.
        held_scheme="$(engine_health_scheme "$ENGINE_PORT")"
        echo ""
        echo "ERROR: port $ENGINE_PORT is held by ${holder_cmd:-an unknown process} (PID ${holder:-unknown})"
        if [ -n "$held_scheme" ]; then
            echo "       It is healthy over $held_scheme, but no engine holds"
            echo "       $(engine_lock_path "$WORKSPACE"), so this launch cannot adopt it."
        else
            echo "       /api/v1/health returned no successful response over HTTP or HTTPS."
        fi
        echo ""
        echo "  In the normal dev topology the gateway owns this port. Launch"
        echo "  through it instead of starting a direct engine:"
        echo "    ./scripts/web-dev.sh -w $WORKSPACE"
        echo "  Or stop whatever holds the port first:"
        echo "    ./scripts/stop.sh -w $WORKSPACE"
        exit 1
    fi

    echo ""
    echo "Starting Lucidos engine..."
    # Rotate log if > 10 MB
    if [ -f "$ENGINE_LOG" ]; then
        local log_size
        log_size=$(wc -c < "$ENGINE_LOG" 2>/dev/null || echo 0)
        if [ "$log_size" -gt 10485760 ]; then
            tail -c 1048576 "$ENGINE_LOG" > "$ENGINE_LOG.tmp" 2>/dev/null && mv "$ENGINE_LOG.tmp" "$ENGINE_LOG"
            echo "[$SCRIPT_NAME] Log rotated (was $(( log_size / 1048576 )) MB)" >> "$ENGINE_LOG"
        fi
    fi

    # Raise FD limit — macOS defaults to 256 which is too low for the engine
    ulimit -n 8192 2>/dev/null

    enable_clamshell_prevention

    # Spawn the supervisor (engine_supervisor.sh:run_supervised) as a
    # backgrounded subshell. It loops the engine binary so an unexpected
    # kill (SIGKILL from a stale worktree's ports.sh, OOM, panic) becomes
    # a 1–30 s blip instead of a session outage. Legit stops (exit 0, or
    # the default exit of SIGINT or SIGUSR1, or SIGTERM to the supervisor
    # itself from kill_stale_processes' `pkill -P`) flow through cleanly.
    #
    # ENGINE_STAMP_KEY_FILE, when set, holds a stamp key the engine reads from
    # its stdin at boot (scripts/lib/e2e_stamp.sh). Only the flag rides in the
    # environment, never the key.
    if [ -n "${ENGINE_STAMP_KEY_FILE:-}" ]; then
        # A plain assignment, not a prefix: a prefix exports the path to the
        # engine and every agent it starts.
        ( SUPERVISED_STDIN="$ENGINE_STAMP_KEY_FILE"
          run_supervised "$WORKSPACE/.lucidos" "$ENGINE_LOG" \
            env LUCIDOS_STAMP_KEY_ON_STDIN=1 "$ENGINE_BIN" ) &
    else
        ( run_supervised "$WORKSPACE/.lucidos" "$ENGINE_LOG" "$ENGINE_BIN" ) &
    fi
    ENGINE_SUPERVISOR_PID=$!

    # Wait for engine to be ready. Cold boot does pgvector init, migrations and
    # the memory index load, which can push past 30s on a fresh workspace or a
    # slow disk. Give it 90s before declaring failure. (The embedding model is
    # NOT in that window: it loads in the background and boot never waits on
    # it.)
    #
    # Ready means the engine of THIS launch owns the workspace and answers. The
    # engine publishes engine.pid itself once it holds the owner lock, so until
    # then the file may still name a predecessor that is draining (ADR 0438).
    # TCP can connect before HTTP is ready. Bound each probe and keep the
    # overall deadline independent of probe duration.
    echo -n "Waiting for engine"
    local engine_ready="" deadline=$((SECONDS + 90)) next_dot=$((SECONDS + 1))
    while [ "$SECONDS" -lt "$deadline" ]; do
        if ! kill -0 "$ENGINE_SUPERVISOR_PID" 2>/dev/null; then
            break
        fi
        ENGINE_PID="$(engine_pid_of_this_launch)"
        if [ -n "$ENGINE_PID" ] \
            && curl -fsk --max-time 1 "$PROTO://localhost:$ENGINE_PORT/api/v1/health" >/dev/null 2>&1; then
            echo " ready!"
            engine_ready="yes"
            break
        fi
        if [ "$SECONDS" -ge "$next_dot" ]; then
            echo -n "."
            next_dot=$((SECONDS + 1))
        fi
        sleep 0.2
    done

    if [ -z "$engine_ready" ]; then
        echo ""
        echo "ERROR: Engine failed to start within 90 seconds. Check logs:"
        tail -20 "$ENGINE_LOG"
        kill -KILL "$ENGINE_SUPERVISOR_PID" 2>/dev/null || true
        exit 1
    fi
    # The engine's own account of where its boot went.
    grep -E "\[pid:$ENGINE_PID\].*(Migrations checked|Boot stages)" "$ENGINE_LOG" 2>/dev/null | tail -n 2 \
        | sed -E 's/^.*\[Startup\] /Engine: /' || true
}

# ── Workspace gateway (ADR 0014) ──────────────────────────────────────────
# Dev runs ONE machine-global `lucidos-gateway` binary as the user-facing front
# (on DEFAULT_DEV_GATEWAY_PORT; the packaged app keeps its own port).
# It reverse-proxies /<slug>/ to each
# workspace's engine (which it spawns + supervises) and serves the workspace
# picker behind the sigil namespace /~/. The registry, pidfile, and log live
# under a SHARED, machine-global dir (gateway_data_dir), NOT per-workspace,
# so every `web-dev.sh` launch accumulates into ONE registry served by ONE
# gateway, and the picker lists every workspace ever launched (ADR 0014 §10). A
# workspace's engine binds its own per-workspace port (ENGINE_PORT = VITE_PORT)
# on LOOPBACK, so only this machine reaches it and every other device goes
# through the gateway.
# More workspaces are also created from the picker (the gateway then provisions
# their Docker Postgres itself). Set LUCIDOS_NO_GATEWAY=1 to fall back to the
# legacy direct-engine model (engine serves the app at / directly).

# The gateway's app-data dir is machine-global (one gateway per machine), so it
# is keyed off $HOME, not $WORKSPACE. `gateway_data_dir` lives in
# storage_root.sh, beside the home it defaults under.
dev_gateway_port() { echo "${LUCIDOS_DEV_GATEWAY_PORT:-$DEFAULT_DEV_GATEWAY_PORT}"; }
gateway_pidfile()  { echo "$(gateway_data_dir)/gateway.pid"; }
gateway_log()      { echo "$(gateway_data_dir)/gateway.log"; }

# `loopback_curl` carrying the machine-local credential the gateway's control
# plane requires. Mirrors `lucidos-local-token`: same header, same path.
#
# A loopback address proves nothing to the gateway, because `tailscale serve`
# proxies remote requests from `127.0.0.1` too. Reading this mode 0600 file is
# what a remote caller cannot do.
#
# A missing file is normal and sends no header: a workspace can run with no
# gateway at all, and every caller here already tolerates failure.
gateway_curl() {
    local token_file
    token_file="$(lucidos_private_entry local-token)"
    if [ -r "$token_file" ]; then
        loopback_curl -H "x-lucidos-local-token: $(cat "$token_file")" "$@"
    else
        loopback_curl "$@"
    fi
}

# ── which gateway owns a workspace ──────────────────────────────────────
# More than one gateway runs on this machine: the dev one, serving
# source-checkout workspaces, and the packaged Lucidos.app one. Each has
# its own registry, and a stop posted to the wrong one reaches a process that
# has never heard of the workspace. So the port cannot be a constant.
#
# It does not have to be. The gateway puts its own port into every engine it
# spawns (`engine_env_overrides` in crates/lucidos-gateway/src/stack.rs), so the
# engine being stopped carries the answer in its own environment.

# The gateway port of the engine that owns workspace $1, or nothing.
#
# Nothing means: no engine holds the workspace's lock, an engine started with no
# gateway (LUCIDOS_NO_GATEWAY dev, the e2e harness), or a platform whose `ps`
# refuses `-E`. Only macOS prints another process's environment that way, and
# Linux lands on the same fallback the whole script used before. The caller
# falls back and says so, rather than guessing which gateway an engine belonged
# to.
engine_gateway_port() {
    local pid
    pid="$(engine_live_pid "$1")"
    [ -n "$pid" ] || return 0
    proc_env_value "$(ps -E -p "$pid" -o command= 2>/dev/null)" LUCIDOS_GATEWAY_PORT
}

# POST the gateway's stop control for $2 on port $1, printing the HTTP status.
# "000" is curl's own answer when no gateway is listening, or when the listener
# cannot prove itself with the loopback CA.
#
# The call is `|| true`, and that is load-bearing under the caller's `set -e`:
# curl exits non-zero on a refused connection, which would otherwise take
# stop.sh down before it ever reached the engine signal. The status still
# reaches us, because `-w` prints 000 on its way out.
gateway_stop_status() {
    local port="$1" slug="$2" path code
    path="/~/api/v1/control/workspaces/$slug/stop"
    code="$(gateway_curl -s -o /dev/null -w '%{http_code}' -X POST "$(loopback_origin "$port")$path" 2>/dev/null || true)"
    printf '%s' "${code:-000}"
}

# Stable, filesystem/URL-safe slug from the workspace dir basename — the routing
# key (/<slug>/). Mirrors gateway::registry::slugify; empty → "workspace".
workspace_slug() {
    local s
    s="$(basename "$WORKSPACE" | tr '[:upper:]' '[:lower:]' | sed -E 's/[^a-z0-9]+/-/g; s/^-+//; s/-+$//')"
    [ -n "$s" ] && echo "$s" || echo "workspace"
}

# The URL a dev window loads (tauri-dev.sh passes it as LUCIDOS_DEV_WINDOW_URL).
#
# Gateway mode reaches the workspace through the gateway at /<slug>/, which is
# the door the packaged app navigates to (desktop.rs). That prefix is what
# makes the engine stamp `<base href="/<slug>/">`, so a dev window exercises
# the same routing the packaged one does. Legacy direct-engine mode
# (LUCIDOS_NO_GATEWAY) has no gateway, so the engine root is the front.
#
# The condition is show_banner's, deliberately: the banner and the window must
# never name different URLs. The gateway's loopback door is always https, like
# the packaged window's `gateway_url`. <proto> names the engine.
desktop_window_url() { # <gateway_mode> <proto> <gateway_port> <ws_id> <engine_port>
    local mode="$1" proto="$2" gateway_port="$3" ws_id="$4" engine_port="$5"
    if [ -n "$mode" ] && [ -n "$ws_id" ]; then
        printf 'https://localhost:%s/%s/' "$gateway_port" "$ws_id"
    else
        printf '%s://localhost:%s' "$proto" "$engine_port"
    fi
}

# Register this workspace with the gateway at `base` (default: the dev
# gateway on GATEWAY_PORT), and set GATEWAY_WS_ID from its answer.
#
# Through the adopt endpoint, never by writing workspaces.json: the gateway owns
# that file and writes it under its own lock (ADR 0438). The port is the
# engine's own (ENGINE_PORT = VITE_PORT, ADR 0014 §4). Name and autostart are
# left out, so a re-adopt keeps what the picker set, and a new entry is named
# after its directory with autostart off.
#
# The gateway owns the port it spawns this workspace's engine on, and the launch
# only proposes one. The gateway may start the engine on its registered port at
# any time before this adopt: a boot autostart after `-b`, or a lazy start from
# an open tab. It then refuses to move the running engine. The launch adopts
# that engine and its port (ADR 0219), so the two always agree. A launch that
# finds the engine stopped moves it.
#
# Any other refusal fails the launch and quotes the gateway. Carrying on would
# leave a window on a route the gateway does not know.
adopt_into_gateway() { # [base-url]
    local base="${1:-$(loopback_origin "$GATEWAY_PORT")}" registered
    if ! post_adopt "$base" "$ENGINE_PORT" && [ "$ADOPT_CODE" = 409 ] \
        && registered="$(gateway_engine_port_to_follow "$base")"; then
        echo "[ports] the gateway already runs this workspace's engine on port $registered, so this launch adopts it instead of port $ENGINE_PORT (ADR 0219). A launch that finds it stopped moves it." >&2
        use_engine_port "$registered"
        post_adopt "$base" "$ENGINE_PORT" || true
    fi
    if [ -z "$GATEWAY_WS_ID" ]; then
        echo "ERROR: the gateway at $base did not register $WORKSPACE (HTTP ${ADOPT_CODE:-no answer})." >&2
        [ -z "$ADOPT_RESPONSE" ] || echo "       It said: $ADOPT_RESPONSE" >&2
        return 1
    fi
    echo "Gateway: workspace '$GATEWAY_WS_ID' → engine :$ENGINE_PORT, database $(workspace_database_name), gateway at $base"
}

# How long a launch waits for an engine the gateway is booting, in probes one
# second apart. wait_for_workspace_health shares it.
GATEWAY_ENGINE_BOOT_PROBES=90
# How many probes a launch waits for the gateway to list a stack it is starting.
GATEWAY_STACK_LISTING_PROBES=5

# Print the gateway's registered port for this workspace once its engine answers
# there for this workspace. Fails when the gateway runs no engine for it.
#
# A booting engine refuses connections, so the probe repeats while the gateway
# lists the engine as booting. A start the gateway has not listed yet shows as
# not started, so a short grace covers it.
gateway_engine_port_to_follow() { # <base>
    local probe=0 registered health
    while [ "$probe" -lt "$GATEWAY_ENGINE_BOOT_PROBES" ]; do
        read -r registered health <<<"$(gateway_listed_engine "$1")"
        [ -n "$registered" ] && [ "$registered" != "$ENGINE_PORT" ] || return 1
        if engine_on_port_serves_workspace "$registered" "$WORKSPACE"; then
            echo "$registered"
            return 0
        fi
        case "$health" in
            booting | restoring | healthy) ;;
            *) [ "$probe" -lt "$GATEWAY_STACK_LISTING_PROBES" ] || return 1 ;;
        esac
        probe=$((probe + 1))
        sleep 1
    done
    return 1
}

# POST the adopt of this workspace at <port> to the gateway at <base>. Sets
# ADOPT_CODE and ADOPT_RESPONSE, and GATEWAY_WS_ID only on success.
post_adopt() { # <base> <port>
    local body response
    GATEWAY_WS_ID=""
    body="$(python3 -I -c 'import json, sys; print(json.dumps({"dir": sys.argv[1], "port": int(sys.argv[2])}))' \
        "$WORKSPACE" "$2")"
    response="$(gateway_curl -s --max-time 10 -w '\n%{http_code}' -X POST \
        -H 'content-type: application/json' --data "$body" \
        "$1/~/api/v1/control/workspaces/adopt" 2>/dev/null || true)"
    ADOPT_CODE="${response##*$'\n'}"
    ADOPT_RESPONSE="${response%$'\n'*}"
    [ "$ADOPT_CODE" = 200 ] || return 1
    GATEWAY_WS_ID="$(printf '%s' "$ADOPT_RESPONSE" \
        | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["workspace"]["id"])' 2>/dev/null)" || true
    [ -n "$GATEWAY_WS_ID" ]
}

# The port and health the gateway at <base> lists for this workspace. Nothing
# when no gateway answers or it does not know the workspace.
gateway_listed_engine() { # <base>
    gateway_curl -fs --max-time 5 "$1/~/api/v1/control/workspaces" 2>/dev/null \
        | python3 -I -c '
import json, os, sys
want = os.path.realpath(sys.argv[1])
try:
    workspaces = json.load(sys.stdin)["workspaces"]
except (ValueError, KeyError, TypeError):
    sys.exit(0)
for ws in workspaces:
    if os.path.realpath(ws.get("path", "")) == want:
        print(ws["port"], ws.get("health", ""))
        break
' "$WORKSPACE" 2>/dev/null || true
}

# Make <port> this launch's engine port, in the environment and the ports file.
use_engine_port() { # <port>
    ENGINE_PORT="$1"
    VITE_PORT="$1"
    API_PORT="$1"
    export API_PORT VITE_PORT
    ports_file_set "$WORKSPACE/.lucidos/ports" "API_PORT=$1" "VITE_PORT=$1"
}

# Wait for /<slug>/api/v1/health — the engine the gateway spawned.
#
# `-f`, not a bare `-s`: curl exits 0 for ANY http response, and the gateway
# answers an unrouted slug with a 404 or a 503 rather than by hanging up. So
# without it this loop printed "ready!" on its first tick whether or not the
# workspace could be reached, which is the whole thing it is here to find out.
#
# `gateway_curl`, because the gateway gates every workspace path, health
# included. A bare curl gets 401 on a healthy engine and waits out every tick.
wait_for_workspace_health() {
    echo -n "Waiting for workspace '$GATEWAY_WS_ID' engine"
    for _ in $(seq 1 "$GATEWAY_ENGINE_BOOT_PROBES"); do
        if gateway_curl -fs "$(loopback_origin "$GATEWAY_PORT")/$GATEWAY_WS_ID/api/v1/health" >/dev/null 2>&1; then
            echo " ready!"; return 0
        fi
        echo -n "."; sleep 1
    done
    echo ""
    echo "WARNING: workspace engine not healthy yet — check the picker or the gateway log:"
    echo "  $(gateway_log)"
}

# ── workspace_engine_restart_is_needed ──────────────────────────────────
# Whether this launch must ask the gateway to RESTART this workspace's engine,
# rather than adopt the one already answering.
#
# Pure, so the decision is testable without a gateway. Args: $1 = ENGINE_ONLY,
# $2 = non-empty when our engine is already serving its port. The launch has
# just registered the workspace, so the gateway's supervise tick adopts it.
#
# A restart is the wrong ask when the engine is already up. It tears down every
# in-flight thread, and those settle crash-shaped because a script carries no
# device (RestartIntentNotify::Skipped, crates/lucidos-gateway/src/stack.rs).
# start_engine has always adopted on the direct path, and this is the same rule
# for the gateway one. See
# docs/plans/2026-09-18-a-launch-never-tears-down-a-healthy-engine.md.
#
# Two launches still need the POST. --engine-only IS the Apply switch, whose
# whole job is to respawn onto the freshly built binary. A `-b` arrives here with
# its engine already reaped by kill_stale_processes, so the probe says "not
# running" and the POST becomes a start, which is what it is for: a new workspace
# defaults to autostart off, so the gateway's own boot does not spawn it.
workspace_engine_restart_is_needed() { # <engine_only> <engine_is_live>
    [ -n "$1" ] && return 0
    [ -z "$2" ] && return 0
    return 1
}

# Make sure this workspace's engine is running, and reachable at /<slug>/.
#
# The health wait runs on BOTH branches. An adopted engine may have no gateway
# route yet, and `adopt_running_engines` installs one on the next supervise tick.
# The wait cannot hurry that along: the gateway lazy-starts on a document
# navigation only, never on the API call this makes.
#
# Both branches end on record_engine_scheme. Adopting skips the gateway's spawn,
# and with it the gateway's ports publish. The restart POST is fire-and-forget,
# so its branch cannot count on that publish either.
ensure_workspace_engine_running() {
    local live=""
    if engine_on_port_serves_workspace "$ENGINE_PORT" "$WORKSPACE"; then
        live=1
    fi
    if workspace_engine_restart_is_needed "${ENGINE_ONLY:-}" "$live"; then
        gateway_curl -s -X POST "$(loopback_origin "$GATEWAY_PORT")/~/api/v1/control/workspaces/$GATEWAY_WS_ID/restart" >/dev/null 2>&1 || true
    else
        echo "Reusing the running engine for '$GATEWAY_WS_ID' on port $ENGINE_PORT"
    fi
    wait_for_workspace_health
    record_engine_scheme
}

# Start (or reuse) the ONE shared workspace gateway on the fixed GATEWAY_PORT. It
# spawns + supervises each workspace's engine network-bound on its own
# ENGINE_PORT (so the app is reachable directly there too, ADR 0014 §4) and
# routes /<slug>/ + the picker at /~/. Once the gateway is up, this workspace is
# registered through its adopt endpoint. New workspaces default to autostart
# OFF, so the gateway's own boot does NOT spawn this one, and
# ensure_workspace_engine_running starts (or respawns, for an Apply) it. Sets GATEWAY_PID; leaves ENGINE_SUPERVISOR_PID
# EMPTY (the detached gateway supervisor is a machine-global daemon web-dev.sh
# must never `wait` on — its non-tty wait falls back to the pidfile poll).
start_gateway() {
    assert_stack_is_protected "$ENGINE_BIN" || exit 1
    assert_stack_is_protected "$GATEWAY_BIN" || exit 1
    GATEWAY_MODE=1
    # GATEWAY_PORT (fixed, see swap_ports) and ENGINE_PORT (=VITE_PORT) are set by
    # swap_ports. The gateway's data dir / pidfile / log are machine-global.
    local gw_pidfile gw_log
    ensure_storage_root "$(lucidos_home_dir)"
    ensure_storage_root "$(gateway_data_dir)"
    gw_pidfile="$(gateway_pidfile)"
    gw_log="$(gateway_log)"

    export LUCIDOS_API_PORT="$GATEWAY_PORT"
    LUCIDOS_GATEWAY_DATA="$(gateway_data_dir)"
    export LUCIDOS_GATEWAY_DATA
    export LUCIDOS_GATEWAY_PG_BACKEND="docker"
    export LUCIDOS_GATEWAY_PG_PORT="$PG_PORT"
    LUCIDOS_GATEWAY_PG_CONTAINER="$(shared_pg_container)"
    export LUCIDOS_GATEWAY_PG_CONTAINER
    export LUCIDOS_ENGINE_BIN="$ENGINE_BIN"
    # The gateway spawns loopback-only engines in dev exactly as it does
    # packaged (ADR 0826). It authenticates every network caller (ADR 0094),
    # so another device reaches a workspace through it, at
    # `https://<host>:$GATEWAY_PORT/<slug>/`, and pairs.
    #
    # The gateway itself binds all interfaces in dev, which is now the only
    # network door. It defaults to loopback-only (the packaged security posture;
    # "deployments that intentionally front Lucidos on the network must opt in
    # explicitly", crates/lucidos-gateway/src/server.rs). Dev IS such a
    # deployment: the user reaches the picker and `/<slug>/` routing from other
    # devices, e.g. an iOS PWA over Tailscale. Without this opt-in a gateway
    # rebuild+reload comes up on 127.0.0.1 only and is unreachable remotely.
    # Packaged (desktop.rs::spawn_gateway, LUCIDOS_PACKAGED=1) does NOT run
    # start_gateway, so it stays loopback-only. Defers to ~/.lucidos/network.toml
    # when the user set an explicit gateway bind there.
    apply_dev_gateway_bind
    # The gateway serves the picker from dist/ and passes LUCIDOS_STATIC_DIR
    # through to the engines it spawns so they serve dist/ too (set by swap_ports;
    # re-exported here for clarity). Asserted in `gateway` scope — the opt-out does
    # NOT apply, because this is the machine-global daemon that outlives the shell
    # and propagates these paths into every engine it spawns. That combination is
    # what made the 2026-07-26 pin self-perpetuating.
    assert_stack_not_worktree_pinned "$PROJECT_DIR" gateway || exit 1
    export LUCIDOS_STATIC_DIR="$FRONTEND_DIR/dist"

    # Reuse a healthy gateway already on the port (no -b restart), then make sure
    # this workspace's stack is up. ensure_workspace_engine_running decides
    # between a restart (the engine-only Apply path in gateway dev) and adopting
    # the engine already serving. The gateway's own surface lives behind the
    # sigil namespace (/~/, ADR 0014 §2).
    if [ -f "$gw_pidfile" ]; then
        local existing; existing="$(cat "$gw_pidfile" 2>/dev/null || true)"
        if [ -n "$existing" ] && kill -0 "$existing" 2>/dev/null \
           && loopback_curl -fs "$(loopback_origin "$GATEWAY_PORT")/~/api/v1/health" >/dev/null 2>&1; then
            echo "Reusing existing gateway (PID $existing) on port $GATEWAY_PORT"
            GATEWAY_PID="$existing"; ENGINE_SUPERVISOR_PID=""
            enable_clamshell_prevention
            adopt_into_gateway || exit 1
            ensure_workspace_engine_running
            return
        fi
    fi

    echo ""
    echo "Starting Lucidos workspace gateway..."
    if [ -f "$gw_log" ]; then
        local log_size; log_size=$(wc -c < "$gw_log" 2>/dev/null || echo 0)
        if [ "$log_size" -gt 10485760 ]; then
            tail -c 1048576 "$gw_log" > "$gw_log.tmp" 2>/dev/null && mv "$gw_log.tmp" "$gw_log"
        fi
    fi
    ulimit -n 8192 2>/dev/null
    enable_clamshell_prevention

    # Safety net: ensure GATEWAY_PORT is free before binding. kill_stale_processes
    # already SIGUSR1'd + reaped a prior gateway on a `-b`; this clears a wedged or
    # leftover one (e.g. the first `-b` after upgrading from the old gateway-on-
    # the-user-port topology) so the fresh gateway doesn't hit AddrInUse.
    if ! port_is_free "$GATEWAY_PORT"; then
        local occ occ_cmd; occ=$(lsof -ti :"$GATEWAY_PORT" -sTCP:LISTEN 2>/dev/null | head -1 || true)
        occ_cmd=$(ps -p "$occ" -o comm= 2>/dev/null || true)
        # Only ever signal one of OUR binaries (never broad-kill a foreign
        # occupant on this fixed gateway port — CLAUDE.md kill safety). The
        # gateway (lucidos-gateway) or, on the first `-b` after an older
        # topology, an old `lucidos-engine --gateway`.
        if [ -n "$occ" ] && { [[ "$occ_cmd" == *lucidos-gateway* ]] || [[ "$occ_cmd" == *lucidos-engine* ]]; }; then
            echo "Reclaiming gateway port $GATEWAY_PORT from $occ_cmd (PID $occ)..."
            kill -USR1 "$occ" 2>/dev/null || true
            # Wait for the process, not the port. A draining gateway closes its
            # listener at once but holds the data dir's owner lock until it
            # exits, and the fresh gateway would exit 75 against it (ADR 0438).
            local _i; for _i in $(seq 1 10); do kill -0 "$occ" 2>/dev/null || break; sleep 0.3; done
            kill -0 "$occ" 2>/dev/null && kill -KILL "$occ" 2>/dev/null || true
        fi
    fi

    # Spawn the DEDICATED gateway supervisor (gateway_supervisor.sh), NOT the
    # engine's. It ignores SIGHUP/SIGINT/SIGTERM, so it survives this launcher's
    # shell exiting and the terminal closing — the gateway is a machine-global
    # daemon, not a child of this dev session (the orphan-on-terminal-close bug).
    # `disown` removes it from this shell's job table so web-dev.sh never `wait`s
    # on the daemon, and ENGINE_SUPERVISOR_PID is left EMPTY in gateway mode (the
    # gateway, not start_engine, owns the engines) so web-dev.sh's non-tty wait
    # falls back to the pidfile poll instead of blocking on the daemon.
    #
    # Two launches racing here are safe: the gateway that loses the data dir's
    # owner lock exits with the already-running code, its supervisor stops,
    # and gateway.pid keeps naming the winner (ADR 0438).
    ( unset "$AGENT_RUN_ENV"; run_gateway_supervised "$(gateway_data_dir)" "$gw_log" "$GATEWAY_BIN" ) &
    GATEWAY_SUPERVISOR_PID=$!
    disown "$GATEWAY_SUPERVISOR_PID" 2>/dev/null || true
    ENGINE_SUPERVISOR_PID=""

    local pid_deadline=$(( $(date +%s) + 5 ))
    while [ "$(date +%s)" -lt "$pid_deadline" ]; do
        if [ -s "$gw_pidfile" ]; then
            GATEWAY_PID="$(cat "$gw_pidfile" 2>/dev/null || true)"
            [ -n "$GATEWAY_PID" ] && kill -0 "$GATEWAY_PID" 2>/dev/null && break
        fi
        sleep 0.1
    done

    echo -n "Waiting for gateway"
    local ready=""
    for _ in $(seq 1 30); do
        if loopback_curl -fs "$(loopback_origin "$GATEWAY_PORT")/~/api/v1/health" >/dev/null 2>&1; then
            echo " ready!"; ready="yes"; break
        fi
        echo -n "."; sleep 1
    done
    if [ -z "$ready" ]; then
        echo ""
        echo "ERROR: gateway failed to start within 30s. Check logs:"
        tail -20 "$gw_log"
        kill -KILL "$GATEWAY_SUPERVISOR_PID" 2>/dev/null || true
        exit 1
    fi
    # Fresh gateway is up. Its boot adopts already-running engines + spawns
    # autostart workspaces, but it has not heard of this one yet. Register it,
    # then start it, exactly as the reuse path does.
    adopt_into_gateway || exit 1
    ensure_workspace_engine_running
}

# The gateway is now ONE shared machine-global process fronting every workspace,
# so stop.sh's stop_workspace does NOT tear it down — it POSTs the gateway's
# /stop control API to stop just the target workspace's engine (the gateway drops
# that stack so its supervisor won't respawn it; the registry entry survives, so
# the workspace stays listed in the picker as stopped). web-dev.sh's Ctrl+C trap
# (cleanup_processes) likewise leaves the shared gateway running. To stop the
# gateway itself: `kill $(cat "$(gateway_data_dir)/gateway.pid")`.

# ── shared build-watch (checkout-level singleton) ───────────────────────
# The build-watch produces the SHARED crates/lucidos-app/dist/ that every
# workspace of this checkout serves (each engine serves it directly via
# LUCIDOS_STATIC_DIR, ADR 0014). So exactly one runs per checkout, and the last
# consumer to go tears it down. Three locks in .build-watch/, one role each
# (ADR 0438):
#
#   watch.lock      the watcher's owner lock, held for its whole life. Taken
#                   blocking (build_watch_exec.pl), so probing it is sound.
#   start.lock      build-watch-start.sh deciding whether to spawn one. It
#                   passes to the wrapper, which releases it once it owns
#                   watch.lock.
#   consumers.lock  shared by every engine serving this dist/ (the engine takes
#                   it itself), and by a launcher while it starts the watch.
#                   Teardown takes it exclusively without waiting.
#
# In a source store all of this is in the store's frontend tree, also for
# stop.sh and status.sh, which run from the checkout.
#
# The paths match lucidos_owner_lock::build_watch, which the engine reads. A
# gateway test pins them (the_shell_reads_the_pidfiles_the_owners_write).
build_watch_dir()            { echo "$(frontend_source_dir)/.build-watch"; }
build_watch_log()            { echo "$(build_watch_dir)/log"; }
build_watch_lock()           { echo "$(build_watch_dir)/watch.lock"; }
build_watch_pidfile()        { echo "$(build_watch_dir)/pid"; }
build_watch_consumers_lock() { echo "$(build_watch_dir)/consumers.lock"; }

# The descriptor the launcher holds its consumer lock on.
BUILD_WATCH_CONSUMERS_FD=8

# How long a launch waits for its watch to build, and its wrapper for
# watch.lock, so no wrapper holds start.lock past the launch's deadline.
BUILD_WATCH_START_SECS=180

# 0 while a watcher runs, 1 when none does, 2 when the probe failed.
build_watch_running() { lock_is_held "$(build_watch_lock)"; }

# The watcher's pid, while one runs.
build_watch_live_pid() { live_pid "$(build_watch_lock)" "$(build_watch_pidfile)"; }

# Stop a build-watch started before the watch lock existed. It holds no lock,
# so nothing else can see it, and a new watcher would run beside it. It is the
# one named by the old pidfile, running `node dev-build-watch.mjs`. Temporary
# measure: docs/temporary-measures.md § "Pre-lock engine pidfile fallback".
stop_pre_lock_build_watch() {
    [ ! -e "$(build_watch_lock)" ] || return 0
    local pid cmd
    pid="$(pidfile_pid_running "$(build_watch_pidfile)" node)"
    [ -n "$pid" ] || return 0
    cmd="$(ps -o command= -p "$pid" 2>/dev/null)" || return 0
    cmd="${cmd#* }"
    [ "${cmd%% *}" = dev-build-watch.mjs ] || return 0
    echo "Stopping a build-watch from before the watch lock (PID $pid)"
    kill "$pid" 2>/dev/null || true
}

# Stop the build-watch that ran from the checkout before its store existed, once
# no engine serves the checkout's dist/ any more. Agents can write its pid file,
# so the process must also be that watcher.
stop_checkout_build_watch() {
    local dir pid cmd rc=0
    [ -n "$(source_store_above "$PROJECT_DIR")" ] || return 0
    dir="$(checkout_dir)/crates/lucidos-app/.build-watch"
    [ -f "$dir/pid" ] || return 0
    (flock_try 7 "$dir/consumers.lock" ex) || rc=$?
    [ "$rc" -eq 0 ] || return 0
    pid="$(live_pid "$dir/watch.lock" "$dir/pid")"
    [ -n "$pid" ] || return 0
    cmd="$(ps -o command= -p "$pid" 2>/dev/null)" || return 0
    [ "$cmd" = "node dev-build-watch.mjs" ] || return 0
    echo "Stopping the build-watch from before the protected store (PID $pid)"
    kill -USR2 "$pid" 2>/dev/null || true
}

# Tear down the shared build-watch when nothing serves this checkout any more.
#
# One exclusive, non-blocking try on consumers.lock decides it. Granted means
# no engine serves this dist/ and no launcher is starting the watch, and none
# can register until this lets go. So the decision and the kill cannot be split
# by a consumer arriving. A refusal always says so.
#
# It waits for the watcher to exit before letting go, so a launch that
# registers next never reuses a dying watch. Callers that just stopped their
# own engine wait for it to exit first, since a draining engine still holds its
# consumer lock.
teardown_shared_build_watch_if_idle() {
    [ -d "$(build_watch_dir)" ] || return 0
    local rc=0
    flock_try "$BUILD_WATCH_CONSUMERS_FD" "$(build_watch_consumers_lock)" ex || rc=$?
    if [ "$rc" -eq 1 ]; then
        echo "Keeping the shared frontend build-watch: an engine or a launch still uses $(checkout_dir)"
        return 0
    fi
    if [ "$rc" -ne 0 ]; then
        echo "Keeping the shared frontend build-watch: could not read its consumer lock"
        return 0
    fi
    local state
    state="$(build_watch_state)"
    if [ "$state" != gone ]; then
        echo "Stopping the shared frontend build-watch ($state): nothing serves this checkout any more"
        build_watch_stop || true
    fi
    flock_close "$BUILD_WATCH_CONSUMERS_FD"
}

# The watcher's state by recorded identity: alive, orphaned, held_outside,
# gone or unknown (build_watch_identity.sh).
build_watch_state() {
    bash "$WORKSPACE_LIB_DIR/build_watch_identity.sh" state "$(build_watch_dir)"
}

# Whether the live watcher has built: ready, ready_failed or waiting
# (build_watch_identity.sh).
build_watch_readiness_now() {
    bash "$WORKSPACE_LIB_DIR/build_watch_identity.sh" ready "$(build_watch_dir)"
}

# Stop the build-watch through the one stop procedure, which waits until it is
# gone. Pass a pid and its start token for a wrapper with no pid file yet.
build_watch_stop() { # [<pid> <start-token>]
    "$WORKSPACE_LIB_DIR/../build-watch-stop.sh" "$(build_watch_dir)" "$@"
}

# ── _resolve_npm_install_root ─────────────────────────────────────────
# For npm-workspace members, deps are hoisted to the workspace root —
# the per-package node_modules dir often only holds Vite's cache (or
# nothing on a fresh git worktree). Walk up looking for an ancestor
# package.json that lists this dir as a workspace member; if found,
# use that ancestor as the install root. Echoes the resolved path.
_resolve_npm_install_root() {
    local dir="$1"
    local p="$dir"
    while [ "$p" != "/" ] && [ -n "$p" ]; do
        local parent
        parent="$(dirname "$p")"
        [ "$parent" = "$p" ] && break
        p="$parent"
        if [ -f "$p/package.json" ] && grep -qE '"workspaces"[[:space:]]*:' "$p/package.json" 2>/dev/null; then
            echo "$p"
            return 0
        fi
    done
    echo "$dir"
}

# ── _deps_fingerprint ──────────────────────────────────────────────────
# Content fingerprint of the inputs that decide an npm install at this root:
# every package.json `_deps_manifest_files` lists, plus the root lockfile. Content-only by design — unlike an mtime comparison, a
# no-op rewrite (a git checkout, `git worktree add`, or a CC change apply
# rewrites package.json and bumps its mtime without changing a byte) yields
# an identical fingerprint, so it can't trigger a spurious reinstall that
# would deadlock an engine-only restart while a frontend is running.
# cksum is portable (macOS + Linux) and sufficient for change detection.
_deps_fingerprint() {
    local root="$1"
    {
        _deps_manifest_files "$root" \
            | LC_ALL=C sort | while IFS= read -r f; do cat "$root/$f" 2>/dev/null; done
        [ -f "$root/package-lock.json" ] && cat "$root/package-lock.json"
    } | cksum
}

# _deps_manifest_files ROOT: every package.json the install reads, relative to
# ROOT. In a git checkout, ask git: a nested checkout under ROOT (a coding
# agent's `.claude/worktrees/<name>`) holds another tree's manifests, never this
# install's. Engine worktrees share main's stamp, so both must count alike.
_deps_manifest_files() {
    local root="$1"
    if [ "$(git -C "$root" rev-parse --show-toplevel 2>/dev/null)" = "$(cd "$root" && pwd -P)" ]; then
        git -C "$root" ls-files --cached --others --exclude-standard -- ':(glob)**/package.json'
        return
    fi
    (cd "$root" && find . \
        \( -name node_modules -o -name .git -o -name target \
           -o -name .lucidos -o -name dist \) -prune \
        -o -name package.json -print 2>/dev/null) | sed 's|^\./||'
}

# ── ensure_npm_deps ───────────────────────────────────────────────────
# Run npm install if node_modules is missing or incomplete (no npm install
# marker), or the dependency fingerprint changed (see _deps_fingerprint — content, not mtime). Refuses while
# THIS checkout's build-watch runs: npm workspaces hoists deps to one shared
# node_modules tree, and replacing it under a running build corrupts that build
# (a blank page in the browser). The watch lock is per checkout, so a watch in
# another checkout (e.g. a CC worktree) does not block.
# Usage: ensure_npm_deps "path/to/package" "label"
ensure_npm_deps() {
    local dir="$1"
    local label="${2:-dependencies}"
    local needs_install=""

    # Resolve the actual install marker. In npm-workspace setups the per-package
    # node_modules dir is essentially Vite cache — the real install marker is
    # the workspace-root node_modules. Without this, fresh git worktrees fail
    # the "node_modules missing" check even though `npm install` already ran at
    # the root and hoisted everything.
    local install_root
    install_root="$(_resolve_npm_install_root "$dir")"

    local stamp="$install_root/node_modules/.lucidos-deps-stamp"

    if [ ! -d "$install_root/node_modules" ]; then
        needs_install="node_modules missing"
    elif [ ! -f "$install_root/node_modules/.package-lock.json" ]; then
        # npm writes this marker at the end of an install, so its absence is one
        # that never finished, such as an `npm ci` killed mid-wipe. Stamping it
        # as current would trust a tree with packages missing.
        needs_install="node_modules incomplete"
    elif [ ! -f "$stamp" ]; then
        # node_modules exists but predates this fingerprint scheme (installed by
        # an older script, or `npm install` run directly). Trust it as current
        # and stamp it now rather than forcing a reinstall — forcing one here
        # would deadlock an engine-only restart whenever a frontend is running.
        # Genuine content changes are detected normally once the stamp exists.
        _deps_fingerprint "$install_root" > "$stamp" 2>/dev/null || true
    elif [ "$(_deps_fingerprint "$install_root")" != "$(cat "$stamp" 2>/dev/null)" ]; then
        needs_install="dependencies changed"
    fi

    if [ -n "$needs_install" ]; then
        local watch_rc=0 holder
        build_watch_running || watch_rc=$?
        if [ "$watch_rc" -ne 1 ]; then
            holder="this checkout's build-watch (PID $(build_watch_live_pid))"
            [ "$watch_rc" -eq 0 ] || holder="this checkout's build-watch, whose lock could not be read,"
            # Two non-disruptive paths deliberately keep the running frontend
            # alive and so MUST NOT touch its shared node_modules:
            #   • --engine-only (CC Apply switch): a per-workspace restart never
            #     touches the shared build-watch.
            #   • --engine-build (Apply background rebuild): just compiles the new
            #     on-disk binary and exits — no restart, no teardown at all.
            # For BOTH, generate_build_outputs runs, so a hard-fail here kills the whole build
            # or restart. So skip the install and keep the working node_modules.
            # The stamp stays un-updated, so the next full restart re-detects the
            # change. Outside these two paths a running build-watch IS a genuine
            # conflict, so hard-fail and say so.
            if [ -n "${ENGINE_ONLY:-}" ] || [ -n "${ENGINE_BUILD_ONLY:-}" ]; then
                local skip_ctx="engine restart"
                [ -n "${ENGINE_BUILD_ONLY:-}" ] && skip_ctx="background build"
                echo "" >&2
                echo "WARNING: $label changed ($needs_install) but $holder is running." >&2
                echo "Skipping install to keep it alive; the $skip_ctx will still proceed." >&2
                echo "The build-watch installs the new dependencies before its next build." >&2
                echo "" >&2
                return 0
            fi
            echo "" >&2
            echo "ERROR: $label install needed ($needs_install), but $holder is running." >&2
            echo "Installing now would corrupt the build it is running (blank page)." >&2
            echo "Stop every workspace of this checkout first:  ./scripts/stop.sh -w <name>" >&2
            echo "" >&2
            exit 1
        fi
        echo "Installing $label ($needs_install)..."
        # `npm ci` (not `npm install`) so the install is strict + deterministic:
        # it installs exactly the committed lockfile, verifies integrity hashes,
        # and ERRORS on any manifest↔lock drift instead of silently rewriting the
        # lock. Run from the workspace root (install_root) — npm workspaces hoist
        # deps there, and `npm ci` resolves the whole tree from the root lockfile.
        # Only reached when deps genuinely changed AND no frontend is running
        # (guarded above), so the wipe-and-reinstall `npm ci` does is safe here.
        # A deliberate dep change is `npm install <pkg>` run by hand (updates the
        # lock); this automated path just restores that frozen state.
        (cd "$install_root" && npm ci)
        # Record what we just installed so the next check compares content.
        _deps_fingerprint "$install_root" > "$stamp" 2>/dev/null || true
    fi
}

# ── ensure_frontend_deps ───────────────────────────────────────────────
# Run npm install if node_modules is missing or package.json has changed
# since the last install. Safe to call from both web-dev and tauri-dev.
ensure_frontend_deps() {
    ensure_npm_deps "$FRONTEND_DIR" "frontend dependencies"
}

# ── generate_build_outputs ─────────────────────────────────────────────
# Write every generated file (scripts/codegen.sh): the Rust-rendered TS, CSS
# and JSON, then the SDK bundles in packages/lucidos-sdk/dist/, which the
# engine serves (/api/v1/sdk.js and the scripts beside it). Runs after
# build_or_find_engine. A live build's cache miss uses the built lucidos-codegen
# and its sibling CLI when possible. The CLI writer test handles the fallback.
#
# A launch tree build already filled the cache from its snapshot. A checkout
# whose HEAD moved past that snapshot keeps its generated files: rendering them
# here would compile the engine's writer test in the live target. The next
# build covers them. Only a checkout with none renders in full.
#
# REUSED_CODEGEN_BIN names a lucidos-codegen the e2e engine cache matched to
# this tree, for a caller that reused a build rather than compiling one.
#
# A build in a source store writes nothing into the checkout. Its frontend build
# writes these files there, and the engine refreshes the checkout's copy.
generate_build_outputs() {
    [ -z "$(source_store_above "$PROJECT_DIR")" ] || return 0
    local checkout codegen codegen_bin
    checkout="$(checkout_dir)" || return 1
    # SDK deps are hoisted to root node_modules by npm workspaces
    ensure_npm_deps "$checkout" "workspace dependencies"
    echo "Generating build outputs..."
    codegen="$checkout/scripts/codegen.sh"
    codegen_bin="$PROJECT_DIR/target/$(engine_build_profile)/lucidos-codegen"
    if [ -n "${REUSED_CODEGEN_BIN:-}" ]; then
        "$codegen" --reused-bin "$REUSED_CODEGEN_BIN"
    elif [ -n "${BUILD:-}" ] && [ -n "${LAUNCH_TREE:-}" ]; then
        "$codegen" --cached-only || "$codegen"
    elif [ -n "${BUILD:-}" ] && [ -x "$codegen_bin" ]; then
        "$codegen" --bin "$codegen_bin"
    else
        "$codegen"
    fi
}

# ── start_vite ──────────────────────────────────────────────────────────
# Install npm deps if needed, then ensure the shared `vite build --watch` is
# running so dist/ exists + rebuilds on source change. ADR 0014: the engine
# serves dist/ DIRECTLY (LUCIDOS_STATIC_DIR) — there is no `vite preview` and no
# live dev server. ENGINE_ONLY restarts never reach here (web-dev.sh exits before
# start_vite), so a CC Apply leaves the running build-watch untouched.
start_vite() {
    if [ -n "$(source_store_above "$PROJECT_DIR")" ]; then
        # The launch built the frontend before it switched, and an engine builds
        # a later one itself while no watch runs.
        [ -n "${LUCIDOS_FRONTEND_ONESHOT:-}" ] || start_frontend_built
        return
    fi
    ensure_frontend_deps
    # End-user launchers (scripts/run.sh) set LUCIDOS_FRONTEND_ONESHOT=1: an
    # installed user never edits source, so build dist/ ONCE and leave no
    # long-lived watcher behind. Every dev caller leaves it unset and gets the
    # checkout-level `vite build --watch` singleton exactly as before — this
    # branch is the ONLY behavioural difference between run.sh and web-dev.sh.
    if [ -n "${LUCIDOS_FRONTEND_ONESHOT:-}" ]; then
        build_frontend_oneshot
    else
        start_frontend_built
    fi
}

# ── build_frontend_oneshot ──────────────────────────────────────────────
# End-user (scripts/run.sh) frontend build: produce the served dist/ with a
# SINGLE `vite build` and leave NO long-lived watcher behind (an installed user
# never edits source). The engine serves dist/ directly via LUCIDOS_STATIC_DIR
# (ADR 0014), exactly like the dev path — only the "keep rebuilding on change"
# watcher is dropped. Mirrors the one-shot build scripts/lib/e2e.sh uses.
#
# Always rebuilds: run.sh passes -b on every launch (so a `git pull` + restart
# picks up new source), and a fresh `vite build` here is sub-second. It starts
# no watcher, so it takes none of the build-watch locks.
build_frontend_oneshot() {
    echo "Building frontend (one-shot vite build)..."
    # Drop the atomic-publish scratch dirs a prior `vite build --watch` may have
    # left in this checkout; a plain `vite build` (no LUCIDOS_ATOMIC_DIST) empties
    # and writes dist/ itself, so dist/ is left for vite to manage.
    rm -rf "${FRONTEND_DIR:?}/dist.staging" "$FRONTEND_DIR/dist.prev"
    (cd "$FRONTEND_DIR" && npx vite build) || {
        echo "ERROR: frontend build failed" >&2
        exit 1
    }
    if [ ! -f "$FRONTEND_DIR/dist/index.html" ]; then
        echo "ERROR: vite build did not produce $FRONTEND_DIR/dist/index.html" >&2
        exit 1
    fi
}

# Built frontend: the build-watch (dev-build-watch.mjs) runs a clean `vite build`
# per change, producing a bundled, content-hashed dist/ served DIRECTLY by the
# engine via LUCIDOS_STATIC_DIR (ADR 0014 — no `vite preview`). The SW caches
# /assets/* so an iOS PWA resumes instantly, and the "New version available" toast
# (driven by the per-build sw.js stamp) signals when a rebuild is ready to reload.
# Note: this skips `tsc --noEmit` — type errors surface at the explicit build / in
# CC harden.
#
# The build-watch + dist/ are a CHECKOUT-LEVEL singleton shared by every workspace
# of this checkout, held by locks (see the shared build-watch section above).
# This launch reuses a running watch and starts one only when none runs. A live
# watch already serves current source, so nothing here replaces it.
#
# Holds consumers.lock shared until the watch it reused or started has
# published dist/, so no teardown can stop that watch first. The engine took
# its own consumer lock at boot. scripts/build-watch-start.sh decides under
# start.lock, so two launches, or a launch and a Restart, never both spawn one.
start_frontend_built() {
    local bw_log
    bw_log="$(build_watch_log)"
    mkdir -p "$(build_watch_dir)"

    flock_open "$BUILD_WATCH_CONSUMERS_FD" "$(build_watch_consumers_lock)" sh || exit 1
    stop_pre_lock_build_watch
    stop_checkout_build_watch

    # The start script must not inherit this launch's consumer lock, or the
    # watcher would count itself as a consumer for its whole life.
    # LUCIDOS_CLI_BIN lets the watcher raise a notification when a build fails.
    # Absolute, the convention `desktop.rs` `spawn_gateway` uses.
    local started rc=0 spawned="" spawned_token=""
    started="$(flock_close "$BUILD_WATCH_CONSUMERS_FD" \
        && export LUCIDOS_CLI_BIN="${ENGINE_BIN:+${ENGINE_BIN%/*}/lucidos}" \
            LUCIDOS_BUILD_WATCH_WAIT_SECS="$BUILD_WATCH_START_SECS" \
        && unset "$AGENT_RUN_ENV" && exec "$WORKSPACE_LIB_DIR/../build-watch-start.sh" "$FRONTEND_DIR")" || rc=$?
    case "$rc:$started" in
        "0:reused "*)
            BUILD_WATCH_PID="${started#reused }"
            echo "Reusing shared frontend build-watch (PID $BUILD_WATCH_PID) serving $FRONTEND_DIR/dist."
            ;;
        "0:spawned "*)
            echo "Building frontend (fresh vite build per change)..."
            read -r _ BUILD_WATCH_PID spawned_token <<<"$started"
            spawned=1
            ;;
        *)
            flock_close "$BUILD_WATCH_CONSUMERS_FD"
            echo "ERROR: could not start the shared frontend build-watch (build-watch-start.sh exit $rc). See above." >&2
            exit 1
            ;;
    esac

    if [ -n "$(source_store_above "$PROJECT_DIR")" ]; then
        # The engine already serves a folder that fits it.
        flock_close "$BUILD_WATCH_CONSUMERS_FD"
        return 0
    fi

    echo -n "Waiting for the frontend build (log: $bw_log)"
    local build_deadline=$((SECONDS + BUILD_WATCH_START_SECS)) readiness=waiting
    while (( SECONDS < build_deadline )); do
        # Ready means a build by the live watcher, never a dist/ an earlier
        # watcher left behind. A spawned watcher must also be this launch's.
        readiness="$(build_watch_readiness_now)"
        if [ "$readiness" != waiting ] \
            && { [ -z "$spawned" ] || [ "$(cat "$(build_watch_pidfile)" 2>/dev/null)" = "$BUILD_WATCH_PID" ]; }; then
            echo " done!"
            break
        fi
        readiness=waiting
        if [ -n "$spawned" ] && ! kill -0 "$BUILD_WATCH_PID" 2>/dev/null; then
            echo ""
            echo "ERROR: frontend build-watch exited before producing dist/index.html. See $bw_log" >&2
            flock_close "$BUILD_WATCH_CONSUMERS_FD"
            exit 1
        fi
        echo -n "."
        sleep 1
    done
    flock_close "$BUILD_WATCH_CONSUMERS_FD"
    if [ "$readiness" = ready_failed ]; then
        echo "WARNING: the newest frontend build failed, so the last good dist/ is served. See $bw_log" >&2
    fi
    if [ "$readiness" = waiting ]; then
        echo ""
        echo "ERROR: the frontend build did not complete within ${BUILD_WATCH_START_SECS}s. See $bw_log" >&2
        if [ -n "$spawned" ]; then
            if [ -n "$spawned_token" ]; then
                build_watch_stop "$BUILD_WATCH_PID" "$spawned_token" || true
            else
                build_watch_stop || true
            fi
        fi
        exit 1
    fi
}

# ── sleep_prevention_status ─────────────────────────────────────────────
sleep_prevention_status() {
    local pmset_out status=""
    pmset_out="$(pmset -g 2>/dev/null || true)"
    if echo "$pmset_out" | grep -q "disablesleep.*1"; then
        status="Blocked (lid-close safe)"
    else
        status="WARNING: lid-close will sleep Mac (restart from terminal once)"
    fi
    if echo "$pmset_out" | grep -q "lowpowermode.*1"; then
        status="$status — Low Power Mode ON (may override)"
    fi
    echo "$status"
}

# ── show_banner ─────────────────────────────────────────────────────────
# Print startup info. $1 = "web" or "tauri".
show_banner() {
    local mode="${1:-web}"

    # Detect network
    local local_ip ts_hostname
    local_ip=$(ipconfig getifaddr en0 2>/dev/null || echo "unknown")
    ts_hostname=$(tailscale status --self --json 2>/dev/null | python3 -I -c "import sys,json; print(json.load(sys.stdin)['Self'].get('DNSName','').rstrip('.'))" 2>/dev/null || echo "")

    echo ""
    echo "========================================"
    if [ "$mode" = "tauri" ]; then
        echo "  Lucidos Tauri dev ready"
    elif [ "$mode" = "engine-only" ]; then
        echo "  Lucidos engine restarted"
    else
        echo "  Lucidos dev server ready"
    fi
    echo "  Workspace:   $WORKSPACE"
    # Dev topology (ADR 0014 §4): the gateway is the only network door, and it
    # serves the workspace under /<slug>/ with the picker at /~/. The engine it
    # spawns binds loopback and plain http, so its port answers on this machine
    # alone. Legacy direct-engine mode (no gateway) prints the engine URLs,
    # because there the engine IS the front.
    if [ -n "${GATEWAY_MODE:-}" ] && [ -n "${GATEWAY_WS_ID:-}" ]; then
        echo "  Local:       https://localhost:$GATEWAY_PORT/$GATEWAY_WS_ID/"
        echo "  Network:     $PROTO://$local_ip:$GATEWAY_PORT/$GATEWAY_WS_ID/"
        if [ -n "$ts_hostname" ]; then
            echo "  Tailscale:   $PROTO://$ts_hostname:$GATEWAY_PORT/$GATEWAY_WS_ID/"
        fi
        echo "  Picker:      https://localhost:$GATEWAY_PORT/~/"
        echo "  Engine port: http://localhost:$ENGINE_PORT/  (loopback only)"
        # A source checkout has no installer to trust the loopback CA, so the
        # banner names the step. Trusting twice shows no second prompt.
        echo "  Certificate: if a browser warns on https://localhost, run once:"
        echo "               $(launch_bin_dir)/lucidos tls trust"
    else
        echo "  Local:       $PROTO://localhost:$ENGINE_PORT/"
        echo "  Network:     $PROTO://$local_ip:$ENGINE_PORT/"
        if [ -n "$ts_hostname" ]; then
            echo "  Tailscale:   $PROTO://$ts_hostname:$ENGINE_PORT/"
        fi
    fi
    # ADR 0014: the engine serves the built dist/ directly (no Vite in the
    # serving path) in every mode, including tauri-dev (the dev window loads
    # dist/ through the gateway or the engine). An --engine-only restart leaves the running
    # build-watch untouched.
    if [ "$mode" = "engine-only" ]; then
        echo "  Frontend:    built dist/ served by the engine (unchanged)"
    else
        echo "  Frontend:    built dist/ served by the engine (fresh vite build per change)"
    fi
    echo "  PostgreSQL:  shared localhost:$PG_PORT / $(workspace_database_name)"
    case "$(uname -s)" in
        Darwin)
            echo "  Engine:      Native macOS"
            echo "  Sleep:       $(sleep_prevention_status)"
            ;;
        *) echo "  Engine:      Native $(uname -s)" ;;
    esac
    echo "  Log:         $ENGINE_LOG"
    echo "========================================"
    echo ""
}

# ── cleanup_processes ───────────────────────────────────────────────────
# Stop frontend (always) and engine (only if we started it). Called from trap handlers.
cleanup_processes() {
    echo ""
    release_sleep_lock
    # The build-watch is a checkout-level singleton. This workspace's engine
    # keeps running and keeps its consumer lock, so this tears the watch down
    # only when that engine has already gone.
    teardown_shared_build_watch_if_idle
    echo "Engine still running for workspace: $WORKSPACE (port $ENGINE_PORT)"
    echo "Stop with: ./scripts/stop.sh -w $WORKSPACE"
    echo "Shared PostgreSQL still running (container $(shared_pg_container)) for all workspaces."
    if _legacy_postgres_exists; then
        echo "Legacy per-workspace PostgreSQL is preserved for rollback. Decommission after verifying with:"
        echo "  ./scripts/decommission-legacy-postgres.sh -w $WORKSPACE"
    fi
}
