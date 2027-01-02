# shellcheck shell=bash
# The functions behind scripts/codegen.sh, sourced so codegen_test.sh can drive
# them on a scratch repository. Generated files are build outputs
# (docs/plans/2026-10-12-generated-files-become-build-outputs.md).
#
# The Rust step is keyed by a *codegen fingerprint*: a hash of the blob ids of
# every codegen input. A hit copies the outputs from the *codegen cache*, which
# lives in the git common dir, so the main checkout and every worktree share it.
# A miss renders the engine through `lucidos-codegen` or its ignored writer
# test. Then the built CLI or its writer test supplies the CLI command tree
# for composition into the agent surface.

# The renderer, its local Rust dependencies and other inputs, plus the
# lockfile and the toolchain. The core source holds the wire declarations the
# reader crate parses from disk, and the compiled catalogs, constants and
# fixtures.
CODEGEN_INPUT_ROOTS=(
    .cargo/config.toml
    Cargo.lock
    Cargo.toml
    rust-toolchain.toml
    scripts/codegen.sh
    scripts/lib/codegen.sh
    scripts/lib/codegen_blocks.py
    packages/lucidos-sdk/src/index.ts
    crates/lucidos-agent-claude-code
    crates/lucidos-agent-codex
    crates/lucidos-agent-copilot
    crates/lucidos-agent-loop
    crates/lucidos-agent-pi
    crates/lucidos-agent-runtime
    crates/lucidos-agent-sandbox
    crates/lucidos-agent-session
    crates/lucidos-api
    crates/lucidos-api-diagnostics
    crates/lucidos-api-proxy
    crates/lucidos-api-threads
    crates/lucidos-build-slot
    crates/lucidos-capabilities
    crates/lucidos-chat
    crates/lucidos-claude-code-managed
    crates/lucidos-content
    crates/lucidos-core/Cargo.toml
    crates/lucidos-core/src
    crates/lucidos-diagnostic-log
    crates/lucidos-diagnostic-log-macros
    crates/lucidos-engine
    crates/lucidos-engine-bin
    crates/lucidos-engine-boot
    crates/lucidos-event-wait
    crates/lucidos-events
    crates/lucidos-git
    crates/lucidos-guard
    crates/lucidos-landing
    crates/lucidos-llm
    crates/lucidos-llm-providers
    crates/lucidos-mcp
    crates/lucidos-memory
    crates/lucidos-runtime
    crates/lucidos-scheduler
    crates/lucidos-snapshot
    crates/lucidos-store/Cargo.toml
    crates/lucidos-store/build.rs
    crates/lucidos-store/src
    crates/lucidos-tools
    crates/lucidos-voice
    crates/lucidos-cli
    crates/lucidos-installs
    crates/lucidos-update-channel
    crates/lucidos-wire-codegen
    crates/lucidos-engine-socket
    crates/lucidos-event-hooks
    crates/lucidos-file-backup-exclusion
    crates/lucidos-frame-capability
    crates/lucidos-gateway-constants
    crates/lucidos-gateway-stamp
    crates/lucidos-home
    crates/lucidos-local-token
    crates/lucidos-loopback-ca
    crates/lucidos-loopback-listener
    crates/lucidos-owner-lock
    crates/lucidos-pg-url
    crates/lucidos-pi-tools
    crates/lucidos-secret-store
    crates/lucidos-source-store
    crates/lucidos-stray-signal
    crates/lucidos-tailscale
    crates/lucidos-turn-markers
    crates/vendor
)

# The packages the renderers compile: the `lucidos-codegen` bin and the writer
# tests behind each fallback. Every workspace crate they depend on needs an
# entry in CODEGEN_INPUT_ROOTS (`codegen_uncovered_crates`).
CODEGEN_RENDERER_PACKAGES=(lucidos-engine-bin lucidos-engine-boot lucidos-cli)

# Files the engine embeds that no renderer reads, so a change to one is no
# reason to render again. Keeping them out is what lets a frontend-only change
# stay a cache hit. A path here must never feed a generated file.
CODEGEN_COMPILE_ONLY=(
    system-knowhow/git-hosts.json
    crates/crate-tiers.tsv
    crates/engine_crate_paths.rs
    crates/lucidos-store/migrations
    crates/lucidos-store/tests/fixtures/seed_open_card.sql
    eval/command-guard/cases.toml
    crates/lucidos-app/VERSION
    .gitattributes
    scripts/lib/merge_drivers.sh
    crates/lucidos-app/src/utils/dataPathPrefixes.ts
    .agents/skills/lucidos-cli/SKILL.md
    CHANGELOG.md
    RELEASE
    release-notices.toml
    crates/lucidos-app/public/
    crates/lucidos-app/src/assets/fonts/
    crates/lucidos-app/src/styles/global/
    .agents/skills/run-e2e/SKILL.md
    .agents/skills/run-tests/SKILL.md
    .agents/skills/update-lucidos-models/estimate_rungs.py
    crates/lucidos-app/dev-build-watch.mjs
    crates/lucidos-app/e2e/fake-claude-code/claude.mjs
    crates/lucidos-app/e2e/themes/
    crates/lucidos-app/src/components/settings/LocaleSection.tsx
    crates/lucidos-app/src/store/actions/entityReferences.ts
    crates/lucidos-wire
)

# Wire-step inputs: the reader crate and every Rust file it parses from disk,
# plus the lockfile, toolchain and codegen scripts. Editing a wire-only input
# misses only the wire step (sub-second), never the engine step.
CODEGEN_WIRE_INPUT_ROOTS=(
    .cargo/config.toml
    Cargo.lock
    Cargo.toml
    rust-toolchain.toml
    scripts/codegen.sh
    scripts/lib/codegen.sh
    crates/lucidos-wire
    crates/lucidos-wire-codegen
    crates/lucidos-events/src/engine/thread_events
    crates/lucidos-events/src/core/apps.rs
    crates/lucidos-events/src/core/codegen.rs
    crates/lucidos-events/src/core/coding_agent.rs
    crates/lucidos-events/src/core/event_hooks.rs
    crates/lucidos-events/src/core/event_subscription/mod.rs
    crates/lucidos-events/src/core/grants.rs
    crates/lucidos-events/src/core/store/mod.rs
    crates/lucidos-events/src/llm/api_usage.rs
    crates/lucidos-events/src/llm/billing_provider.rs
    crates/lucidos-events/src/llm/cache_lifetime.rs
    crates/lucidos-events/src/llm/call_trace.rs
    crates/lucidos-events/src/llm/intelligence_rungs.rs
    crates/lucidos-events/src/llm/provider.rs
    crates/lucidos-events/src/llm/spend_cap.rs
    crates/lucidos-capabilities/src/provider.rs
)

# How many renderings each step cache keeps, newest first.
CODEGEN_CACHE_KEEP=32

# One file each step writes, so their presence means a checkout has its
# generated files. `codegen_sentinel_is_rendered` in the engine-boot crate
# pins CODEGEN_SENTINEL to `render_all`.
CODEGEN_WIRE_SENTINEL=crates/lucidos-app/src/generated/thread-event-wire.ts
CODEGEN_SENTINEL=crates/lucidos-app/src/generated/thread-lifecycle.ts
CODEGEN_BLOCKS=.codegen/knowhow-blocks.json

codegen_log() { echo "codegen: $*" >&2; }

# The fingerprint of one codegen step (`wire` or `engine`) for <root>'s working
# tree, or of <rev> when given. Neither needs a checkout: a commit is read from
# its tree, and the working tree from the index plus every changed or untracked
# file.
codegen_step_fingerprint() { # <root> <step> [rev]
    local root=$1 step=$2 rev=${3:-}
    local -a roots=()
    case "$step" in
        wire) roots=("${CODEGEN_WIRE_INPUT_ROOTS[@]}") ;;
        engine) roots=("${CODEGEN_INPUT_ROOTS[@]}") ;;
        *) codegen_log "unknown step: $step (expected wire or engine)"; return 2 ;;
    esac
    {
        if [ -n "$rev" ]; then
            git -C "$root" ls-tree -r "$rev" -- "${roots[@]}" |
                awk -F'\t' '{ split($1, f, " "); print f[3] " " $2 }'
        else
            codegen_working_tree_blobs_for "$root" "${roots[@]}"
        fi
    } | LC_ALL=C sort -k2 | git hash-object --stdin
}

# Combined fingerprint over both steps, so callers checking equality without
# `--step` detect drift in either step.
codegen_fingerprint() { # <root> [rev]
    local root=$1 rev=${2:-} wfp efp
    wfp=$(codegen_step_fingerprint "$root" wire "$rev") || return 1
    efp=$(codegen_step_fingerprint "$root" engine "$rev") || return 1
    printf 'wire %s\nengine %s\n' "$wfp" "$efp" | git hash-object --stdin
}

# "<blob> <path>" for each input in the working tree, unsorted.
codegen_working_tree_blobs_for() { # <root> <roots...>
    local root=$1 changed path
    shift
    changed=$(git -C "$root" ls-files -m -o -d --exclude-standard -- "$@" | LC_ALL=C sort -u)
    git -C "$root" ls-files -s -- "$@" |
        awk -F'\t' '{ split($1, f, " "); print f[2] " " $2 }' |
        codegen_drop_paths "$changed"
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        [ -f "$root/$path" ] || continue
        echo "$(git -C "$root" hash-object -- "$path") $path"
    done <<<"$changed"
}

codegen_working_tree_blobs() { # <root>
    codegen_working_tree_blobs_for "$1" "${CODEGEN_INPUT_ROOTS[@]}"
}

# Drop the lines whose path is in the newline-separated <paths>.
codegen_drop_paths() { # <paths>
    CODEGEN_DROP=$1 awk 'BEGIN { n = split(ENVIRON["CODEGEN_DROP"], d, "\n"); for (i = 1; i <= n; i++) if (d[i] != "") gone[d[i]] = 1 }
        { path = substr($0, index($0, " ") + 1); if (!(path in gone)) print }'
}

codegen_cache_root() { # <root>
    local common
    common=$(git -C "$1" rev-parse --git-common-dir)
    case $common in /*) ;; *) common="$1/$common" ;; esac
    echo "$common/lucidos-codegen"
}

codegen_step_cache_root() { # <root> <step>
    echo "$(codegen_cache_root "$1")/$2"
}

# Copy each file of a rendering into <root>, writing only bytes that changed,
# so an unchanged file keeps its mtime and no watcher rebuilds for nothing.
codegen_sync() { # <rendering> <root>
    local from=$1 root=$2 rel tmp
    while IFS= read -r rel; do
        rel=${rel#./}
        case "$rel" in .codegen/*) continue ;; esac
        if ! cmp -s "$from/$rel" "$root/$rel"; then
            mkdir -p "$(dirname "$root/$rel")" || return 1
            tmp=$(mktemp "$root/$rel.XXXXXX") || return 1
            if ! cp "$from/$rel" "$tmp" || ! mv "$tmp" "$root/$rel"; then
                rm -f "$tmp"
                return 1
            fi
        fi
    done < <(cd "$from" && find . -type f | LC_ALL=C sort)
    if [ -f "$from/$CODEGEN_BLOCKS" ]; then
        python3 -I "$root/scripts/lib/codegen_blocks.py" sync "$from/$CODEGEN_BLOCKS" "$root"
    fi
}

# The rendering for <step>/<fingerprint>, if the cache holds one. A hit
# refreshes its mtime, so the prune keeps what checkouts still read.
codegen_step_cached() { # <root> <step> <fingerprint>
    local dir
    dir="$(codegen_step_cache_root "$1" "$2")/$3"
    [ -d "$dir" ] && touch "$dir" && echo "$dir"
}

codegen_cached() { # <root> <fingerprint>
    codegen_step_cached "$1" engine "$2"
}

# Render the engine step into the cache under engine/<fingerprint>.
codegen_render() { # <root> <fingerprint> [bin] [reused]
    local root=$1 fp=$2 bin=${3:-} reused=${4:-} cache tmp
    cache=$(codegen_step_cache_root "$root" engine)
    mkdir -p "$cache"
    tmp=$(mktemp -d "$cache/.rendering.XXXXXX")
    codegen_render_to "$root" "$tmp" "$bin" "$reused" || { rm -rf "$tmp"; return 1; }
    # Another checkout may have rendered the same fingerprint meanwhile. Its
    # copy is byte-identical, so the one already there stays. `mv` onto an
    # existing directory moves into it, so a lost race is removed from inside.
    if [ -d "$cache/$fp" ]; then
        rm -rf "$tmp"
    else
        mv "$tmp" "$cache/$fp"
        rm -rf "${cache:?}/$fp/$(basename "$tmp")"
    fi
    codegen_prune "$cache"
}

# Render the wire step into the cache under wire/<fingerprint>.
codegen_wire_render() { # <root> <fingerprint> [bin] [reused]
    local root=$1 fp=$2 bin=${3:-} reused=${4:-} cache tmp
    cache=$(codegen_step_cache_root "$root" wire)
    mkdir -p "$cache"
    tmp=$(mktemp -d "$cache/.rendering.XXXXXX")
    codegen_wire_render_to "$root" "$tmp" "$bin" "$reused" || { rm -rf "$tmp"; return 1; }
    if [ -d "$cache/$fp" ]; then
        rm -rf "$tmp"
    else
        mv "$tmp" "$cache/$fp"
        rm -rf "${cache:?}/$fp/$(basename "$tmp")"
    fi
    codegen_prune "$cache"
}

# Render wire outputs without consulting the cache. Uses the sibling
# `lucidos-wire-codegen` beside <bin> when present and fresh; otherwise runs
# `cargo run --locked -p lucidos-wire-codegen` under the build slot.
codegen_wire_render_to() { # <root> <out> [bin] [reused]
    local root=$1 tmp=$2 bin=${3:-} reused=${4:-} wire_bin=""
    mkdir -p "$tmp"
    if [ -n "$bin" ]; then
        wire_bin="$(dirname "$bin")/lucidos-wire-codegen"
    fi
    if [ -n "$wire_bin" ] && [ -x "$wire_bin" ]; then
        if [ -n "$reused" ] || codegen_check_inputs "$root" "$wire_bin.d" "$wire_bin"; then
            codegen_log "rendering wire with $wire_bin"
            "$wire_bin" --out "$tmp" --repo-root "$root" || { rm -rf "$tmp"; return 1; }
            return 0
        fi
    fi
    codegen_log "rendering wire with cargo run -p lucidos-wire-codegen"
    (cd "$root" && "$root/scripts/with-build-slot.sh" --label "codegen lucidos-wire-codegen" -- \
        cargo run --locked -p lucidos-wire-codegen -- --out "$tmp" --repo-root "$root") ||
        { rm -rf "$tmp"; return 1; }
}

# Render without syncing or consulting the cache, for committed freshness.
codegen_render_to() { # <root> <out> [bin] [reused]
    local root=$1 tmp=$2 bin=${3:-} reused=${4:-} cli=""
    mkdir -p "$tmp"
    if [ -n "$bin" ]; then
        cli="$(dirname "$bin")/lucidos"
        codegen_log "rendering with $bin"
        "$bin" --out "$tmp" --repo-root "$root" || { rm -rf "$tmp"; return 1; }
        if [ -z "$reused" ]; then
            codegen_check_inputs "$root" "$bin.d" "$bin" || { rm -rf "$tmp"; return 1; }
        fi
    else
        codegen_writer "$root" "$tmp" lucidos-engine-bin --bin=lucidos-codegen tests::write_generated_outputs ||
            { rm -rf "$tmp"; return 1; }
    fi
    codegen_cli_surface "$root" "$tmp" "$cli" || { rm -rf "$tmp"; return 1; }
}

# Cargo reports every dependency artifact, including cached ones. Check each
# local crate's dep-info rather than only the writer's direct source list.
# Fallback when the corresponding built writer is unavailable.
codegen_writer() { # <root> <out> <package> <--lib|--bin=lucidos> <test>
    local root=$1 out=$2 package=$3 target=$4 test=$5 log artifacts dep artifact rc
    log=$(mktemp)
    artifacts=$(mktemp)
    (cd "$root" && LUCIDOS_CODEGEN_OUT="$out" LUCIDOS_CODEGEN_REPO_ROOT="$root" \
        "$root/scripts/with-build-slot.sh" --label "codegen $package" -- \
        cargo test --locked --message-format=json -p "$package" "$target" -- \
        --ignored --exact "$test") > "$log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then cat "$log" >&2; rm -f "$log" "$artifacts"; return 1; fi
    codegen_artifacts "$root" "$log" > "$artifacts"
    rc=$?
    rm -f "$log"
    if [ "$rc" -eq 0 ]; then
        while IFS=$'\t' read -r dep artifact; do
            codegen_check_inputs "$root" "$dep" "$artifact" || { rc=1; break; }
        done < "$artifacts"
    fi
    rm -f "$artifacts"
    return "$rc"
}

# Print the local dependency artifacts and their required dep-info files.
codegen_artifacts() { # <root> <cargo-json-log>
    python3 -I - "$2" "$1" <<'PYARTIFACTS'
import json
import pathlib
import sys
import urllib.parse

root = pathlib.Path(sys.argv[2]).resolve()
found = 0
for line in pathlib.Path(sys.argv[1]).read_text().splitlines():
    try:
        message = json.loads(line)
    except ValueError:
        continue
    if message.get('reason') != 'compiler-artifact':
        continue
    package = message['package_id']
    if not package.startswith('path+file://'):
        continue
    package_path = pathlib.Path(urllib.parse.unquote(package.split('#', 1)[0][len('path+file://'):])).resolve()
    if root not in package_path.parents:
        continue
    filenames = message['filenames']
    candidates = []
    for filename in filenames:
        artifact = pathlib.Path(filename)
        if artifact.suffix in ('.rmeta', '.dSYM'):
            continue
        stem = artifact.stem.removeprefix('lib') if artifact.suffix in ('.rlib', '.dylib', '.so') else artifact.name
        dep = artifact.with_name(stem + '.d')
        if artifact.name == 'build-script-build':
            dep = next(artifact.parent.glob('build_script_build-*.d'), dep)
        candidates.append((dep, artifact))
    if not candidates:
        raise SystemExit('codegen: no dependency artifact for ' + package)
    dep, artifact = candidates[0]
    if not dep.is_file() or not artifact.is_file():
        raise SystemExit('codegen: missing dependency artifact or dep-info: ' + str(dep))
    print(str(dep) + '\t' + str(artifact))
    found += 1
if not found:
    raise SystemExit('codegen: cargo reported no local dependency artifacts')
PYARTIFACTS
}

codegen_cli_surface() { # <root> <out> [cli]
    local root=$1 out=$2 cli=${3:-}
    if [ -x "$cli" ] && codegen_check_inputs "$root" "$cli.d" "$cli" &&
        "$cli" cli-surface --out "$out"; then
        codegen_log "rendered the CLI surface with $cli"
    else
        rm -f "$out/cli-surface.json"
        codegen_writer "$root" "$out" lucidos-cli --bin=lucidos tests::write_agent_surface || return 1
    fi
    python3 -I - "$out" <<'PYCOMBINE'
import json
import pathlib
import sys

out = pathlib.Path(sys.argv[1])
path = out / 'docs/generated/agent-surface.json'
surface = json.loads(path.read_text())
cli_path = out / 'cli-surface.json'
cli = json.loads(cli_path.read_text())
if not surface.get('tools', {}).get('offered') or not cli.get('commands'):
    raise SystemExit('codegen: empty engine or CLI surface')
surface['cli'] = cli
rendered = json.dumps(surface, indent=2, sort_keys=True)
retired = surface['tools']['retired']
# Keep the classification beside its names for the retired-term check.
pretty = json.dumps(retired, indent=2).replace('\n', '\n    ')
rendered = rendered.replace('"retired": ' + pretty, '"retired": ' + json.dumps(retired), 1)
path.write_text(rendered + '\n')
cli_path.unlink()
PYCOMBINE
}

codegen_prune() { # <cache>
    # shellcheck disable=SC2012 # fingerprints are hex, with no newlines
    ls -1t "$1" | tail -n "+$((CODEGEN_CACHE_KEEP + 1))" | while IFS= read -r old; do
        rm -rf "${1:?}/$old"
    done
}

# Fail when the renderer compiled an input of this repo that the fingerprint does
# not cover, or one newer than the renderer. Either would cache output that does
# not match its fingerprint, which is the failure this scheme exists to remove.
codegen_check_inputs() { # <root> <dep-info> <artifact> [--freshness-only]
    local root=$1 depinfo=$2 artifact=$3 coverage=${4:-} found inputs
    [ -s "$depinfo" ] && [ -f "$artifact" ] || { codegen_log "missing artifact or empty dep-info at $depinfo, so the inputs cannot be checked"; return 1; }
    [ "$coverage" = --freshness-only ] || found=$(codegen_undeclared_inputs "$root" "$depinfo")
    if [ -n "${found:-}" ]; then
        codegen_log "the renderer compiled files the codegen fingerprint does not cover:"
        printf '%s\n' "$found" | sed 's/^/  /' >&2
        codegen_log "add each to CODEGEN_INPUT_ROOTS, or to CODEGEN_COMPILE_ONLY if no renderer reads it (scripts/lib/codegen.sh)"
        return 1
    fi
    inputs=$(codegen_repo_inputs "$root" "$depinfo")
    [ -n "$inputs" ] || { codegen_log "dep-info has no repo inputs: $depinfo"; return 1; }
    found=$(printf '%s\n' "$inputs" | while IFS= read -r rel; do
        if [ ! -e "$root/$rel" ] || [ "$root/$rel" -nt "$artifact" ]; then echo "$rel"; fi
    done)
    if [ -n "$found" ]; then
        codegen_log "$artifact has missing or newer compiled inputs, so it would render stale output:"
        printf '%s\n' "$found" | sed 's/^/  /' >&2
        return 1
    fi
}

# The repo files <dep-info> lists, repo-relative with `.` and `..` resolved, one
# per line. rustc writes a workspace file relative to the root. The target dir
# and the git dir (the engine's build script watches HEAD) are skipped.
codegen_repo_inputs() { # <root> <dep-info>
    local root=$1 target=${CARGO_TARGET_DIR:-$1/target}
    sed '/^#/d; s/\\ /@@SP@@/g; s/\\$//' "$2" | tr ' ' '\n' | sed '/:$/d; /^$/d' |
        awk -v root="$root" -v target="$target" '
            function normal(p,    n, parts, out, i, k) {
                n = split(p, parts, "/"); k = 0
                for (i = 1; i <= n; i++) {
                    if (parts[i] == "" || parts[i] == ".") continue
                    if (parts[i] == "..") { if (k > 0) k--; continue }
                    out[++k] = parts[i]
                }
                p = ""; for (i = 1; i <= k; i++) p = p "/" out[i]
                return p
            }
            {
                gsub("@@SP@@", " ")
                p = $0
                if (substr(p, 1, 1) != "/") p = root "/" p
                p = normal(p)
                if (index(p, normal(target) "/") == 1) next
                if (index(p, normal(root) "/") != 1) next
                rel = substr(p, length(normal(root)) + 2)
                if (rel == ".git" || index(rel, ".git/") == 1) next
                print rel
            }' | LC_ALL=C sort -u
}

# Cargo also lists the core crate directory because the engine build stamp
# watches it. The directory entry itself has no renderer input bytes.
# Descendants still need their own coverage.
codegen_undeclared_inputs() { # <root> <dep-info>
    codegen_repo_inputs "$1" "$2" |
        CODEGEN_COVERED=$(printf '%s\n' "${CODEGEN_INPUT_ROOTS[@]}" "${CODEGEN_COMPILE_ONLY[@]}") awk '
            BEGIN { n = split(ENVIRON["CODEGEN_COVERED"], c, "\n") }
            $0 == "crates/lucidos-core" { next }
            {
                # Rust still embeds skill files through the compatibility link.
                sub(/^\.claude\/skills\//, ".agents/skills/")
                for (i = 1; i <= n; i++) {
                    if (c[i] == "") continue
                    if ($0 == c[i] || index($0, c[i] (c[i] ~ /\/$/ ? "" : "/")) == 1) next
                }
                print
            }'
}

# The workspace crates the renderers depend on that no CODEGEN_INPUT_ROOTS entry
# covers, one directory per line. This reads `cargo metadata` (JSON on stdin),
# so it needs no compile. A cache hit never compiles the renderer, so
# `codegen_check_inputs` alone would miss a new crate until the next miss.
# A crate may be covered either as a whole directory or by its `Cargo.toml`
# and `src` entries (for crates with embedded migrations outside the codegen
# fingerprint). Paths are relative to cargo's `workspace_root`, since cargo
# resolves symlinks in every path.
codegen_uncovered_crates_in() { # metadata on stdin
    CODEGEN_COVERED=$(printf '%s\n' "${CODEGEN_INPUT_ROOTS[@]}" "${CODEGEN_COMPILE_ONLY[@]}") \
        CODEGEN_RENDERERS=$(printf '%s\n' "${CODEGEN_RENDERER_PACKAGES[@]}") python3 -I -c '
import json, os, sys
meta = json.load(sys.stdin)
root = meta["workspace_root"]
covered = [c for c in os.environ["CODEGEN_COVERED"].split("\n") if c]
covered_set = set(covered)
renderers = set(os.environ["CODEGEN_RENDERERS"].split("\n"))
packages = {p["id"]: p for p in meta["packages"]}
deps = {n["id"]: [d["pkg"] for d in n["deps"]] for n in meta["resolve"]["nodes"]}
todo = [i for i, p in packages.items() if p["name"] in renderers]
seen = set()
while todo:
    pid = todo.pop()
    if pid not in seen:
        seen.add(pid)
        todo.extend(deps[pid])
dirs = {os.path.relpath(os.path.dirname(packages[i]["manifest_path"]), root) for i in seen if packages[i]["source"] is None}
for d in sorted(dirs):
    if f"{d}/Cargo.toml" in covered_set and f"{d}/src" in covered_set:
        continue
    if not any(d == c or d.startswith(c + "/") for c in covered):
        print(d)
'
}

# `cargo build` downloads only what the host target needs, so a lockfile entry
# behind a `cfg` the host never sets can be absent from the cargo cache. The
# offline read then refuses, so a miss fetches the lockfile once and retries.
codegen_uncovered_crates() { # <root>
    local metadata
    metadata=$(cd "$1" && {
        cargo metadata --format-version 1 --locked --offline 2> /dev/null ||
            { cargo fetch --locked >&2 && cargo metadata --format-version 1 --locked --offline; }
    }) || return 1
    printf '%s' "$metadata" | codegen_uncovered_crates_in
}

# Build the SDK bundles into packages/lucidos-sdk/dist/. They import the
# Rust-generated TS, so this always runs after the Rust step.
codegen_build_sdk() { # <root>
    (cd "$1/packages/lucidos-sdk" && node build.mjs) >&2
}

codegen_usage() {
    cat >&2 <<'EOF'
Usage: scripts/codegen.sh [--bin <lucidos-codegen> | --reused-bin <lucidos-codegen>] [--cached-only]
       scripts/codegen.sh --fill-cache --bin <lucidos-codegen>
       scripts/codegen.sh --fingerprint [--step wire|engine] [<rev>]
       scripts/codegen.sh --cache-dir [--step wire|engine] [<rev>]

Writes every generated file: the wire types (`wire` step), the engine-rendered
TS, CSS and JSON (`engine` step), then the SDK bundles in packages/lucidos-sdk/dist/.

  --bin <path>     render a miss with this freshly built lucidos-codegen
                   (and its sibling lucidos-wire-codegen for the wire step)
  --reused-bin <path>
                   render a miss with a lucidos-codegen the e2e engine cache
                   matched to this tree, without checking its inputs again
  --cached-only    never compile: on a miss keep the outputs already there
  --fill-cache     render a miss into the shared cache only: write nothing
                   into this checkout and build no SDK. The engine build uses
                   it in its launch tree, so the live checkout syncs from it
  --fingerprint    print the codegen fingerprint of the working tree or <rev>
  --cache-dir      print the cached rendering for the working tree or <rev>
  --step <step>    select the `wire` or `engine` step for --fingerprint/--cache-dir
EOF
}

codegen_query_step() { # <mode: fingerprint|cache-dir> <root> [args...]
    local mode=$1 root=$2 step="" rev="" wfp efp wdir edir
    shift 2
    while [ $# -gt 0 ]; do
        case $1 in
            --step) step=${2:?--step needs wire or engine}; shift 2 ;;
            -*) codegen_usage; return 2 ;;
            *) [ -z "$rev" ] || { codegen_usage; return 2; }; rev=$1; shift ;;
        esac
    done
    if [ "$mode" = fingerprint ]; then
        if [ -n "$step" ]; then
            codegen_step_fingerprint "$root" "$step" "$rev"
        else
            codegen_fingerprint "$root" "$rev"
        fi
        return
    fi
    if [ -n "$step" ]; then
        efp=$(codegen_step_fingerprint "$root" "$step" "$rev") || return 1
        codegen_step_cached "$root" "$step" "$efp"
        return
    fi
    wfp=$(codegen_step_fingerprint "$root" wire "$rev") || return 1
    efp=$(codegen_step_fingerprint "$root" engine "$rev") || return 1
    wdir=$(codegen_step_cached "$root" wire "$wfp") || return 1
    edir=$(codegen_step_cached "$root" engine "$efp") || return 1
    [ -n "$wdir" ] && [ -n "$edir" ] || return 1
    echo "$edir"
}

codegen_main() { # <root> [args...]
    local root=$1 bin="" reused="" cached_only="" fill_cache="" wfp efp wdir edir
    shift
    case ${1:-} in
        --fingerprint) shift; codegen_query_step fingerprint "$root" "$@"; return ;;
        --cache-dir) shift; codegen_query_step cache-dir "$root" "$@"; return ;;
    esac
    while [ $# -gt 0 ]; do
        case $1 in
            --bin) bin=${2:?--bin needs a path}; shift 2 ;;
            --reused-bin) bin=${2:?--reused-bin needs a path}; reused=1; shift 2 ;;
            --cached-only) cached_only=1; shift ;;
            --fill-cache) fill_cache=1; shift ;;
            -h | --help) codegen_usage; return 0 ;;
            *) codegen_usage; return 2 ;;
        esac
    done
    if [ -n "$fill_cache" ] && { [ -z "$bin" ] || [ -n "$cached_only" ]; }; then
        codegen_usage
        return 2
    fi
    wfp=$(codegen_step_fingerprint "$root" wire) || return 1
    efp=$(codegen_step_fingerprint "$root" engine) || return 1
    if [ -n "$fill_cache" ]; then
        if codegen_step_cached "$root" wire "$wfp" >/dev/null; then
            codegen_log "wire cache hit"
        else
            codegen_log "wire cache miss"
            codegen_wire_render "$root" "$wfp" "$bin" "$reused" || return 1
        fi
        if codegen_step_cached "$root" engine "$efp" >/dev/null; then
            codegen_log "engine cache hit"
        else
            codegen_log "engine cache miss"
            codegen_render "$root" "$efp" "$bin" "$reused" || return 1
        fi
        return 0
    fi
    if wdir=$(codegen_step_cached "$root" wire "$wfp"); then
        codegen_log "wire cache hit"
    elif [ -n "$cached_only" ]; then
        if [ -f "$root/$CODEGEN_WIRE_SENTINEL" ]; then
            codegen_log "wire cache miss: keeping the generated files already here. Run ./scripts/codegen.sh to render them"
        else
            codegen_log "wire cache miss and no generated files. Run: ./scripts/codegen.sh"
            return 1
        fi
    else
        codegen_log "wire cache miss"
        codegen_wire_render "$root" "$wfp" "$bin" "$reused" || return 1
        wdir=$(codegen_step_cached "$root" wire "$wfp")
    fi
    if edir=$(codegen_step_cached "$root" engine "$efp"); then
        codegen_log "engine cache hit"
    elif [ -n "$cached_only" ]; then
        if [ -f "$root/$CODEGEN_SENTINEL" ]; then
            codegen_log "engine cache miss: keeping the generated files already here. Run ./scripts/codegen.sh to render them"
        else
            codegen_log "engine cache miss and no generated files. Run: ./scripts/codegen.sh"
            return 1
        fi
    else
        codegen_log "engine cache miss"
        codegen_render "$root" "$efp" "$bin" "$reused" || return 1
        edir=$(codegen_step_cached "$root" engine "$efp")
    fi
    if [ -n "${wdir:-}" ]; then
        codegen_sync "$wdir" "$root" || return 1
    fi
    if [ -n "${edir:-}" ]; then
        codegen_sync "$edir" "$root" || return 1
    fi
    codegen_build_sdk "$root"
}
