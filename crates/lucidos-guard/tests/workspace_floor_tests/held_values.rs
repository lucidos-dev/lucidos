//! Verdicts where the folder or the command comes from the shell itself: the
//! current folder, `set`, a held command, an `eval` and a wrapped `xargs`.

use super::older_values::{assert_each, assert_rows};
use super::{PROVEN, UNPROVEN};

#[test]
fn the_current_folder_counts_as_that_folder_typed_out() {
    assert_rows(
        "workspaces/ws1",
        &[
            (PROVEN, r#"rm -rf "$PWD""#),
            (PROVEN, r#"rm -rf "$(pwd)""#),
            (PROVEN, r#"rm -rf "$(pwd -P)""#),
            (PROVEN, r#"rm -rf $PWD"#),
            (PROVEN, r#"rm -rf "${PWD}""#),
            (PROVEN, r#"rm -rf "`pwd`""#),
            (PROVEN, r#"rm -rf "$PWD"/*"#),
            (PROVEN, r#"d=$(pwd); cd /tmp; rm -rf "$d""#),
            (PROVEN, r#"d=$PWD; cd /tmp; rm -rf "$d""#),
            (PROVEN, r#"echo "$PWD" | xargs rm -rf"#),
            (PROVEN, r#"pwd | xargs rm -rf"#),
            (PROVEN, r#"for d in "$PWD"; do rm -rf "$d"; done"#),
            (PROVEN, r#"find "$PWD" -delete"#),
            (PROVEN, r#"mv "$PWD" /opt/x"#),
            (PROVEN, r#"rsync -a --delete src/ "$PWD/""#),
            (PROVEN, r#"bash -c 'rm -rf "$PWD"'"#),
            (PROVEN, r#"f() { cd /opt/x; rm -rf "$1"; }; f "$PWD""#),
            (PROVEN, r#"cd "$PWD/.." && rm -rf ws1"#),
            (UNPROVEN, r#"D=$PWD; [ "$X" ] && D=build; rm -rf "$D""#),
            (UNPROVEN, r#"[ "$X" ] && cd data; d=$PWD; rm -rf "$d""#),
            (None, r#"pwd | xargs ls"#),
            (None, r#"rm -rf '$PWD'"#),
            (None, r#"pwd() { echo /opt/x; }; rm -rf "$(pwd)""#),
            (None, r#"cd /opt/x && rm -rf "$PWD""#),
            (None, r#"R=$PWD; cd build && make; rm -rf "$R/out""#),
            (None, r#"rm -rf "$PWD/build""#),
            (None, r#"rm -rf "$(pwd)/build""#),
            (None, r#"PWD=/tmp/x; rm -rf "$PWD""#),
        ],
    );
    assert_rows(
        "project",
        &[
            (None, r#"rm -rf "$PWD""#),
            (PROVEN, r#"cd DIR && rm -rf "$PWD""#),
            (PROVEN, r#"PWD=/tmp/x; cd DIR && rm -rf "$PWD""#),
            (PROVEN, r#"PWD=DIR; cd /tmp; rm -rf "$PWD""#),
        ],
    );
    assert_each("workspaces", PROVEN, &[r#"rm -rf "$PWD""#]);
}

#[test]
fn the_current_folder_after_too_many_folders_asks() {
    let branches: String = (0..6)
        .map(|n| format!("case $X in {n}) cd d{n};; esac; "))
        .collect();
    for end in [r#"rm -rf "$PWD""#, r#"d=$PWD; rm -rf "$d""#] {
        assert_each("project", UNPROVEN, &[&format!("{branches}{end}")]);
    }
}

#[test]
fn a_set_gives_arguments_as_a_call_does() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"set -- DIR; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; rm -rf "$@""#),
            (PROVEN, r#"set -- build DIR; shift; rm -rf "$1""#),
            (PROVEN, r#"f() { set -- DIR; rm -rf "$1"; }; f build"#),
            (UNPROVEN, r#"[ $# -eq 0 ] && set -- DIR; rm -rf "$1""#),
            (
                UNPROVEN,
                r#"f() { [ "$X" ] && set -- build; rm -rf "$1"; }; f DIR"#,
            ),
            (None, r#"set -- DIR; set -- build; rm -rf "$1""#),
            (PROVEN, r#"cd /opt/x && set -- DIR; rm -rf "$1""#),
            (PROVEN, r#"cd /opt && cd x && set -- DIR && rm -rf "$1""#),
            (UNPROVEN, r#"make && cd x && set -- DIR; rm -rf "$1""#),
            (UNPROVEN, r#"make || cd x && set -- DIR; rm -rf "$1""#),
            (None, r#"cd /opt/x && set -- build; rm -rf "$1""#),
            (
                UNPROVEN,
                r#"f() { cd /opt/x && set -- build; rm -rf "$1"; }; f DIR"#,
            ),
            (PROVEN, r#"set -- DIR && rm -rf "$1""#),
            (PROVEN, r#"set -- DIR || exit 1; rm -rf "$1""#),
            (PROVEN, r#"set -euo pipefail -- DIR; rm -rf "$1""#),
            (PROVEN, r#"D=DIR; set $D; rm -rf "$1""#),
            (PROVEN, r#"set -- a; set -- "$@" DIR; rm -rf "$2""#),
            (PROVEN, r#"D="a DIR"; set -- $D; rm -rf "$2""#),
            (PROVEN, r#"set -- a DIR; for x; do rm -rf "$x"; done"#),
            (PROVEN, r#"set -- DIR; d=$1; set -- a; rm -rf "$d""#),
            (PROVEN, r#"set -- rm -rf DIR; "$@""#),
            (PROVEN, r#"set -- DIR; f() { rm -rf "$1"; }; f "$@""#),
            (PROVEN, r#"set -- DIR; bash -c "rm -rf $1""#),
            (PROVEN, r#"set -- DIR; eval 'rm -rf "$1"'"#),
            (PROVEN, r#"set -- DIR; echo "$(rm -rf "$1")""#),
            (PROVEN, r#"bash -c 'set -- DIR; rm -rf "$1"'"#),
            (PROVEN, r#"(set -- DIR; rm -rf "$1")"#),
            (PROVEN, r#"set -- DIR; cd "$1" && rm -rf ./*"#),
            (PROVEN, r#"set -- DIR; echo "$1" | xargs rm -rf"#),
            (PROVEN, r#"set --; rm -rf DIR/"$1""#),
            (
                UNPROVEN,
                r#"[ $# -eq 0 ] && set -- DIR; cd "$1" && rm -rf ./*"#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; set -- "$D"; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"if [ "$X" ]; then set -- DIR; else set -- build; fi; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"for x in a DIR; do set -- "$x"; rm -rf "$1"; done"#,
            ),
            (
                UNPROVEN,
                r#"set -- a DIR; while [ $# -gt 0 ]; do rm -rf "$1"; shift; done"#,
            ),
            (UNPROVEN, r#"set -- "${X:-DIR}"; rm -rf "$1""#),
            (
                UNPROVEN,
                r#"bash -c '[ "$X" ] && set -- build; rm -rf "$1"' _ DIR"#,
            ),
            (None, r#"bash -c 'set -- build; rm -rf "$1"' _ DIR"#),
            (None, r#"(set -- DIR); rm -rf "$1""#),
            (None, r#"set -- DIR; bash -c 'rm -rf "$1"'"#),
            (None, r#"set -- DIR; f() { rm -rf "$1"; }; f build"#),
            (None, r#"set -- "$X"; X=DIR; rm -rf "$1""#),
            (None, r#"set -- a; rm -rf DIR/"$1""#),
            (None, r#"set -- $(ls); rm -rf DIR/"$1""#),
            (
                None,
                r#"set -- a b; while [ $# -gt 0 ]; do rm -rf "$1"; shift; done"#,
            ),
            (None, r#"[ "$X" ] && set -- a; make "$@"; rm -rf build"#),
            (
                None,
                r#"f() { [ $# -eq 0 ] && set -- DIR; rm -rf "$1"; }; f build"#,
            ),
        ],
    );
    assert_rows(
        "workspaces/ws1",
        &[
            (None, r#"set -- build dist; rm -rf "$@""#),
            (PROVEN, r#"set -- "$PWD"; cd /opt/x; rm -rf "$1""#),
        ],
    );
}

/// Past the limit on the values of one command, a delete of an argument asks
/// and any other command stays clear.
#[test]
fn many_skipped_sets_ask_only_where_an_argument_is_deleted() {
    let sets: String = (0..6)
        .map(|n| format!("[ \"$X{n}\" ] && set -- \"$@\" a{n}; "))
        .collect();
    assert_each(
        "project",
        None,
        &[&format!("{sets}make \"$@\"; rm -rf build")],
    );
    assert_each("project", UNPROVEN, &[&format!("{sets}rm -rf \"$1\"")]);
}

#[test]
fn a_held_command_counts_as_that_command_typed_out() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"C="rm -rf DIR"; bash -c "$C""#),
            (PROVEN, r#"f() { bash -c "$1"; }; f "rm -rf DIR""#),
            (PROVEN, r#"f() { bash -c "$*"; }; f rm -rf DIR"#),
            (PROVEN, r#"f() { cmd=("$@"); "${cmd[@]}"; }; f rm -rf DIR"#),
            (
                PROVEN,
                r#"f() { cmd=$1; shift; "$cmd" "$@"; }; f rm -rf DIR"#,
            ),
            (UNPROVEN, r#""$CMD" rm -rf DIR"#),
            (UNPROVEN, r#"bash -c "$CMD rm -rf DIR""#),
            (UNPROVEN, r#"$CMD rm -rf DIR"#),
            (UNPROVEN, r#""$LOG" rm -rf DIR"#),
            (UNPROVEN, r#""$CMD" -v rm -rf DIR"#),
            (UNPROVEN, r#""$BIN/$TOOL" rm -rf DIR"#),
            (UNPROVEN, r#"$(which sudo) rm -rf DIR"#),
            (UNPROVEN, r#""$CMD" "$X" rm -rf DIR"#),
            (UNPROVEN, r#""$CMD" sudo rm -rf DIR"#),
            (UNPROVEN, r#"sudo "$CMD" rm -rf DIR"#),
            (UNPROVEN, r#"R=rm; "$CMD" $R -rf DIR"#),
            (UNPROVEN, r#"eval "$CMD rm -rf DIR""#),
            (UNPROVEN, r#""$CMD" bash -c "rm -rf DIR""#),
            (UNPROVEN, r#""$CMD" find DIR -delete"#),
            (UNPROVEN, r#""$CMD" rsync -a --delete src/ DIR/"#),
            (UNPROVEN, r#"echo DIR | "$CMD" xargs rm -rf"#),
            (UNPROVEN, r#"echo DIR | xargs "$CMD" rm -rf"#),
            (UNPROVEN, r#"run() { "$@"; }; run "$CMD" rm -rf DIR"#),
            (UNPROVEN, r#"[ "$DRY" ] && E=echo; $E rm -rf DIR"#),
            (PROVEN, r#"R=rm; $R -rf DIR"#),
            (None, r#"E=echo; $E "$X" rm -rf DIR"#),
            (None, r#""$GIT" commit -m "rm -rf DIR""#),
            (
                None,
                r#""$CMD" "$X" "$X" "$X" "$X" "$X" "$X" "$X" "$X" "$X" DIR"#,
            ),
            (None, r#"C="rm -rf DIR"; echo "$C""#),
            (None, r#"C="rm -rf DIR"; "$C""#),
            (None, r#""$CMD" ls DIR"#),
            (None, r#""$CMD" DIR"#),
            (None, r#"C="ls DIR"; bash -c "$C""#),
        ],
    );
    assert_each(
        "workspaces/ws1",
        PROVEN,
        &[r#"G="cd /tmp"; $G; rm -rf ./*"#],
    );
    assert_each(
        "workspaces/ws1",
        UNPROVEN,
        &[r#""$CMD" rm -rf ."#, r#""$CMD" sudo rm -r ."#],
    );
    assert_each(
        "workspaces/ws1",
        None,
        &[
            "$GIT rm -r --cached .",
            "($GIT rm -r .)",
            "$GIT mv a b",
            r#""$CMD" rm -rf build"#,
        ],
    );
}

#[test]
fn an_empty_list_an_eval_and_a_wrapped_xargs_hide_no_delete() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"f() { local d=(); [ "$X" ] && d+=(a); [ "$W" ] && d="$1"; for x in "${d[@]}"; do rm -rf DIR/"$x"; done; }; f"#,
            ),
            (
                UNPROVEN,
                r#"f() { d=build; eval '[ "$X" ] && d="$1"'; rm -rf DIR/"$d"; }; f"#,
            ),
            (PROVEN, r#"run() { "$@"; }; echo DIR | run xargs rm -rf"#),
            (
                PROVEN,
                r#"f() { local o=(); [ "$D" ] && o+=(--delete); [ "$W" ] && o="$1"; rsync -a "${o[@]}" src/ DIR/; }; f"#,
            ),
            (PROVEN, r#"eval 'd=DIR'; rm -rf "$d""#),
            (
                UNPROVEN,
                r#"[ "$X" ] && eval 'w=build'; rm -rf ~/workspaces/"$w""#,
            ),
            (
                UNPROVEN,
                r#"eval '[ "$X" ] && w=build'; rm -rf ~/workspaces/"$w""#,
            ),
            (None, r#"d=DIR; eval 'd=build'; rm -rf "$d""#),
            (
                UNPROVEN,
                r#"d=DIR; [ "$X" ] && eval 'd=build'; rm -rf "$d""#,
            ),
            (None, r#"run() { "$@"; }; echo DIR | run xargs ls"#),
            (
                None,
                r#"d=(); for x in "${d[@]}"; do rm -rf DIR/"$x"; done"#,
            ),
        ],
    );
}

#[test]
fn the_shell_keeps_what_the_text_of_an_eval_sets() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"eval 'd=DIR; e=1'; rm -rf "$d""#),
            (PROVEN, r#"eval 'a=~/workspaces; b=ws1'; rm -rf "$a/$b""#),
            (PROVEN, r#"eval "d=DIR; e=1" || exit; rm -rf "$d""#),
            (PROVEN, r#"eval 'for d in DIR; do ls; done'; rm -rf "$d""#),
            (PROVEN, r#"eval '[ "$X" ] && a=DIR; d=$a'; rm -rf "$d""#),
            (PROVEN, r#"eval "eval 'd=DIR; e=1'"; rm -rf "$d""#),
            (
                PROVEN,
                r#"a=(DIR); eval 'b=("${a[@]}"); a=(x)'; rm -rf "${b[@]}""#,
            ),
            (
                PROVEN,
                r#"a=(DIR); b=("${a[@]}"); eval 'a=(x); c=1'; rm -rf "${b[@]}""#,
            ),
            (PROVEN, r#"D=DIR; eval 'd=1; e=build'; rm -rf "$D""#),
            (PROVEN, r#"d=DIR; x=1 eval 'ls; y=1'; rm -rf "$d""#),
            (
                PROVEN,
                r#"d=DIR; S='d=build'; [ "$X" ] && eval "$S"; rm -rf "$d""#,
            ),
            (
                PROVEN,
                r#"d=DIR; eval 'if [ "$X" ]; then d=a; else d=b; fi'; rm -rf "$d""#,
            ),
            (
                PROVEN,
                r#"x=(DIR a); y=(b); [ "$X" ] && y=("${x[@]}"); eval 'x=(c); z=1'; rm -rf "${y[@]}""#,
            ),
            (
                PROVEN,
                r#"[ "$X" ] && d=DIR; eval "[ -n \"\$d\" ] && e=1; ls"; rm -rf "$d""#,
            ),
            (
                UNPROVEN,
                r#"d=DIR; [ "$X" ] && eval 'd=build; e=1'; rm -rf "$d""#,
            ),
            (UNPROVEN, r#"d=x; eval 'd=DIR; e=1'; rm -rf "$d""#),
            (
                UNPROVEN,
                r#"d=build; eval '[ "$X" ] && d=DIR'; rm -rf "$d""#,
            ),
            (UNPROVEN, r#"d=DIR; eval 'd=build; e=1' | cat; rm -rf "$d""#),
            (UNPROVEN, r#"d=DIR; eval 'd=build; e=1' >log; rm -rf "$d""#),
            (UNPROVEN, r#"d=DIR; eval 'd=build; e=1' & rm -rf "$d""#),
            (
                UNPROVEN,
                r#"readonly d=DIR; eval 'd=build; e=1'; rm -rf "$d""#,
            ),
            (UNPROVEN, r#"eval 'readonly d=DIR'; d=build; rm -rf "$d""#),
            (
                UNPROVEN,
                r#"d=build; eval 'e=2; eval "[ x ] && d=DIR"'; rm -rf "$d""#,
            ),
            (
                UNPROVEN,
                r#"d=build; if [ "$X" ]; then eval 'd=DIR; e=1'; fi; rm -rf "$d""#,
            ),
            (
                UNPROVEN,
                r#"a=(DIR); c=1; eval 'c=2; b=("${a[@]}")'; [ "$X" ] && a=(x); rm -rf "${a[@]}""#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; eval 'e=$D; f=1'; rm -rf "$e""#,
            ),
            (UNPROVEN, r#"D=DIR; D=build eval 'ls; y=1'; rm -rf "$D""#),
            (
                UNPROVEN,
                r#"trap 'rm -rf "$d"' EXIT; eval 'd=DIR; e=1'; d=build"#,
            ),
            (
                UNPROVEN,
                r#"d=(); eval '[ "$X" ] && d+=(DIR)'; for x in "${d[@]}"; do rm -rf "$x"; done"#,
            ),
            (
                UNPROVEN,
                r#"f() { eval 'd="$1"; e=1'; rm -rf "$d"; }; f DIR"#,
            ),
            (
                UNPROVEN,
                r#"d=a; eval 'if [ "$X" ]; then d=DIR; else d=b; fi'; rm -rf "$d""#,
            ),
            (
                UNPROVEN,
                r#"P=DIR; S=/build; eval 'if [ "$X" ]; then P=/tmp/x; S=; fi'; [ "$Y" ] && P=DIR; rm -rf "$P$S""#,
            ),
            (None, r#"d=DIR; eval 'd=build; e=1'; rm -rf "$d""#),
            (None, r#"d=build; eval '(d=DIR; e=1)'; rm -rf "$d""#),
            (
                None,
                r#"d=DIR; if [ "$X" ]; then eval 'd=a; e=1'; else d=b; fi; rm -rf "$d""#,
            ),
            (None, r#"eval 'd=build; e=1'; rm -rf "$d""#),
            (None, r#"d=out; eval 'd=$d/x; e=1'; rm -rf "$d""#),
            (None, r#"eval "$(ssh-agent -s)"; rm -rf build"#),
            (None, r#"D=DIR; eval "$(make env)"; rm -rf build; ls "$D""#),
            (
                None,
                r#"f() { d=build; eval '[ "$X" ] && d=out'; rm -rf DIR/"$d"; }; f"#,
            ),
            (None, r#"S=out; eval "export D=$S; E=1"; rm -rf "$D""#),
            (None, r#"S='d=build; e=1'; eval "$S"; rm -rf "$d""#),
            (None, r#"f() { eval 'd="$1"; e=1'; rm -rf "$d"; }; f build"#),
            (None, r#"f() { eval "$1=\$2"; rm -rf build; }; f d DIR"#),
            (None, r#"d=build; eval "$(foo --a=1)"; rm -rf "$d""#),
            (None, r#"d=build; eval 'X=1; [ "$Y" ] && Z=2'; rm -rf "$d""#),
            (
                None,
                r#"for i in a b; do eval "v_$i=x; w=1"; done; rm -rf build"#,
            ),
            (
                None,
                r#"d=DIR; [ "$X" ] && eval 'd=build; e=1' && rm -rf "$d""#,
            ),
            (None, r#"D=DIR; eval 'P=/tmp/x; S=y'; rm -rf "$P/$S""#),
            (
                None,
                r#"P=DIR; S=/build; eval 'if [ "$X" ]; then P=/tmp/x; S=; fi'; rm -rf "$P$S""#,
            ),
            (
                None,
                r#"x=(DIR a); y=("${x[@]}"); [ "$X" ] && y=(b); eval 'x=(c); z=1'; rm -rf "${x[@]}""#,
            ),
        ],
    );
    assert_rows(
        "workspaces/ws1",
        &[
            (
                PROVEN,
                r#"eval 'PWD=/tmp/x; e=1'; cd /opt; cd ~/workspaces/ws1; rm -rf "$PWD""#,
            ),
            (None, r#"eval 'PWD=/tmp/x'; rm -rf "$PWD""#),
        ],
    );
}

#[test]
fn a_pipe_feeds_the_xargs_that_a_function_runs() {
    assert_rows(
        "project",
        &[
            (
                PROVEN,
                r#"run() { shift; "$@"; }; echo DIR | run a xargs rm -rf"#,
            ),
            (
                PROVEN,
                r#"run() { "$@"; }; r2() { run "$@"; }; echo DIR | r2 xargs rm -rf"#,
            ),
            (
                PROVEN,
                r#"run() { "$@"; }; echo DIR | cat | run xargs rm -rf"#,
            ),
            (
                PROVEN,
                r#"run() { "$@"; }; f() { echo DIR | run xargs rm -rf; }; f"#,
            ),
            (
                PROVEN,
                r#"run() { "$@"; }; run cd ~/workspaces; echo ws1 | run xargs rm -rf"#,
            ),
            (PROVEN, r#"run() { "$@"; }; find DIR | run xargs rm -rf"#),
            (
                PROVEN,
                r#"run() { eval "$@"; }; echo DIR | run xargs rm -rf"#,
            ),
            (
                PROVEN,
                r#"bash -c 'run() { "$@"; }; echo DIR | run xargs rm -rf'"#,
            ),
            (
                UNPROVEN,
                r#"run() { "$@"; }; echo DIR | run "$CMD" xargs rm -rf"#,
            ),
            (
                UNPROVEN,
                r#"run() { "$@"; }; d=DIR; [ "$X" ] && d=b; echo "$d" | run xargs rm -rf"#,
            ),
            (None, r#"run() { echo "$@"; }; echo DIR | run xargs rm -rf"#),
            (
                None,
                r#"run() { "$@"; }; f() { ls; echo DIR | run xargs rm -rf; }"#,
            ),
            (
                None,
                r#"run() { "$@"; }; ls | run xargs -n1 echo; rm -rf build"#,
            ),
            (None, r#"run() { "$@"; }; echo build | run xargs rm -rf"#),
        ],
    );
    assert_rows(
        "workspaces",
        &[(
            UNPROVEN,
            r#"run() { "$@"; }; run cd /opt/x; echo ws1 | run xargs rm -rf"#,
        )],
    );
}

#[test]
fn the_groups_combined_keep_their_verdicts() {
    assert_rows(
        "workspaces/ws1",
        &[
            (
                PROVEN,
                r#"D=build; [ "$X" ] && D=$PWD; cd /opt/x; rm -rf "$D" && [ "$Y" ] && D=a"#,
            ),
            (PROVEN, r#"set -- "$PWD"; rm -rf "$1""#),
            (PROVEN, r#"eval 'd=$PWD; e=1'; cd /opt/x; rm -rf "$d""#),
            (PROVEN, r#"C='rm -rf "$PWD"'; bash -c "$C""#),
            (PROVEN, r#"C='rm -rf "$PWD"'; eval "$C""#),
            (PROVEN, r#"run() { "$@"; }; pwd | run xargs rm -rf"#),
            (PROVEN, r#"run() { "$@"; }; echo "$PWD" | run xargs rm -rf"#),
            (
                PROVEN,
                r#"f() { local o=(); [ "$D" ] && o+=(--delete); [ "$W" ] && o="$1"; rsync -a "${o[@]}" src/ "$PWD/"; }; f"#,
            ),
            (
                UNPROVEN,
                r#"D=$PWD; [ "$X" ] && D=build; set -- "$D"; cd /opt/x; rm -rf "$1""#,
            ),
            (UNPROVEN, r#""$CMD" rm -rf "$PWD""#),
            (None, r#"set -- "$PWD/build"; rm -rf "$1""#),
            (None, r#"eval 'd=$PWD/out; e=1'; rm -rf "$d""#),
            (
                None,
                r#"D=build; [ "$X" ] && D=out; set -- "$D"; rm -rf "$1""#,
            ),
        ],
    );
    assert_rows(
        "project",
        &[
            (
                PROVEN,
                r#"run() { "$@"; }; D=DIR; eval '[ "$X" ] && D=build'; echo "$D" | run xargs rm -rf"#,
            ),
            (PROVEN, r#"eval 'D=DIR; e=1'; cd "$D" && rm -rf ./*"#),
            (PROVEN, r#"eval 'D=DIR; e=1'; set -- "$D"; rm -rf "$1""#),
            (PROVEN, r#"eval 'C="rm -rf DIR"; e=1'; bash -c "$C""#),
            (PROVEN, r#"eval 'R=rm; e=1'; $R -rf DIR"#),
            (
                PROVEN,
                r#"eval 'd=(DIR); e=1'; for x in "${d[@]}"; do rm -rf "$x"; done"#,
            ),
            (
                PROVEN,
                r#"eval 'o=(-a --delete); e=1'; rsync "${o[@]}" src/ DIR/"#,
            ),
            (PROVEN, r#"set -- xargs rm -rf; echo DIR | "$@""#),
            (PROVEN, r#"set -- DIR; eval 'd="$1"; e=1'; rm -rf "$d""#),
            (
                PROVEN,
                r#"set -- DIR; run() { "$@"; }; echo "$1" | run xargs rm -rf"#,
            ),
            (PROVEN, r#"bash -c 'set -- DIR; C="rm -rf $1"; eval "$C"'"#),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; C="rm -rf $D"; bash -c "$C""#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; bash -c "rm -rf $D""#,
            ),
            (
                UNPROVEN,
                r#"C="rm -rf DIR"; [ "$X" ] && C="ls"; bash -c "$C""#,
            ),
            (UNPROVEN, r#"R=rm; [ "$X" ] && R=ls; $R -rf DIR"#),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; "$CMD" rm -rf "$D""#,
            ),
            (
                UNPROVEN,
                r#"run() { "$@"; }; D=DIR; [ "$X" ] && D=build; run rm -rf "$D""#,
            ),
            (
                UNPROVEN,
                r#"run() { "$@"; }; D=DIR; [ "$X" ] && D=build; echo "$D" | run xargs rm -rf"#,
            ),
            (
                UNPROVEN,
                r#"D=build; eval '[ "$X" ] && D=DIR'; set -- "$D"; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"D=build; eval '[ "$X" ] && D=DIR'; cd "$D" && rm -rf ./*"#,
            ),
            (
                UNPROVEN,
                r#"o=(-a); eval '[ "$X" ] && o+=(--delete)'; rsync "${o[@]}" src/ DIR/"#,
            ),
            (
                UNPROVEN,
                r#"o=(-a); [ "$X" ] && o+=(--delete); set -- "${o[@]}"; rsync "$@" src/ DIR/"#,
            ),
            (UNPROVEN, r#"set -- rm -rf DIR; C="$*"; bash -c "$C""#),
            (
                UNPROVEN,
                r#"[ "$X" ] && set -- DIR; eval 'd="$1"; e=1'; rm -rf "$d""#,
            ),
            (
                UNPROVEN,
                r#"set -- build; [ "$X" ] && set -- DIR; for x in "$@"; do rm -rf "$x"; done"#,
            ),
            (
                UNPROVEN,
                r#"d=(); [ "$X" ] && d=(DIR); "$CMD" rm -rf "${d[@]}""#,
            ),
            (
                UNPROVEN,
                r#"cmd=(rm -rf); [ "$X" ] && cmd=(ls); "${cmd[@]}" DIR"#,
            ),
            (
                UNPROVEN,
                r#"cmd=(xargs); [ "$X" ] && cmd+=(rm -rf); echo DIR | "${cmd[@]}""#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; trap 'rm -rf "$D"' EXIT"#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; echo "rm -rf $D" | sh"#,
            ),
            (UNPROVEN, r#"D=DIR; [ "$X" ] && D=build; mv "$D" /opt/x"#),
            (UNPROVEN, r#"D=DIR; [ "$X" ] && D=build; find "$D" -delete"#),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; echo "$(rm -rf "$D")""#,
            ),
            (
                None,
                r#"D=DIR; [ "$X" ] && D=build; set -- "$D"; ls "$1"; rm -rf build"#,
            ),
            (
                None,
                r#"run() { "$@"; }; D=DIR; [ "$X" ] && D=b; echo "$D" | run xargs ls -d"#,
            ),
            (
                None,
                r#"D=DIR; eval 'D=build; e=1'; set -- "$D"; rm -rf "$1""#,
            ),
            (
                None,
                r#"D=DIR; eval 'D=build; e=1'; C="rm -rf $D"; bash -c "$C""#,
            ),
            (
                None,
                r#"set -- DIR; eval 'd="$1"; e=1'; ls "$d"; rm -rf build"#,
            ),
            (None, r#"C="rm -rf DIR"; [ "$X" ] && C=ls; echo "$C""#),
            (
                None,
                r#"f() { local o=(); [ "$V" ] && o+=(-v); rsync -a "${o[@]}" src/ DIR/; }; f"#,
            ),
            (
                None,
                r#"cmd=(cargo test); [ "$X" ] && cmd+=(--release); "${cmd[@]}"; rm -rf target"#,
            ),
            (
                None,
                r#"set -euo pipefail; d=$(mktemp -d); trap 'rm -rf "$d"' EXIT; eval "$(cat env)"; make"#,
            ),
            (
                None,
                r#"for x in a b; do set -- "$x"; eval "y=$1; z=1"; rm -rf "out/$y"; done"#,
            ),
        ],
    );
}
