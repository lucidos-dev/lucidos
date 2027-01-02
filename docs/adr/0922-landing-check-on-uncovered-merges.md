# 0922: The landing lane runs the repository's landing check on a merge no harden certificate covers, before main moves; a failure resolves in a lane batch; amends 0463 and 0890

- **Status**: Accepted
- **Date**: 2026-12-22

## Context

A harden certificate covers one snapshot commit (ADR 0890). The landing lane
lands a *merge* of that snapshot onto the current `main`. Two places treated
"no shared path" as "no interaction":

1. **The clean pass** (`land_one`). Any merge with no textual conflict landed.
   Nothing checked the merged tree.
2. **The lane catch-up.** A catch-up whose paths were disjoint carried the
   certificate.

Three branches forked from one base. Each passed `/harden` against it, and
the lane landed them one after another. The third merged cleanly, but the
merged tree measured 1950.01 kB, over the 1950 kB first-paint budget
(ADR 0436, 0739). Every `vite build` on `main` then failed. Only the dev
build-watch alert caught it, after the fact.

A budget is a sum over the whole tree, so path-disjoint changes can break it
together. The same holds for any whole-tree build invariant, for example a
clean merge that removes an export one side still imports.

## Decision

The candidate merge's tree can differ from the certified commit's tree. Then
the lane runs the repository's *landing check* from the candidate commit,
under the merge lock, before `main` moves. A failed check sets the member
aside into a lane batch, as a conflict does (ADR 0463).

The contract:

- **Location.** `scripts/landing-check.sh` in the candidate commit, mode
  `100755`. Absent means the repository declares no check, and the merge
  lands as before.
- **Only an applied launcher runs.** The check runs outside the agent sandbox
  (ADR 0645). So the candidate's launcher must match the one on the main
  side. A change that adds or edits it fails the check, and lands only on a
  fresh `main` or through a hardened lane batch. Otherwise an agent could add
  a script that runs unconfined at Apply. Its helpers still come from the
  candidate, as Apply's own build of the merged tree does.
- **Arguments.** `<main side> <certified> <candidate>`, with cwd at the
  repository root. In the clean pass these are the tip, the snapshot and the
  landing merge. In a catch-up they are `main`, the pre-catch-up head and the
  caught-up head.
- **Scratch.** `LUCIDOS_LANDING_CHECK_SCRATCH` names a fresh directory under
  the workspace's `.lucidos/landing-check/`, keyed by a digest of the
  repository's git common dir. It sits outside the checkout, so a build there
  cannot resolve the lander's own `node_modules`. The engine removes it and
  prunes worktrees after each check.
- **Environment.** The check gets the engine's environment without the
  inherited secrets, and its output tail is masked (ADR 0516).
- **Exit.** Zero passes. Anything else fails, and the output tail reaches the
  lane thread's prompt. A crash, a missing interpreter or the 300 s timeout
  fails closed. The timeout kills the whole process group.
- **Catch-up.** A disjoint catch-up keeps the certificate only when the check
  passes. Otherwise it needs hardening.

This amends ADR 0890. A merge with a different tree from the snapshot needs a
passing landing check or a new certificate. It amends ADR 0463: a lane batch
also resolves a failed check.

## Rationale

- **Check the exact tree that lands.** Only the candidate merge shows a
  whole-tree interaction. Checking it before `main` moves keeps `main`
  buildable, rather than detecting the break after landing.
- **Pay only when coverage is missing.** If the merged tree equals the
  snapshot's tree, the certificate already covers it. A fresh `main` costs
  nothing.
- **The engine owns the primitive, the repository owns the check**
  (ADR 0505, 0746). The engine names no budget, tool or path list. Lucidos's
  check lives in `scripts/landing-check.sh` and `first-paint-growth.mjs`.
- **Every rule comes from the candidate** (ADR 0752). A change that edits the
  filter or the budget is judged by its new version. The launcher must load
  its helpers from the candidate, never from the lander's tree. The launcher
  itself is the one exception, for the sandbox reason above.
- **A failure is a conflict, not an error.** The lane thread trims or asks, as
  for any conflict. A broken check costs a lane thread, never a broken `main`.
- **Run under the merge lock.** The lane stays the one mover of `main`, and the
  check judges exactly the tip that lands. Lucidos's filter skips the build
  when no build input interacts, which keeps the wait rare.

## Consequences

- Most landings pay milliseconds: the tree comparison, then the repository's
  filter. A landing whose build inputs interact pays a candidate checkout and
  a Vite build under the merge lock.
- A lander without Node sends Lucidos frontend merges to a lane batch. That is
  loud and safe.
- Lucidos's check renders no codegen at landing time. A candidate whose exact
  rendering is not cached fails closed to a lane batch.
- No new event, column or migration. The set-aside reason rides on the
  existing lane batch.
- The main check (ADR 0464) still runs the engine suite after landing. The
  landing check is not a general semantic-merge check for Rust.

## Alternatives considered

- **B. Reject a stale-base certificate, re-harden or lane batch.** Prevents
  the break, but spends a coding-agent thread and a full `/harden` on most
  concurrent frontend changes. Too slow and costly for a common case.
- **C. Add `vite build` to the main check.** Detects the break only after
  `main` moved, which keeps today's failure.
- **D. Require budget headroom at `/harden`.** Makes the race less likely but
  does not close it.
- **E. Make the budget warn-only in `vite build`.** `main` still goes over
  budget. It moves the goalpost.
- **Run the check outside the merge lock, then re-validate `main`.** Avoids
  the wait, but adds a second retry loop beside the origin-push retries. Not
  worth it at today's landing rate.
- **A `LaneLandingRequested` event hook.** Hooks run outside the merge lock by
  invariant and judge the snapshot, not the merge. Hooks are workspace
  content; this check is repository content.
