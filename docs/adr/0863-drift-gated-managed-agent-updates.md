# 0863: Drift-gated managed coding-agent updates

- **Status**: Accepted
- **Date**: 2026-12-05
- **Amends**: [0861](0861-managed-coding-agent-installs-and-updates.md):
  the update target for automatic and default manual updates.
- **Relates to**: 0031, 0388, 0715, 0831.
- **Amended by**: [0885](0885-unified-managed-coding-agent-updates.md) unifies managed updates for all four coding agents.

## Context

ADR 0861 lets an owner opt in to automatic updates of managed Claude Code and
Codex. An opted-in engine installs the newest upstream release within hours of
its publication. Nothing checks that the release still speaks the output the
engine parses. Claude Code's stream-json is parsed in
`crates/lucidos-agent-claude-code/src/parse.rs`. Codex's app-server JSON-RPC is
parsed in `crates/lucidos-agent-codex/src/codex_app_server_parse.rs`. A renamed
event or a moved field breaks every session for every opted-in user, on the day
upstream ships it.

Lucidos already detects that drift. Each fake agent under
`crates/lucidos-app/e2e/` has a `drift-check.mjs`. It replays scripted turns
against a real CLI and the fake, and compares only what the engine parses
(ADR 0388). The checks cost real model calls and need a signed-in account. They
run on a maintainer's machine, never on a user's. Pi avoids the problem with
a compiled pin that moves only after its contract suite passes (ADR 0831).

## Decision

**An update installs only a verified version.** A version is verified when it
passed the drift check, and a signed *verdict feed* says so. Automatic updates
and the default manual Update target the newest verified version. A newer
unverified release is held back, and Settings says why.

1. **Separate feeds under one domain, grouped by subject.** Public update
   metadata lives under `updates.lucidos.dev`. The target layout puts Lucidos
   update channels at `/lucidos/{stable,beta,nightly}/latest.json` and the
   coding-agent verdict feed at `/coding-agents/verdicts.json` plus
   `/coding-agents/verdicts.json.minisig`. Initial rollout adds only the
   `/coding-agents/*` route; existing Beta Pages and Stable URLs migrate in a
   follow-up.
2. **Two R2 buckets behind a tiny Worker isolate the two writers.** A
   stateless Cloudflare Worker routes `/lucidos/*` to a releases R2 bucket
   and `/coding-agents/*` to a verdicts R2 bucket. The releases bucket token
   stays on the release Mac. The verdicts bucket token stays on the cloud
   drift server and grants write access to that single bucket only. The
   Worker itself deploys by hand from the maintainer's Mac (ADR 0031).
3. **A dedicated verdict key signs the feed.** The engine bakes the public
   key list and verifies the detached minisign signature on every read. The
   updater key that signs Lucidos app bundles never signs verdicts. A verdict
   also needs a keyless macOS launch check on GitHub's runner.
4. **Each verdict binds a protocol revision and exact per-platform digests.**
   Each agent driver declares an integer *protocol revision*. A verified
   entry records that revision and the upstream SHA-256 digest for every
   supported platform target. An engine accepts a verdict at or below its own
   revision and requires downloaded bytes to match the signed digest.
5. **The feed can withdraw a version.** A withdrawn version is never a
   target. An engine that runs a withdrawn managed release rolls back to the
   newest verified release, automatically when auto-update is on.
6. **An unreachable or invalid feed fails closed.** The engine keeps the last
   valid feed it cached. With none, it targets nothing and installs nothing
   on its own.
7. **The owner can install an unverified version anyway.** It is an explicit,
   per-version action behind the owner-device gate. It never turns into a
   standing permission for automatic updates.
8. **Pi keeps its compiled pin.** The pin is a build-time verdict, already
   gated by the fake-pi drift check and `scripts/bump-pi.sh`. The feed format
   reserves room for Pi, but Pi does not read it.

### The feed

```json
{
  "schema": 1,
  "serial": 42,
  "issued_at": "2026-12-05T08:30:00Z",
  "agents": {
    "claude-code": {
      "verified": [
        {
          "version": "2.3.4",
          "protocol_revision": 3,
          "artifacts": {
            "darwin-arm64": { "sha256": "<64-hex>" },
            "darwin-x64": { "sha256": "<64-hex>" },
            "linux-arm64": { "sha256": "<64-hex>" },
            "linux-arm64-musl": { "sha256": "<64-hex>" },
            "linux-x64": { "sha256": "<64-hex>" },
            "linux-x64-musl": { "sha256": "<64-hex>" }
          }
        }
      ],
      "withdrawn": [{ "version": "2.3.6", "reason": "Sessions stop after a tool call" }]
    },
    "codex": { "verified": [], "withdrawn": [] }
  }
}
```

Target keys match the platform strings each agent driver resolves. `serial`
rises with every publish. The engine refuses a feed whose serial is lower
than the one it holds, so a replayed old feed cannot hide a withdrawal.

## Rationale

- **The harm is per user, so the gate sits in the engine.** Every install
  shape runs the engine, including headless ones with no app updater. A gate
  in the app would miss them.
- **Verdicts cost model calls, so one machine pays once.** One drift run per
  upstream release covers every user. A local check would bill each user,
  need dev tooling the release does not ship, and report a drift no user
  can fix.
- **A maintainer's own server produces it.** ADR 0031 keeps publishing to a
  `lucidos.dev` origin off public CI. CI would also need a paid Claude and
  ChatGPT login in its secrets. A server is always on, unlike a laptop, and a
  Lucidos gateway there already runs triggers.
- **Separate feeds, because cadences and keys diverge.** Lucidos channels
  publish on release cuts under the human-gated updater key. Coding-agent
  verdicts publish daily and withdraw immediately under the unattended
  verdict key. Combining them would couple both failure domains and signing
  authorities.
- **Two R2 buckets behind a Worker, not Cloudflare Pages.** A Cloudflare
  Pages deploy replaces the whole project manifest, so two writers would
  overwrite each other. Pages Edit tokens are also account-scoped, which
  would let an unattended server touch `lucidos.dev`. R2 tokens scope to one
  bucket, so neither writer can touch the other prefix, Pages, or DNS.
- **Exact per-platform digests in the feed.** A version-only verdict cannot
  detect upstream replacing bytes under the same version tag. Upstream
  release metadata already lists SHA-256 digests for every supported target,
  so signing them into the verdict feed closes that gap at tiny size cost.
- **The feed can only narrow what upstream offers.** Installation checks
  both the upstream manifest digest (ADR 0861) and the signed verdict digest.
  A forged feed could never introduce foreign bytes, and the signature stops
  it from unlocking an unverified release or hiding a withdrawal.
- **A dedicated key, because it must sign unattended.** ADR 0715 kept one key
  because both keys would sit on one machine. Here they would not: the
  updater key stays on the release Mac, and the verdict key lives on a server
  that signs without a person present. That key must not sign app bundles.
- **A protocol revision, because users run older engines.** A release that
  passed against today's fake may need a parser fix that older engines lack.
  Main's fake reflects main's parser. Recording the revision keeps a verdict
  true for exactly the engines it covers.
- **A revision, not a Lucidos version range.** The fake changes for test
  reasons too. Keying on the fake's history would hold users back for changes
  that touch no parsed shape. A hand-bumped integer marks only the changes
  that matter, and review can check it.
- **Fail closed, because the failure is silent.** A broken parser shows the
  user a session that stops or loses output. Staying on a working version
  costs nothing but a few days.
- **Pi already has the right shape.** Its pin moves with a Lucidos release and
  its drift check gates the bump. A feed would add a second path to the
  same answer.

## Consequences

- **Opted-in users trail upstream by up to a day.** The daily drift trigger
  sets the pace. A server that is down for days holds every user on the last
  verified versions, which is safe.
- **Drift needs a Lucidos release to clear.** When a release drifts, the fake
  and the parser change together, the revision rises, and the release is
  verified at the new revision. Users on older engines stay on older
  releases until they update Lucidos. Settings tells them so.
- **A revision bump must stay additive.** A parser at revision N must still
  read every release verified at a lower revision. Dropping an old shape
  needs its own decision.
- **The drift check is a floor, not a proof.** It covers the scripted
  scenarios. A release can pass and still break an unexercised path. The
  withdrawal list exists for that case.
- **A rollback can meet a newer session file.** A resumed session that a newer
  CLI wrote may not load in an older one. Running sessions keep their
  resolved release path through any swap (ADR 0861).
- **External and custom-path binaries stay ungated.** Lucidos does not manage
  them, so it neither holds nor rolls them back.
- **The verdict key is a new secret on that server.** Losing it freezes
  verdicts until a release ships a new public key. The engine accepts a short
  list of keys so a rotation can overlap.
- **The server holds a single-bucket R2 token for the feed.** It writes only
  to the verdicts bucket backing `/coding-agents/*` and cannot touch
  `/lucidos/*`, Cloudflare Pages, or DNS (ADR 0031).
- **Existing Beta and Stable URLs migrate later.** Routing only
  `/coding-agents/*` through the Worker leaves Beta Pages and Stable
  untouched while shipping the verdict gate. Moving Lucidos channels onto
  `/lucidos/*` (with a `/beta/latest.json` alias) stays a clean follow-up.

## Alternatives considered

- **One combined feed indexing Lucidos versions and coding agents.** Lost:
  daily agent checks or urgent withdrawals would have to republish the
  Lucidos release feed and reconcile two different signing keys. Every
  Lucidos release would also need maintenance in the feed, leaving dev builds
  without an entry.
- **Share the Beta Cloudflare Pages project.** Lost: Pages deploys replace
  the full manifest, and Pages Edit tokens are account-scoped across all
  Pages projects.
- **Version-only verdicts without signed SHA-256 digests.** Lost: upstream
  could silently republish different bytes under an already-verified version
  tag.
- **Ship a maximum version in each engine build.** Lost as the main source: a
  Claude Code release would reach users only with the next Lucidos release.
  Pi keeps this shape because Pi releases rarely and needs the pin anyway.
- **Embed a verdict snapshot in each build as an offline floor.** Lost: it
  helps only an engine that reaches Anthropic or GitHub but not our feed.
  It costs a release-time commit and a second code path.
- **Run drift checks in GitHub Actions per upstream release.** Lost: it puts
  paid model logins in CI secrets, and ADR 0031 keeps `lucidos.dev`
  publishing off CI.
- **Run the drift check on each user's machine.** Lost: it bills every user,
  needs the fakes and Node, and gives a verdict the user cannot act on.
- **No signature, HTTPS from our origin only.** Lost: a Cloudflare account or
  DNS compromise would steer every opted-in engine. A signature is a few
  hundred lines of verification.
- **Sign with the updater key.** Lost: the trigger signs unattended, and that
  key also signs app bundles.
- **A standing "allow unverified updates" switch.** Lost: it rebuilds the
  ungated auto-update this ADR removes. An owner who wants every release
  points Lucidos at their own binary.
