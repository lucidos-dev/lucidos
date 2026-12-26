# Security Policy

This document lists which versions receive security fixes and how to report a
vulnerability privately.

## Supported Versions

Lucidos is **pre-1.0**. Only the **latest release** receives security fixes.
There are no long-term support branches. The latest release is the newest `v*`
tag on [GitHub Releases](https://github.com/lucidos-dev/lucidos/releases).
Please reproduce there before reporting.

| Version | Supported |
|---------|-----------|
| Latest release | ✅ |
| Any earlier release | ❌ |

At 1.0 we will revisit this policy and define a longer support window.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues,
discussions, or pull requests.**

**Primary channel: GitHub private vulnerability reporting.** Report through
GitHub's built-in private reporting:

1. Go to the repository's **Security** tab:
   <https://github.com/lucidos-dev/lucidos/security>
2. Click **Report a vulnerability** to open a private advisory.
3. Describe the issue (see "What to include" below). Only you and the
   maintainers can see the report.

We discuss and fix the issue in that private advisory. We coordinate disclosure
and credit through it as a GitHub security advisory.

> **There is no email channel.** Use GitHub private reporting above. Do not rely
> on `security@lucidos.dev` until this page lists it as a working fallback.

### What to include

Include as much of this as you can:

- The version / release (or commit) you reproduced on.
- The type of issue and the affected component or surface (engine, frontend,
  workspace data, an app, a trigger, the JS SDK, …).
- Steps to reproduce, including any proof-of-concept.
- The impact: what an attacker could do.
- Any suggested mitigation.

## What to expect

- **Acknowledgement** that we received your report, as soon as we can.
- An initial assessment and, where relevant, a request for more detail.
- Coordination on a fix and a disclosure timeline. Lucidos is a small, pre-1.0
  project with no dedicated security team yet. Please allow reasonable time for
  a fix before any public disclosure.
- **Credit** in the advisory and release notes, unless you ask to remain
  anonymous.

## Scope

Lucidos is local-first: you own and run your own workspace, data, and LLM
credentials. The most useful reports concern the engine, the frontend, the
handling of workspace data or credentials, or the app/trigger/SDK execution
surfaces. An issue may be out of scope if an attacker must already have full
local access to your machine. An issue that depends on a third-party service
outside this repository may also be out of scope. When in doubt, report it and
we will decide together.

## Release signing keys

`install.sh` checks each release's `SHA256SUMS` against an ECDSA P-256 signature,
`SHA256SUMS.sig`. It trusts only the public keys baked into `install.sh`, in
`release_signing_keys`. The check applies from the version that
`LUCIDOS_FIRST_SIGNED_VERSION` names in that file. Older releases install on
their sha256 checksum, with a warning.

Compare the fingerprints below with the ones the
installer prints, and with the `install.sh` you downloaded. Each is the SHA-256
of the key's DER encoding:

```sh
openssl pkey -pubin -in key.pem -outform DER | openssl dgst -sha256
```

<!-- release-key-fingerprints: one `- <hex> (<role>)` line per baked key; install_test.sh pins this list to install.sh -->
- `79dc290879474a4e2b14a012426cdbc76c6ccd37ac609d0bbbcd69371af037ec` (primary)
- `1ab6b5cdf69e119443a7c34fa436e895ced6ad011568a4797513438253d67f76` (recovery, offline)
<!-- /release-key-fingerprints -->

A compromised key is removed from `install.sh` in the next release, and the
releases that must stay installable are re-signed with the offline recovery key.

A saved copy of `install.sh` knows only the keys it was saved with. If it refuses
a newer release, download `install.sh` again and compare its key fingerprints
with the list above.

### Mirrors and forks

`install.sh` checks the signature wherever the release comes from. No flag or
variable turns the check off.

- **A mirror of Lucidos releases** copies `SHA256SUMS` and `SHA256SUMS.sig`
  unchanged, beside the tarballs and their `.sha256` files. `--base-url` then
  works as before. Without both files, the installer refuses a signed release.
- **A fork that signs its own builds** makes its own keys and signs each release
  with the commands below. It replaces the keys in `release_signing_keys` and
  sets `LUCIDOS_FIRST_SIGNED_VERSION` to its first signed release. It also lists
  its fingerprints above.
- **A fork that does not sign** empties the key block and sets
  `LUCIDOS_FIRST_SIGNED_VERSION` to an empty string, both in the same change.
  Its installer then checks the sha256 checksum only.

Make a key once, and keep `release.key` private:

```sh
(umask 077 && openssl ecparam -name prime256v1 -genkey -noout -out release.key)
openssl ec -in release.key -pubout -out release.pub.pem
```

Sign each release, in the directory that holds all its tarballs:

```sh
shasum -a 256 lucidos-*.tar.gz > SHA256SUMS
openssl dgst -sha256 -sign release.key -out SHA256SUMS.sig SHA256SUMS
```
