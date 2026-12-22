---
paths:
  - "scripts/build*.sh"
  - "scripts/check-staged-copies.sh"
  - "scripts/check-codegen-inputs.sh"
  - "scripts/landing-check.sh"
  - "scripts/check-crate-*.sh"
  - "scripts/lib/check_crate_*_test.sh"
  - "scripts/lib/crate_guardrails*.py"
  - "scripts/engine-module-graph.py"
  - "scripts/measure-engine-build.sh"
  - "scripts/lib/lab_slot.sh"
  - "scripts/lib/measure_*.sh"
  - "scripts/lib/gateway_build_id_check.sh"
  - "scripts/release*.sh"
  - "scripts/lib/build_*.sh"
  - "scripts/lib/dmg_*.sh"
  - "scripts/lib/dmg_layout.py"
  - "scripts/lib/stage_runtime*.sh"
  - "scripts/lib/stage_runtime*.py"
  - "scripts/lib/resource_contract*.sh"
  - "scripts/lib/headless_tarball*.sh"
  - "scripts/lib/install*.sh"
  - "scripts/sync-installer-libs.sh"
  - "scripts/lib/sync_installer_libs_test.sh"
  - "scripts/lib/service*.sh"
  - "scripts/lib/release_*.sh"
  - "scripts/lib/release_rc.sh"
  - "scripts/lib/release_blockers*"
  - "scripts/lib/private_data_patterns*.sh"
  - "scripts/lib/github_auth*.sh"
  - "scripts/*onnxruntime*.sh"
  - "scripts/block-ort-upstream.sh"
  - "scripts/lib/onnxruntime_*.sh"
  - "crates/vendor/ort-sys/build.rs"
  - "scripts/lib/tauri_signing_key.sh"
  - "crates/lucidos-app/tauri.conf.json"
  - "scripts/lib/updater_payload*.sh"
  - "scripts/lib/codesign.sh"
  - "scripts/lib/version_sources*_test.sh"
  - "install.sh"
  - "uninstall.sh"
  - "rust-toolchain.toml"
  - ".github/workflows/*.yml"
  - "scripts/check-e2e-workflow.sh"
  - "scripts/lib/check_e2e_workflow_test.sh"
  - "scripts/check-mirror-pushers.sh"
  - "scripts/mirror-push-gate.sh"
  - "scripts/lib/check_mirror_pushers_test.sh"
  - "scripts/lib/plan_archive.sh"
  - "scripts/publish-local-channel.sh"
  - "scripts/lib/local_channel*.sh"
  - "scripts/lib/update_channel_feed*"
  - "scripts/lib/release_channel*.py"
  - "scripts/*agent-verdict*.sh"
  - "scripts/lib/agent_*"
  - "scripts/lib/r2_put*"
  - "scripts/updates-worker/*"
---

# Build, Packaging & Installer

See `docs/release-pipeline-notes.md`.

## Build

### GitHub Actions: release verification, on-demand e2e and the main check

- **Workflows verify delivery, run e2e on request or run the post-land main
  check** (ADRs 0382, 0386, 0464, 0536).
- **Keep per-change gates in hardening.** Use `scripts/harden-gates.sh` or
  `scripts/lib/harden_suites.sh`. Do not add push or PR checks.
- **Nothing in a workflow deploys.** Deploys run on the maintainer's machine
  (ADR 0031).
- **The main check gates nothing.** Software Factory's trigger dispatches
  after landing and owns red-main repair. `/harden` reads it via
  `scripts/main-check-factory/status.py`.
- **Each `install-smoke.yml` cron verifies something external.** Every job guards
  on `github.event.schedule`, or the other jobs multiply its frequency.

### Toolchain pin: `rust-toolchain.toml` is authoritative

- **`Cargo.lock` pins what is compiled, the toolchain pin pins what compiles it.**
  It fixes clippy's lint set and rustfmt's output (ADR 0030), and declares the
  wasm32 target `signers/build-all.sh` needs.
- **Bumping the pin is its own commit.** Run `make lint` and the engine suite, fix
  the new lints, and run `make fmt` in the same change.
- **Never install a toolchain ahead of the pin in CI.** Containers install rustup
  with `--default-toolchain none`.

### CI caches DEPENDENCIES only, and the release legs sit in their own namespace

Pin `Swatinem/rust-cache` by commit and drop workspace members before caching.
Key per triple/container; only `rc/**` saves. Keep release and smoke prefixes
separate. `release_tarballs_gate_test.sh` enforces this contract.

### Lockfile determinism: builds are fail-closed (ADR 0020)

- **Every cargo build, test, check, clippy and run in `scripts/**` and `Makefile`
  passes `--locked`.** Every npm install site uses `npm ci`, never `npm install`.
- **A dependency changes only through a `cargo update` or
  `npm install <pkg>` that commits the lockfile.** Never drop `--locked` to fix a
  lock failure. Manifests keep caret ranges, not exact `=` pins.

### Shared staging and the resource contract (ADR 0121)

- **`scripts/lib/stage_runtime.sh` stages the runtime for both build paths.** It
  takes `<name>=<path>` pairs and does not source the contract lib:
  `install.sh` inlines it, and an inlined lib may not source.
- **`scripts/lib/resource_contract.sh` is the one list.** Never restate
  `RESOURCE_NAMES`, `BUNDLED_EXECUTABLES` or the Tauri resource map.
  `resource_contract_check` asserts a three-way set equality against both runtime
  launchers (`service.sh`, `desktop.rs::spawn_gateway`). A new resource is added in
  one place plus the launcher that resolves it.
- **`scripts/check-staged-copies.sh` guards a stale stage** from
  `tauri.conf.json`'s `beforeBuildCommand`. An absent stage is clean.
- **The `lucidos` CLI is load-bearing.** The engine finds it beside
  `lucidos-engine` or through `LUCIDOS_CLI_BIN`.
- **Headless tarballs.** `build-dmg.sh --emit-tarball` emits the signed one and
  `build-headless.sh` the unsigned one, both through
  `scripts/lib/headless_tarball.sh`.
- **Linux tarballs via CI (`release-tarballs.yml`).** Linux builds inside the glibc
  2.35 floor container, and only the tag push attaches, to a DRAFT release. The
  attach step never deletes an asset from a published release. The macOS tarballs
  on a Release are unsigned (ADR 0034). The workflow header holds the rest.

### The release candidate IS the published artifact (rc-first, ADR 0024)

A release is one stripped tree, built once, tested, then promoted. Never validate
one tree and ship another.

- **`scripts/lib/release_tree.sh` is the one strip implementation.** It owns
  `RELEASE_TREE_EXCLUDE_PATHS`, the fail-closed `release_tree_scan` and the
  deterministic `release_tree_commit`. `release-to-lucidos.sh` has no exclusion
  list of its own.
- **Phase A (`release.sh --verify-build`) builds the candidate and arms the gate.**
  It scans, commits onto the mirror's `main` lineage and force-pushes
  `rc/<version>` before the DMG build, then records `RC_COMMIT` and `RC_PARENT`.
- **The `rc-<version>` release is a draft, and `dmg-verify` is dispatched
  explicitly.** Never add `created` to its `release: types:` (ADR 0036).
- **A dispatch failure must print gh's own words.** `dispatch_dmg_verify` classifies
  through `release_dispatch_failure_class`.
- **Phase B (`--publish-verified`) promotes and never rebuilds.**
  `release_promote_preflight` refuses a moved rc or mirror `main`, a missing
  `RC_PARENT`, a `source_commit` mismatch and drifted hashes.
  See ADRs 0250 and 0042 for draft publication and source settlement.
- **The legacy one-shot has no rc gate**, and is held to both ADR 0039 rules.

#### The mirror's `main` is a linear release history (ADR 0039)

Release N's commit has release N-1's as its only parent. That parent must be the
object the mirror's `main` already holds, because a push sends every reachable
object while the scan inspects only the tip. All of it is in `release_tree.sh`:

- **`release_tree_ancestry_is_published` allows one parent**, exactly the mirror's
  `main`. **`RC_PARENT` is decided once**, in Phase A.
- **`release_main_push_decision` returns `published`, `lease`, `create` or
  `refuse`.** `lease` pushes with `--force-with-lease=refs/heads/main:<parent>`.
- **The mirror's `main` moves last (ADR 0642).** `release_mirror_main_advance`
  runs after every publish and never rewinds.
- **`release_mirror_history_check` runs on every publish path.** It refuses both
  fewer and more commits than tags, except an in-flight tag on a direct child of
  `main`. Never `git fetch --tags` here (ADR 0029).
- **`RELEASE_MIRROR_HISTORY_EXCEPTIONS` is re-verified against the live mirror
  every run.** A stale entry refuses, the SHA is the full 40 hex, and a human adds
  entries (`docs/temporary-measures.md`).

#### The mirror has one door: `release_tree_push` (ADR 0462)

Every write to the public mirror goes through `release_tree_push` in
`scripts/lib/release_tree.sh`. It refuses unless the ref is a release or e2e ref
(`main`, `rc/*`, `e2e/*`, `v*`, exactly `channel/beta`), the tree passes the scan and the ancestry is
published. `release_mirror_gate` points `remote.lucidos.pushurl` at a refusing
value, installed by `scripts/mirror-push-gate.sh`. `./scripts/check-mirror-pushers.sh`
fails `/harden` when any other tracked script pushes. Route the push through
`release_tree_push`; no other channel ref is allowed.

### The source side: main gets the bump, and the tag names it (ADR 0029)

- **The mirror's `v<version>` names the stripped commit, pushed by SHA.** The local
  and `origin` tags name the release commit.
- **`release_main_sync.sh` lands the bump** (`settle_and_announce_release`):
  fast-forward, else merge, else hard-fail after `merge --abort`.
- **A release ships its cut (ADR 0639).** A moved `main` never forces a
  re-fold. `--cut` never sets `BASE_REF_OVERRIDE`.
- **`LucidosReleased` fires only after the landing, tag and `origin` push.**
- **Skips reprint at the end in a `STILL OWED` block.** `origin` is never forced.
- **`PREV_TAG` is a semver sort, never `git describe`.**

### Notarization is resumable: never a foreground `--wait`

- **`build-dmg.sh` submits with `--no-wait` and persists the handle first**
  (`.lucidos/release-state/notarize-<version>.json`, `release_notarize.sh`). A
  killed waiter must cost a poll, not a rebuild.
- **One handle carries both submissions (ADR 0033).** `stage` is `app` or `dmg`,
  and every key is always written.
- **Resume with `release.sh --resume-notarize <version>`.** Adopt an unrecorded
  submission with `--adopt-submission` or `--adopt-app-submission`, never both.
- **The resume gate is strict (`release_notarize_resumable`).** Fields, hashes and
  `source_commit` must match, or the manifest would claim a commit the DMG never
  came from.
- **Credentials go through `notarytool_run`.** Never `--password` in argv, never
  `store-credentials`.

### Preparing a release unattended: preflight, deadline, abandon

None of `--prep-preflight`, `--notarize-deadline` or `--abandon` publishes, pushes
to `main`, creates a `v*` tag or publishes a Release. Preserve that.

- **`--prep-preflight` is read-only.** Exit 0 is GO, 10 SKIP, 1 ERROR. An
  unreadable mirror fails closed to skip.
- **`--notarize-deadline` stages nothing on expiry.** It replaces
  `NOTARIZE_POLL_TIMEOUT` and is refused with `--defer-notarization`.
- **`--abandon` refuses once `v<version>` is published.** It deletes a tag `main`
  never took.
- **Both Phase A entry points call `run_release_build_dmg`**, the one reader of
  build-dmg.sh's exit status.

### The release does not wait on Apple: deferred DMG (ADR 0027)

- **`--defer-notarization` defers only the DMG's verdict.** Phase A stages an
  unstapled DMG, Phase B publishes with the pending banner and keeps the staging
  inputs, and `release.sh --attach-notarized <version>` staples and re-stages.
- **The pending state is a manifest field, never a flag.**
  `release_staging_is_notarized` is the one question, and an absent key means
  notarized.

### The updater payload is repacked from the SIGNED app (the v0.19.0 bug)

`scripts/lib/updater_payload.sh` repacks the signed app:

- **Repack and re-sign after `sign_app_bundle`**, through `tauri_signer_sign_file`.
- **A round-trip gate and a publish gate check the bytes.** The publish gate asserts
  a Developer ID designated requirement at `stage_release_artifacts` and
  `upload_staged_assets`.
- **The verdict is re-derived from the bytes, never recorded in the manifest.**
- **Local builds fall back to the dev identity** in `scripts/lib/codesign.sh`.

### Signing, pairing and publish order

- **A bundled helper carries its own entitlements (ADR 0160).** The gate is
  running the signed bytes. See `docs/release-pipeline-notes.md`.
- **The notarize handle pins a SET.** The updater pairing is captured once,
  pinned with `cp -c`, never a hardlink, and checked before every irreversible
  step.
- **Every DMG discovery excludes `.rw.dmg` and `.zlib.dmg`.**
- **`latest.json` is attached last**, and its platform key comes from
  `lipo -archs` at build time, recorded as `platform_key`.
- **`release_sums.sh` signs `SHA256SUMS` before publish (ADR 0889).** The
  private key never reaches CI. Never change `LUCIDOS_FIRST_SIGNED_VERSION`.
  `check_signing_policy` blocks it.
- **Banner and changelog text come from `scripts/lib/release_notes.sh`.**
- **Ask once per release whether it needs a release notice.**

### Named update channels (ADR 0715)

- **Completed Phase A staging publishes to Local automatically**, including
  resume. Failures print the retry without failing Phase A. Local only advances;
  identical retries succeed. Discover its directory through the gateway CLI.
- Agents: `system-knowhow/lucidos-cli.md`.
- **rc builds stay local (ADR 0727).** Never reuse numbers or publish rc bytes
  publicly. Finals rebuild the last rc cut by default and retain every gate.
- **Beta reuses Phase A bytes after every rc install-smoke gate succeeds.**
  Only `release_tree_push` moves `refs/tags/channel/beta`.
- **Reserve before exposure.** Commit the private version/hash ledger before
  public mutation. Retired versions cannot be reused; assets are immutable.
- **Serialize publish, retire and refresh.** Stable stays the feed floor.
  Refresh failure prints `STILL OWED` without failing Stable.
- **Verify before advertising.** HEAD-check bundles; compare feed bytes at edge
  and origin. Deploy through the workspace, never CI.

Commands and retries: `docs/release-pipeline-notes.md`; tester flow: `docs/desktop-app.md`.

## Installer (`install.sh` + `uninstall.sh`)

- **The default path verifies the checksum, fail-closed.** `--dev` compiles from
  source in the foreground. `--from-tarball` installs offline.
- **The signed `SHA256SUMS` adds to the checksum, never replaces it (ADR 0889).**
  The trusted keys live only in `install.sh`; no variable or flag changes them.
- **Both front doors inline libs and stay bash-3.2 POSIX (ADR 0889).**
  Edit a lib, then run `scripts/sync-installer-libs.sh`.
  `scripts/lib/install_test.sh` enforces the subset.
- **The service is the gateway only (ADR 0014).** It stops on SIGUSR1, not SIGTERM.
- **Instances are slug-keyed**, and the port is a mutable property. A pinned
  `--port` fails closed on a foreign holder. `<prefix>/<slug>/port` is the
  discovery marker.
- **Wide TLS is opt-in.** Loopback serves https from the loopback CA.
- **Warn, never die:** the CLT preflight and CA trust step. **Degrade, never fail:** no
  service manager means a foreground launch.
- **`finish_install` runs `lucidos-gateway --build-id` once**, so a bad glibc
  fails at install time.
- **Uninstall keeps data unless purged.** Neither uninstaller removes the other
  vehicle (ADR 0189).
- **A fetched payload is content-sniffed before it reaches a shell, fail-closed.**
  Three sites do it (`docs/release-pipeline-notes.md`). A new site gets a sniff and
  a test.
- **`service.sh` splits pure helpers from effectful wrappers.** The launchd
  wrappers decide by observing `service_launchd_wait_gone`, never launchctl's exit
  code.
- **A piped one-liner installs the baked `LUCIDOS_DEFAULT_VERSION`**, since it has
  no `RELEASE` file.
- **The publisher serves only `install.sh` and `uninstall.sh`.**

### One source of truth for the version

`RELEASE` is the one source. `build.rs` reads it, `release.sh` rewrites
`install.sh`'s baked constant in the same step that bumps it, and the site
publisher pins the download links. `scripts/lib/version_sources_test.sh` enforces
it, and Phase A runs it against the worktree after both bumps.

### A release tag needs a clean blocker ledger

The gate reads the ledger from the workspace event store and checks fix ancestry against the cut.
Never write a waiver unattended; only a device tap counts.
Format, retry state and audit records: `docs/release-pipeline-notes.md` § Release blockers.
