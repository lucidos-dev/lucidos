//! Verdicts where a variable may still hold what it held before.

use super::word_lists::Home;
use super::{Catastrophe, PROVEN, UNPROVEN};

/// Fails for each command, run from `folder`, that gets another verdict than
/// its own. `DIR` stands for a registered workspace.
pub(super) fn assert_rows(folder: &str, rows: &[(Option<Catastrophe>, &str)]) {
    let home = Home::new();
    let cwd = home.at(folder);
    let wrong: Vec<_> = rows
        .iter()
        .map(|(expected, row)| (row, *expected, home.verdict(&in_full(row), &cwd)))
        .filter(|(_, expected, verdict)| expected != verdict)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

fn in_full(row: &str) -> String {
    row.replace("DIR", "~/workspaces/ws1")
}

/// Fails for each of `rows` whose verdict is not `expected`.
pub(super) fn assert_each(folder: &str, expected: Option<Catastrophe>, rows: &[&str]) {
    let rows: Vec<_> = rows.iter().map(|row| (expected, *row)).collect();
    assert_rows(folder, &rows);
}

#[test]
fn a_redirect_that_may_fail_skips_its_command() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"D=DIR; [ -n "$D" ] <flag && D=build; rm -rf "$D""#,
            ),
            (UNPROVEN, r#"set -- DIR build; shift <flag; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -- build <flag; rm -rf "$1""#),
            (UNPROVEN, r#"D=DIR; D=build <flag; rm -rf "$D""#),
            (UNPROVEN, r#"D=DIR; D=build >/dev/null <flag; rm -rf "$D""#),
            (UNPROVEN, r#"D=DIR; D=build make 2>/dev/null; rm -rf "$D""#),
            (None, r#"D=DIR; D=$(cat name) 2>/dev/null; rm -rf "$D/out""#),
            (None, r#"D=DIR; export D=build >/dev/null; rm -rf "$D""#),
            (UNPROVEN, r#"D=DIR; D=build >/dev/null<flag; rm -rf "$D""#),
            (
                None,
                r#"D=DIR; [ -n "$D" ] 2>/dev/null && D=build; rm -rf "$D""#,
            ),
            (None, r#"set -- DIR build; shift 2>/dev/null; rm -rf "$1""#),
            (
                None,
                r#"set -- DIR build; shift > /dev/null 2>&1; rm -rf "$1""#,
            ),
            (None, r#"D=DIR; D=build 2>/dev/null; rm -rf "$D""#),
            (None, r#"set -- a build; shift <flag; rm -rf "$1""#),
            (UNPROVEN, r#"D=DIR; export D=build 2>&9; rm -rf "$D""#),
            (UNPROVEN, r#"D=DIR; D=build 2>&9; rm -rf "$D""#),
            (UNPROVEN, r#"D=DIR; D=build >&12; rm -rf "$D""#),
            (None, r#"exec 3>&1; D=build >&3; rm -rf "$D""#),
            (UNPROVEN, r#"set -- DIR build; shift 2>&9; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -- build >&7; rm -rf "$1""#),
            (None, r#"D=DIR; D=build >&2; rm -rf "$D""#),
            (None, r#"D=DIR; D=build 2>&-; rm -rf "$D""#),
        ],
    );
}

#[test]
fn a_pipe_is_read_with_each_command_that_may_take_it() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"C=xargs; [ "$X" ] && C=echo; echo DIR | "$C" rm -rf"#,
            ),
            (
                UNPROVEN,
                r#"C='xargs rm -rf'; [ "$X" ] && C=cat; echo DIR | $C"#,
            ),
            (
                UNPROVEN,
                r#"C=xargs; [ "$X" ] && C=cat; echo DIR | sort | "$C" rm -rf"#,
            ),
            (
                UNPROVEN,
                r#"set -- xargs; [ "$X" ] && set -- echo; echo DIR | "$1" rm -rf"#,
            ),
            (
                UNPROVEN,
                r#"set -- xargs rm -rf; [ "$X" ] && set -- cat; echo DIR | "$@""#,
            ),
            (
                PROVEN,
                r#"C=echo; [ "$X" ] && C=xargs; echo DIR | "$C" rm -rf"#,
            ),
            (
                None,
                r#"D=build; C=xargs; if [ "$X" ]; then D=DIR; C=cat; fi; echo "$D" | "$C" rm -rf"#,
            ),
            (None, r#"C=cat; [ "$X" ] && C=sort; echo DIR | "$C""#),
        ],
    );
}

#[test]
fn a_set_with_only_options_keeps_the_arguments() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"set -- DIR; set -; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; set -x -; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; set -e; rm -rf "$1""#),
            (PROVEN, r#"O=-e; set $O DIR; rm -rf "$1""#),
            (UNPROVEN, r#"O=-e; set -- DIR; set $O; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set $(cat options); rm -rf "$1""#),
            (None, r#"set -- DIR; set --; rm -rf "$1""#),
            (None, r#"set -- DIR; set - build; rm -rf "$1""#),
            (None, r#"O=-e; set -- DIR; set $O build; rm -rf "$1""#),
            (None, r#"O=-e; set -- build; set $O; rm -rf "$1""#),
        ],
    );
}

#[test]
fn an_unread_word_of_a_set_may_be_an_option_or_an_argument() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"O=-e; set $O DIR *.txt; rm -rf "$1""#),
            (PROVEN, r#"O=-e; set $O a DIR $(cat x); rm -rf "$2""#),
            (UNPROVEN, r#"set -- build; set $(cat x) DIR; rm -rf "$1""#),
            (UNPROVEN, r#"set -- build; set $O DIR; rm -rf "$1""#),
            (UNPROVEN, r#"O=-e; set $O $(cat x) DIR; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set - $(cat x); rm -rf "$1""#),
            (
                UNPROVEN,
                r#"set -- DIR; set "$(cat x)" noclobber; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"set -- build; set $(cat x) noclobber DIR; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"set -- DIR; set $(cat x) list ./a; rm -rf "$1""#,
            ),
            (UNPROVEN, r#"set -- DIR; set $(cat x) ./a; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -o $(cat x) ./a; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -o ./b ./a; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -$O a; rm -rf "$1""#),
            (UNPROVEN, r#"set -- build; set -$foo DIR; rm -rf "$1""#),
            (UNPROVEN, r#"set -- build; set -$ARGS DIR; rm -rf "$1""#),
            (PROVEN, r#"set -- build; set -o "$O" DIR; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; set -oe pipefail; rm -rf "$1""#),
            (PROVEN, r#"set -- build; set -oe pipefail DIR; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; set +; rm -rf "$1""#),
            (PROVEN, r#"set -- build; set + DIR; rm -rf "$1""#),
            (None, r#"set -- DIR; set -euo pipefail ./a; rm -rf "$1""#),
            (None, r#"set -- DIR; set -Eeuo pipefail build; rm -rf "$1""#),
            (None, r#"set -- build; set $(cat x) ./a DIR; rm -rf "$1""#),
            (PROVEN, r#"D=DIR; set - "$D"; rm -rf "$1""#),
            (None, r#"set -- DIR; set - "$(cat x)" b; rm -rf "$2""#),
            (None, r#"set -- build; O=-e; set $O out *.txt; rm -rf "$1""#),
            (None, r#"set -- build; set $(cat x) out; rm -rf "$1""#),
            (None, r#"set -- build; set $(cat x); rm -rf "$1""#),
        ],
    );
}

#[test]
fn an_option_of_a_set_may_fail_or_split_or_take_several_names() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"set -- DIR; set -ox pipefal build; rm -rf "$1""#,
            ),
            (UNPROVEN, r#"set -- DIR; set -Z build; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set --e build; rm -rf "$1""#),
            (PROVEN, r#"set -- DIR; set -o; rm -rf "$1""#),
            (None, r#"set -- DIR; set -ox pipefail build; rm -rf "$1""#),
            (PROVEN, r#"O="x DIR"; set -$O; rm -rf "$1""#),
            (PROVEN, r#"O="- DIR"; set -$O; rm -rf "$1""#),
            (PROVEN, r#"O="pipefail DIR"; set -o $O; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set "-$O"; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set "${O}e" build; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set "$O/x" build; rm -rf "$1""#),
            (UNPROVEN, r#"set -- DIR; set -e "$O.txt"; rm -rf "$1""#),
            (UNPROVEN, r#"f() { set "$O/x"; rm -rf "$1"; }; f DIR"#),
            (None, r#"set -- DIR; set -- "$O/x" build; rm -rf "$1""#),
            (None, r#"set -- DIR; set "$HOME/x" build; rm -rf "$1""#),
            (None, r#"set -- DIR; set "a$O/x" build; rm -rf "$1""#),
            (None, r#"set -- build; set "$O/x" DIR; rm -rf "$1""#),
            (None, r#"set "$O/x" build; rm -rf "$1""#),
            (None, r#"set -- DIR; set *.txt; rm -rf "$1""#),
            (None, r#"set -- build; set *.txt DIR; rm -rf "$1""#),
            (None, r#"set -- build; set -$O; rm -rf "$1""#),
            (None, r#"set -- build; set -o "$O"; rm -rf "$1""#),
            (
                UNPROVEN,
                r#"set -- build; set "$(cat x)" pipefail noclobber DIR; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"set -- build; set -$(cat x) pipefail noclobber DIR; rm -rf "$1""#,
            ),
            (
                UNPROVEN,
                r#"set -- build; set -o $(cat x) pipefail DIR; rm -rf "$1""#,
            ),
            (
                None,
                r#"set -- build; set $O a b c d e f g h i j; rm -rf "$1""#,
            ),
            (
                None,
                r#"set -- build; set $O $P $Q $R $S $T a b c; rm -rf "$1""#,
            ),
        ],
    );
}

#[test]
fn a_folder_counts_only_with_the_values_that_lead_there() {
    assert_rows(
        "project",
        &[
            (
                None,
                r#"P=~/workspaces; S=old; if [ "$X" ]; then P=~/project; S=ws1; fi; cd "$P" && rm -rf "$S""#,
            ),
            (
                None,
                r#"P=~/workspaces; S=old; if [ "$X" ]; then P=~/project; S=ws1; fi; cd "$P"; rm -rf "$PWD/$S""#,
            ),
            (
                None,
                r#"P=~/workspaces; S=old; if [ "$X" ]; then P=~; S=ws1; fi; cd "$P"; cd ./; rm -rf "$S""#,
            ),
            (
                UNPROVEN,
                r#"P=~/workspaces; S=ws1; if [ "$X" ]; then P=~/project; S=old; fi; cd "$P" && rm -rf "$S""#,
            ),
            (
                UNPROVEN,
                r#"P=~/workspaces; S=old; [ "$X" ] && P=~/project; [ "$Y" ] && S=ws1; cd "$P" && rm -rf "$S""#,
            ),
            (
                PROVEN,
                r#"P=~/workspaces; S=old; if [ "$X" ]; then P=~/project; S=ws1; fi; cd "$P"; cd ~/workspaces; rm -rf "$S""#,
            ),
            (
                UNPROVEN,
                r#"f() { cd "$1"; rm -rf "$2"; }; P=~/workspaces; S=ws1; if [ "$X" ]; then P=~/project; S=old; fi; f "$P" "$S""#,
            ),
            (
                PROVEN,
                r#"P=~/project; S=old; for i in 1 2; do if [ "$X" ]; then P=~/workspaces; else S=ws1; fi; cd "$P"; rm -rf "$S"; done"#,
            ),
        ],
    );
}

#[test]
fn a_nested_case_on_one_line_keeps_its_own_patterns() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"D=DIR; case "$X" in a) case "$Y" in *) D=build;; esac;; esac; rm -rf "$D""#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; case "$X" in *) case "$Y" in a) D=build;; esac;; esac; rm -rf "$D""#,
            ),
            (
                None,
                r#"D=DIR; case "$X" in *) case "$Y" in *) D=build;; esac;; esac; rm -rf "$D""#,
            ),
        ],
    );
}

#[test]
fn a_script_that_always_sets_pwd_deletes_what_it_set() {
    assert_rows(
        "workspaces/ws1",
        &[
            (None, r#"PWD=/tmp/a; [ "$X" ] && PWD=/tmp/b; rm -rf "$PWD""#),
            (None, r#"PWD=/tmp/a; PWD=/tmp/b make; rm -rf "$PWD""#),
            (PROVEN, r#"[ "$X" ] && PWD=/tmp/b; rm -rf "$PWD""#),
            (PROVEN, r#"PWD=/tmp/b <flag; rm -rf "$PWD""#),
            (
                PROVEN,
                r#"PWD=/tmp/a; cd .; [ "$X" ] && PWD=/tmp/b; rm -rf "$PWD""#,
            ),
        ],
    );
}

#[test]
fn a_skipped_assignment_leaves_the_older_value() {
    assert_each(
        "project",
        UNPROVEN,
        &[
            r#"D=DIR; [ "$X" ] && D=build; rm -rf "$D""#,
            r#"a=l; [ "$W" ] && a="$1"; cd DIR/"$a"; rm -rf ./*"#,
            r#"d=build; [ "$X" ] && d+=" DIR"; for x in $d; do rm -rf "$x"; done"#,
            r#"d=(build); [ "$X" ] && d+=(DIR); for x in "${d[@]}"; do rm -rf "$x"; done"#,
            r#"f() { [ "$X" ] && d+=DIR; [ "$W" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"D=DIR; [ "$X" ] && D=build || rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] || D=build && rm -rf "$D""#,
            r#"[ "$X" ] && w=build; rm -rf ~/workspaces/"$w""#,
            r#"D=DIR; if [ "$X" ]; then D=build; fi; rm -rf "$D""#,
            r#"D=DIR; case "$X" in a) D=build;; esac; rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] || D=build; rm -rf "$D""#,
            r#"D=DIR; while [ "$X" ]; do D=build; break; done; rm -rf "$D""#,
            r#"if [ "$X" ]; then D=DIR; else D=build; fi; rm -rf "$D""#,
            r#"if [ "$X" ]; then D=DIR; elif [ "$Y" ]; then D=a; else D=build; fi; rm -rf "$D""#,
            r#"D=DIR; D=build make; rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; E=$D; rm -rf "$E""#,
            r#"D=DIR; [ "$X" ] && D=build; E=$D/.; rm -rf "$E""#,
            r#"D=DIR; [ "$X" ] && D=build; for x in "$D"; do rm -rf "$x"; done"#,
            r#"D=DIR; [ "$X" ] && D=build; find "$D" -delete"#,
            r#"D=DIR; [ "$X" ] && D=build; mv "$D" /srv/old"#,
            r#"D=DIR; [ "$X" ] && D=build; trash "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; rsync -a --delete empty/ "$D/""#,
            r#"D=DIR; [ "$X" ] && D=build; f() { rm -rf "$1"; }; f "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; eval "rm -rf $D""#,
            r#"D=DIR; [ "$X" ] && D=build; trap "rm -rf $D" EXIT"#,
            r#"D=DIR; [ "$X" ] && D=build; echo "rm -rf $D" | sh"#,
            r#"D=DIR; [ "$X" ] && D=build; echo "$D" | xargs rm -rf"#,
            r#"A=~; [ "$X" ] && A=/tmp; B=workspaces/ws1; [ "$Y" ] && B=b; rm -rf "$A/$B""#,
        ],
    );
}

#[test]
fn an_assignment_that_can_fail_leaves_the_older_value() {
    assert_each(
        "project",
        UNPROVEN,
        &[
            r#"readonly D=DIR; export D=build; rm -rf "$D""#,
            r#"declare -r D=DIR; export D=build; rm -rf "$D""#,
            r#"D=DIR; readonly D; D=build; rm -rf "$D""#,
            r#"D=DIR; D=build <flag; rm -rf "$D""#,
            r#"D=DIR; { D=build; } <flag; rm -rf "$D""#,
            r#"D=DIR; if true; then D=build <flag; rm -rf "$D"; fi"#,
            r#"D=DIR; local D=build; rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && local D=build; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; { D=out; ls; } >log; rm -rf "$D""#,
        ],
    );
}

#[test]
fn an_assignment_that_surely_counts_leaves_no_older_value() {
    assert_each(
        "project",
        None,
        &[
            r#"D=DIR; D=build; rm -rf "$D""#,
            r#"D=DIR; if [ "$X" ]; then D=a; else D=b; fi; rm -rf "$D""#,
            r#"D=DIR; case "$X" in a) D=a;; *) D=b;; esac; rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && { D=build; rm -rf "$D"; }"#,
            r#"D=DIR; if [ "$X" ]; then D=build; rm -rf "$D"; fi"#,
            r#"D=DIR; [ "$X" ] && D=build || exit 1; rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; ls; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; Y=1; mkdir -p out; cd /tmp; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$PWD" = /tmp ] && D=build; [ "$PWD" = /tmp ] && rm -rf "$D""#,
            r#"D=DIR; [[ $X = 1 ]] && D=build; echo a >out 2>&1; [[ $X = 1 ]] && rm -rf "$D""#,
            r#"set -euo pipefail; D=DIR; [ "$X" ] && D=build; [ "$X" ] && rm -rf "$D""#,
            r#"f() { local D=DIR; [ "$1" ] && D=build; [ "$1" ] && rm -rf "$D"; }; f a"#,
            r#"P=DIR; S=/build; if [ "$X" ]; then P=/tmp/x; S=; fi; rm -rf "$P$S""#,
            r#"D=DIR; [ "$X" ] && D=build; ls "$D""#,
            r#"D=DIR; case "$X" in a | b) D=a;; c|*) D=b;; esac; rm -rf "$D""#,
            r#"D=DIR; eval D=build; rm -rf "$D""#,
            r#"D=DIR; for i in a b; do D=$i; done; rm -rf "$D""#,
        ],
    );
}

#[test]
fn a_repeated_test_that_may_come_out_otherwise_counts_as_another() {
    assert_each(
        "project",
        UNPROVEN,
        &[
            r#"D=DIR; [ "$X" ] && D=build; X=1; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ -d out ] && D=build; mkdir out; [ -d out ] && rm -rf "$D""#,
            r#"p=out; D=DIR; [ -d "$p" ] && D=build; mkdir out; [ -d "$p" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; read X; [ "$X" ] && rm -rf "$D""#,
            r#"X=1; [ "$Q" ] && X=2; D=DIR; [ "$X" ] && D=build; read X; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; unset X; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; printf -v X 1; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; source env.sh; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; eval "$Y"; [ "$X" ] && rm -rf "$D""#,
            r#"g() { X=1; }; D=DIR; [ "$X" ] && D=build; g; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$PWD" = /tmp ] && D=build; cd /tmp; [ "$PWD" = /tmp ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; : "${X:=1}"; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; : $((X=1)); [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && ls out && D=build; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$RANDOM" = 1 ] && D=build; [ "$RANDOM" = 1 ] && rm -rf "$D""#,
            r#"X='out*'; D=DIR; [ $X = out ] && D=build; mkdir out; [ $X = out ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; printf 'a%n' X; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; printf -v X '%s' a; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; printf '%d' 'X=1'; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; printf "$F" X; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; echo a {X}>out; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; echo a {X}</dev/null; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; echo a {X}<<<b; [ "$X" ] && rm -rf "$D""#,
            r#"test() { [ -d out ]; }; D=DIR; test "$X" && D=build; mkdir out; test "$X" && rm -rf "$D""#,
            r#"mkdir() { X=1; }; D=DIR; [ "$X" ] && D=build; mkdir out; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] <flag && D=build; echo ok >flag; [ "$X" ] <flag && rm -rf "$D""#,
            r#"D=DIR; { [ "$X" ] && D=build; } <flag; [ "$X" ] && rm -rf "$D""#,
            r#"readonly D=DIR; [ "$X" ] && export D=build; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; ! [ "$X" ] && D=build; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] || D=build; [ "$X" ] && rm -rf "$D""#,
            r#"declare -n Y=X; D=DIR; [ "$X" ] && D=build; Y=1; [ "$X" ] && rm -rf "$D""#,
            r#"declare -i Y; D=DIR; [ "$X" ] && D=build; Y='X=1'; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; echo $Y[X=1]; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; X=1 :; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; ls *(e:'X=1':); [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; zstat -A X out; [ "$X" ] && rm -rf "$D""#,
            r#"D=DIR; [ "$X" ] && D=build; PS4='${X:=1}'; set -x; [ "$X" ] && rm -rf "$D""#,
            r#"chpwd() { X=1; }; D=DIR; [ "$X" ] && D=build; cd /tmp; [ "$X" ] && rm -rf "$D""#,
            r#"f() { D=DIR; [ "$1" ] && D=build; shift; [ "$1" ] && rm -rf "$D"; }; f "" a"#,
        ],
    );
}

#[test]
fn a_current_value_that_names_a_workspace_stays_refused() {
    assert_each(
        "project",
        PROVEN,
        &[
            r#"D=DIR; (D=build); rm -rf "$D""#,
            r#"D=DIR; for i in 1 2; do [ "$X" ] && rm -rf "$D"; [ "$X" ] && D=build; X=1; done"#,
        ],
    );
}

#[test]
fn harmless_scripts_the_guard_cannot_tell_apart_ask() {
    assert_each(
        "project",
        UNPROVEN,
        &[
            r#"D=DIR; mkdir -p out && D=out; rm -rf "$D""#,
            r#"D=DIR; [ -n "$A" ] && D=out; [ -z "$A" ] || rm -rf "$D""#,
            r#"D=DIR; [ -d out ] && D=out; [ -d out ] && rm -rf "$D""#,
            r#"source env.sh; D=DIR; [ "$X" ] && D=out; [ "$X" ] && rm -rf "$D""#,
            r#"read Y; D=DIR; [ "$X" ] && D=out; [ "$X" ] && rm -rf "$D""#,
            r#"printf a; D=DIR; [ "$X" ] && D=out; [ "$X" ] && rm -rf "$D""#,
            r#"for i in a; do ls; done; D=DIR; [ "$X" ] && D=out; [ "$X" ] && rm -rf "$D""#,
        ],
    );
    assert_each(
        "workspaces",
        UNPROVEN,
        &[r#"[ "$V" ] && O=-v; rm -rf $O old"#],
    );
    assert_each("project", PROVEN, &[r#"D=DIR; cd "$D"; cd -; rm -rf ./*"#]);
}

#[test]
fn a_delete_with_too_many_combinations_of_older_values_asks() {
    let skipped: String = ["A", "B", "C", "D", "E", "F"]
        .map(|name| format!("{name}=a; [ \"$X{name}\" ] && {name}=b; "))
        .concat();
    let delete = r#"rm -rf "$A$B$C$D$E""#;
    assert_each("project", None, &[&format!("{skipped}{delete}")]);
    let delete = r#"rm -rf "$A$B$C$D$E$F""#;
    assert_each("project", UNPROVEN, &[&format!("{skipped}{delete}")]);
    assert_each("project", None, &[&format!("{skipped}ls \"$A$B$C$D$E$F\"")]);
}

#[test]
fn a_called_body_reads_the_older_values_and_an_uncalled_one_does_not() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"D=DIR; f() { [ "$X" ] && D=build; rm -rf "$D"; }; f"#,
            ),
            (
                UNPROVEN,
                r#"D=DIR; f() { [ "$X" ] && D=build; rm -rf "$D"; }; trap f EXIT"#,
            ),
            (None, r#"D=DIR; f() { [ "$X" ] && D=build; rm -rf "$D"; }"#),
            (None, r#"D=DIR; f() { D=build; }; f; rm -rf "$D""#),
        ],
    );
}

#[test]
fn a_test_of_a_variable_decides_over_its_own_values() {
    assert_rows(
        "project",
        &[
            (UNPROVEN, r#"D=DIR; [ -z "$D" ] && D=build; rm -rf "$D""#),
            (None, r#"D=DIR; [ -n "$D" ] && D=build; rm -rf "$D""#),
            (None, r#"D=; [ -n "$D" ] || D=build; rm -rf DIR/"$D""#),
        ],
    );
}

#[test]
fn a_folder_named_by_a_missing_argument_is_the_one_around_it() {
    assert_rows(
        "project",
        &[
            (
                UNPROVEN,
                r#"a=l; [ "$W" ] && a="$1"; cd DIR/"$a"; rm -rf ./*"#,
            ),
            (None, r#"a=l; [ "$1" ] && a="$1"; cd DIR/"$a"; rm -rf ./*"#),
            (
                None,
                r#"a=l; [ $# -gt 0 ] && a="$1"; cd DIR/"$a"; rm -rf ./*"#,
            ),
            (None, r#"a=l; [ -z "$1" ] || a=$1; cd DIR/"$a"; rm -rf ./*"#),
        ],
    );
}

#[test]
fn a_cd_to_a_variable_counts_as_the_folder_typed_out() {
    assert_rows(
        "project",
        &[
            (PROVEN, r#"D=DIR; cd "$D" && rm -rf ./*"#),
            (PROVEN, r#"a=ws1; cd ~/workspaces/"$a"; rm -rf ./*"#),
            (
                UNPROVEN,
                r#"D=DIR; [ "$X" ] && D=build; cd "$D" && rm -rf ./*"#,
            ),
            (UNPROVEN, r#"a=; [ "$W" ] && a=l; cd DIR/"$a"; rm -rf ./*"#),
            (PROVEN, r#"a=l; [ "$W" ] && a=; cd DIR/"$a"; rm -rf ./*"#),
            (None, r#"D=DIR; cd "$D" && rm -rf build"#),
        ],
    );
    assert_rows(
        "workspaces/ws1",
        &[
            (None, r#"D=build; cd "$D" && rm -rf ./*"#),
            (PROVEN, r#"D=/tmp; [ "$X" ] && cd "$D"; rm -rf ./*"#),
        ],
    );
}
