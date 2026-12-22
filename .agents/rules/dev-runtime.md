---
paths:
  - "scripts/bump-{pi,copilot}.sh"
  - "scripts/lib/bump_{pi,copilot}_test.sh"
  - "scripts/copilot-contract/**"
  - "scripts/web-dev.sh"
  - "scripts/run.sh"
  - "scripts/tauri-dev.sh"
  - "scripts/stop.sh"
  - "scripts/restart.sh"
  - "scripts/recover-billing*.py"
  - "scripts/status.sh"
  - "scripts/tail.sh"
  - "scripts/populate.sh"
  - "scripts/new-migration.sh"
  - "scripts/merge-drivers.sh"
  - "scripts/replay-merge-drivers.sh"
  - "scripts/lib/merge_drivers*.sh"
  - "scripts/decommission-legacy-postgres.sh"
  - "scripts/dev-codesign-setup.sh"
  - "scripts/dev-refresh-app-frontend.sh"
  - "scripts/deps-state.sh"
  - "scripts/lib/deps_state*.sh"
  - "scripts/test-engine.sh"
  - "scripts/confinement-tests.sh"
  - "scripts/lib/confinement_tests*"
  - "scripts/codegen.sh"
  - "scripts/lib/codegen*"
  - "scripts/harden-gates.sh"
  - "scripts/lib/harden_gates_test.sh"
  - "scripts/review-{budget,roster,rounds}.sh"
  - "scripts/lib/review_{budget,roster,rounds}_test.sh"
  - "scripts/{check-skills,rules-for}.sh"
  - "scripts/lib/{agent_frontmatter.mjs,check_skills*,rules_for*}"
  - "scripts/harden-suites.sh"
  - "scripts/lib/harden_suites*.sh"
  - "scripts/harden-scope.sh"
  - "scripts/lib/harden_scope_test.sh"
  - "scripts/lib/factory_evidence*.py"
  - "scripts/lane-report.sh"
  - "scripts/scoreboard.sh"
  - "scripts/scoreboard/**"
  - "scripts/lib/proc_tree.sh"
  - "scripts/lib/ps_tools*.sh"
  - "scripts/lib/bin/ps"
  - "scripts/lib/e2e_adopt*.py"
  - "scripts/test-scripts.sh"
  - "scripts/lib/test_skip*.sh"
  - "scripts/with-build-slot.sh"
  - "scripts/lib/with_build_slot_test.sh"
  - "scripts/lib/build_slot_lease*.sh"
  - "scripts/with-run-limit.sh"
  - "scripts/lib/with_run_limit_test.sh"
  - "scripts/build-memory-gate.sh"
  - "scripts/build-prerequisites.sh"
  - "scripts/dev-prerequisites.sh"
  - "scripts/lib/dev_prerequisites*.sh"
  - "scripts/lib/build_prerequisites*.sh"
  - "scripts/measure-app.sh"
  - "scripts/lib/lab_slot.sh"
  - "scripts/measure-engine-build.sh"
  - "scripts/lib/measure_probe*.sh"
  - "scripts/engine-module-graph.py"
  - "scripts/build-openssl-prebuilt.sh"
  - "scripts/lint-shell.sh"
  - "scripts/lib/shellcheck_pin*.sh"
  - "scripts/lib/lint_shell*.sh"
  - "scripts/check-{em-dashes,prose,comments,adrs,context-budget}.sh"
  - "scripts/lib/prose_scan*.sh"
  - "scripts/check-knowhow-*.sh"
  - "scripts/lib/check_knowhow*_test.sh"
  - "scripts/check-audit-scans.sh"
  - "scripts/lib/check_audit_scans_test.sh"
  - "scripts/check-retired-terms.sh"
  - "scripts/lib/check_retired_terms_test.sh"
  - "scripts/check-default-flows.sh"
  - "scripts/lib/check_default_flows_test.sh"
  - "scripts/check-no-ok-errors.sh"
  - "scripts/lib/tool_outcome_guard*.py"
  - "scripts/check-non-rust-guards.sh"
  - "scripts/lib/check_non_rust_guards_test.sh"
  - "scripts/check-plan-sections.sh"
  - "scripts/lib/check_plan_sections_test.sh"
  - "scripts/archive-landed-plans.sh"
  - "scripts/lib/plan_archive*.sh"
  - "scripts/check-workspace-client-contract.sh"
  - "scripts/lib/check_workspace_client_contract_test.sh"
  - "scripts/check-prompt-mirror.sh"
  - "scripts/check-build-script-paths.sh"
  - "scripts/check-eval-not-a-test.sh"
  - "scripts/eval-context-mode.sh"
  - "scripts/eval-comments/**"
  - "scripts/comment-strip/**"
  - "scripts/lib/build_script_path_scan*.sh"
  - "scripts/adr-new.sh"
  - "scripts/lib/adr_scan*.sh"
  - "scripts/lib/context_budget*.sh"
  - "scripts/lib/prompt_mirror*.sh"
  - "scripts/lib/hooks_registered_test.sh"
  - "scripts/e2e*.sh"
  - "scripts/main-check.sh"
  - "scripts/main-check-shadow/**"
  - "scripts/main-check-factory/**"
  - "scripts/lib/main-check-read-run.sh"
  - "scripts/lib/main_check*.sh"
  - "scripts/lib/prune_old_entries*.sh"
  - "scripts/lib/workspace*.sh"
  - "scripts/lib/launch_tree*.sh"
  - "scripts/lib/pg_secret*.sh"
  - "scripts/lib/ports*.sh"
  - "scripts/lib/storage_root*.sh"
  - "scripts/lib/loopback_curl*.sh"
  - "scripts/lib/flock*.sh"
  - "scripts/lib/build_watch_*"
  - "scripts/build-watch-*.sh"
  - "scripts/lib/e2e*.sh"
  - "scripts/lib/engine_manifest*.sh"
  - "scripts/lib/touched_specs*.sh"
  - "scripts/lib/gateway_supervisor*.sh"
  - "scripts/lib/engine_supervisor*.sh"
  - "scripts/lib/codesign.sh"
  - "scripts/lib/docker*.sh"
  - "scripts/lib/preflight.sh"
  - "scripts/lib/linux_dev_install_test.py"
  - "scripts/lib/preflight_test.sh"
  - "scripts/lib/engine_build_only_test.sh"
  - "scripts/lib/engine_build_spares_other_builds_test.sh"
  - "scripts/lib/stale_{objects,incremental,dep_groups}*.sh"
  - "scripts/lib/cargo_build_lock.sh"
  - "scripts/lib/preflight_gate_test.sh"
  - "scripts/lib/proc_env*.sh"
  - "scripts/lib/sleep.sh"
  - "scripts/lib/host_load_guard*.sh"
  - "scripts/lib/host_memory_guard*.sh"
  - "scripts/memory-watch*.sh"
  - "scripts/lib/memory_watch*.sh"
  - "scripts/preflight-reclaim-engines.sh"
  - "scripts/lib/preflight_reclaim*.sh"
  - "scripts/lib/webkit_reaper*.sh"
  - "scripts/lib/sigterm_contract_test.sh"
  - "scripts/lib/wait_for_engine_shutdown_test.sh"
  - "scripts/lib/em_dash*.sh"
  - "Makefile"
---

# Dev Runtime & Workspace Scripts

See [build rules](build-release.md) and [runtime notes](../../docs/dev-runtime.md).

Register scripts in either rule’s `paths:`.

## Dev / runtime scripts

**Run these from the real checkout, never a worktree** (ADR 0021). A worktree pins gateway, engine and `dist/`, hiding later frontend changes.

- `assert_stack_not_worktree_pinned` prints the corrective command.
- `LUCIDOS_ALLOW_WORKTREE_STACK=1` (set by `scripts/lib/e2e.sh`) covers only a session-scoped direct engine. The gateway ignores it: `-b` relaunches that machine-global daemon from the invoking checkout.
- **Run `./scripts/e2e.sh` directly.** Its local mode starts its own engine.

Use the Software Factory trigger to run main checks (ADR 0464).

### Evals spend money and run by hand only

`scripts/eval-comments/eval-comments.sh` and `scripts/eval-context-mode.sh` (ADR 0110, about $120 per run) SPEND MONEY.

- **Nothing runs them from `make test`, `/harden` or a workflow.** `check-eval-not-a-test.sh` fails `make lint` if `cargo test` can reach one (ADR 0087).
- **An eval touches only workspaces it created** (`eval-<arm>-<repeat>`). Its pins are the measurement: changing one changes what a result means.
- **No criterion may name an internal of the mode** (`Fixture::validate`, ADR 0110 decision 5).

### Pre-flight reclaim, memory watch, Docker probe

`preflight_reclaim.sh`, `memory_watch.sh` and `docker.sh` carry the rationale in their headers.

- **Stop an engine with `scripts/stop.sh`, never a raw signal.** The engine ignores SIGTERM, and the gateway respawns one that gets a bare SIGUSR1.
- **Read a workspace path from the process environment** (`ps -E`), never from an assumed layout. A survivor or a comeback fails the reclaim (ADR 0179).
- **Never kill what you cannot name.** The memory watch measures footprint, never RSS, and records before it kills.
- **The Docker probe is an exit status, never a matched error string.** `classify_docker_probe` mirrors `docker_daemon_state` in `crates/lucidos-gateway-storage/src/postgres.rs`: **keep both in step** (ADR 0037).
- **Every `scripts/lib/*_test.sh` is hermetic by construction** (ADR 0025).

### Shell lint (`make lint-shell`) and Rust formatting (`make lint-fmt`, ADR 0030)

- **Discovery is `git ls-files '*.sh'`.** A missing ShellCheck or an empty discovery fails the gate. Flags live in the root `.shellcheckrc`.
- **Suppress only a genuine false positive, with the reason on the same line.** Prefer `# shellcheck source=<path>`. Verify an SC2034 or SC2329 first, since some are dead code.
- **macOS bash is 3.2.** No `mapfile`, and `${#arr[@]}` on an empty array trips `set -u`.
- **There is no `rustfmt.toml`, and `lint-fmt` has no `--locked`.** `cargo fmt` rejects the flag. The fix is `make fmt`. Generated Rust lives in `OUT_DIR`, never the tree.

### Workspace gateway + dev topology (ADR 0014: dev is not packaged)

**Two ports are live at once.** Read ADR 0014 § "Dev runtime topology" before touching ports or binds.

| | binds | serves |
|---|---|---|
| **engine** (one per workspace) | `ENGINE_PORT` = `VITE_PORT` (17173+offset), `127.0.0.1`+`[::1]`, http | the workspace app at `/` |
| **gateway** (ONE per machine) | fixed **5251** (`LUCIDOS_DEV_GATEWAY_PORT`) | `https://localhost:5251/<slug>/`, the picker at `/~/`, and a proxy to every launched workspace |

Packaged uses 5252.

**The gateway is the only network door, in dev as well as packaged.**

- **Every engine binds loopback**, even directly launched, and nothing widens it (ADR 0826). Gateway proxies over its Unix socket (ADR 0445); a network port bypasses pairing (ADR 0094).
- **The engine admits only a loopback Host** (`api::local_auth`), and `api::browser_origin` refuses a cross-origin browser request. `LUCIDOS_PERMISSIVE_CORS` lifts only the second.
- **Register a directory by POSTing `/~/api/v1/control/workspaces/adopt`**, never by writing `workspaces.json` (ADR 0438). Contract: `docs/dev-runtime.md`.
- **The shared Postgres password is minted, never `lucidos`.** `~/.lucidos/private/pg-shared-password` (0600; older homes keep it outside `private/`) holds it, never argv.
- **Probe through the workspace prefix** (`/<slug>/api/v1/...`): `docs/dev-runtime.md`.
- **`stop.sh -w <ws>` leaves the gateway up.** `engine_gateway_port` reads which gateway owns the engine off its environment.
- **e2e drives a direct engine** (`scripts/lib/e2e.sh`), pinned with `LUCIDOS_PIN_ENGINE_VERSION=1`, on a RELEASE build by default (ADR 0022, ADR 0385). A local filtered run takes the debug engine (ADR 0536). `LUCIDOS_NO_GATEWAY=1` runs the legacy single-engine model.

**The `web-dev.sh -w <ws>` sequence** (`scripts/lib/workspace.sh`): `swap_ports`, `build_or_find_engine`, `start_gateway`, `adopt_into_gateway`, `ensure_workspace_engine_running`. **Auto-start, gateway self-reload and the legacy Postgres cluster:** `docs/dev-runtime.md`.

### A launch never tears down a healthy engine (ADR 0219)

**A dev launch adopts a running engine. Only `-b` and `--engine-only` replace a live one.** A launcher teardown is unattributed, so every in-flight thread settles as an `engine_shutdown` abort and none auto-resume.

- **Ownership of a port is what the engine ANSWERS, never a pidfile** (`engine_on_port_serves_workspace`, `scripts/lib/ports.sh`). A timeout is not an answer: only a refused connection says nothing is there.
- **A test that stubs a library function must RESTORE it** (`restore_reclaim_fn`), never `unset -f` it.

**A pidfile belongs to its owner, under its owner lock (ADR 0438).** Neither supervisor writes one.

- **A script trusts `engine.pid` only while `engine.lock` is held** (`engine_live_pid`, `scripts/lib/flock.sh`) and never deletes it. Signal through `engine_pids_to_signal`, which also checks the pid still runs `lucidos-engine`.
- **Never delete a `.lock` file.** A new opener would lock a new inode. Probe a lock only where its owner acquires blocking, so nothing probes `gateway.lock`.
- `run_gateway_supervised` is `disown`ed and ignores SIGTERM. Its only stop is SIGUSR1 to the gateway child.

### Published launch binaries (ADR 0022 + 0063): never launch from `target/<profile>/lucidos-engine`

Cargo variants overwrite that path. `build_or_find_engine` publishes engine, gateway and CLI into `.launch/<profile>/<variant>/`, and every launcher points there.

- **`-r` compiles `local-release`** into `.launch/release/` (ADR 0669).
- **Atomic:** copy to a temp name, then `mv -f`.
- **Compile once from a pinned launch tree** in primary checkouts; linked worktrees build live (ADR 0668).
- **`.launch/` stays in the checkout, outside `target/`,** so `cargo clean` never reaches it.
- **`crates/lucidos-e2e` must never request `features = ["e2e-test-hooks"]`** on its engine dev-dependency. Cargo unifies it workspace-wide.
- **Signing follows the published binary** (`sign_engine_binary`), so macOS TCC grants survive a rebuild (`scripts/dev-codesign-setup.sh`).

**Apply builds in the background, then switches** (ADR 0412). The switch only respawns onto the built binary; a second Apply joins that build. A built engine must boot on a copy of the workspace database before it is published. An engine build never signals another cargo or deletes a `.cargo-lock` (ADR 0294). `--engine-build` allocates no ports.

### Frontend: the engine serves the built `dist/` directly (ADR 0014)

`start_frontend_built` runs `vite build` through `dev-build-watch.mjs`. Frontend previews use private Vite sockets behind `/~preview/<key>/<slug>/`, with HMR. Relaying requires trusted pairing (ADR 0828).

- **The running engine serves ONLY a compatible client (INV-A).** At boot it pins a private `dist/` snapshot (`crates/lucidos-engine-boot/src/engine/frontend_snapshot.rs`); *Switch to new version* respawns it so client and engine advance together.
- **Exception: frontend-only Apply advances it in-process** (`crates/lucidos-engine-boot/src/engine/frontend_refresh.rs`), gated on `frontend_advance_is_safe`.
- **Peers catch up on their own**, guarded by `engine_source_matches_head`, which reuses Apply's `files_require_restart`.
- **`dist/` publishes atomically**, so a failed build keeps the last good one and cannot 404 the app.
- **Shared build-watch: one per checkout**, under three locks in `crates/lucidos-app/.build-watch/` (ADR 0438). A running watch is reused, so stop it to pick up an edit to `dev-build-watch.mjs`.
- **Start and stop the build-watch only with `scripts/build-watch-start.sh` and `scripts/build-watch-stop.sh`**, never a raw signal: the watcher ignores SIGTERM.
- **`ensure_npm_deps` never installs under a live build-watch.** In engine-only modes it warns and returns 0. Use `npm ci` only: [Lockfile determinism](build-release.md#lockfile-determinism).
- **`.build-watch/status.json` records the last build, and `watch.lock` says whether anything still builds.**
- **The service worker caches `/assets/*` first and the shell network-first** (`networkFirstShell`); cache-first once blacked out the PWA.
- A missed update toast: `docs/dev-runtime.md` § Debugging a missed toast.

### Port allocation never signals an ancestor (ADR 0025)

`allocate_ports` can reclaim a port from a stale engine with `kill -USR1`. In `is_protected_host_pid`, two arms the caller cannot defeat: never this process or an ancestor, and never pid 1 or below.

- **The allocation is one critical section** (ADR 0438): an exclusive flock on `$LUCIDOS_PORT_REGISTRY.lock`.
- **Sandboxing `HOME` never disarms host protection.** Use `start_lock_holder` (`scripts/lib/flock_test_support.sh`) for a protected pid.
- **Process-selection guards match `argv[0]`, NEVER the full command line.** A path mention is not a running process. `webkit_reaper.sh` and `e2e_lock.sh` match `${command%% *}`. The e2e sweep also needs its run marker (ADR 0251).
- **A `scripts/lib/*_test.sh` that sources `ports.sh` stubs `lsof` for the WHOLE file.** It also needs a kill shim refusing any lethal signal to a pid it did not spawn. Copy `ports_test.sh`.
- **Sandboxed macOS `ps` is the `lucidos ps` shim, else `scripts/lib/bin/ps`** (`ps_tools_env`). A new option goes in both.
- **An empty test feed means no candidates.** Never fall back to real `ps`.

## Engine tests need Postgres: use `test-engine.sh`

Engine tests (`setup_test_db`, `crates/lucidos-store/src/test_support.rs`) create a `lucidos_test_*` DB per test via `TEST_DATABASE_URL`.

`make test` runs the eval, gateway and library crates, then `test-engine.sh`. `make test-full` runs the whole crate. A filter goes after `--`: `./scripts/test-engine.sh -- -- migration_tests`. `--fresh` recreates the test container.

`test-engine.sh` provisions a disposable `lucidos-pg-test` container (`pgvector/pgvector:pg18`, port `LUCIDOS_TEST_PG_PORT`, default 5510), isolated from workspace Postgres. Restart with `web-dev.sh -b`. The shared Postgres stays up when one workspace stops.
