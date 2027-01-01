# 0682: Main checks continue while red; a red starts its repair at once

- **Status**: Accepted
- **Date**: 2026-11-13, amended 2026-12-03
- **Amends**: [0464](0464-main-check-on-github.md), [0501](0501-main-check-names-failures-and-flaky-tests-do-not-block.md)

## Context

A red main stopped checks of later landings. One repair should own all
findings, reducing repeated hardening costs.

The first version of this decision also held automatic repair starts until
workspace work and machine builds had been idle for two minutes. That window
never cleared in practice: every repair from 1 to 3 December started from Fix
now. So every red main waited for the owner to tap a button.

## Decision

Checks continue while red, one at a time with coalescing. A newer failed check
updates the red under its existing repair owner. A newer pass closes it with
`passed_on_newer_main`; the failed verdict remains recorded as failed.

A fix landing closes red even while a check runs. That older check cannot reopen
red: its failure records `superseded_by_fix`, and a follow-up checks newer main.
Flaky findings share the existing repair owner.

Under the `here` setting, a red starts its repair at once, with
`started_by = auto`. There is no idle admission and no "Main is red"
notification: the repair thread is the signal. Automatic repairs use the
yielding background build class ([0683](0683-background-main-repair-builds.md)),
so they never take a build slot ahead of chosen work. Fix now remains an owner
action under any setting. A running repair is never stopped.

An automatic start fails closed. It needs a fresh read of the setting and the
verdict on record. A start whose durable `MainCheckRepairStarted` cannot be
recorded opens nothing and retries every 30 seconds. A fix thread whose latest
turn failed waits for Fix now and names the reason, so a spawn that always
fails cannot loop. The thread's own events carry that state, so it survives a
restart, and a manual Continue makes the repair run again.

## Rationale

Only the latest checked main determines red. Stable ownership avoids competing
repair sessions; retaining failed events preserves the audit history. The
background build class already protects chosen work, so an idle wait on top of
it only delayed repairs.

## Consequences

The scheduler changes reach source checkouts capable of running the main check;
packaged installs cannot run it. Build classes cover macOS and Linux source
builds. Hardening, E2E selection, releases and GitHub checks remain unchanged.
A later pass closes a waiting red but never stops a running repair.
Optional removal of touched WebKit checks is outside this decision.

## Alternatives considered

- Blocking later checks while red loses newer evidence and requires manual Close.
- One thread per finding repeats hardening and races other repairs.
- Stopping running repairs on new work discards paid progress.
- Waiting for two idle minutes before an automatic start: rejected on
  2026-12-03, because a busy machine never reaches the window.
