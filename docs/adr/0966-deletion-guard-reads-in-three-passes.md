# 0966: The deletion guard reads a command up to three times: as typed, spelled out, and guessed. Only the first two may refuse

- **Status**: Superseded by [ADR 0988](0988-os-blocks-workspace-deletion.md)
- **Date**: 2026-12-29

## Context

The workspace floor ([ADR 0804](0804-workspace-floor-asks-when-unproven.md)) still missed forms that delete a whole workspace.
A list could be filled by index or by braces. The command itself could come from a variable or from `eval`.
It could also stand in a function, before a redirect as in `bash -c '…' 2>/dev/null`, or in text sent to a shell as in `echo '…' | sh`.
A folder could be the default of a variable, as in `"${WS:-my-workspace}"`, or a changed value, as in `"${F%/*}"`.

Reading more forms also reaches more ordinary folders. That raises two risks:

- A folder the guard only guessed at could be refused.
- The search for an unregistered workspace fails closed on a large folder. So `node_modules` in a list could be refused.

## Decision

This adds to ADR 0804 and [ADR 0962](0962-workspace-floor-reads-brace-and-loop-words.md).
The floor reads the whole command up to three times. A later reading only adds folders, and each has its own budget.

| Reading | Runs when | Reads also | Strongest verdict |
|---|---|---|---|
| Plain | Always | | Refused |
| Spelled | The command has one of the forms on the right | List indexes, braces inside a list, commands in a variable or handed to a shell, and what that shell gets beside its script | Refused |
| Guessed | The command has a default or a changed value | All of the above, defaults, changed values | Asks |

1. **A guess never refuses.** The shell picks between a variable and its default when it runs, so a guess is no proof.
2. **A default counts whenever the shell may use it.** The floor records whether each variable may be unset, empty or hold text.
   An assignment behind a condition, or in front of a command, only adds to that record.
3. **A folder only a later reading found needs a real find.** A search that did not finish gives no verdict there, unless the folder holds the home folder. A registered workspace is found without a search.
4. **A command that a later reading had to leave unread asks.** Any other limit of a later reading counts only when it found a deletion.

5. **A script gets its own variables and arguments.** In `D=ws1 bash -c 'rm -rf "$D"'` and `bash -c 'rm -rf "$1"' _ ws1` the folder is read in full, so the floor refuses.
   In `D=ws1 bash -c "rm -rf $D"` the outer shell fills `$D` first, so that value does not count.
   A script with a function, a `shift` or a `set` with words may change `$1`. Then each argument is doubtful, and the floor asks.

6. **Each reading follows functions, `eval`, traps and text written into a shell** as ADR 0962 says.
   So a default or a changed value counts there too.
   Text for a shell that holds the output of a command asks, as in `eval "$(cat x); rm -rf ws1"`.
7. **Text that names a variable set again since asks.** In `CMD='rm -rf "$D"'; D=build; eval "$CMD"` the floor cannot tell which `D` the text means.

8. **A `(` glued to the first word hides nothing.** The extra readings read `(D=ws1; rm -rf "$D")` as if a space stood after it.
   A value set in a subshell ends with it there. The plain reading keeps that value, as before.
9. **A function that runs its arguments gets one more plain reading.** In `run cd /srv; run rm -rf ws1` that reading follows the `cd` the arguments spell.
   A delete that the arguments spell counts as proof only in that reading. The extra readings treat a command from the arguments the same way.

## Rationale

One reading with a doubt on each value was the other choice. It would mix new guesses into verdicts that are certain today.
With separate readings, today's verdict stands by construction, and a mistake in a new form can only add a card.

## Consequences

- `rm -rf "${OUT:-build}"` and `rm -rf "${F%/*}/tmp"` stay clear, since the folder is read.
- `"${F%/*}"` asks even when the result is certain. One rule for all changed values is simpler.
- An empty default stays unread as a folder. As a command word it is left out, so `${SUDO:-} rm -rf my-workspace` asks.
- A brace inside a list is now read. ADR 0962 lists it as not read.
- An unregistered workspace deep inside a very large folder is not found by a later reading.
- A list given to `rsync` asks and is never refused, as before.
- Still not read:
  - Values from input or output, such as `read`, `mapfile` and `$(dirname …)`.
  - A script that a shell reads from a file, a download or a process substitution.
  - A pattern with a variable or a quote in it, and zsh modifiers other than `:h`.
  - The arguments of a function, and those after a script without quotes, as in `bash -c $CMD _ ws1`.
  - A folder that `env -C` or `sudo -D` sets, as in `env -C .. rm -rf ws1`.
  - Paths piped into a script, as in `ls | bash -c 'xargs rm -rf'`.
  - A quoted script of several commands, or a `cd` with a delete, after `if (…) then`. The parser rejects that form.
  - A few unusual nestings, such as `bash <<< "bash -c '…'"`, `echo "$((…))"` and `case … in a) (D=ws1; …)`.
  - An unknown word in front of a command, as in `$SUDO rm -rf …`. The guard cannot tell it from `$GIT rm`.
- The normal approval rules still see each of those.

## Alternatives considered

- **Refuse a default after `unset`.** The result is certain there, but it needs a proof that nothing set the variable in between.
- **Ask about every default and changed value in a delete.** Most cards would be about build folders, and people would learn to click them away.
- **Let an unfinished search count in every reading.** Then a large build folder in a variable would be refused.
