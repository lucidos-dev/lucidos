# 0962: The workspace floor spells out braces and loops, and asks about a name it cannot read only beside a registered workspace

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

The workspace floor ([ADR 0804](0804-workspace-floor-asks-when-unproven.md)) compared each deleted path as it was typed.
So `rm -rf ~/workspaces/{a,b}` and `for w in a b; do rm -rf ~/workspaces/$w; done` matched nothing.
A broad saved permission then ran them with no card.
A path with a name nothing in the command sets, as in `rm -rf ~/workspaces/$w`, was also clear.

## Decision

This adds to ADR 0804. Its three verdicts and lanes stay as they are.

1. **The floor spells out what the command itself says.** It expands braces into words first, then picks out the folders.
   A `for` loop is read once per word of its list. The verdict is the one the spelled-out command gets.
2. **A name the floor cannot read stands for any one name in its folder.** Such a name is a variable the command never sets, command output or a sequence like `{1..3}`.
   A brace list of over 64 words, and a loop too long to repeat, count as one too.
   The floor answers `Unproven` only if a registered workspace, or a folder that holds one, sits right in that folder.
3. **The comparison uses names from the workspace registry.** It never reads the folder on disk.
4. **A long list with an item that is no plain name always asks.** It may stand for any path.

The check for the root and home folders uses the same brace words. A name the floor cannot read never counts there.

## Rationale

A brace list and a loop list are in the command, so reading them is proof and no guess.

An unread name is no proof. Asking about each one would raise a card for `rm -rf "$BUILD_DIR"` and `rm -rf build/$x`, which agents run all day.
The folder around the name is usually plain text, and it settles nearly every case.

The scan for unregistered workspaces reads the disk and fails closed on a large folder. Used here, it would raise a card for `rm -rf /tmp/$x`.

## Consequences

- An unregistered workspace is not matched by a name the floor cannot read. Its full path is still refused.
- `rm -rf "$w"` asks when the command runs in the folder that holds the workspaces.
- `rm -rf ~/$x` asks when the workspaces sit below the home folder.
- A trigger or background task cannot ask, so there an unread name beside a workspace is refused (ADR 0804).
- The floor judge may clear such a match ([ADR 0929](0929-judge-clears-unproven-workspace-floor.md)).
- Braces around the command word are spelled out too, so `{rm,-rf} <path>` gets the verdict of `rm -rf <path>`.
  `{rm,ls} -rf /` runs `rm ls -rf /`, so it is refused.
- A loop with a `cd` in its body is read in three ways, since no single one is right:
  - Each round starts in the folder the loop started in. This is how the floor read a loop before.
  - Each round starts where the last one ended, and each `cd` runs.
  - Each round starts in any folder an earlier round may have reached, up to 32 of them. Here any `cd` may fail, so a match asks and never refuses.
- That third reading leaves a folder only at a `cd` that surely ran, as in `cd X || exit` or inside an `&&` chain.
  A `cd` after `||`, after `!`, in a pipe or in the background only adds a folder.
- A folder left that way comes back when the `&&` chain ends, and when the branch, group, subshell or inner loop around the `cd` ends. Each new round brings all of them back.
- So a loop that climbs past the workspaces with `cd .. || exit` and then deletes may ask, though `exit` makes it safe. One rule for all is simpler to trust.
- A `done`, `fi` or `esac` ends a part only where the shell reads a keyword.
  So a `done)` pattern or a `(done failed)` array ends no loop.
- So `for d in a b; do cd $d; rm -rf *; cd ..; done` asks when the workspaces sit just above. If a `cd` fails there, the loop does delete them. With `cd $d || continue` it stays clear.
- A delete after a `case` pattern or a function header gets the verdict of the same delete on its own line.
  A `;;` ends a command, and a folder change in a branch may be skipped.
- A function body counts where a command calls the function, with the folders and variables of that call.
  Without a call, its first command is not read, so a script that only defines a cleanup function stays clear.
- After a call the caller keeps its folders and variables, so a call never hides a delete.
  A folder change in the body adds a folder, unless its name holds a variable.
- A `cd` inside a subshell of a function body ends with that subshell, so it adds no folder to the caller.
  A `cd` in a pipe adds one, since Zsh runs the last command of a pipe in the shell itself.
- The floor follows up to 32 folders at once. Past that, only a delete of a relative path asks.
  A command that deletes nothing stays clear, however often it changes folder.
  Six `case` branches with a relative `cd` each pass the limit, so `rm -rf build` after them asks.
- Each body a name got so far is read. Calls take their text from the budget of the loops.
  A call past that budget, or nested too deep, asks.
- A delete of an argument gets the verdict of the same delete written out, as in `f() { rm -rf "$1"; }; f DIR`.
  The floor reads `$1`, `"$@"`, `"$*"`, `${1:-word}` and `for x; do`, also in a call inside the body and in `eval` text.
- The words of the call decide which argument is which. bash splits an unquoted variable and zsh does not, so both readings count.
- After a word that may pass any number of arguments, such as `$X` or `*.log`, the place of each argument is unsure.
  Such an argument stays an unread name. It also counts as each argument it may be, and a match there asks and never refuses.
- `${1%/}`, `${1##*/}` and `${@:2}` count as the whole argument, and a match there asks.
- A missing argument is empty, so `f() { rm -rf ~/workspaces/"$1"; }; f` is refused.
- An empty argument on its own names no folder for `rm`, `mv`, `trash` and `find`, also in a variable that holds only it.
  For `rsync` it is still the current folder, since old versions and `--old-args` read it so.
  Any other empty variable is still the current folder too, since a skipped branch may have emptied it.
- An assignment of an empty argument may be skipped, as in `d=DIR; [ -n "$1" ] && d="$1"`. Then the older value of `d` still counts.
  An older `$PWD` is the current folder there. The empty value counts beside it, and a match only there asks.
  So `d=build; [ "$X" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"` asks in a call without an argument.
- Where a `+=` may have run on `d` as well, a command that uses `d` as a delete target asks.
  The text it added still counts, as a `--delete` for `rsync` does. So does each word it added to a list.
- The floor works out a test of the arguments of the call: `-n`, `-z`, a comparison with `""`, and `$#` against a number.
  A command that such a test rules out empties nothing, so a harmless default stays clear.
  This covers `&&`, `||`, `if`, `elif`, `else` and `while`. Another test, as in `(( $# ))` or `case "$1"`, counts as one that may pass.
- Such a test decides only over an empty value. A delete that the test rules out is still read, as in `[ -n "$1" ] && rm -rf ~/workspaces/"$1"`.
  A delete inside that same branch gets the older value too, so it may be refused though it deletes nothing.
- A read of a body costs its text, its arguments and those of its caller. A function that calls itself with other arguments is read one level deeper.
- A `shift` moves the arguments when it surely runs, as on its own line of the body.
  In a loop, a branch, a chain or a pipe it leaves them unsure, and so does a count the guard cannot read.
  Then `$N` may be any argument from the Nth on. In a loop that holds a `shift`, that is so from its start.
- So `while [ $# -gt 0 ]; do rm -rf "$1"; shift; done` asks about a workspace among its arguments.
  An option parser that gets one as the value of another option asks too.
- A `set` that gives new arguments leaves them unread, or unsure if it may be skipped. `set -euo pipefail` gives none.
  An argument that the call does not pass is then empty or unread, so `[ $# -eq 0 ] && set -- build; rm -rf ~/workspaces/ws1/"$1"` asks.
  A loop over `"$@"` gets only unread names there.
- Arguments in the place of a command are read as that command, as in `run() { "$@"; }; run rm -rf DIR`.
  This holds for `"$1"`, `"${@:2}"` and `eval "$@"` too, and after `sudo`. Where the first word is unsure, the command may start at each argument, and a match asks.
  The text of an `eval` counts as typed there too, so a workspace that the text itself names is refused.
- The function may run such a command or only print it. So the floor reads the script twice when one is there:
  - In the *kept folders*, a `cd` spelled that way moves nothing. A plain delete gets its verdict here, as before. A spelled one asks.
  - In the *spelled-out folders*, that `cd` counts as a plain one. A spelled delete gets its verdict here, and a plain one asks.
- So `run cd /tmp/build; rm -rf ./*` inside a workspace stays refused, and `run cd ~/workspaces; run rm -rf ws1` is refused as well.
- The second reading holds up to 32 folders and leaves out the rest, so it never asks by their number. A relative delete in a folder left out is not read.
  Each spelled `cd` that may be skipped can double them, so five or six may reach the limit.
- `run cd /tmp/build; run rm -rf ./*` from the root of a workspace asks, since the function may have skipped only the `cd`.
- After a `cd` that the floor only guessed at, a relative delete asks and is never refused.
- Not read: a variable that a spelled command sets, and a list from a pipe that a spelled `xargs rm` gets.
- Nor is a command word from another variable, as in `cmd=$1; shift; "$cmd" "$@"`, `"${cmd[@]}"` and `bash -c "$1"`.
- Not read: the older value where a branch may skip any other assignment, as in `d=DIR; [ "$X" ] && d=build; rm -rf "$d"`.
  Nor is text that a `+=` gave to a name without a value, before `[ "$X" ] && d="$1"`.
  Nor is `$PWD` or `$(pwd)` as a target, as in `rm -rf "$PWD"`.
- Not read in functions: a target from its input, as in `echo DIR | f`, and `cd "$1"` before a delete.
  Nor is a call by a name the guard cannot read, as in `$x`, or a call another program makes.
- Nor is an argument that `set -- DIR` gives, in a function or a script.
  Nor is one a shell gets, as in `bash -c '...' _ DIR` and `bash -s DIR`.
- Nor is `${!1}`, `${@: -1}`, or `$argv` of zsh.
- Nor is an argument in a here-document that a shell runs, or in the single-quoted text of a `trap`.
- In `$(...)` that defines a function, a reference counts only where the text runs, not as a word of the command around it.
- Nor is a target that a called function sets for later, or one hidden by an assignment in a function defined after it.
- A keyword after a subshell starts a command of its own, as in `(ls) done)` and `if (ls) then`.
  So a loop body ends before its `done`, and a `)` after that ends the outer subshell once.
- The output of a group, a loop or a function in a pipe to `xargs rm` is not read as a list of targets.
  The exception is a command that touches the closing keyword, as in `(echo DIR) done | xargs rm -rf`.
- Text that a shell will run is read as a script of its own. It takes its text from the budget of the loops, and asks past it.
  This covers `eval`, `trap`, `bash <<< TEXT`, and what `echo` or `printf` writes into a shell. `cat` and `tee` may stand between them.
  A shell with `-c` or a script file reads the pipe as data, so there the text stays clear.
- Shells differ on a backslash in `echo` text, so it is read both as typed and with its escapes applied.
  With a `printf` format other than `%s`, `%b` and `%%`, each word is read as a script and a match asks.
- A trap refuses on the folders and variables at the end of its script, where an `EXIT` trap runs.
  An early `exit` or a signal can run it sooner. So it is also read where it is set, and after each later change to a folder or variable it uses. A match only there asks.
- A trap that a later `trap - EXIT` cancels still counts.
- Not read: a folder change among several commands in `eval` text, or a function or trap it sets, when the delete comes after the `eval`.
- Nor is text that a group, a loop or a function writes into a shell.
- Text that goes through `sed` or another program on its way to a shell may change there, so a match asks.
- Nor is `source <(echo TEXT)`, `source /dev/stdin`, or a file the command writes and then runs.
  Nor is text given to another program that runs it, such as `su -c`, `ssh`, `watch`, `at` and `crontab`.
- The root and home check does not read `eval`, `trap`, pipe and here-string text. The workspace floor refuses those deletes when they hold a registered workspace.
- Still not read: braces that build a `cd` or a shell call, such as `{cd,DIR}` and `{bash,-c}`.
  Nor is a command word made by a sequence or by a list of over 64 words.
- Also not read: a brace inside a list assignment such as `L=({a,b})`, `cd "$X"` before a delete, `~user`, `$'...'` and zsh pattern groups.

## Alternatives considered

- **Ask about every unread name in a delete.** Safest, but most cards would be about build folders. People would learn to click them away.
- **Leave unread names clear.** Then a delete right beside the workspaces runs unseen under a broad permission.
- **Read the folder on disk.** It finds unregistered workspaces, but its cost and its verdict depend on what else is in the folder.
