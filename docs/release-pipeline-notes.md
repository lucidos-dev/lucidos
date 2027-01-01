# Release pipeline notes

Facts about building, signing and installing Lucidos that no ADR, script header
or workflow comment holds. The rule is `.claude/rules/build-release.md`.

## DMG layout without Finder

The v0.59.0 sandbox build failed when Tauri asked Finder to arrange the volume.
`build-dmg.sh` now asks Tauri for the app bundle only (ADR 0714).
`dmg_volume.sh` builds the image around the final app; `dmg_layout.py` writes
its five layout records, matching the shipped v0.58.0 window.
Never restore the Tauri DMG bundle or a CI-only layout bypass.
Run `bash scripts/lib/dmg_volume_test.sh` to check real image assembly and flags.

## Ask once per release: does it need a release notice?

The changelog says what changed. A release notice says what the user has to do
about it. It is the only surface that reaches the user unprompted, as a modal on
the first open after an upgrade.

Nothing derives a notice. A release that needed one and shipped without it tells
nobody, and the drift it caused sits silently in every workspace.

The test is narrow, and most releases correctly carry none. Write one when the
release leaves existing content or settings **stale rather than broken**, so
nothing errors and nobody notices.

- A renamed event that stops a trigger firing.
- A schema an app should migrate off.
- A setting that now wants configuring.

A new feature needs no notice, because the changelog covers it. For a release
that does need one, follow these rules:

1. Give each change one notice item in `release-notices.toml`.
2. Use the real shipping version for `since`. Items with that version appear
   in one release notice.
3. Append in release order and keep every item ID stable. The workspace
   remembers which item it last answered.
4. Say what to do in a one-line summary of at most 100 characters. Put the
   explanation and links under Read more.
5. Use conditions and supersession to show only the items that still apply.
   Carry the replaced item's checks and action forward.
6. Name the smallest relevant checks in the audit sections that own them.
   Add a separate action sentence when the user needs something else.

The engine combines the shown items' requests into Check my workspace. Got it
or a successful check answers the items shown. Closing keeps them owed.
Adding a notice item is an ordinary change on `main` before the cut.

## A bundled helper process carries its own entitlements

An entitlement belongs to one binary. The outer `.app` signature governs the app
process only. The engine and the gateway each need their own plist, applied to
that binary by name.

- `crates/lucidos-app/Entitlements.plist` covers the outer `.app` (the camera).
- `crates/lucidos-app/EngineEntitlements.plist` covers
  `Contents/Resources/lucidos-engine`.
- The engine embeds wasmtime and compiles a signer module, so it claims
  `com.apple.security.cs.allow-unsigned-executable-memory`.
- Release 0.32.0 shipped without that key, and macOS SIGKILLed the engine on
  every turn that reached a Wasm-signed proxy.

The gate runs the signed bytes. `sign_app_bundle` runs
`lucidos-engine --wasm-selftest` as its last step, after the outer codesign. A
readback says what the plist asked for. Only the run says what macOS allowed.
The difference is real: `allow-jit` reads fine and still crashes, because
wasmtime never asks for a `MAP_JIT` mapping.

Measure with a real Developer ID identity, never `-s -`. An ad-hoc signature does
not honour these keys the same way, and trusting it picked the wrong key first.
The static halves live in `build_dmg_test.sh`. See ADR 0160.

## Fetched payloads that reach a shell

Every place a fetched payload reaches a shell is sniffed first, and fails closed.
Production origins soft-404: they answer an unknown path with landing-page HTML
at status 200. `curl -fsSL` plus a non-empty test then passes, and the shell runs
HTML. There are three sites, all covered by `scripts/lib/install_test.sh`.

| site | reaches the shell via |
|---|---|
| `install.sh` bootstrap guard (dash re-exec) | `exec bash -s` (stdin) |
| `install.sh` `dispatch_uninstall` (fetched uninstaller) | `exec bash -s` (stdin) |
| `uninstall.sh` bootstrap guard (dash re-exec) | `exec bash -s` (stdin) |

- Each asserts that the payload starts with `#!`.
- Each feeds the payload on stdin. Linux caps one argument at 128 KiB, and
  the self-contained `install.sh` is larger than that.
- Both re-exec guards must stay POSIX sh, since they run before bash is
  guaranteed.
- No front door fetches a helper lib: each carries its libs inline (ADR 0889).
  So a piped run sources nothing it fetched.

## Release signing key

A signed GA release carries `SHA256SUMS` and `SHA256SUMS.sig`, an ECDSA P-256
signature that `install.sh` checks against its baked keys (ADR 0889).

**Signing follows the published installer.** `release_draft_ensure_signed` reads
the `install.sh` the mirror holds at the release's commit, never a working file.
It is a no-op while that file sets no `LUCIDOS_FIRST_SIGNED_VERSION`. Once set,
publication requires a verified signature, unless `--allow-missing-tarballs`
is set and there are no tarballs to sign. A failed read of the installer refuses
publication too.

The step, in `scripts/lib/release_draft.sh` and `scripts/lib/release_sums.sh`:

1. Verify what the release holds (`release_draft_sums_verified`). Stop here on a pass.
2. Download the release's tarballs and their `.sha256` sidecars.
3. Check each tarball against its sidecar, then write `SHA256SUMS`.
4. For a release that was already public, preserve every previously signed hash.
   If neither manifest asset exists, require terminal confirmation instead.
5. Sign it, and verify the signature against that installer's baked keys.
6. Attach both files with `--clobber`, then verify the release again.

Verification downloads `SHA256SUMS`, its signature and the `.sha256` sidecars
from the release. It compares hashes with the sidecars, not tarball bytes.

Every publishing path checks before and after the draft goes public. CI may
replace a draft's assets, so the same run can re-sign what it sees after
publication. A failure before publication leaves the draft intact. A failure
on the second check reports the release as public and stops before settlement.
`scripts/release.sh --publish-draft <version>` can resume either case when it
has local release state. Without that state, rerun the standalone publisher
from the same source commit to finish.

The release Mac locks signing and publication across local checkouts. It
rechecks whether the release is public after waiting for the tarballs.
`require_release_signing_credentials` test-signs before any build, so a bad key
fails before anything is pushed.

**After a platform backfill, re-run `--publish-draft <version>`.** CI attaches the
tarball and its sidecar, and holds no key. Until the re-run signs a manifest that
names the new tarball, `install.sh` refuses that platform. On a settled release,
the command checks or signs the manifest without moving the mirror or
announcing the release again.

**Recovering a public release with changed hashes.** The signer refuses to
overwrite a signed hash during a rerun. Verify that the replacement is intended
and compare it with trusted artifacts before removing both manifest assets.
Then rerun `--publish-draft <version>` at a terminal on the release Mac. Compare
the proposed hashes with the trusted ones and type the exact tag to sign them.

If you did not expect the pair to be absent, stop and investigate. A run without
a terminal cannot authorize first signing or recovery on a public release.

The `rc-<version>` draft carries no tarballs, so it is not signed. The RC front
door runs payload mode and installs nothing.

### Custody

| Key | Where it lives |
|---|---|
| Primary private key | the release Mac only, mode 0600, named by `LUCIDOS_RELEASE_SIGNING_KEY_PATH` |
| Recovery private key | offline storage, never on the release Mac |
| Both public keys | `install.sh`'s `release_signing_keys`, with fingerprints in `SECURITY.md` |

Neither private key may reach CI or the repository (ADR 0034, ADR 0031).
`release_sums_test.sh` fails if a workflow names the key variable.

The primary is a plain file with no passphrase. ADR 0889 records why.

### The signing policy check

Signing is on, and `LUCIDOS_FIRST_SIGNED_VERSION` never changes again.
`check_signing_policy` in `scripts/release.sh` runs when a release is cut and
before each phase that publishes it. It refuses:

- a version that its own `install.sh` would not check;
- a first signed version that differs from the previous release's;
- a release that `install.sh` on `main` would reject. lucidos.dev serves that
  copy, so a candidate cut before a key change must be cut again.

**Land a key change with no release in flight**, for that last reason.

### Making keys

1. Mount encrypted removable media on the release Mac, and check that it is there.
2. Run `scripts/release-signing-key.sh init --recovery-out <path on that media>`.
   Set `LUCIDOS_RELEASE_SIGNING_KEY_PATH` first: the primary goes there.
3. Eject the media and store it away from the Mac.
4. Bake the public keys into `release_signing_keys`, and list their fingerprints
   in `SECURITY.md`, in one commit.

`init` refuses, and writes nothing, when the recovery path's directory does not
exist. It cannot tell a mounted volume from a plain directory with the same
name. So step 1's check is yours: a recovery key written to the Mac's own disk
is not offline.

The tests bake their own keys into a copy of `install.sh`
(`scripts/lib/release_sums_fixtures.sh`), so they hold for any baked keys. One
case in `install_test.sh` runs the committed file, and expects a refusal.
The `install-smoke.yml` leg that installs over `file://` signs its CI-built
tarball the same way, with a throwaway key.

### Rotation

1. Add the new public key in release N, which the old key still signs.
2. Sign with the new key from release N+1.
3. Remove the old public key once no supported installer needs it.

### Compromise

1. Remove the compromised public key from `install.sh`, and from `SECURITY.md`.
2. With the recovery key, re-sign every release that must stay installable.
   Replace each release's `SHA256SUMS.sig` with `gh release upload --clobber`.
3. Make a new primary pair, and add it as in Rotation.

### Lost keys

No installed Lucidos checks these keys, so running installs are not affected.

**The primary is lost.** Nobody else holds it, so its public key stays baked.

1. Make a new pair, and add its public key as in Rotation.
2. Point `LUCIDOS_RELEASE_SIGNING_KEY_PATH` at the recovery key for release N, so
   saved installers accept it.
3. Sign with the new primary from release N+1.

**Both keys are lost.** No release can be built until new keys are baked.

1. Make two new keys, and add both public keys and their fingerprints.
2. Keep the old public keys, so older signed releases still verify.
3. Leave `LUCIDOS_FIRST_SIGNED_VERSION` unchanged.
4. Cut the next release from that `main`, signed with the new primary.

A saved `install.sh` from before step 1 refuses that release. Say so in its
release notes. A release signed by a lost key cannot gain a platform tarball
later: its own `install.sh` trusts only the lost keys. Cut a new release instead.

## Two installers, one `.app` layout

A machine can carry the `.app`, several `install.sh` instances and a source
checkout at once. Neither uninstaller can remove the other vehicle (ADR 0189).
Each one reports what it found and names the command that removes it.

The `.app` layout is written down twice. `crates/lucidos-installs` is the source
of truth. `service_desktop_app_paths` in `service.sh` mirrors its four constants
for the shell side. `service_test.sh` greps them out of the Rust and fails on
drift.

`install.sh` also says when it lands on the app's own port. The packaged gateway
cannot step aside, because the stable gateway port is an address that paired
devices hold. `report_coexisting_app` compares this instance's port with
`service_desktop_app_port`. Two ports get an info line. One shared port gets a
warning.

## Instance discovery is the `port` marker or the unit

`service_list_instance_names` lists the `<prefix>/*/` directories that carry a
`port` marker. It adds each service unit that belongs to the prefix, which finds
a data folder outside it (ADR 0959). A foreground install has no unit, so for it
the marker is the whole meaning of "installed":

- No marker means the instance is invisible to `--list`.
- No marker means `--all` never targets it.
- No marker makes `run_uninstall` return before the purge, which leaves the data
  directory and the shared runtime on disk.

Both launch shapes (service and foreground) write the marker.
The orderings stay deliberately different. `register_service` writes after its unit, so a failed registration leaves no marker. `launch_runtime` writes before an `exec` that never returns.

## Release blockers

The blocker ledger lives in the workspace event store. The Software Factory app
writes it, and `scripts/lib/release_blockers_ledger.py` reads it through
`lucidos events count` and `lucidos events query`. A ledger is keyed by the
repository's root commit. Recording a blocker needs no repository commit.

The reader projects the records into one row per blocker, under the header
`id state ref work_item title reason`:

- `open` refuses every cut.
- `fixed`: `ref` is the fixing commit; passes only when that commit is in the cut.
- `withdrawn` passes. Only a paired device may withdraw.
- `waived`: `ref` is one `N.N.N` version. Only a paired device may waive.

A ledger counts only once a paired device opens it. A void, also device only,
removes a rejected record. An agent's device-only record is listed as
unconfirmed and changes nothing. Any doubt refuses with exit 1:

- no CLI, a CLI failure, or unreadable output;
- a count that moved during the read, twice;
- no device ledger, or two;
- an unvoided rejected record, an unknown `v`, or an `invalid` blocker.

An unattended release never writes a waiver. There is no waiver flag.

The digest is the 12-hex prefix of `git hash-object` over the snapshot. The
report names the ledger, its sequence and the digest. The local tag message adds
the whole snapshot, which is the record of what the gate judged.
`release_blockers_ledger.py --until-sequence` replays the snapshot at that
sequence as a cross-check. The sequence is the highest one the read saw, and
Postgres allots sequences before commit. So an emit in flight during the read
can land below it, and the replay then differs.

The record format and the app's script: the app's `knowhow/release-blockers.md`.

Phase A records its gate trailer in verify-build state for deterministic retries.
Phase B reads the ledger from the workspace event store again without rebuilding the candidate.
Waivers appear in the gate report, STILL OWED and the local annotated tag.

`ReleaseGateChecked` emission is best effort. It carries `ledger`, `ledger_sequence` and `ledger_digest`.
Nightly preflight returns SKIP on refusal, with a `release_blockers` JSON field.
For `auto`, a version-specific waiver refuses until the version is selected.
The mirror workflow checks the public trailer before either tarball push arm runs.

## Local rc builds

Use `scripts/release.sh --verify-build --rc <target>` for local testing (ADR 0727).
The target is the next `X.Y.Z` final. Each invocation durably allocates a fresh
`X.Y.Z-rc.N`; failures and abandonment never free a number.
These builds create no public branch, draft or release and run no public install-smoke gate.
Both plist version keys retain the full prerelease version.

Completed staging publishes automatically to Local, including completed
`--resume-notarize <version>` runs. A Local failure prints
`STILL OWED: scripts/publish-local-channel.sh <version>` without failing Phase A.
The publisher discovers its directory through the gateway CLI, verifies the
staged signature and hashes, and uses the staged manifest's publication time.
It serializes writes and refuses older offers or changed bytes under an existing version.
An identical retry succeeds. Never construct the feed or copy the bundle by hand.

Build the final with `scripts/release.sh -c <notes> --verify-build <target>`.
Without `--cut`, it uses the last rc's recorded cut, even if main moved.
An explicit differing cut lists untested and omitted commits before confirmation.
The final rebuilds every artifact because the version is compiled in.
Its own bytes pass every existing blocker, front-door and install-smoke gate before publication.
Beta only accepts these gated final bytes; it never carries local rc builds.

After public final publication, cleanup removes that target's rc worktrees,
branches, staging and state. It preserves allocation history, the Local feed,
other targets and any final inputs awaiting deferred completion.
Tester steps: [Test an update before publishing](desktop-app.md#test-an-update-before-publishing).

## Named update feeds

Beta and Local carry the packaged Apple Silicon macOS app. Any gateway can save
that machine-wide selection when the install inventory finds a desktop app.
Headless-only machines support Stable and Custom addresses. Nightly has no publisher.

Agents read the Local staging directory through their own engine (ADR 0729).
Channel writes print `request_id:` and exit 3 until the owner grants Allow once.
Ask the question tool with that id, then rerun the exact command. Omit `--port`
on this path. Local publication retains every staging hash and version check.

`release.sh --publish-beta <version>` verifies the recorded Phase A identity,
current release blockers, and every install-smoke run for that rc commit. Both
source-install and DMG-verification jobs must have succeeded. It reserves the
bundle hash before public mutation, moves only the scanned `channel/beta` tag,
and uploads immutable assets to the Beta prerelease. Retries compare existing
bytes. They never replace an asset under the same name.

`release-channel-versions.tsv` stays private and survives abandonment. A new
Beta supersedes the previous active candidate. Abandonment retires the active
version without reviving older candidates.

Cached candidate feeds live under
`.lucidos/release-channels/`; both lock files live there. The producer commits
only the private ledger before continuing, keeping the source checkout clean.
A missing cache rebuilds from the reserved version and immutable GitHub signature.
A corrupt cache fails closed. Never point Beta at unrelated bytes under an exposed version.

Stable remains the hosted feed's floor. Stable publication requests a refresh
after announcing the release. A failed refresh prints `STILL OWED` without
failing Stable. Retry with `release.sh --refresh-update-feeds <version>`.

The release scripts write `artifacts/update-feeds/beta/latest.json` through the
workspace CLI, then emit `UpdateFeedPublishRequested` with these fields:

```json
{
  "channel": "beta",
  "version": "1.2.3",
  "feed": "artifacts/update-feeds/beta/latest.json"
}
```

The workspace publisher deploys that file to
`https://updates.lucidos.dev/beta/latest.json` on the public Pages project.
It must preserve the JSON bytes and serve without Access or redirects. Deploy
from the maintainer's machine; no Cloudflare deployment credential goes to CI.
The producer HEAD-checks the bundle URL first, then verifies identical feed
bytes through both an edge read and a cache-defeating origin read.

Serialize publisher runs. Always read the current workspace artifact when a run
starts, rather than caching an older request's contents. A delayed request must
not overwrite a newer feed. Emit `UpdateFeedPublished` only after the current
artifact is served, with the channel, version and public URL actually verified.
