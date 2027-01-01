//! Verdicts for lists and split words.

use super::{create_workspace, wrong_verdicts, PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{floor_shell_verdict, Catastrophe};

/// Fails with each command whose verdict differs from `expected`, run
/// beside a workspace called `my-workspace`.
fn assert_verdicts<S: AsRef<str>>(commands: &[S], expected: Option<Catastrophe>) {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    let commands: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
    let wrong = wrong_verdicts(&commands, temp.path(), expected);
    assert!(wrong.is_empty(), "expected {expected:?}: {wrong:#?}");
}

/// `setup`, then each command that removes what `word` names.
fn removals(setup: &str, word: &str) -> Vec<String> {
    [
        format!("rm -rf {word}"),
        format!("trash {word}"),
        format!("mv {word} /srv/elsewhere"),
        format!("find {word} -delete"),
    ]
    .iter()
    .map(|command| format!("{setup}; {command}"))
    .collect()
}

#[test]
fn a_variable_that_splits_into_a_workspace_is_refused() {
    let mut commands = Vec::new();
    for (setup, word) in [
        ("BOTH='my-workspace notes'", "$BOTH"),
        ("BOTH='notes my-workspace'", "${BOTH}"),
        ("BOTH='notes\tmy-workspace'", "$BOTH"),
        ("BOTH='my-workspace /srv'", "$BOTH/\"backup\""),
        ("BOTH='notes my-workspace'", "\"old/\"$BOTH"),
        ("BOTH='notes my-workspace'", "$BOTH/\"\""),
        ("BOTH='my-workspace notes'", "\"$X\" $BOTH"),
        ("BASE=my-workspace; BOTH=\"$BASE notes\"", "$BOTH"),
        ("BASE=my-workspace; WS=$BASE", "\"$WS\""),
    ] {
        commands.extend(removals(setup, word));
    }
    commands.extend(
        [
            "BOTH='my-workspace out'; mv $BOTH",
            "ARGS='-t out my-workspace'; mv $ARGS",
            "BOTH='my-workspace notes'; echo $BOTH | xargs rm -rf",
            "ARGS='my-workspace -delete'; find $ARGS",
        ]
        .map(String::from),
    );
    assert_verdicts(&commands, PROVEN);
}

#[test]
fn a_split_word_of_an_rsync_is_refused() {
    assert_verdicts(
        &[
            "BOTH='empty/ my-workspace'; rsync -a --delete $BOTH",
            "BOTH='empty/ my-workspace'; rsync -a --delete $BOTH/\"\"",
            "BOTH='empty/ my-workspace'; rsync -a --delete \"\"$BOTH",
            "BOTH='my-workspace/ /srv'; rsync -a --remove-source-files $BOTH",
            "BOTH='my-workspace/ /srv'; rsync -a --remove-source-files $BOTH/\"backup\"",
            "BOTH='empty my-workspace/'; rsync -a --remove-source-files \"old/\"$BOTH /srv",
        ],
        PROVEN,
    );
}

#[test]
fn a_folder_the_guard_does_not_read_in_full_asks() {
    let mut commands = Vec::new();
    for (setup, word) in [
        ("WS=my-; WS+=workspace", "$WS"),
        ("WS=my-; WS+=workspace", "\"$WS\""),
        ("BOTH=notes; BOTH+=' my-workspace'", "$BOTH"),
        ("WS=my-workspace", "\"${WS:?}\""),
        ("WS=my-workspace", "\"${WS:?is not set}\""),
        ("WS=my-workspace", "${WS%/}"),
        ("WS=my-workspace", "\"${WS:-notes}\""),
        ("WS=my-workspace/; WS=\"${WS%/}\"", "\"$WS\""),
        ("WS=my-workspace; WS=\"${WS:-$HOME/ws}\"", "\"$WS\""),
        ("WS=my-workspace; WS=${WS:-$(pwd)}", "$WS"),
    ] {
        commands.extend(removals(setup, word));
    }
    commands.push("BOTH='notes my-workspace'; mv $BOTH $X".into());
    assert_verdicts(&commands, UNPROVEN);
}

#[test]
fn a_word_that_names_no_workspace_stays_clear() {
    let mut commands = Vec::new();
    for (setup, word) in [
        ("BOTH='my-workspace notes'", "\"$BOTH\""),
        ("BOTH='my-workspace notes'", "\"$BOTH\"/x"),
        ("BOTH='my-workspace notes'; TAIL=/x", "\"$BOTH\"$TAIL"),
        ("BOTH='my-workspace notes'", "'$BOTH'/x"),
        ("BUILD='dist target'", "$BUILD"),
        ("WS=my-workspace", "$WS/\"data/tmp\""),
        ("WS=my-workspace", "\"${WS:?}/data\""),
        ("WS=my-workspace", "\"${WS:?is not set}/data\""),
        ("WS=my-workspace", "\"${WS:+build}\""),
        ("WS=my-workspace", "\"${#WS}\""),
        ("D=my-workspace; D=\"$D/build\"", "$D"),
        ("D=my-workspace; D=\"${D%/}/build\"", "\"$D\""),
        ("D=my-workspace; D+=/build; D=$(mktemp -d)", "\"$D\""),
    ] {
        commands.extend(removals(setup, word));
    }
    commands.extend(
        [
            "BOTH='notes my-workspace'; mv $BOTH",
            "BOTH='notes my-workspace'; mv \"$X\" $BOTH",
            "ARGS='-t my-workspace notes'; mv $ARGS",
            "WS=my-workspace; mv notes \"${WS:?}\"",
            "ARGS='my-workspace -name *.log'; find $ARGS -delete",
            "BOTH='my-workspace notes'; find $BOTH -name x",
        ]
        .map(String::from),
    );
    assert_verdicts(&commands, None);
}

/// A default the shell reads from the variable it sets names no folder.
#[test]
fn a_variable_that_defaults_from_itself_stays_clear() {
    let mut commands = Vec::new();
    for (setup, word) in [
        ("OUT=\"${OUT:-$HOME/out}\"", "\"$OUT\""),
        ("OUT=${OUT:-$HOME/out}", "$OUT/x"),
        ("OUT=\"${OUT:=$(pwd)}\"", "\"$OUT/dist\""),
        ("OUT=a; OUT=\"${OUT:-$HOME/out}\"", "\"$OUT\""),
        ("OUT=(\"${OUT[@]:-$HOME/out}\")", "\"${OUT[@]}\""),
        ("OUT=(\"${OUT:-$HOME/out}\")", "\"${OUT[@]}\""),
        ("OUT=(${OUT:-$HOME/out})", "${OUT[@]}"),
        ("export HOME=\"${HOME:-/root}\"", "\"$HOME/.cache/x\""),
        ("HOME=\"${HOME:-$(pwd)}\"", "\"$HOME/.cache/x\""),
        ("HOME=${HOME%/}", "$HOME/.cache/x"),
        ("HOME=${HOME[0]}", "$HOME/.cache/x"),
        ("HOME=$HOME[1]", "$HOME/.cache/x"),
        (
            "OUT=\"${HOME:-/root}\"; HOME=\"${OUT:-/x}\"",
            "\"$HOME/.cache/x\"",
        ),
    ] {
        commands.extend(removals(setup, word));
    }
    assert_verdicts(&commands, None);
}

/// The home folder holds `my-workspace` here.
#[test]
fn a_home_that_defaults_from_itself_stays_the_home_folder() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    for setup in ["HOME=\"${HOME:-/root}\"", "HOME=\"${HOME:-$(pwd)}\"", "X=x"] {
        for command in removals(setup, "\"${HOME%/}/my-workspace\"") {
            let verdict = floor_shell_verdict(&command, None, &[], Some(temp.path()));
            assert_eq!(verdict, UNPROVEN, "{command}");
        }
        for command in removals(setup, "\"${HOME[1]}/my-workspace\"") {
            let verdict = floor_shell_verdict(&command, None, &[], Some(temp.path()));
            assert_eq!(verdict, UNPROVEN, "{command}");
        }
        for command in removals(setup, "\"$HOME/other\"") {
            let verdict = floor_shell_verdict(&command, None, &[], Some(temp.path()));
            assert_eq!(verdict, None, "{command}");
        }
    }
    let reset = "HOME=\"${HOME:-/root}\"; rm -rf \"$HOME/my-workspace\"";
    let verdict = floor_shell_verdict(reset, None, &[], Some(temp.path()));
    assert_eq!(verdict, UNPROVEN);
}

#[test]
fn text_that_grows_without_end_asks_and_hides_no_other_folder() {
    let doubling = "A=$A$A; ".repeat(40);
    let mut nested = String::from("A=x");
    for (name, inner) in [("B", "$A"), ("C", "$B"), ("D", "$C"), ("E", "$D")] {
        nested.push_str(&format!("; {name}={}", inner.repeat(200)));
    }
    assert_verdicts(
        &[
            format!("A='x '; {doubling}rm -rf $A"),
            format!("{nested}; rm -rf $E"),
        ],
        UNPROVEN,
    );
    assert_verdicts(
        &[
            format!("WS=my-workspace; A='x '; {doubling}rm -rf $A; rm -rf $WS"),
            format!("WS=my-workspace; {nested}; rm -rf $E; rm -rf $WS"),
            "rm -rf my-workspace $X".into(),
            "mv my-workspace $DEST".into(),
        ],
        PROVEN,
    );
}

#[test]
fn a_list_that_passes_a_workspace_is_refused() {
    let one = "DIRS=(my-workspace)";
    let first = "DIRS=(my-workspace notes)";
    let last = "DIRS=(notes my-workspace)";
    let mut commands = Vec::new();
    for (setup, word) in [
        (one, "\"${DIRS[@]}\""),
        (one, "${DIRS[@]}"),
        (one, "${DIRS[*]}"),
        (one, "$DIRS"),
        (one, "\"${DIRS[*]}\""),
        (one, "\"$DIRS\""),
        (one, "\"${DIRS[@]}/\""),
        (one, "${DIRS[@]+\"${DIRS[@]}\"}"),
        (first, "\"${DIRS[@]}\""),
        (first, "\"$DIRS\""),
        (first, "\"${DIRS}\""),
        (first, "\"${DIRS[@]}/data\""),
        (last, "\"${DIRS[@]}\""),
        (last, "${DIRS[@]}"),
        (last, "${DIRS[*]}"),
        (last, "$DIRS"),
        (last, "$DIRS[@]"),
        (last, "\"old/${DIRS[@]}\""),
        (last, "\"${DIRS[@]+\"${DIRS[@]}\"}\""),
        (
            "DIRS=(\n  notes # keep\n  my-workspace\n)",
            "\"${DIRS[@]}\"",
        ),
        ("declare -a DIRS=(notes my-workspace)", "\"${DIRS[@]}\""),
        ("DIRS=(my-workspace); DIRS+=(notes)", "\"${DIRS[@]}\""),
        (
            "DIRS=(my-workspace); DIRS=(\"${DIRS[@]}\" notes)",
            "\"${DIRS[@]}\"",
        ),
        (
            "DIRS=(notes); DIRS=(\"${DIRS[@]}\" my-workspace)",
            "\"${DIRS[@]}\"",
        ),
        (
            "A=(notes my-workspace); B=(\"${A[@]}\"); A=(x)",
            "\"${B[@]}\"",
        ),
        ("A=(my-workspace); B=\"${A[@]}\"", "\"$B\""),
        ("A=(notes my-workspace); B=\"${A[@]}\"", "$B"),
        ("BOTH='notes my-workspace'; DIRS=($BOTH)", "\"${DIRS[@]}\""),
        (
            "BOTH='notes my-workspace'; DIRS=($BOTH notes)",
            "\"${DIRS[@]}\"",
        ),
        ("WS=my-workspace; DIRS=(\"$WS\"); WS=x", "\"${DIRS[@]}\""),
        ("DIRS=('notes my-workspace')", "${DIRS[@]}"),
        ("DIRS=('notes my-workspace' x)", "$DIRS"),
    ] {
        commands.extend(removals(setup, word));
    }
    commands.extend(
        [
            "ARGS=(my-workspace out); mv \"${ARGS[@]}\"",
            "ARGS=(-t out); mv my-workspace \"${ARGS[@]}\"",
            "ARGS=(-t out my-workspace); mv \"${ARGS[@]}\"",
            "ARGS=(-rf my-workspace); rm \"${ARGS[@]}\"",
            "ARGS=(my-workspace -delete); find \"${ARGS[@]}\"",
            "DIRS=(notes my-workspace); echo \"${DIRS[@]}\" | xargs rm -rf",
            "DIRS=(notes my-workspace); find \"${DIRS[@]}\" | xargs rm -rf",
            "rm -rf my-workspace \"${DIRS[@]}\"",
        ]
        .map(String::from),
    );
    assert_verdicts(&commands, PROVEN);
}

#[test]
fn a_list_the_guard_does_not_read_in_full_asks() {
    let list = "DIRS=(notes my-workspace)";
    let mut commands = Vec::new();
    for (setup, word) in [
        (list, "\"${DIRS[*]}\""),
        (list, "\"${DIRS[0]}\""),
        (list, "${DIRS[$i]}"),
        (list, "\"${DIRS[-1]}\""),
        (list, "\"${DIRS[@]:1}\""),
        (list, "\"${DIRS[@]%/}\""),
        (list, "${DIRS[@]%/}"),
        ("DIRS=(my-workspace)", "\"${DIRS[0]}\""),
        ("DIRS=(my-workspace)", "\"${DIRS%/}\""),
        ("DIRS=(notes); DIRS+=(my-workspace)", "\"${DIRS[@]}\""),
        ("DIRS+=(my-workspace)", "\"${DIRS[@]}\""),
        (
            "DIRS=(my-workspace); DIRS=(\"${DIRS[@]%/}\")",
            "\"${DIRS[@]}\"",
        ),
        ("A=(notes my-workspace); B=\"${A[@]}\"", "\"$B\""),
        ("WS=my-; WS+=workspace; DIRS=(\"$WS\")", "\"${DIRS[@]}\""),
    ] {
        commands.extend(removals(setup, word));
    }
    assert_verdicts(&commands, UNPROVEN);
}

#[test]
fn a_list_that_passes_no_workspace_stays_clear() {
    let one = "DIRS=(my-workspace)";
    let mut commands = Vec::new();
    for (setup, word) in [
        ("DIRS=(notes my-workspace)", "\"$DIRS\""),
        ("DIRS=(notes my-workspace)", "\"${DIRS}\""),
        (one, "\"${DIRS[@]}/data\""),
        (one, "\"$DIRS/data\""),
        (one, "\"${DIRS[0]}/data\""),
        (one, "\"${DIRS[@]%/}/data\""),
        (one, "\"old/${DIRS[@]}\""),
        (one, "\"${#DIRS[@]}\""),
        (one, "\"${!DIRS[@]}\""),
        (one, "\"${DIRS[@]:+build}\""),
        ("DIRS=(dist target \"$X\")", "\"${DIRS[@]}\""),
        (
            "DIRS=(my-workspace/data/tmp my-workspace/dist)",
            "\"${DIRS[@]}\"",
        ),
        ("DIRS=('notes my-workspace')", "\"${DIRS[@]}\""),
        ("DIRS=(my-workspace); DIRS=(dist)", "\"${DIRS[@]}\""),
        ("DIRS=(\"$(git -C my-workspace status)\")", "\"${DIRS[@]}\""),
    ] {
        commands.extend(removals(setup, word));
    }
    commands.extend(
        [
            "DIRS=(my-workspace); mv notes \"${DIRS[@]}\"",
            "DIRS=(my-workspace); mv notes \"${DIRS[0]}\"",
            "ARGS=(notes my-workspace); mv \"${ARGS[@]}\"",
            "ARGS=(-t my-workspace); mv notes \"${ARGS[@]}\"",
            "ARGS=(-name '*.log' -delete); find my-workspace \"${ARGS[@]}\"",
            "DIRS=(my-workspace); echo \"${DIRS[@]}\"",
        ]
        .map(String::from),
    );
    assert_verdicts(&commands, None);
}

#[test]
fn lists_that_grow_without_end_ask_and_hide_no_other_folder() {
    let doubling = "A=(\"${A[@]}\" \"${A[@]}\"); ".repeat(40);
    let mut nested = String::from("A=(x)");
    for (name, inner) in [("B", "A"), ("C", "B"), ("D", "C"), ("E", "D")] {
        let words = format!("\"${{{inner}[@]}}\" ").repeat(200);
        nested.push_str(&format!("; {name}=({words})"));
    }
    let empty = nested.replace("A=(x)", "A=()");
    assert_verdicts(
        &[
            format!("A=(x); {doubling}rm -rf \"${{A[@]}}\""),
            format!("{nested}; rm -rf \"${{E[@]}}\""),
            format!("{empty}; rm -rf \"${{E[@]}}\""),
            format!("{nested}; rm -rf \"${{E[0]}}\""),
        ],
        UNPROVEN,
    );
    assert_verdicts(
        &[
            format!("WS=my-workspace; A=(x); {doubling}rm -rf \"${{A[@]}}\"; rm -rf $WS"),
            format!("WS=my-workspace; {nested}; rm -rf \"${{E[@]}}\"; rm -rf $WS"),
        ],
        PROVEN,
    );
    let folders = " build/output/folder".repeat(300);
    assert_verdicts(
        &[
            format!("DIRS=({folders}); rm -rf \"${{DIRS[@]}}\""),
            format!("DIRS=({folders}); rm -rf \"${{DIRS[0]}}\""),
        ],
        None,
    );
}

#[test]
fn a_reference_the_shell_keeps_as_text_is_never_filled() {
    let commands: Vec<String> = [
        ("DIRS=(my-workspace)", "'${DIRS[@]}'"),
        ("DIRS=(my-workspace)", "\"\\${DIRS[@]}\""),
        ("BOTH='my-workspace notes'", "\\$BOTH/x"),
    ]
    .iter()
    .flat_map(|(setup, word)| removals(setup, word))
    .collect();
    assert_verdicts(&commands, None);
}

/// The reader marks text with control characters, which a command may hold.
#[test]
fn a_control_character_in_a_command_never_stops_the_scan() {
    let mut commands = Vec::new();
    for mark in '\u{18}'..='\u{1f}' {
        for text in [
            format!("{mark}"),
            format!("{mark}é"),
            format!("${mark}é{mark}"),
        ] {
            commands.push(format!("rm -rf $X {text} my-workspace"));
            commands.push(format!("L=({text}); rm -rf \"${{L[@]}}\" my-workspace"));
        }
    }
    assert_verdicts(&commands, PROVEN);
}
