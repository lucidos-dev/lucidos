# 0889: The front doors inline their helper libs, and each release ships a signed SHA256SUMS the installer verifies with openssl

- **Status**: Accepted
- **Date**: 2026-12-11
- **Amends**: ADR 0625, the consequence that the piped `install.sh` checks only
  the checksum "because a POSIX shell cannot verify the signature".

## Context

Every promotion channel points at `curl -fsSL https://lucidos.dev/install.sh | sh`.
A wary reader raises two questions about it.

1. **Does it run code I did not read?** It did. A piped `install.sh` fetched six
   helper libs from `<origin>/scripts/lib` and sourced them. `uninstall.sh` did
   the same for `service.sh`. Only an HTML sniff guarded them.
2. **Does the checksum prove anything?** It proves integrity, not origin. The
   tarball and its `.sha256` come from the same release, so whoever can replace
   one can replace both.

Neither was an exploitable hole: the libs came from the same origin as the
installer. They only defeated reading.

## Decision

**The committed `install.sh` and `uninstall.sh` are self-contained.** Each lib
they need sits inline between generated markers:

```sh
# >>> inlined from scripts/lib/service.sh (generated: edit the lib, then run scripts/sync-installer-libs.sh)
...
# <<< inlined from scripts/lib/service.sh
```

`scripts/sync-installer-libs.sh` writes the blocks, and its `--check` runs in
`/harden`. It refuses a lib that sources a file, so an inlined lib only defines.
The fetch, `_source_libs` and `LUCIDOS_LIB_BASE_URL` are gone. The front doors'
only fetches are the release artifacts, the dash re-exec of the piped script,
and `uninstall.sh` for `--uninstall`.

**Each release ships `SHA256SUMS` and `SHA256SUMS.sig`.** The manifest lists the
four tarballs by filename, so the version is bound into what is signed. The
signature is ECDSA P-256 over SHA-256. The installer verifies it with:

```sh
openssl dgst -sha256 -verify <pubkey.pem> -signature SHA256SUMS.sig SHA256SUMS
```

The per-tarball `.sha256` check stays, unchanged and mandatory. The signature is
an extra gate, never a substitute.

**Policy.** Anything an attacker can influence fails closed: a missing manifest
or signature, a signature no baked key verifies, a missing or wrong manifest
line. A missing `openssl` warns and continues on the checksum, because an
attacker controls the network, not the user's installed tools. A version below
`LUCIDOS_FIRST_SIGNED_VERSION` installs on the checksum, with a warning.

**Keys.** The primary private key lives only on the release Mac, named by
`LUCIDOS_RELEASE_SIGNING_KEY_PATH`. A recovery key stays offline. Both public
keys are baked into `install.sh`, the one definition, with fingerprints in
`SECURITY.md`. No environment variable or flag swaps the trusted keys: the keys
are what the reader read.

**Custody.** The primary is a plain file, mode 0600, with no passphrase. The
recovery key is written straight to encrypted removable media and stored away
from the Mac. A release runs unattended, so anything that unlocks the primary
must sit on the same Mac. Malware running as the owner could read both.
FileVault covers a stolen disk, and the recovery key covers a lost file.

**Key loss.** No installed copy of Lucidos holds these keys. The `.app` updates
with its own updater key, and a headless update fetches a fresh `install.sh`. So
a lost key stops new releases until new keys are baked, and nothing else. Only a
saved `install.sh` refuses releases signed by a key it does not know. The
procedures are in `docs/release-pipeline-notes.md`.

**Signing.** The release signs between "every asset attached" and "publish",
inside `release_draft_wait_then_publish`. `scripts/lib/release_sums.sh`
re-checks each tarball against its `.sha256`, signs, and verifies its own
signature against the baked keys before it uploads. A failure at this check
leaves the draft unpublished. A release allowed to ship without any tarballs
has no tarball manifest to sign. `scripts/release-signing-key.sh init` makes
both key pairs once.

**Signing is required exactly when `install.sh` sets `LUCIDOS_FIRST_SIGNED_VERSION`.**
The release reads that one value, so the installer and the release cannot
disagree about whether a version is signed. For an `install.sh` that leaves it
empty, the step logs and skips. The `rc-<version>` draft is not signed: it carries no tarballs, and the RC
front door installs nothing.

## Rationale

**Committed inlining makes the tested file the shipped file.** A reader can diff
lucidos.dev's copy against the tagged file on GitHub. The only expected
difference is the publisher's `LUCIDOS_INSTALL_URL` line. Raw GitHub, forks and
the checkout all run the same bytes. The cost is about 1,700 duplicated lines in
git, which the sync check keeps honest.

**`openssl dgst -verify` is the one verifier a bare box has.** Every Mac ships
`/usr/bin/openssl` (LibreSSL). On Debian and Ubuntu it arrives with
`ca-certificates`, which `curl` needs for HTTPS anyway. Fedora and Arch install
it by default. P-256 is the curve LibreSSL and OpenSSL 1.1 and 3 all verify with
that one command.

**What it buys.** An installer that checks signatures refuses replacement
bytes unless a trusted key signed their hash. This holds for GitHub Releases,
mirrors and custom `LUCIDOS_RELEASE_BASE_URL` hosts. Replacing a tarball and
its `.sha256` does not replace the signed hash.

**What it does not buy.** The release Mac signs the tarballs CI built, after
checking each against its own `.sha256` file. It does not rebuild them. CI can
still supply bytes that the publishing run signs, including replacements during
the draft window. Checks of an existing signature compare the manifest with
sidecars, not tarball bytes. The installer checks the bytes it downloads.

A compromised
lucidos.dev origin alone can still serve an installable runtime, for a piped
install: it can serve a different `install.sh` with its own key. That is
inherent to `curl | sh`. The reader's defence is the diff against GitHub and the
fingerprints in `SECURITY.md`. A compromised release Mac is not blocked either;
it already holds the updater key and the Developer ID.

## Consequences

- The site publisher uploads `install.sh` and `uninstall.sh` and no
  `scripts/lib/*.sh`. The publish route set is those two paths.
- `front-door` rung 1 and `front-door-parity` assert each served front door pins
  its own origin and fetches no helper code.
- `loopback_curl.sh` no longer sources `storage_root.sh`; its callers do.
- A second release key exists beside the updater key. ADR 0715's one-key rule
  covers the app's update channels. The front door needs a key a bare shell can
  check.
- The signer reads its keys and first signed version from the `install.sh` at
  the published commit. The publishing run checks before and after the draft
  goes public. It can re-sign if CI replaced an asset during that run.
- A rerun on an already-public release refuses to change signed hashes. A
  platform backfill can add a hash without replacing an old one.
- To authorize a replacement, verify the artifacts independently and remove
  both manifest assets. Rerun `--publish-draft <version>` on the release Mac.
  The signer shows the exact hashes and requires the operator to type the tag
  at a terminal. The missing pair alone is not authorization.
- A runtime installed without `openssl` from a download or local tarball
  with a signed manifest carries a `.checksum-only` file. A signature-verified
  runtime writes a matching random token to `.signature-verified` and a
  sibling proof file beside the runtime dir. Unpacked trees are stripped of
  both markers before writing. A later install replaces any runtime for a
  signed release that lacks that matching pair once it verifies the signature.
- Signing is on: `install.sh` bakes both public keys and sets
  `LUCIDOS_FIRST_SIGNED_VERSION`. An empty key list with a set version fails
  closed, so no half-enabled state installs unchecked.
- `LUCIDOS_FIRST_SIGNED_VERSION` never changes again. Raising it would drop
  signed releases to the checksum. `check_signing_policy` in `release.sh`
  refuses a cut that changes it.
- lucidos.dev builds `install.sh` from source `main`, not from the release tag.
  So `check_signing_policy` also refuses to publish a release that `main`'s
  installer would reject. A key change lands with no release in flight.
- A mirror must copy `SHA256SUMS` and `SHA256SUMS.sig`. A fork bakes its own
  keys or turns the check off. `SECURITY.md` has the steps.

## Alternatives considered

| Option | Why not |
|---|---|
| Bundle the libs at publish time | The publisher lives on the owner's Mac, outside the repo. The bundle would be a second, untested artifact, and raw GitHub and forks would stay unbundled. |
| Reuse the Tauri updater key (minisign, Ed25519) | No tool on a bare box verifies minisign. LibreSSL on current macOS cannot verify Ed25519 with `openssl`. |
| `ssh-keygen -Y verify` (SSHSIG) | Present on every Mac, but absent from minimal Linux images more often than `openssl`. |
| Sigstore or GitHub artifact attestations | Verifying needs `cosign` or `gh`. It also attests the CI build, which is the party we want to stop trusting alone. |
| Encrypt the primary, passphrase in the macOS login Keychain | It helps only when the file alone leaks, through a backup or a synced folder. A locked Keychain stops a release run over SSH. Offered to the owner; not chosen. |
| GPG | Not installed on macOS, and keyring handling is a reader's nightmare. |
| Fail closed when `openssl` is missing | An attacker cannot cause the absence, and it degrades to today's checksum. Offered to the owner at approval; not chosen. |
