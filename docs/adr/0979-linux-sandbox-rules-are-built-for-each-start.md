# 0979: Linux sandbox rules are built afresh for each start, and a folder is judged once

- **Status**: Accepted
- **Date**: 2026-12-30
- **Amends**: [0963](0963-engine-git-runs-in-the-agent-sandbox.md), whose cost for a crowded folder is now lower.

## Context

Landlock only adds access. A folder above a protected path therefore gets no
full rule, and each entry in it gets one of its own. A start in a workspace
beside 100,000 entries adds 100,000 rules, and each engine git call is a start.

With 63 protected paths such a start took about a second in a release build.
Three quarters of that was our own code, which compared each entry with each
protected path.

Plan: `docs/plans/2026-12-30-quick-linux-sandbox-below-crowded-folders.md`.

## Decision

1. **The rules stay the same**: one for each open entry beside a protected path.
2. **A folder is judged once.** Only an entry that a policy path names, or leads
   to, can differ from its folder. All others take the class of the folder.
3. **Each entry opens relative to its folder**, with the kind that the listing
   gave. If the kernel refuses folder rights on an entry, its real kind is read.
4. **Nothing is kept between starts.** Each start reads the policy and the
   folders of that moment.

## Rationale

The number of rules is fixed by what Landlock can express, so the work for each
rule is what can shrink. Judging a folder once cannot change a grant: every
policy path above an unnamed entry is also at or above its folder. A test
compares the two ways over thousands of generated policies.

A start in the crowded folder now takes about a quarter of a second or less.
The number of protected paths hardly matters any more.

## Consequences

- The cost still grows with the number of entries, at a much lower rate.
- A new list of paths in `Policy` must reach `Walk::named_in`, or its paths
  would take the class of their folder. The generated test must learn it too.

## Alternatives considered

- **Keep one ruleset for many starts.** A rule follows its entry, so an entry
  moved into a protected path would stay writable. An entry created later would
  have no rule, and git would fail in a new clone. A check of the folder's
  change time catches both, but a crowded folder changes all the time. A kept
  ruleset also holds each deleted entry on disk.
- **One rule on the crowded folder.** It would open the protected path below it.
- **A mount namespace.** ADR 0645 and 0968 rejected it: many machines block it,
  and root's files look foreign.
- **A longer timeout, or a special case for `/tmp`.** Both hide the cost, and a
  home or projects folder can be crowded too.
