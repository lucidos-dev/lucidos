# 0961: A possibly half-emptied Trash entry warns, and is never blocked or deleted

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

Older versions emptied Trash by deleting each entry in place. An interruption
could leave an entry with files missing, while its journal still said
"completed". The row looked healthy, and Restore reported plain success.

No list of an entry's files was ever saved, so nothing can prove a loss.

## Decision

Lucidos warns when a folder in a completed entry changed after an Empty Trash
batch named it. The warning shows on the row, in the confirmation and after
Restore. Restore stays available, and nothing is deleted without a new
confirmation.

An entry that lost its recovery copies is different. Without the database copy or
the saved Git records, a restore could never finish. That entry offers no
Restore, and the row names the folder that holds the remaining files.

## Rationale

Removing an item updates the time of the folder that held it. An untouched entry
has no such change after the batch began. The time shows that something changed,
but not who changed it. That is enough to warn, and too little to refuse: the
remaining files may be the ones the user wants.

A batch on its own is no evidence, because a user can open the confirmation and
walk away. The time of `workspace/.lucidos` is ignored, because a refused restore
takes engine locks there.

## Consequences

- The warning can be wrong if another program changed a folder in the entry.
- It misses an entry when the clock moved backwards or a copy tool reset the
  folder times.
- It also misses one that lost only items directly in `workspace/.lucidos`.
- Without folder creation times, it also misses an entry that lost only whole
  items at its top level.
- The suspicion is saved in the journal when a restore begins, because the restore
  itself changes folder times.
- Database entries never get this warning. Their two files are each checked
  directly.

## Alternatives considered

- **Block Restore on suspicion.** It strands the remaining files on a guess.
- **Delete the entry, since the user asked for that once.** ADR 0620 refuses to
  delete anything without proof and a current confirmation.
- **Warn for every entry a batch names.** It would warn about intact entries, so
  users would learn to ignore it.
- **Restore without the recovery copies, as plain files.** More work for a rare
  case, and the files can still be copied by hand.
