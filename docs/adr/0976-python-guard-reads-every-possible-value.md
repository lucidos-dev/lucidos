# 0976: The deletion guard reads every value a Python name may have, and an extra value only asks

- **Status**: Superseded by [ADR 0988](0988-os-blocks-workspace-deletion.md)
- **Date**: 2026-12-30

## Context

The workspace floor ([ADR 0804](0804-workspace-floor-asks-when-unproven.md)) reads which folder a Python `rmtree` deletes.
For a name it took the last assignment above the delete, in whatever branch that stood.
So a harmless value in an `if` hid the dangerous one before it.
Common starts and steps, such as `Path.home()` and `.parents[1]`, were not read, or were judged at the wrong folder.

## Decision

1. **The guard reads each value the name may have at the delete.** The last one above it stays the likeliest, with the verdict it had before.
   Each other value is an extra one. It may ask, and never refuses. The doubt follows a value into a second name.
2. **An assignment replaces an earlier one only when it surely runs after it.** That holds in the same block, or in a block around the earlier one.
   A `break` or `continue` that may skip it keeps the earlier value in doubt.
3. **One branch of an `if` does not reach another**, unless a loop encloses both. Then an earlier round may have set the value, so it asks.
4. **A value from another function counts only when it is the last one above the delete**, as before.
5. **A folder that only the new reading names needs a real find.** This is decision 3 of [ADR 0966](0966-deletion-guard-reads-in-three-passes.md), now for Python too.
6. **More values than the guard can follow ask**, but only where the delete reads that name.

## Rationale

A full analysis of the code is out of reach, and a guess must not refuse ordinary work.
Blocks and their order are enough to tell a replaced value from a possible one.

## Consequences

- A name reused in straight-line code still reads as its last value.
- An `if` value no longer refuses a delete in its `else`. In a loop that shape asks, where it was refused before.
- A default that every branch replaces still asks, because the guard does not check that an `if` covers all cases.
- An unregistered workspace deep inside a very large folder is not found by the new forms.
- Still not read:
  - A folder from the environment, and `__file__`.
  - `os.chdir()` before a delete.
  - A value from a function call, an f-string, an unpacked tuple, `:=` or `iterdir()`.
  - A value kept because an error left a `try` early, or a `return` that runs a `finally`.
  - Delete calls other than `rmtree`.
- The normal approval rules still see each of those.

## Alternatives considered

- **Refuse on any possible value.** A build folder in one branch and a workspace in another would then block the agent, with no way for the owner to allow it.
- **Ask about every name with two assignments.** Most cards would be about reused names, and people would learn to click them away.
- **Run Python's own parser.** The guard would depend on a Python install, and would differ between machines.
