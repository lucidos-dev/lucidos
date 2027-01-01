# 0947: /harden-project takes its scope from the live tree, reads a bounded part per run, reports before it fixes, and names no crate or folder

- **Status**: Accepted
- **Date**: 2026-12-27

## Context

`/harden-project` split the codebase with a hand-written table of eight chunks.
Crates were later split and moved, and nobody updated the table. By December
2026 it reached about 11% of the Rust source, and three of its folders were gone.
A run still ended with "Project is clean".

The tree also outgrew a single run. It holds about 1.1 million lines of
production code and 0.8 million lines of tests.

## Decision

`scripts/harden-project-chunks.sh` builds the chunks from `git ls-files` at run
time. The skill, the script and their data name no crate, module or source folder.

- A run reads at most eight chunks of 8,000 lines. One larger file may exceed that
  alone. The remaining files are listed as deferred.
- Without a path, the agent picks the scope by what the code does, starting with
  security-heavy code.
- Agents report first. A fresh context tries to refute each critical and high
  finding. Only confirmed ones are fixed, one commit each, and `/harden` reviews
  the result.
- `ProjectSweepCompleted` records each file as its path, its blob id and `clean`
  or `open`. The latest planned run wins.

## Rationale

**A list of our structure is a second copy of the tree.** It goes stale without
an error, and a sweep that misses code looks the same as a clean one. The live
tree cannot go stale.

**The blob id ties a result to the content that was read.** An edit makes the
file unread again, and no one has to remember to reset it.

**Verification comes before the fix** because a finder that may edit will act on
its own false positives. Those edits then need a review of their own.

## Consequences

- No run can claim that the whole project is clean. Each report names what is
  still unread.
- Covering the whole tree takes many runs. Unread files go before open ones, so
  an unfixed finding never blocks progress.
- A file that changes often is often unread.
- Problems that span modules need the separate `cross-cutting` run. Every report
  says when it last ran.
- Without a Lucidos thread there is no history. `plan --continue` then carries on
  from an earlier plan file.

## Alternatives considered

- **A maintained table of areas and priorities.** This is what went stale. The
  maintainer ruled out any copy of the structure.
- **A chunk list generated from the crate list.** It follows crate renames, but
  misses scripts, documents and every other language. It also ties the skill to
  one build tool.
- **Crediting a file by commit.** Every later commit would make the whole tree
  unread, or need a diff per file to decide. The blob id answers it directly.
- **The whole tree in one run.** It needs well over two hundred chunks. The
  findings would be too many to verify, and the fixes too many to review.
