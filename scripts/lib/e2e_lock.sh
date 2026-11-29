#!/bin/bash
# Single-writer lock for the shared e2e-test workspace.
#
# Two CC sessions running Playwright concurrently against ~/workspaces/e2e-test
# crashed a 32 GB Mac on 2026-04-19 — WebKit GPU processes ballooned to 28 GB,
# the kernel page-thrashed, and the OS rebooted. This lock makes the second
# entrant exit cleanly instead of joining the pile-on.
#
# Lock file: <e2e-workspace>/.lucidos/e2e.lock (or $E2E_LOCK_DIR_OVERRIDE for tests)
# Format:
#   PID=12345
#   THREAD_ID=<LUCIDOS_THREAD_ID or "unknown">
#   WORKTREE=<pwd at acquire time>
#   STARTED=<ISO 8601 UTC>
#   STARTED_EPOCH=<the same instant in epoch seconds>
#   SCRIPT=<entry-point name>
#   RUN_ID=<this hold's e2e run marker; see _e2e_export_run_id>
#
# STARTED_EPOCH is redundant with STARTED and exists so held_secs is portable
# arithmetic: parsing the ISO form back needs `date -j -f` on BSD and `date -d`
# on GNU. An unknown key is ignored by the reader, so a lock file written before
# it existed still reclaims; its release just carries no held_secs.
#
# THE LOCK ANNOUNCES ITSELF. Every hold emits E2ELockAcquired when it starts and
# E2ELockReleased when it ends, as domain events through `lucidos events emit`.
#
# A REFUSED RUN GIVES UP, IT NEVER WAITS (ADR 0541). The refusal exits
# $E2E_LOCK_BUSY_EXIT, which /harden reads as a skip: the main check runs the
# specs after landing. Waiting for a release parked a dozen threads at once.
# .claude/skills/e2e-lock-busy/ carries the agent-facing rule.
#
# Taking the lock stands the acquiring thread's own watch for E2ELockReleased
# down (`_e2e_stand_down_lock_waits`), so a watch armed before ADR 0541 cannot
# outlive the run it waited for. Only that watch is ended, never `--all`. Both
# announcements of one hold are addressed as of the moment it was TAKEN
# (`_e2e_capture_emit_env`), because the entry scripts repoint
# $LUCIDOS_WORKSPACE at the e2e workspace in between. A holder killed hard
# enough to skip its EXIT trap still gets its release announced: the next run
# to reclaim its stale lock emits it on its behalf, outcome=reclaimed.
#
# Reclaiming a stale lock is ORPHAN-SAFE, not blind. A "stale" lock is one whose
# owner PID is dead — but an INTERRUPTED run (killed before its EXIT trap could
# tear down) leaves orphaned e2e processes alive, still holding their RSS. The
# nightly orchestrator re-spawned the full e2e suite THREE times on 2026-06-21,
# and each re-spawn reclaimed the "free" stale lock and stacked a fresh set of
# browsers on top of the orphans → 23.5 GB compressed + 14 GB swap, the machine
# pinned in critical memory pressure for 4+ hours.
#
# THREE KINDS of orphan, because a run leaks three kinds of process:
#   browser: Playwright's browser children. The browsers-cache path narrows the
#            candidates, and THIS RUN's marker in the process environment
#            decides. Every Playwright on the host shares the cache, so the
#            path alone SIGKILLed other tools' browsers (ADR 0251).
#   engine:  the e2e-test workspace's own engine, keyed on its pidfile.
#   agent:   the CODING-AGENT subprocesses the suite's own tests spawn (Claude
#            Code / Codex, and the `lucidos mcp-permission-server` each one
#            runs). The engine starts them with their cwd inside a worktree
#            under the e2e workspace; when it dies they are re-parented to init
#            and keep running. Four survived 55 minutes on 2026-08-07, the
#            single largest contributor to a memory exhaustion that froze the
#            host, and nothing here looked for them: the sweep knew only about
#            browsers and the engine.
#
# The sweep runs at two moments, and it needs both:
#   - at TEARDOWN of every run that stops its workspace (`sweep_e2e_orphans`),
#     so a run cleans up after itself instead of banking on the next one; and
#   - before RECLAIMING a stale lock, the only backstop left when a run is
#     killed hard enough that its EXIT trap never fires.
# Reclaim re-scans after sweeping and takes the lock only once they are gone; if
# the sweep cannot clear them it REFUSES rather than stack. The four states:
#   1. no lock file           → acquire
#   2. live-PID lock          → hard-fail (another run is live)
#   3. stale lock, no orphans → reclaim (as before)
#   4. stale lock + orphans   → sweep; reclaim if clean, else refuse
# A reclaim is one step under a flock (`_e2e_reclaim_stale_lock`), so of two
# runs reclaiming the same stale lock, one wins and the other refuses.

# The refusal line, and the exit code of a run refused because every slot it
# needs is held (E2E_LOCK_BUSY_EXIT).
# shellcheck source=host_busy_exits.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/host_busy_exits.sh"
# For E2E_DEFAULT_WORKSPACE.
# shellcheck source=e2e_root.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/e2e_root.sh"
E2E_LOCK_HELD_MESSAGE="another e2e run is in progress on the e2e-test workspace."

E2E_LOCK_OWNED=""

# Fields of the lock file, as filled in by `_e2e_read_lock_file`. Globals rather
# than a return value because bash cannot return a record, and both the acquire
# and the release path need the same set. Initialised here so a caller running
# under `set -u` is safe before the first read.
_E2E_LK_PID=""
_E2E_LK_THREAD=""
_E2E_LK_WORKTREE=""
_E2E_LK_STARTED=""
_E2E_LK_STARTED_EPOCH=""
_E2E_LK_SCRIPT=""
_E2E_LK_RUN_ID=""
_E2E_LK_CHECKOUT=""

# The other slots' lock files an exclusive hold took beside its own. They are
# taken silently and removed before the hold's own lock, by release_e2e_lock.
E2E_LOCK_COMPANIONS=()

# PID of the announcement `acquire_e2e_lock` backgrounded, so the release can
# order itself after it. See `_e2e_await_acquire_announcement`.
E2E_LOCK_ANNOUNCE_PID=""

# Directory this lib lives in (scripts/lib), used to point operators at stop.sh
# in the refusal message. Resolved at source time; safe under `set -u`.
_E2E_LOCK_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" 2>/dev/null && pwd)"

# For `proc_env_has_entry`, which decides the `browser` kind.
# shellcheck source=proc_env.sh
source "$_E2E_LOCK_LIB_DIR/proc_env.sh"
# For `engine_pids_to_signal`, which names the e2e engine only while it owns its
# lock and still runs lucidos-engine.
# shellcheck source=flock.sh
source "$_E2E_LOCK_LIB_DIR/flock.sh"

# ── e2e slots ───────────────────────────────────────────────────────────
# Local runs share out two e2e workspaces, each with its own database, ports
# and lock: slot 1 is the base workspace ($E2E_WORKSPACE as first set), slot 2
# its sibling `<base>-2`. A run without mobile-webkit takes one free slot. A
# run with it, or the umbrella, takes every slot, so WebKit never runs beside
# another run (the 2026-04-19 crash above). Fixed at source time, so a run
# that moved $E2E_WORKSPACE to its slot still names both.
E2E_BASE_WORKSPACE="${E2E_WORKSPACE:-$E2E_DEFAULT_WORKSPACE}"

# The checkout these scripts run from. A run records it, because two runs from
# one checkout would share its dist/ and test-results/.
_E2E_LOCK_CHECKOUT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." 2>/dev/null && pwd -P)"

# e2e_slot_workspaces: every slot's workspace, slot 1 first, one per line.
e2e_slot_workspaces() {
    local base="$E2E_BASE_WORKSPACE"
    while [ "${base%/}" != "$base" ]; do base="${base%/}"; done
    printf '%s\n' "$base" "$base-2"
}

# e2e_lock_kind <projects>: `exclusive` when the comma-separated projects
# include a WebKit project, else `shared`.
e2e_lock_kind() {
    case ",$1," in
        *-webkit,*) echo exclusive ;;
        *) echo shared ;;
    esac
}

# Resolve the lock file path of $E2E_WORKSPACE. $E2E_LOCK_DIR_OVERRIDE is for
# tests, and a slot other than the base gets a subdirectory of it.
_e2e_lock_path() {
    local ws="${E2E_WORKSPACE:-$E2E_DEFAULT_WORKSPACE}" dir
    while [ "${ws%/}" != "$ws" ]; do ws="${ws%/}"; done
    dir="$ws/.lucidos"
    if [ -n "${E2E_LOCK_DIR_OVERRIDE:-}" ]; then
        dir="$E2E_LOCK_DIR_OVERRIDE"
        [ "$ws" = "$(e2e_slot_workspaces | head -1)" ] || dir="$dir/${ws##*/}"
    fi
    mkdir -p "$dir" 2>/dev/null
    echo "$dir/e2e.lock"
}

# The e2e-test workspace directory ($E2E_WORKSPACE for tests; default otherwise).
_e2e_workspace_dir() {
    printf '%s' "${E2E_WORKSPACE:-$E2E_DEFAULT_WORKSPACE}"
}

# ── orphan detection + sweep (the test seam) ────────────────────────────
# A stale lock means the prior run's controlling PID is dead, but an interrupted
# run can leave orphans alive (see the header). These helpers find and reap them.

# Process listing seam. Emits one "PID COMMAND" line per process. The test
# overrides this to feed synthetic rows for real sleeper PIDs without spawning
# browsers. `-Aww` = every process, unlimited width (long browser paths intact).
_e2e_orphan_ps() {
    ps -Aww -o pid=,command= 2>/dev/null
}

# Executable-path substrings that mark a process as SOME Playwright browser.
# They keep us off the user's own Safari/Chrome and unrelated WebKit consumers,
# and honor PLAYWRIGHT_BROWSERS_PATH like webkit_reaper.sh. They NARROW only:
# every Playwright on the host shares this cache, so the run marker decides.
#
# Tested against argv[0] ONLY, never the whole command line. See _e2e_list_orphans.
_e2e_orphan_browser_tokens() {
    local base
    if [ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ]; then
        base="${PLAYWRIGHT_BROWSERS_PATH%/}"
    else
        base="ms-playwright"
    fi
    printf '%s\n' "$base/webkit" "$base/chromium" "$base/firefox"
}

# argv[0] basenames worth asking the kernel about for the `agent` kind. This
# list NARROWS the candidate set only; the cwd check below is what decides, so
# adding a name here can never by itself make something a kill candidate.
# `lucidos` is the engine-bundled CLI that Claude Code runs as its MCP
# permission server. `lucidos-engine` is deliberately absent: the engine has its
# own pidfile-keyed kind, and listing it here would double-report it.
_e2e_orphan_agent_basenames() {
    printf '%s\n' claude codex node lucidos
}

# A pid's current working directory, or empty when it cannot be read.
#
# This is a KERNEL FACT, which is the whole reason the `agent` kind keys on it.
# argv[0] cannot separate an e2e coding-agent subprocess from the user's own
# session (both are `.../bin/claude`), and the rest of the command line is
# actively unsafe to match: a Claude Code process carried the engine's thread
# history inside a ~22 KB `--append-system-prompt`, so a session that merely
# DISCUSSED the e2e workspace's paths contains them verbatim (the session that
# designed this sweep did). That is not hypothetical: the sibling matcher in
# webkit_reaper.sh SIGKILLed two real sessions on 2026-08-03 for quoting a path.
# No prompt text can forge a cwd.
#
# Test seam: overridden by the test to feed synthetic paths.
_e2e_proc_cwd() {
    local pid="$1"
    if [ -r "/proc/$pid/cwd" ]; then
        readlink "/proc/$pid/cwd" 2>/dev/null
        return 0
    fi
    lsof -a -d cwd -p "$pid" -Fn 2>/dev/null | sed -n 's/^n//p' | head -1
}

# ── the e2e run marker ──────────────────────────────────────────────────
# One random id per hold, written to the lock file and exported, so every
# process the run starts carries it: the engine, the Playwright runner, and
# each browser. It is how the sweep and webkit_reaper.sh tell this run's
# browsers from everyone else's. They read it with `proc_env_has_entry`.
#
# The `__XPC_` twin is load-bearing on macOS. WebKit's Networking, GPU and
# WebContent helpers are XPC services, launchd children from birth, and launchd
# passes them only `__XPC_`-prefixed variables, with the prefix stripped. So the
# twin arrives in them as the plain name. See ADR 0251 for the probe.
_e2e_new_run_id() {
    local rnd
    rnd="$(od -An -N8 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
    printf '%s-%s-%s' "$(date +%s)" "$$" "${rnd:-$RANDOM$RANDOM}"
}

_e2e_export_run_id() {
    export LUCIDOS_E2E_RUN_ID="$1" __XPC_LUCIDOS_E2E_RUN_ID="$1"
}

# The e2e workspace dir with symlinks resolved, so a prefix test can match the
# real paths `lsof` reports. Falls back to the unresolved form if it is gone.
_e2e_resolved_workspace_dir() {
    local ws
    ws="$(_e2e_workspace_dir)"
    (cd "$ws" 2>/dev/null && pwd -P) || printf '%s' "$ws"
}

# Is $1 the directory $2, or anything beneath it? Prefix test on whole path
# components, so a sibling like `<ws>-old` can never match `<ws>`.
#
# Trailing slashes are stripped from the root first. `_e2e_workspace_dir` hands
# back $E2E_WORKSPACE verbatim, so an operator who exported it with one would
# otherwise make `<root>/*` read `<root>//*`, which matches nothing: the scan
# would go silently blind, the same class of disarming as the whitespace
# browsers path that `_e2e_list_orphans` warns about.
_e2e_path_under() {
    local path="$1" root="$2"
    while [ "${root%/}" != "$root" ] && [ -n "${root%/}" ]; do root="${root%/}"; done
    [ -n "$path" ] && [ -n "$root" ] || return 1
    case "$path" in
        "$root" | "$root"/*) return 0 ;;
    esac
    return 1
}

# Is $1 an ancestor of this shell? Never signal one (ADR 0025): a sweep that can
# reach its own caller kills the run that is trying to clean up. The cwd gate
# already excludes our own session, so this is defence in depth, and it is the
# same posture `is_protected_host_pid` takes in ports.sh. Bounded walk so a
# malformed ppid chain cannot spin.
_e2e_is_ancestor_of_self() {
    local target="$1" p=$$ hops=0
    while [ "$p" -gt 1 ] && [ "$hops" -lt 64 ]; do
        [ "$p" = "$target" ] && return 0
        p="$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' ')"
        case "$p" in ''|*[!0-9]*) return 1 ;; esac
        hops=$((hops + 1))
    done
    return 1
}

# Emit "KIND PID" for every LIVE orphan of the e2e run whose marker is $1.
# KIND ∈ browser|engine|agent. A browser must carry that run's marker in its
# environment, so an empty $1 finds no browser at all (a lock file from before
# RUN_ID existed). The engine is keyed on the e2e-test workspace's OWN
# engine.pid (so we never touch another workspace's engine). PID≤1 and our own
# shell are always skipped.
_e2e_list_orphans() {
    local run_id="${1:-}" self=$$
    local marker=""
    [ -z "$run_id" ] || marker="LUCIDOS_E2E_RUN_ID=$run_id"
    local tokens
    tokens="$(_e2e_orphan_browser_tokens)"
    local pid command tok

    # Tokens are matched against argv[0], which is read up to the first space, so
    # a browsers path containing whitespace can never match and orphan detection
    # is effectively off. Say so out loud: a silently blind scan lets a new run
    # stack on live orphans, which is the pile-up this lock exists to prevent.
    # Only an operator override of PLAYWRIGHT_BROWSERS_PATH can reach this; the
    # default cache paths carry no spaces.
    while IFS= read -r tok; do
        case "$tok" in
            *[[:space:]]*)
                echo "[e2e-lock] WARNING: browser token '$tok' contains whitespace, so it can never match argv[0]. Orphan browser detection is effectively OFF. Use a PLAYWRIGHT_BROWSERS_PATH without spaces." >&2
                ;;
        esac
    done <<EOF
$tokens
EOF
    _e2e_orphan_ps | while read -r pid command; do
        case "$pid" in ''|*[!0-9]*) continue ;; esac
        [ "$pid" -le 1 ] && continue
        [ "$pid" = "$self" ] && continue
        # Iterate tokens via read (not `for tok in $(...)`) so a browsers-cache
        # path containing whitespace can't word-split the match.
        #
        # Each token is matched against argv[0] ONLY, never the whole command
        # line: a process is a browser child if the BINARY IT RUNS lives under
        # the browsers cache, not if its arguments mention that path. This
        # branch SIGKILLs unconditionally with no RSS threshold, so a full
        # command-line match is especially dangerous here. A Claude Code process
        # carried the engine's THREAD HISTORY inside a ~22 KB
        # --append-system-prompt argument, and on 2026-08-03 the sibling matcher
        # in webkit_reaper.sh killed two sessions that merely discussed these
        # paths.
        #
        # The one Playwright-owned process this deliberately stops matching is
        # the `pw_run.sh` wrapper shell, whose argv[0] is bash and whose path is
        # only argv[1]. That is fine and must not be "fixed" by widening back to
        # the whole command line: the wrapper holds a few MB, not the browser's
        # RSS, and since it runs the browser WITHOUT exec it simply exits once we
        # kill its child. Widening to argv[1] would put every `bash -c` whose
        # argument mentions these paths back in scope.
        local cached=""
        while IFS= read -r tok; do
            [ -z "$tok" ] && continue
            case "${command%% *}" in
                *"$tok"*) cached=1; break ;;
            esac
        done <<EOF
$tokens
EOF
        [ -n "$cached" ] || continue
        # The cache path says only "some Playwright launched this". The marker
        # in the environment is what says THIS run did. See `proc_env_has_entry`.
        if [ -z "$marker" ] || ! proc_env_has_entry "$pid" "$marker"; then
            continue
        fi
        echo "browser $pid"
    done

    # Coding-agent subprocesses the suite's own tests spawned. Two-stage on
    # purpose: argv[0]'s basename narrows the candidates (so we ask the kernel
    # about a handful of pids, not 500), and the CWD decides. See `_e2e_proc_cwd`
    # for why nothing else in the command line may be trusted here.
    #
    # No ppid==1 gate. Both callers hold the lock, so nothing else is legitimately
    # driving this workspace: at teardown the engine has already been stopped, and
    # on the reclaim path the owning run is dead. Requiring re-parenting would
    # also miss an agent whose parent is another leaked agent.
    # Both forms of the workspace root, because the two sides of the comparison
    # are resolved differently: `lsof` reports a cwd with symlinks already
    # resolved, while $E2E_WORKSPACE may be written through one (macOS `/var` is
    # a symlink to `/private/var`, which is where a temp-dir workspace lives).
    # Matching either root means a symlinked path can't silently disarm the scan.
    local ws_raw ws_real agent_names argv0 cwd name
    ws_raw="$(_e2e_workspace_dir)"
    ws_real="$(_e2e_resolved_workspace_dir)"
    agent_names="$(_e2e_orphan_agent_basenames)"
    _e2e_orphan_ps | while read -r pid command; do
        case "$pid" in ''|*[!0-9]*) continue ;; esac
        [ "$pid" -le 1 ] && continue
        [ "$pid" = "$self" ] && continue
        argv0="${command%% *}"
        local matched=""
        while IFS= read -r name; do
            [ -z "$name" ] && continue
            [ "${argv0##*/}" = "$name" ] && { matched=1; break; }
        done <<EOF
$agent_names
EOF
        [ -n "$matched" ] || continue
        cwd="$(_e2e_proc_cwd "$pid")"
        _e2e_path_under "$cwd" "$ws_real" || _e2e_path_under "$cwd" "$ws_raw" || continue
        _e2e_is_ancestor_of_self "$pid" && continue
        echo "agent $pid"
    done

    # e2e-test workspace engine, named by its pidfile only while it holds the
    # workspace's engine lock (ADR 0438).
    local engine_pid
    for engine_pid in $(engine_pids_to_signal "$(_e2e_workspace_dir)"); do
        if [ "$engine_pid" != "$self" ]; then echo "engine $engine_pid"; fi
    done
}

# Deliberate, logged sweep of the "KIND PID" lines from _e2e_list_orphans (read
# on stdin). Browser children: SIGKILL — the owning run is dead, free their RSS
# now (exactly what the webkit reaper does). Engine: SIGUSR1 — the engine ignores
# SIGTERM but exits 0 on SIGUSR1, and its supervisor then stops on that clean
# exit (the same mechanism stop.sh relies on; SIGKILL would just get respawned).
# Every reap prints a line — never a silent kill. Test seam: overridden to a
# no-op to exercise the refuse-on-survive path.
_e2e_reap_orphans() {
    local kind pid
    local agents=""
    while read -r kind pid; do
        [ -z "$pid" ] && continue
        case "$kind" in
            browser)
                kill -KILL "$pid" 2>/dev/null \
                    && echo "[e2e-lock] reaped orphan browser pid=$pid (SIGKILL)" >&2
                ;;
            engine)
                kill -USR1 "$pid" 2>/dev/null \
                    && echo "[e2e-lock] signaled orphan engine pid=$pid to stop (SIGUSR1)" >&2
                ;;
            agent)
                # SIGTERM first: a coding agent owns a git worktree and a child
                # MCP server, and its own handler unwinds both far more tidily
                # than we can. Escalated below rather than trusted, because one
                # that ignores it keeps ~150 MB and a node runtime for the life
                # of the host, which is the pile-up being prevented.
                kill -TERM "$pid" 2>/dev/null \
                    && echo "[e2e-lock] asked orphan agent pid=$pid to stop (SIGTERM)" >&2
                agents="$agents $pid"
                ;;
        esac
    done
    if [ -n "$agents" ]; then
        sleep "${E2E_ORPHAN_AGENT_GRACE_S:-2}"
        for pid in $agents; do
            kill -0 "$pid" 2>/dev/null || continue
            kill -KILL "$pid" 2>/dev/null \
                && echo "[e2e-lock] orphan agent pid=$pid ignored SIGTERM, killed" >&2
        done
    fi
}

# ── sweep_e2e_orphans ───────────────────────────────────────────────────
# Reap whatever this run left behind. Called from the teardown chain AFTER the
# workspace is stopped, so the agents the tests spawned have already lost their
# parent and nothing legitimate is still driving the workspace.
#
# This is the half that makes cleanup UNCONDITIONAL. The reclaim path above only
# ever runs when the NEXT run finds a stale lock, so a run that finished cleanly,
# or one whose successor never came, left its agents alive indefinitely: that is
# exactly how four of them reached 55 minutes on 2026-08-07.
#
# Never fails the caller and never blocks it for long: teardown must not turn a
# green run red, and an orphan that survives is still caught by the reclaim path.
#
# Only THIS run's browsers: the marker is the one `acquire_e2e_lock` exported
# into this shell. A browser any other tool launched is not ours to kill.
sweep_e2e_orphans() {
    local orphans
    orphans="$(_e2e_list_orphans "${LUCIDOS_E2E_RUN_ID:-}" 2>/dev/null)" || return 0
    [ -n "$orphans" ] || return 0
    echo "[e2e-lock] teardown: sweeping processes this run left behind:" >&2
    printf '%s\n' "$orphans" | sed 's/^/[e2e-lock]   orphan: /' >&2
    _e2e_reap_orphans <<EOF
$orphans
EOF
    return 0
}

# ── the lock file ───────────────────────────────────────────────────────

# Read every field of a lock file into the _E2E_LK_* globals. Returns non-zero
# when there is no file to read.
#
# IFS='=' keeps everything after the FIRST '=' in $val, so a worktree path
# containing '=' survives. Every field is cleared first, so a second call over a
# shorter file cannot leave the previous one's values standing.
#
# `|| [ -n "$key" ]` catches a file whose LAST line has no trailing newline:
# `read` returns non-zero there having already filled the variables, so the plain
# form silently drops that line. Our own writer always ends with one, but
# SCRIPT is written last, so a hand-written or truncated lock file
# would lose exactly the field the refusal names.
_e2e_read_lock_file() {
    [ -f "$1" ] || { _e2e_parse_lock_text < /dev/null; return 1; }
    _e2e_parse_lock_text < "$1"
}

# Fill the `_E2E_LK_*` fields from lock text on stdin.
_e2e_parse_lock_text() {
    local key val
    _E2E_LK_PID=""
    _E2E_LK_THREAD=""
    _E2E_LK_WORKTREE=""
    _E2E_LK_STARTED=""
    _E2E_LK_STARTED_EPOCH=""
    _E2E_LK_SCRIPT=""
    _E2E_LK_RUN_ID=""
    _E2E_LK_CHECKOUT=""
    while IFS='=' read -r key val || [ -n "$key" ]; do
        case "$key" in
            CHECKOUT)      _E2E_LK_CHECKOUT="$val" ;;
            PID)           _E2E_LK_PID="$val" ;;
            THREAD_ID)     _E2E_LK_THREAD="$val" ;;
            WORKTREE)      _E2E_LK_WORKTREE="$val" ;;
            STARTED)       _E2E_LK_STARTED="$val" ;;
            STARTED_EPOCH) _E2E_LK_STARTED_EPOCH="$val" ;;
            SCRIPT)        _E2E_LK_SCRIPT="$val" ;;
            RUN_ID)        _E2E_LK_RUN_ID="$val" ;;
        esac
    done
    return 0
}

# The lock file's contents, naming this process. RUN_ID goes before SCRIPT so
# SCRIPT stays last (see the reader above).
_e2e_lock_content() {
    local script_name="$1" run_id="$2"
    printf 'PID=%s\nTHREAD_ID=%s\nWORKTREE=%s\nCHECKOUT=%s\nSTARTED=%s\nSTARTED_EPOCH=%s\nRUN_ID=%s\nSCRIPT=%s\n' \
        "$$" "${LUCIDOS_THREAD_ID:-unknown}" "$PWD" "$_E2E_LOCK_CHECKOUT" \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(date +%s)" "$run_id" "$script_name"
}

# Atomic create-or-fail using noclobber. Returns 0 on success, non-zero if file exists.
_e2e_lock_write() {
    local lock_file="$1" content
    content="$(_e2e_lock_content "$2" "$3")"
    (set -C; printf '%s\n' "$content" > "$lock_file") 2>/dev/null
}

# Replace a stale lock whose contents are still exactly `stale`, as read before
# the orphan sweep. Returns 0 once this run holds the lock.
#
# Two runs can find the same stale lock, so check-and-replace must be one step.
# It runs under an exclusive `flock` on `<lock>.reclaim`: its holder re-reads the
# lock, and replaces it only if it is unchanged. The whole file, not just its
# PID, so a new run that reused the dead PID keeps its lock. The kernel drops
# a flock when its holder dies, so a killed reclaimer leaves nothing to break.
# Perl holds it because macOS ships no `flock` command.
_e2e_reclaim_stale_lock() {
    local lock_file="$1" stale="$2" content
    if ! command -v perl >/dev/null 2>&1; then
        echo "[e2e-lock] ERROR: reclaiming a stale lock needs perl, which is not on PATH." >&2
        echo "[e2e-lock] Install it, or remove $lock_file once no e2e run is live." >&2
        return 1
    fi
    content="$(_e2e_lock_content "$3" "$4")"
    perl -MFcntl=:DEFAULT,:flock -e '
        my ($lock, $stale, $content) = @ARGV;
        open(my $mutex, ">>", "$lock.reclaim") or exit 2;
        flock($mutex, LOCK_EX) or exit 2;
        if (open(my $held, "<", $lock)) {
            my $now = do { local $/; <$held> } // "";
            $now =~ s/\n+\z//;
            exit 1 unless $now eq $stale;
            unlink $lock or exit 1;
        }
        sysopen(my $out, $lock, O_WRONLY | O_CREAT | O_EXCL) or exit 1;
        print $out "$content\n" or exit 1;
        close $out or exit 1;
    ' "$lock_file" "$stale" "$content"
}

# ── announcing a hold (the E2ELock* domain events) ──────────────────────
# See the header. These let a refused run subscribe instead of poll. Every one
# of them is best effort: an e2e run must never go red, and an EXIT trap must
# never stall, because the engine was briefly unreachable.
#
# SYNCHRONOUS FROM THE TRAP, BACKGROUNDED FROM ACQUIRE, and the asymmetry is
# load-bearing rather than a style choice. `release_e2e_lock` runs inside the
# caller's EXIT trap with the lock already gone: nothing there is worth
# protecting, so it emits in the foreground and its bound exists only to stop
# teardown stalling. `acquire_e2e_lock` is the opposite: it returns having TAKEN
# the lock, and both entry points install their teardown only afterwards
# (`scripts/e2e.sh`, `setup_e2e_session`), so every millisecond it blocks widens
# the window in which an interrupt leaves a stale lock nobody releases. That
# window was ~20ms of `kill_orphan_simulator`; a foreground emit against a
# WEDGED engine would have made it 10s (the reclaim path announces twice). So
# acquire's announcements are backgrounded at the call site. The child bounds
# and kills itself exactly as it would in the foreground, so a shell that exits
# first leaves nothing unbounded behind.
#
# ADDRESSED AS OF ACQUIRE TIME, both of them, and this is the second thing about
# them that is load-bearing. `lucidos events emit` writes to the emitting
# subprocess's own $LUCIDOS_WORKSPACE, and the entry scripts REPOINT that
# variable between the two announcements: `acquire_e2e_lock` runs first in
# `setup_e2e_session` / `scripts/e2e.sh` while it still names the caller's
# workspace, then `reset_e2e_database` reaches `setup_postgres`, which does
# `export LUCIDOS_WORKSPACE="$WORKSPACE"` for the e2e-test workspace, into the
# entry script's OWN shell. So the release, emitted from the EXIT trap after
# that (and after `stop_e2e_workspace` has taken that engine down), used to be
# addressed to a dead engine in a workspace nobody watches and whose database
# the next run drops.
#
# That is not ADR 0057's accepted cross-workspace gap, it is the mechanism
# failing in the case that ADR calls the one which already works: a waiter in
# the SAME workspace as the holder was never woken either, and its subscription
# could only end at its own deadline. It showed up as 20 `E2ELockAcquired`
# against 3 `E2ELockReleased` in one workspace on 2026-08-09, the three being
# the only paths that end before `setup_postgres` (two runs that failed in
# seconds, and one reclaim announced from inside `acquire_e2e_lock`).
#
# So the emit environment is captured ONCE, when the lock is taken, and every
# announcement of that hold runs under it. Three states in two variables, and
# each variable means one thing:
#
#   _E2E_LOCK_EMIT_CAPTURED empty  no capture (nobody called the function), so
#                                  the live environment stands, as it always did
#   captured, _E2E_LOCK_EMIT_WS    emit under LUCIDOS_WORKSPACE=<that>
#   captured, WS empty             emit with LUCIDOS_WORKSPACE UNSET
#
# The third state is not the first: the CLI falls back to walking up from the
# working directory when the variable is absent, so a run that had no workspace
# at acquire must still be denied whatever the entry script exported afterwards.
# $_E2E_LOCK_EMIT_CWD is captured for that fallback to resolve the same way at
# both ends.
_E2E_LOCK_EMIT_CAPTURED=""
_E2E_LOCK_EMIT_WS=""
_E2E_LOCK_EMIT_CWD=""

# Capture the environment every announcement of this hold will be emitted under.
# Called at the top of `acquire_e2e_lock`, before either success path announces
# anything, so the reclaim path's release-on-behalf-of-a-dead-owner is covered
# too.
#
# A LUCIDOS_WORKSPACE that is set but EMPTY is recorded as absent, deliberately:
# the CLI reads `env::var(..).ok()`, so it would take `Some("")` for a workspace
# root and resolve `.lucidos/ports` against nothing. There is no state in which
# passing that on is better than falling back to the walk-up.
_e2e_capture_emit_env() {
    _E2E_LOCK_EMIT_WS="${LUCIDOS_WORKSPACE:-}"
    _E2E_LOCK_EMIT_CWD="$PWD"
    _E2E_LOCK_EMIT_CAPTURED=1
}

# Escape a string for embedding in a JSON string literal: backslash and double
# quote, plus control characters dropped (a JSON string may not carry them raw).
#
# Needed here where `release_events.sh` gets away without it: that library embeds
# fixed step ids and N.N.N versions, while WORKTREE is `$PWD` at acquire time and
# is therefore arbitrary. Backslash is escaped before quote, so an escaped quote
# is not re-escaped.
_e2e_json_escape() {
    printf '%s' "$1" | tr -d '[:cntrl:]' | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

# The JSON both lock events share: which entry point, which thread, which
# worktree. $4 is a pre-built fragment of per-event fields, each leading with a
# comma, or empty.
_e2e_lock_event_payload() {
    local script="$1" thread="$2" worktree="$3" extra="$4"
    printf '{"script":"%s","thread_id":"%s","worktree":"%s"%s}' \
        "$(_e2e_json_escape "$script")" \
        "$(_e2e_json_escape "$thread")" \
        "$(_e2e_json_escape "$worktree")" \
        "$extra"
}

# Whole seconds a hold lasted, or EMPTY when it cannot be known: a lock file
# written before STARTED_EPOCH existed, a value that is not a plain number, or a
# clock that went backwards. Empty means the caller omits the field rather than
# emitting `"held_secs":` with nothing after it, which would be invalid JSON.
#
# ALWAYS exits 0, including on every one of those. Callers read it through a
# command substitution in an EXIT trap under `set -e`, where a non-zero exit
# would take the teardown with it.
_e2e_lock_held_secs() {
    local started="$1" now
    case "$started" in ''|*[!0-9]*) return 0 ;; esac
    # Digits alone are not enough: bash's `[` errors with "integer expression
    # expected" on a value outside intmax, and that line would surface mid
    # teardown over a lock file we have already decided we cannot read. 11
    # digits reaches the year 5138.
    [ "${#started}" -le 11 ] || return 0
    now="$(date +%s)"
    [ "$now" -ge "$started" ] || return 0
    printf '%s' "$(( now - started ))"
}

# Run one `lucidos` subcommand, bounded and best effort. Always returns 0, and
# never lets the caller see the CLI's own exit status: every call site here is
# an aside to an e2e run, and none of them is a reason for one to go red.
#
# `$1` names the call for the abandoned-after-timeout line; the rest is the
# CLI's argv.
#
# The guard is $E2E_LOCK_DIR_OVERRIDE. This library's own suite exports it for
# the whole file to sandbox the lock path (scripts/lib/e2e_lock_test.sh), and
# nothing else sets it, so keying on it is what stops a unit-test run from
# reaching the developer's live workspace, whether by writing an E2ELock* event
# or by standing a real subscription down. The suite's emit cases drop it inside
# a subshell and stay sandboxed through $E2E_WORKSPACE, which it pins for the
# same reason.
#
# Bounded in the shell rather than left to the CLI's own 30s reqwest default
# (crates/lucidos-cli/src/http.rs): one caller runs inside an EXIT trap, where
# half a minute of teardown stall is not acceptable, and that default does not
# cover a `lucidos` wedged before its HTTP client exists. macOS ships no
# `timeout` binary, hence the tick loop.
#
# The call runs under the environment `_e2e_capture_emit_env` recorded when the
# lock was taken, so a hold's release lands in the same event store as its
# acquire, and a stand-down reaches the thread's own workspace rather than the
# e2e one. See that function and the section header for what repoints
# $LUCIDOS_WORKSPACE in between. `exec` is the subshell's last act on purpose:
# it replaces the subshell rather than forking under it, so `$!` still names the
# CLI itself and the deadline below still bounds the thing that can hang. With
# no capture (a caller that set E2E_LOCK_OWNED by hand, which only the suite
# does) it runs under the live environment exactly as it always did.
_e2e_run_lucidos_bounded() {
    local label="$1"
    shift
    [ -z "${E2E_LOCK_DIR_OVERRIDE:-}" ] || return 0
    command -v lucidos >/dev/null 2>&1 || return 0

    local timeout_s="${E2E_LOCK_EMIT_TIMEOUT_S:-5}"
    case "$timeout_s" in ''|*[!0-9]*) timeout_s=5 ;; esac

    # Applied through `env` rather than by exporting into the subshell, so this
    # function modifies no variable anybody else reads. The three states are the
    # ones `_e2e_capture_emit_env` documents; `env` with no argument of its own
    # is the no-capture case and changes nothing.
    local -a call_env=(env)
    if [ -n "$_E2E_LOCK_EMIT_CAPTURED" ]; then
        if [ -n "$_E2E_LOCK_EMIT_WS" ]; then
            call_env+=("LUCIDOS_WORKSPACE=$_E2E_LOCK_EMIT_WS")
        else
            call_env+=(-u LUCIDOS_WORKSPACE)
        fi
    fi
    (
        [ -z "$_E2E_LOCK_EMIT_CWD" ] || cd "$_E2E_LOCK_EMIT_CWD" 2>/dev/null || :
        exec "${call_env[@]}" lucidos "$@"
    ) >/dev/null 2>&1 &
    local pid=$!
    # A WALL-CLOCK deadline, not a tick count. Counting `sleep 0.1` iterations
    # bounds the number of naps, not the elapsed time: each one costs a fork,
    # ~0.25s on a busy Mac rather than 0.10s, so a 5s "bound" ran 12s and drifted
    # furthest exactly when the host is loaded, which is when an e2e teardown
    # happens. `SECONDS` is a bash builtin, so reading it costs no fork of its
    # own (unlike the `date` in the orphan reap loop above). Its 1s granularity
    # makes the true ceiling `timeout_s` plus one poll, and the floor
    # `timeout_s - 1`, which at the 5s default is nowhere near a healthy call
    # against a local engine (~0.2s).
    local deadline=$(( SECONDS + timeout_s ))
    while [ "$SECONDS" -lt "$deadline" ] && kill -0 "$pid" 2>/dev/null; do
        sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then
        # Only ever the child backgrounded just above, so the
        # never-signal-an-ancestor rule (ADR 0025) cannot be reached from here.
        kill -KILL "$pid" 2>/dev/null || :
        echo "[e2e-lock] $label exceeded ${timeout_s}s and was abandoned" >&2
    fi
    wait "$pid" 2>/dev/null || :
    return 0
}

# Emit one lock event, bounded and best effort. Always returns 0.
_e2e_emit_lock_event() {
    local event="$1" summary="$2" payload="$3"
    _e2e_run_lucidos_bounded "$event emit" \
        events emit "$event" --summary "$summary" --payload "$payload"
}

# ── standing down the watch this hold just answered ─────────────────────
# The other half of the loop the announcements open, and the half that was
# missing until 2026-08-10.
#
# A run that LOST the lock subscribes to E2ELockReleased and ends its turn. When
# that same thread later WINS the lock, its watch has been answered: you cannot
# hold the lock and still need to be told it is free. Nothing said so, so the
# subscription stayed armed and eventually fired on an unrelated release.
#
# That is not hypothetical and it is what this exists for. On 2026-08-09 a
# thread subscribed at 18:31, took the lock itself seven minutes later and took
# it eight more times over the next half hour, had its change applied at 19:14,
# and was woken at 21:21 by the stale subscription: a seven-minute turn that
# re-ran a spec and re-hardened a branch whose diff with main was empty. In
# between, the thread read "Waiting" in the UI for two hours after its work was
# done. This stands such a watch down at the one moment the answer is a fact
# rather than a judgment.
#
# ONLY E2ELockReleased, which is why `--on` exists rather than `--all`. A thread
# may legitimately be waiting on something else while it runs e2e (a release
# build, a sibling thread), and ending a watch nobody asked about is precisely
# the harm ADR 0052 names. Every other way the answer can arrive is still the
# model's to notice.
#
# Refused when nothing was subscribed, which is the ordinary case: most runs
# never lost the lock. The output and the status are both discarded, so that
# refusal costs nothing and says nothing.
_e2e_stand_down_lock_waits() {
    # No thread, no subscription. A human running e2e from a terminal has no
    # $LUCIDOS_THREAD_ID, and the CLI would refuse for exactly that reason; not
    # spawning the process at all is the same answer without the fork.
    [ -n "${LUCIDOS_THREAD_ID:-}" ] || return 0
    _e2e_run_lucidos_bounded "E2ELockReleased stand-down" \
        event-waits cancel --on E2ELockReleased
}

# A hold has started. `$2` is true when this run took the lock over from a dead
# owner rather than finding it free.
#
# $E2E_LOCK_PROJECTS, when the entry script set it, names the Playwright
# projects the hold will run, comma-separated. It goes in the summary as well as
# the payload, because a memory snapshot log keyed on these events prints the
# summary: it is how a WebKit hold reads apart from a Chromium one.
_e2e_announce_lock_acquired() {
    local script="$1" reclaimed="$2" projects="${E2E_LOCK_PROJECTS:-}"
    local summary="e2e lock acquired by $script" extra=",\"reclaimed\":$reclaimed"
    if [ -n "$projects" ]; then
        summary="$summary (projects: $projects)"
        extra="$extra,\"projects\":\"$(_e2e_json_escape "$projects")\""
    fi
    if [ "$reclaimed" = true ]; then
        summary="$summary (reclaimed from a dead owner)"
    fi
    _e2e_emit_lock_event E2ELockAcquired "$summary" \
        "$(_e2e_lock_event_payload "$script" "${LUCIDOS_THREAD_ID:-unknown}" \
            "$PWD" "$extra")"
}

# A hold has ended, and this is the event a blocked run waits on.
#
# `outcome` is `released` (the owner's own EXIT trap) or `reclaimed` (a dead
# owner's lock taken over by a later run). A waiter cares about both: it is
# blocked on the hold, and a hold whose owner died is over just as finally.
# Every argument describes the hold that ENDED, which on the reclaim path is the
# dead owner's rather than the caller's.
_e2e_announce_lock_released() {
    local script="${1:-unknown}" thread="${2:-unknown}" worktree="${3:-unknown}"
    local started_epoch="$4" outcome="$5"
    local held extra summary
    held="$(_e2e_lock_held_secs "$started_epoch")"
    extra=",\"outcome\":\"$outcome\""
    summary="e2e lock $outcome by $script"
    if [ -n "$held" ]; then
        extra="$extra,\"held_secs\":$held"
        summary="$summary after ${held}s"
    fi
    _e2e_emit_lock_event E2ELockReleased "$summary" \
        "$(_e2e_lock_event_payload "$script" "$thread" "$worktree" "$extra")"
}

# Let the announcement `acquire_e2e_lock` backgrounded finish before this run
# announces anything else, so the two cannot be persisted out of order.
#
# Without it a short-lived run can emit `E2ELockReleased` (synchronous) before
# its own `E2ELockAcquired` (backgrounded) has landed, and anyone replaying the
# timeline reads a lock that was released and then taken and never given back.
# The wake path does not care (a waiter watches only for a release), but a
# timeline that lies is the entire reason the acquire event exists at all.
#
# Blocking HERE is fine and blocking in acquire was not: this runs inside the
# caller's EXIT trap with the lock already gone. Bounded by that child's own
# per-call deadlines (it runs two or three of them, each capped by
# $E2E_LOCK_EMIT_TIMEOUT_S, and only a wedged engine gets anywhere near that),
# and `wait` names one pid rather than taking every background job
# of the entry script, which would otherwise sit on the webkit reaper and the
# host-load sampler until the run ended.
_e2e_await_acquire_announcement() {
    [ -n "${E2E_LOCK_ANNOUNCE_PID:-}" ] || return 0
    local pid="$E2E_LOCK_ANNOUNCE_PID"
    E2E_LOCK_ANNOUNCE_PID=""
    # Already reaped (the test suite waits on its own children) reports "not a
    # child of this shell", which is a success for our purposes: it is done.
    wait "$pid" 2>/dev/null || :
    return 0
}

# acquire_e2e_lock <script-name>
# Take the lock of $E2E_WORKSPACE as this hold's own. Returns 0 on success,
# $E2E_LOCK_BUSY_EXIT when a live run holds it, 1 on a lock write failure,
# and 2 when a dead run's orphans would not clear.
acquire_e2e_lock() {
    # Before anything can be announced, and before the caller's own setup gets a
    # chance to repoint $LUCIDOS_WORKSPACE at the e2e workspace. Every
    # announcement of the hold this call is about to take, including the release
    # its EXIT trap emits an hour later, is addressed from here.
    _e2e_capture_emit_env
    _e2e_take_lock_file "$(_e2e_lock_path)" "${1:-e2e}" "$(_e2e_new_run_id)" own
}

# _e2e_take_lock_file <lock-file> <script-name> <run-id> <own|companion>
# `own` makes the lock this hold's: its run marker is exported (only once the
# lock file names it, so every browser the hold launches is findable by its
# sweep), and the hold is announced. `companion` takes another slot's lock
# silently, for an exclusive hold. A set $E2E_LOCK_QUIET skips the refusal
# block, so a caller can try the next slot. Returns as acquire_e2e_lock.
_e2e_take_lock_file() {
    local lock_file="$1" script_name="$2" run_id="$3" role="$4"

    # Retry once if a holder may have released the lock after our failed write.
    local attempt write_status
    for attempt in 1 2; do
        write_status=0
        _e2e_lock_write "$lock_file" "$script_name" "$run_id" || write_status=$?
        if [ "$write_status" -eq 0 ] || [ -f "$lock_file" ]; then
            break
        fi
        if [ "$attempt" -eq 2 ]; then
            echo "ERROR: cannot write the e2e lock in ${lock_file%/*}." >&2
            return 1
        fi
    done

    if [ "$write_status" -eq 0 ]; then
        if [ "$role" = companion ]; then
            E2E_LOCK_COMPANIONS+=("$lock_file")
            return 0
        fi
        E2E_LOCK_OWNED="$lock_file"
        _e2e_export_run_id "$run_id"
        # Backgrounded: the lock is now HELD and the caller has not armed its
        # teardown yet. See the section header above. The pid is kept so the
        # release can order itself after this, rather than racing it.
        #
        # One child running both in sequence, so the stand-down cannot outlive
        # the acquire it belongs to and the release still has one pid to wait
        # on. The stand-down goes FIRST, on both acquire paths, because the
        # watch is answered the instant the lock file is written rather than
        # when anything is announced. It is only on the reclaim path below that
        # the order can change an outcome, and there it is load-bearing.
        {
            _e2e_stand_down_lock_waits
            _e2e_announce_lock_acquired "$script_name" false
        } &
        E2E_LOCK_ANNOUNCE_PID=$!
        return 0
    fi

    # File exists: read it ONCE. The stale decision and the snapshot the reclaim
    # compares must come from the same contents, or a lock taken in between gets
    # replaced. A holder that released since the write above leaves every field
    # empty, which is not stale and falls through to the refusal.
    local existing_raw
    existing_raw="$(cat "$lock_file" 2>/dev/null)" || :
    _e2e_parse_lock_text <<< "$existing_raw"
    local existing_pid="$_E2E_LK_PID" existing_thread="$_E2E_LK_THREAD"
    local existing_wt="$_E2E_LK_WORKTREE" existing_started="$_E2E_LK_STARTED"
    local existing_started_epoch="$_E2E_LK_STARTED_EPOCH"
    local existing_script="$_E2E_LK_SCRIPT" existing_run_id="$_E2E_LK_RUN_ID"

    # Stale (dead PID) — but a dead run can leave ORPHANED e2e processes alive.
    # Sweep them before reclaiming; refuse if the sweep can't clear them. (State 4.)
    # Browsers are the DEAD run's only, by the marker its lock file recorded.
    if [ -n "$existing_pid" ] && ! kill -0 "$existing_pid" 2>/dev/null; then
        local orphans
        orphans="$(_e2e_list_orphans "$existing_run_id")"
        if [ -n "$orphans" ]; then
            echo "[e2e-lock] stale lock (owner PID $existing_pid is dead) but the prior" >&2
            echo "[e2e-lock] run left orphaned e2e processes still alive — sweeping before" >&2
            echo "[e2e-lock] reclaim (blindly reclaiming would stack a fresh run on top):" >&2
            printf '%s\n' "$orphans" | sed 's/^/[e2e-lock]   orphan: /' >&2
            _e2e_reap_orphans <<EOF
$orphans
EOF
            # Poll until the sweep clears them. Browser SIGKILL is near-instant;
            # an agent gets a SIGTERM grace before its SIGKILL; the engine's
            # SIGUSR1 graceful shutdown can take up to its ~10s budget.
            local timeout_s="${E2E_ORPHAN_REAP_TIMEOUT_S:-15}"
            case "$timeout_s" in ''|*[!0-9]*) timeout_s=15 ;; esac
            local deadline=$(( $(date +%s) + timeout_s ))
            while [ "$(date +%s)" -lt "$deadline" ]; do
                orphans="$(_e2e_list_orphans "$existing_run_id")"
                [ -z "$orphans" ] && break
                sleep 0.5
            done
            if [ -n "$orphans" ]; then
                local ws
                ws="$(_e2e_workspace_dir)"
                echo "" >&2
                echo "ERROR: a prior e2e run died and left orphaned processes that the" >&2
                echo "automatic sweep could not stop within ${timeout_s}s:" >&2
                printf '%s\n' "$orphans" | sed 's/^/  /' >&2
                echo "" >&2
                echo "Reclaiming the lock now would stack a fresh run on top of them and" >&2
                echo "exhaust host memory (3 nightly pile-ups hit 23.5 GB + 14 GB swap on" >&2
                echo "2026-06-21). Refusing to start." >&2
                echo "" >&2
                echo "Clean up the listed PIDs, then re-run. The e2e-test workspace can be" >&2
                echo "stopped with:" >&2
                echo "  ${_E2E_LOCK_LIB_DIR%/lib}/stop.sh -w \"$ws\"" >&2
                echo "and any leftover browser or coding-agent PIDs with: kill -KILL <pid>" >&2
                echo "" >&2
                echo "Lock file: $lock_file" >&2
                return 2
            fi
            echo "[e2e-lock] orphans reaped — reclaiming the stale lock" >&2
        fi
        if _e2e_reclaim_stale_lock "$lock_file" "$existing_raw" "$script_name" "$run_id"; then
            if [ "$role" = companion ]; then
                # The dead owner's hold is over all the same, so a waiter on it
                # still hears so. This hold's own lock announces the acquire.
                E2E_LOCK_COMPANIONS+=("$lock_file")
                _e2e_announce_lock_released "${existing_script:-unknown}" \
                    "${existing_thread:-unknown}" "${existing_wt:-unknown}" \
                    "$existing_started_epoch" reclaimed &
                return 0
            fi
            E2E_LOCK_OWNED="$lock_file"
            _e2e_export_run_id "$run_id"
            # The dead owner's hold is over, and a waiter blocked on that hold
            # is blocked on exactly this. Announced AFTER the new lock file is
            # written, so a waiter that wakes and retries reads the true state
            # (held by us) rather than a gap that is about to close.
            #
            # Backgrounded, both of them, for the reason in the section header:
            # we are holding the lock with no teardown armed. This is the path
            # that made it matter, since it announces twice.
            # ONE background child running both in sequence, not two racing
            # children: the dead owner's release must be persisted before this
            # run's acquire, or the timeline shows the lock taken and then
            # released by someone else.
            {
                # BEFORE the release, and that ordering is the point on this
                # path. We hold the lock, so a watch of ours for its release is
                # already answered; the release this child is about to announce
                # on the dead owner's behalf is an E2ELockReleased, and a watch
                # still live when it lands matches it and wakes us onto a lock
                # we are holding. Standing down first is what makes the reclaim
                # unable to wake its own reclaimer.
                _e2e_stand_down_lock_waits
                _e2e_announce_lock_released "${existing_script:-unknown}" \
                    "${existing_thread:-unknown}" "${existing_wt:-unknown}" \
                    "$existing_started_epoch" reclaimed
                _e2e_announce_lock_acquired "$script_name" true
            } &
            E2E_LOCK_ANNOUNCE_PID=$!
            return 0
        fi
        # Another run won the reclaim. Name it, not the dead owner, so the
        # refusal and its cross-workspace note describe the live hold.
        _e2e_read_lock_file "$lock_file" || :
        existing_pid="$_E2E_LK_PID" existing_thread="$_E2E_LK_THREAD"
        existing_wt="$_E2E_LK_WORKTREE" existing_started="$_E2E_LK_STARTED"
        existing_script="$_E2E_LK_SCRIPT"
    fi

    [ -z "${E2E_LOCK_QUIET:-}" ] || return "$E2E_LOCK_BUSY_EXIT"
    echo ""
    echo "ERROR: $E2E_LOCK_HELD_MESSAGE"
    echo "  Owner:    PID ${existing_pid:-unknown} (script: ${existing_script:-unknown})"
    echo "  Thread:   ${existing_thread:-unknown}"
    echo "  Worktree: ${existing_wt:-unknown}"
    echo "  Started:  ${existing_started:-unknown}"
    echo ""
    echo "Concurrent e2e runs race on Playwright browser processes: two sessions on"
    echo "a 32 GB Mac OOM'd the system on 2026-04-19."
    echo ""
    echo "Do NOT wait for the lock: no event wait, no sleep, no retry loop."
    echo "  - A committed selection: rerun it on GitHub with --github."
    echo "  - Otherwise give up. Rely on the other tests and the main check, which"
    echo "    runs every spec after landing, and report that this spec did not run."
    echo "Full rule: .claude/skills/e2e-lock-busy/SKILL.md"
    echo ""
    echo "Lock file: $lock_file"
    return "$E2E_LOCK_BUSY_EXIT"
}

# acquire_e2e_slots <script-name> <shared|exclusive>
# Take e2e slots for a local run, and point $E2E_WORKSPACE at the one it runs
# in. `shared` takes the first free slot. `exclusive` runs in slot 1 and holds
# every other slot's lock beside its own. Returns as acquire_e2e_lock.
acquire_e2e_slots() {
    local script_name="$1" kind="$2" ws rc=0 run_id
    e2e_root_fits_socket || return 1
    e2e_root_writable || return 1

    local -a slots=()
    while IFS= read -r ws; do slots+=("$ws"); done < <(e2e_slot_workspaces)
    _e2e_capture_emit_env
    run_id="$(_e2e_new_run_id)"

    if [ "$kind" = exclusive ]; then
        # The other slots first, so a refusal leaves nothing announced.
        for ws in "${slots[@]:1}"; do
            _e2e_take_slot_lock "$ws" "$script_name" "$run_id" companion || {
                rc=$?
                _e2e_release_companions
                return "$rc"
            }
        done
        export E2E_WORKSPACE="${slots[0]}"
        _e2e_take_lock_file "$(_e2e_lock_path)" "$script_name" "$run_id" own || {
            rc=$?
            _e2e_release_companions
            return "$rc"
        }
        return 0
    fi

    local same_checkout
    same_checkout="$(_e2e_slot_held_by_this_checkout "${slots[@]}")"
    if [ -n "$same_checkout" ]; then
        echo ""
        echo "ERROR: $E2E_LOCK_HELD_MESSAGE"
        echo "  This checkout already runs e2e in $same_checkout."
        echo "  A second run here would share its dist/ and test-results/."
        echo "  Do not wait for it: rely on that run, or run from another worktree."
        return "$E2E_LOCK_BUSY_EXIT"
    fi
    local last=$(( ${#slots[@]} - 1 )) i
    for i in "${!slots[@]}"; do
        rc=0
        if [ "$i" -lt "$last" ]; then
            E2E_LOCK_QUIET=1 _e2e_take_slot_lock "${slots[$i]}" "$script_name" "$run_id" own || rc=$?
        else
            _e2e_take_slot_lock "${slots[$i]}" "$script_name" "$run_id" own || rc=$?
        fi
        if [ "$rc" -eq 0 ]; then
            export E2E_WORKSPACE="${slots[$i]}"
            [ "$i" -eq 0 ] || echo "[e2e-lock] running in e2e slot $((i + 1)): $E2E_WORKSPACE"
            return 0
        fi
        # Stop on write errors and when orphan cleanup fails.
        [ "$rc" -eq "$E2E_LOCK_BUSY_EXIT" ] || return "$rc"
    done
    echo "[e2e-lock] every e2e slot is taken."
    return "$E2E_LOCK_BUSY_EXIT"
}

# _e2e_take_slot_lock <workspace> <script-name> <run-id> <own|companion>
# _e2e_take_lock_file for another slot. The orphan sweep reads $E2E_WORKSPACE,
# so it is scoped to that slot for the call.
_e2e_take_slot_lock() {
    local E2E_WORKSPACE="$1"
    _e2e_take_lock_file "$(_e2e_lock_path)" "$2" "$3" "$4"
}

# _e2e_slot_held_by_this_checkout <workspace>...: the first slot a live run
# from this checkout holds, or nothing.
_e2e_slot_held_by_this_checkout() {
    local E2E_WORKSPACE
    for E2E_WORKSPACE in "$@"; do
        _e2e_read_lock_file "$(_e2e_lock_path)" || continue
        if [ -z "$_E2E_LK_PID" ] || ! kill -0 "$_E2E_LK_PID" 2>/dev/null; then continue; fi
        if [ -n "$_E2E_LK_CHECKOUT" ] && [ "$_E2E_LK_CHECKOUT" = "$_E2E_LOCK_CHECKOUT" ]; then
            printf '%s\n' "$E2E_WORKSPACE"
            return 0
        fi
    done
}

# Remove every companion lock this shell still holds, silently. A companion
# another PID holds now is left alone, the rule release_e2e_lock keeps.
_e2e_release_companions() {
    local lock
    for lock in ${E2E_LOCK_COMPANIONS[@]+"${E2E_LOCK_COMPANIONS[@]}"}; do
        _e2e_read_lock_file "$lock" || continue
        if [ -n "$_E2E_LK_PID" ] && [ "$_E2E_LK_PID" != "$$" ]; then
            continue
        fi
        rm -f "$lock" || echo "[e2e-lock] WARNING: could not remove $lock, so that slot is STILL HELD." >&2
    done
    E2E_LOCK_COMPANIONS=()
}

# release_e2e_lock: only removes the lock if we own it. Safe in EXIT traps.
#
# The E2ELockReleased emit comes AFTER the file is gone. A waiter woken by it
# retries at once, so waking one to find the lock still held would spend a
# turn on nothing.
release_e2e_lock() {
    # The other slots first, so a waiter woken by the release below finds
    # every slot free.
    _e2e_release_companions
    local owned="${E2E_LOCK_OWNED:-}"
    # Cleared up front: this shell is done with the lock either way, and the
    # early returns below would otherwise each have to remember to clear it.
    E2E_LOCK_OWNED=""
    [ -n "$owned" ] || return 0
    [ -f "$owned" ] || return 0
    # `|| :` because a bare non-zero call takes `set -e` with it, and this runs
    # inside an EXIT trap where that truncates the rest of teardown.
    _e2e_read_lock_file "$owned" || :

    # "Only if we own it" used to mean only that this shell had set
    # E2E_LOCK_OWNED, so a lock some other run had legitimately reclaimed (our
    # pid unreachable to its `kill -0`, e.g. a different user on the host) was
    # deleted out from under it on our way past. Skip ONLY on positive evidence
    # of another owner: an absent or unreadable pid still gets removed, because
    # a lock file nobody will ever clean up wedges every future run, which is
    # the worse of the two failures.
    if [ -n "$_E2E_LK_PID" ] && [ "$_E2E_LK_PID" != "$$" ]; then
        echo "[e2e-lock] not releasing $owned: it is held by PID $_E2E_LK_PID now, not us ($$)" >&2
        return 0
    fi

    local script="${_E2E_LK_SCRIPT:-unknown}" thread="${_E2E_LK_THREAD:-unknown}"
    local worktree="${_E2E_LK_WORKTREE:-unknown}"
    local started_epoch="$_E2E_LK_STARTED_EPOCH"

    # The announcement is conditional on the removal actually happening. `rm -f`
    # is silent about a missing file but NOT about a permission or filesystem
    # error, and announcing through one would wake every waiter onto a lock that
    # is still held: they retry, are refused, and each spends a turn on a
    # release that never happened. Tested in a
    # condition rather than run bare for the reason the read above is: this is an
    # EXIT trap under `set -e`.
    #
    # The reclaim path needs no equivalent, because its `rm` is followed by a
    # noclobber `_e2e_lock_write` that fails in exactly the same case, and its
    # announcement is already gated on that write succeeding.
    if ! rm -f "$owned"; then
        echo "[e2e-lock] WARNING: could not remove $owned, so the lock is STILL HELD." >&2
        echo "[e2e-lock] Not announcing a release: a waiter woken by it would find" >&2
        echo "[e2e-lock] the lock taken and would have burned a subscription." >&2
        return 0
    fi
    _e2e_await_acquire_announcement
    _e2e_announce_lock_released "$script" "$thread" "$worktree" \
        "$started_epoch" released
}
