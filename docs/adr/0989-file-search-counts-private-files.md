# 0989: File searches name what they left out, and count private files without naming them

- **Status**: Accepted
- **Date**: 2027-01-01

## Context

`glob_files` and `grep_files` dropped some entries without a word: files the
agent sandbox hides, links, nested repositories and folders git could not open.
An agent then reported "not found" for something nobody searched.

`grep_files` already answered with a `skipped` list. It covered only files it
had tried to read.

## Decision

- Both tools name what they left out in `skipped`, as `path` and `reason`.
- Private entries are one item with a `count` and no path.
- The private count covers the whole searched tree. The caller's pattern does
  not change it.
- A link is never followed. It is named unless the search covers its target
  under the target's own path.
- Folders a search leaves out by design, such as gitignored ones, are not named.

## Rationale

The sandbox (ADR 0645) stops an agent from listing a private folder, so a name in
it is something the agent cannot see. A count that followed the pattern would
leak the name too. An agent could try `sealed/a*`, `sealed/b*` and so on, and
watch the count change.

## Consequences

- A narrow search of a tree with private files still carries the count, even when
  none of them matches the pattern.
- A link to a private target is counted, not named. So is a link that only
  passes through a private folder, and one whose private target does not exist.
  An agent can make such links itself. A different answer for a missing target
  would confirm a guessed name.

## Alternatives considered

- **Name a private file's path.** Rejected: it shows what the sandbox hides.
- **Count only the private files the pattern matches.** Rejected: it confirms a
  guessed name.
- **Name every link.** Rejected: `node_modules/.bin` alone would fill the list
  with files the search did cover.
