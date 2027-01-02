# 0962: The workspace floor spells out braces and loops, and asks about a name it cannot read only beside a registered workspace

- **Status**: Superseded by [ADR 0988](0988-os-blocks-workspace-deletion.md)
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
5. **An older value counts where the script may have skipped the newer one.** So `D=DIR; [ "$X" ] && D=build; rm -rf "$D"` asks.
   A match that only an older value gives never refuses, since the guard cannot tell which value is there.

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
  The empty value counts beside it, and a match only there asks.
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
  Then `$N` may be any argument from the Nth on. In a loop that holds a `shift`, that is so from its start, and it stays so after the loop.
- So `while [ $# -gt 0 ]; do rm -rf "$1"; shift; done` asks about a workspace among its arguments.
  An option parser that gets one as the value of another option asks too.
- A `set` gives its words as the arguments from there on, as a call does. So `set -- DIR; rm -rf "$1"` is refused.
  `set -euo pipefail` gives none. A subshell gives the arguments back at its end.
- Where such a `set` may be skipped, or stands in a loop, the older arguments count as well, and a match in either asks.
  An argument that the call does not pass is then empty or unread, so `[ $# -eq 0 ] && set -- build; rm -rf ~/workspaces/ws1/"$1"` asks.
- After only `cd` commands and `&&`, a match in the new arguments refuses. A coding agent's command gets such a `cd` in front.
- More than 32 sets of arguments that one place may see count as any path. A delete of an argument asks there.
  Six skipped `set -- "$@" word` commands in a row pass that limit. A command that such arguments spell is not read there.
- Not read: the words of a `set` in an `eval`.
- A `while`, an `until`, a `select`, a `for ((…))` and a `for` over words that are not all known may run more rounds.
  The floor reads such a loop again while a round leaves a value, a folder or arguments that no earlier round started with.
  So `D=build; while read x; do rm -rf "$D"; D=DIR; done` asks. A match that only a later round has never refuses.
  A `for` over known words reads each round, so it is refused there.
- A value that grows in each round, as with `D=$D/x`, counts as its start and any number of the added texts.
  Where an added text holds a `..`, it may climb to each folder above, or be any path. A folder that grows counts the same way.
  A value that gains a typed word in each round stands for a new path each time, since a quoted path may hold spaces.
  So it runs into the limit of rounds, and its delete asks.
  A value or folder that such a growing one stands for is left out, so `while read d; do P=$PWD; cd "$d"; make; cd "$P"; done` settles.
- A loop gets 16 later rounds, and all of them share the extra budget. Past either limit, a name that the loop sets may be any path, so its delete asks.
  Of over 64 open loops inside each other, the rest is not followed, and a delete in such a script asks.
- Not read: a loop that climbs two or more levels above its start because its `cd` failed in several rounds.
  Otherwise `for d in */; do cd "$d"; rm -rf ./*; cd ..; done` would ask in every folder below the home folder.
- Arguments in the place of a command are read as that command, as in `run() { "$@"; }; run rm -rf DIR`.
  This holds for `"$1"`, `"${@:2}"` and `eval "$@"` too, and after `sudo`. Where the first word is unsure, the command may start at each argument, and a match asks.
  The text of an `eval` counts as typed there too, so a workspace that the text itself names is refused.
- The function may run such a command or only print it. So the floor reads the script twice when one is there:
  - In the *kept folders*, a `cd` spelled that way moves nothing. A plain delete gets its verdict here, as before. A spelled one asks.
  - In the *spelled-out folders*, that `cd` counts as a plain one. A spelled delete gets its verdict here, and a plain one asks.
- So `run cd /tmp/build; rm -rf ./*` inside a workspace stays refused, and `run cd ~/workspaces; run rm -rf ws1` is refused as well.
- The readings of guessed and of older values use both folders too. They only ask.
  So `S=ws1; [ "$X" ] && S=old; run cd ~/workspaces; rm -rf "$S"` asks, also where `run` may only print the `cd`.
- The second reading holds up to 32 folders and leaves out the rest, so it never asks by their number. A relative delete in a folder left out is not read.
  Each spelled `cd` that may be skipped can double them, so five or six may reach the limit.
- `run cd /tmp/build; run rm -rf ./*` from the root of a workspace asks, since the function may have skipped only the `cd`.
- After a `cd` that the floor only guessed at, a relative delete asks and is never refused.
- A pipe into a function that runs its arguments feeds an `xargs rm` among them, as in `echo DIR | run xargs rm -rf`.
  That counts as a spelled delete, so it is refused where `run rm -rf DIR` is.
- Not read: a variable that a spelled command sets, also one that an `eval "$@"` sets.
- A command word from another variable is read with its value, as in `cmd=$1; shift; "$cmd" "$@"`, `"${cmd[@]}"` and `bash -c "$1"`.
- After a command word that the guard cannot read, the command may start at the next word that is no option.
  So `"$CMD" rm -rf DIR` asks, and so do `sudo`, `bash -c`, `find -delete`, `rsync --delete` and `xargs rm` there.
  `"$LOG" rm -rf DIR` asks too, though it may only print.
- Not read after such a word: a plain `mv`, and an `rm` of `.` without `-f`. Both are common as `$GIT mv a b` and `$GIT rm -r .`.
  Nor is a command after the value of an option, as in `$CMD -u root rm -rf DIR`, or text piped into `"$CMD" bash`.
  `"$CMD" DIR` stays clear, since asking there would raise a card for nearly every tool in a variable.
- An assignment may be skipped after `&&` or `||`, in a loop, and in a branch that not every path takes.
  It may also fail, on a readonly name, behind a redirect, or after `local` outside a function. The older value counts in each case.
  The same holds for a `set`, a `shift` or a test behind a redirect. One to `/dev/null` never fails. Nor does a copy of descriptor 0, 1 or 2, as in `2>&1`, though a script may have closed it.
- A `set` that may hold only options, as in `set $O`, may leave the arguments as they were. So a delete of an older one asks.
  In `set $O a b`, a word that the guard cannot read may be an option, nothing or the first argument. Each reading counts.
- Such an option may be `-o`, which takes the next word as a name and fails on an unknown one. In zsh it may be `-A`, which fills a list.
  Both leave the arguments as they were. So `set -- DIR; set $O build; rm -rf "$1"` asks, whatever `build` is.
- A typed option may fail too, unless bash knows its letters and names. So `set -- DIR; set -o pipefal build; rm -rf "$1"` asks.
- A word that only starts with something unread may be a failing option too, as `"$O/x"` is where `O` is `-`.
  So `set -- DIR; set "$O/x" build; rm -rf "$1"` asks. A `$HOME` that no command set stays clear, since a path starts it.
  The text of a command counts as unread as well, so `set -- DIR; set "$(mktemp -d)/x"; rm -rf "$1"` asks too.
- One unread option takes at most three names there. Not read: the argument after more of them, as after an unread `-oooo`.
- A pipe is read with each command that may take it. So `C=xargs; [ "$X" ] && C=echo; echo DIR | "$C" rm -rf` asks.
- It does not count where the newer value is sure: after a plain assignment, in the rest of the same branch,
  after an `if` with `else`, or where `|| exit 1` ends every other path.
- Two values that cannot meet are never mixed, so `if [ "$X" ]; then P=/tmp/x; S=; fi; rm -rf "$P$S"` reads two pairs.
  A folder that a `cd` reached counts only with the values that led there.
- A repeated test counts as one decision only in a script of listed commands, which change none of its variables.
  The list is closed, in `repeats.rs`, and holds what the bash and the zsh manual name. Anything else ends the pairing.
  So a harmless script with `source`, `read`, `printf` or a loop before the second test asks.
- A repeated test pairs in the outermost script, in a lone `bash -c '…'`, or in the one function that a script defines.
- A test of a variable's own text, as in `[ -n "$D" ]`, decides over the values of that variable alone.
- One command is read in at most 32 combinations of values. Past that, a delete that uses the variables asks.
- An uncalled function reads only the newest values in its body. An assignment there counts as run for what follows it.
- A `cd` to a variable that the command sets counts as that folder typed out. So `D=DIR; cd "$D" && rm -rf ./*` is refused.
  Where a `+=` changed the variable, it asks, since only the reading of older values tells whether the `+=` ran.
- `D=DIR; cd "$D"; cd -; rm -rf ./*` is refused, as with the folder typed out, since `cd -` is not followed.
- A script that got no arguments reads `$1` as no text. This counts in a `cd` after a skipped assignment,
  so `a=l; [ "$W" ] && a="$1"; cd DIR/"$a"; rm -rf ./*` asks. With `[ "$1" ] && a="$1"` it stays clear.
- Not read: `$1` outside a function in any other place, as in `cd DIR/"$1"; rm -rf ./*` and `rm -rf DIR/"$1"`.
  It counts as one name in that folder there.
- Nor is the value a called function gives its caller, as in `f() { D=DIR; }; D=build; f; rm -rf "$D"`.
- Nor are two tests that differ in text but mean the same or the opposite. The guard reads them as two, so a delete may ask.
- `$PWD`, `$(pwd)` and a `pwd` piped into a delete count as the folder the floor follows there, typed out.
  A stored one keeps that folder after a later `cd`. Where several folders are possible, a stored one asks.
- A script that sets `PWD` itself gets that value until its next `cd`. After that the folder counts too.
- `$OLDPWD` and `${OLDPWD}` count as the folder before the last `cd`, typed out. So `cd DIR; cd /tmp; cd "$OLDPWD"; rm -rf ./*` is refused.
  A `cd` that may be skipped, stands in a loop or runs in a called function leaves several possible folders. Each counts, and a match asks.
- In a chain of `cd` commands joined by `&&`, the folder that the last one names refuses, and one that takes a failed `cd` asks.
  Each folder on the way of such a chain counts, since any later `cd` in it may fail. That holds for a relative delete too.
  So `cd a && cd DIR && cd b; rm -rf ./*` is refused, as it is without the first `cd`.
  The permission prompt puts `cd FOLDER && ` in front of each command, so a single `cd` of the agent is such a chain.
- A script that sets `OLDPWD` itself gets that value until its next `cd`. Before the first `cd` it is a name the guard cannot read.
  Where such an assignment may be skipped, the older value counts too, and a match in it asks.
- A subshell gives `$OLDPWD` back at its end. A `cd` after a subshell takes the folders of that subshell along as possible old ones.
  So `(cd DIR && make); cd /srv; cd "$OLDPWD"; rm -rf ./*` asks.
- `cd -` is not followed, so a delete after it keeps its verdict. Following it would turn refusals into clear verdicts.
  After one, `$OLDPWD` counts as each folder it may be.
- Not read: `~-`, `~+`, `popd`, `${OLDPWD%/}`, `$(cd .. && pwd)`, `${PWD##*/}` and an `$OLDPWD` from outside the script.
- Not read in functions: a target from its input, as in `echo DIR | f`.
  Nor is a call by a name the guard cannot read, as in `$x`, or a call another program makes.
- Nor is an argument that a shell gets from `bash -s DIR`.
- Nor is `${!1}`, `${@: -1}`, or `$argv` of zsh.
- Nor is an argument in a here-document that a shell runs.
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
- The text of a trap sees the arguments of the moment it runs. Those at the end of its script refuse, so `set -- DIR; trap 'rm -rf "$1"' EXIT` does.
  Those of any earlier place after the `trap` ask, since an `exit` or a signal may end the script there.
- A function that sets a trap, or runs after one, shows it the arguments of that call. So `f() { trap 'rm -rf "$1"' EXIT; }; f DIR` asks.
  bash and dash run such a trap with the arguments of the script, unless the script ends inside the function.
- A trap that a subshell sets asks about the arguments of that subshell, and never refuses them.
  A subshell runs no trap of the shell around it, so such a trap never sees its arguments.
  Once the subshell ends, it sees no later arguments.
- The early reads of a trap have an *extra budget*, half of that of the loops. The later rounds of a loop share it. Past it the script asks.
  They never take room from a reading that may refuse.
- The variables that `eval` text sets reach the shell around it. A name without a value takes the new one,
  so `eval 'd=DIR; e=1'; rm -rf "$d"` is refused. A name that had a value also keeps that older one
  where the `eval`, or the assignment in its text, may be skipped or fail. A match in either alone asks.
- Where the text holds more than one command and changes a name that had a value, only the reading of older values follows it.
  So `d=a; eval 'd=DIR; e=1'; rm -rf "$d"` asks, though typed out it is refused.
- Not read: a folder change among several commands in `eval` text, or a function or trap it sets, when the delete comes after the `eval`.
- Nor is text that a group, a loop or a function writes into a shell.
- Text that goes through `sed` or another program on its way to a shell may change there, so a match asks.
- Nor is `source <(echo TEXT)`, `source /dev/stdin`, or a file the command writes and then runs.
  Nor is text given to another program that runs it, such as `su -c`, `ssh`, `watch`, `at` and `crontab`.
- The root and home check does not read `eval`, `trap`, pipe and here-string text. The workspace floor refuses those deletes when they hold a registered workspace.
- Still not read: braces that build a `cd` or a shell call, such as `{cd,DIR}` and `{bash,-c}`.
  Nor is a command word made by a sequence or by a list of over 64 words.
- Also not read: a brace inside a list assignment such as `L=({a,b})`, `cd "$X"` where nothing in the command sets `X`, `~user`, `$'...'` and zsh pattern groups.

## Alternatives considered

- **Ask about every unread name in a delete.** Safest, but most cards would be about build folders. People would learn to click them away.
- **Leave unread names clear.** Then a delete right beside the workspaces runs unseen under a broad permission.
- **Read the folder on disk.** It finds unregistered workspaces, but its cost and its verdict depend on what else is in the folder.
