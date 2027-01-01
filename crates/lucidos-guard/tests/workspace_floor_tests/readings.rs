//! Verdicts for the forms that only an extra pass follows.

use super::word_lists::Home;
use super::{PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{catastrophic_reason_for_command_at, Catastrophe};
use std::path::Path;
use std::time::{Duration, Instant};

/// `setup`, then each command that removes what `word` names. The last one is
/// an `rsync`, which never counts a folder inside a list as certain.
fn deletes(setup: &str, word: &str) -> Vec<String> {
    [
        format!("rm -rf {word}"),
        format!("trash {word}"),
        format!("mv {word} /srv/elsewhere"),
        format!("find {word} -delete"),
        format!("rsync -a --remove-source-files {word} /srv/elsewhere/"),
    ]
    .iter()
    .map(|command| format!("{setup}; {command}"))
    .collect()
}

fn assert_deletes(home: &Home, expected: Option<Catastrophe>, rows: &[(&str, &str)]) {
    for (setup, word) in rows {
        let mut commands = deletes(setup, word);
        let rsync = commands.pop().unwrap();
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        home.assert_all("project", expected, &commands);
        let of_list = expected == PROVEN && word.contains("[@]");
        let expected = if of_list { UNPROVEN } else { expected };
        home.assert_all("project", expected, &[&rsync]);
    }
}

/// Fails when a command gets another verdict than `expected`, or is slow.
fn assert_quick(home: &Home, cwd: &Path, expected: Option<Catastrophe>, command: &str) {
    let started = Instant::now();
    let verdict = home.verdict(command, cwd);
    let head: String = command.chars().take(80).collect();
    assert_eq!(verdict, expected, "{head}");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(10), "{head} took {took:?}");
}

/// A folder in `project` that holds more folders than one search reads.
fn crowd(home: &Home, folder: &str) {
    for n in 0..2100 {
        std::fs::create_dir_all(home.at("project").join(folder).join(format!("p{n}"))).unwrap();
    }
}

#[test]
fn a_list_given_to_rsync_asks_however_it_is_filled() {
    let home = Home::new();
    let command = deletes("DIRS=(~/workspaces/ws1)", "\"${DIRS[@]}\"")
        .pop()
        .unwrap();
    home.assert_all("project", UNPROVEN, &[&command]);
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"DIRS=(empty/ ~/workspaces/ws1/); rsync -a --delete "${DIRS[@]}""#,
            r#"DIRS=(empty/ ~/workspaces/{old,ws1}/); rsync -a --delete "${DIRS[@]}""#,
            r#"DIRS[0]=empty/; DIRS[1]=~/workspaces/ws1/; rsync -a --delete "${DIRS[@]}""#,
        ],
    );
}

#[test]
fn a_brace_form_inside_a_list_is_refused() {
    let home = Home::new();
    assert_deletes(
        &home,
        PROVEN,
        &[
            ("DIRS=(~/workspaces/{ws1,old})", "\"${DIRS[@]}\""),
            ("DIRS=(~/workspaces/{old,ws1})", "\"${DIRS[@]}\""),
            ("DIRS=({~/workspaces/ws1,build})", "${DIRS[@]}"),
            ("DIRS=(build ~/workspaces/ws{1,2})", "\"${DIRS[@]}\""),
            ("DIRS=(\"$HOME\"/workspaces/{old,ws1})", "\"${DIRS[@]}\""),
            ("W=ws1; DIRS=(~/workspaces/{$W,old})", "\"${DIRS[@]}\""),
            ("declare -a DIRS=(~/workspaces/{ws1,old})", "\"${DIRS[@]}\""),
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"DIRS=(~/workspaces/{old,ws1}); for d in "${DIRS[@]}"; do rm -rf "$d"; done"#,
            r#"DIRS=(~/{x,workspaces}); rm -rf "${DIRS[@]}"/{ws1,other}"#,
        ],
    );
}

#[test]
fn a_brace_form_in_a_list_the_guard_cannot_spell_out_asks() {
    let home = Home::new();
    let names: Vec<_> = (0..65).map(|n| format!("x{n}")).collect();
    let names = names.join(",");
    let beside = format!("DIRS=(~/workspaces/{{{names}}})");
    let any_path = format!("DIRS=(build/{{{names},..}})");
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            ("DIRS=(~/workspaces/ws{1..3})", "\"${DIRS[@]}\""),
            (&beside, "\"${DIRS[@]}\""),
            (&any_path, "\"${DIRS[@]}\""),
            (
                "DIRS=(~/workspaces/ws1); DIRS=(); DIRS+=(~/workspaces/{ws1,x})",
                "\"${DIRS[@]}\"",
            ),
        ],
    );
}

#[test]
fn a_list_filled_by_plain_indexes_is_refused() {
    let home = Home::new();
    assert_deletes(
        &home,
        PROVEN,
        &[
            ("DIRS[0]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[1]=~/workspaces/ws1", "${DIRS[@]}"),
            ("DIRS[0]=build; DIRS[1]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[7]=~/workspaces/ws1; DIRS[2]=build", "\"${DIRS[@]}\""),
            ("DIRS[0]=build; DIRS[0]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("W=~/workspaces; DIRS[0]=\"$W/ws1\"; W=x", "\"${DIRS[@]}\""),
            ("DIRS=([0]=~/workspaces/ws1)", "\"${DIRS[@]}\""),
            (
                "DIRS=([3]=build [1]=\"$HOME/workspaces/ws1\")",
                "\"${DIRS[@]}\"",
            ),
            ("DIRS=([0]=build ~/workspaces/ws1)", "\"${DIRS[@]}\""),
            ("DIRS[0]=~/workspaces/ws1; DIRS+=(build)", "\"${DIRS[@]}\""),
            (
                "DIRS[0]=~/workspaces/ws1; DIRS[${#DIRS[@]}]=build",
                "\"${DIRS[@]}\"",
            ),
            (
                "DIRS[0]=~/workspaces/ws1; A=(\"${DIRS[@]}\"); DIRS[0]=x",
                "\"${A[@]}\"",
            ),
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"DIRS[0]=~/workspaces/ws1; for d in "${DIRS[@]}"; do rm -rf "$d"; done"#,
            r#"for w in old ws1; do DIRS[0]=~/workspaces/$w; rm -rf "${DIRS[@]}"; done"#,
        ],
    );
}

#[test]
fn a_list_with_another_index_asks() {
    let home = Home::new();
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            ("DIRS[$i]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[name]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[-1]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[${#DIRS[@]}]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[$((i + 1))]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("declare -A DIRS=([a]=~/workspaces/ws1)", "\"${DIRS[@]}\""),
            ("DIRS=(build); DIRS[1]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS=(); DIRS[0]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS=build; DIRS[1]=~/workspaces/ws1", "\"${DIRS[@]}\""),
            ("DIRS[0]=~/workspaces/ws1; DIRS[$i]=build", "\"${DIRS[@]}\""),
            ("W=~/work; W+=spaces/ws1; DIRS[0]=$W", "\"${DIRS[@]}\""),
        ],
    );
}

#[test]
fn lists_without_a_workspace_stay_clear() {
    let home = Home::new();
    crowd(&home, "crowded");
    assert_deletes(
        &home,
        None,
        &[
            ("DIRS=({build,dist})", "\"${DIRS[@]}\""),
            ("DIRS=(build/{a,b} dist)", "${DIRS[@]}"),
            ("DIRS=(~/workspaces/ws1/{data/tmp,dist})", "\"${DIRS[@]}\""),
            ("DIRS=(~/workspaces/'{ws1,old}')", "\"${DIRS[@]}\""),
            ("DIRS=(build/tmp{1..3})", "\"${DIRS[@]}\""),
            ("DIRS=(~/workspaces/tmp{1..3})", "\"${DIRS[@]}\""),
            ("X=~/workspaces/{ws1,old}", "\"$X\""),
            ("DIRS[0]=build", "\"${DIRS[@]}\""),
            ("DIRS[0]=build; DIRS[1]=dist", "${DIRS[@]}"),
            ("DIRS[0]=~/workspaces/ws1; DIRS[0]=build", "\"${DIRS[@]}\""),
            ("DIRS[0]=~/workspaces/ws1/data/tmp", "\"${DIRS[@]}\""),
            ("DIRS[$i]=build", "\"${DIRS[@]}\""),
            ("DIRS=(build); DIRS[${#DIRS[@]}]=dist", "\"${DIRS[@]}\""),
            ("DIRS=([0]=build [1]=dist)", "\"${DIRS[@]}\""),
            ("declare -A DIRS=([a]=build [b]=dist)", "\"${DIRS[@]}\""),
            ("DIRS[0]=~/workspaces/ws1", "build"),
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"DIRS=({crowded,dist}); rm -rf "${DIRS[@]}""#,
            r#"DIRS[0]=crowded; rm -rf "${DIRS[@]}""#,
            r#"DIRS[0]=~/workspaces/ws1; echo "${DIRS[@]}""#,
            r#"DIRS=(~/workspaces/{ws1,old}); ls "${DIRS[@]}"; rm -rf build"#,
            r#"DIRS=(~/workspaces/{old,ws1}); mv "${DIRS[@]}""#,
            r#"jq '.a[0]="x"' in.json > out.json; rm -rf build"#,
        ],
    );
}

#[test]
fn a_registered_workspace_is_found_in_a_folder_too_large_to_search() {
    let home = Home::new();
    for n in 0..2100 {
        std::fs::create_dir_all(home.at("workspaces").join(format!("a{n}"))).unwrap();
    }
    assert_deletes(
        &home,
        PROVEN,
        &[
            ("DIRS[0]=~/workspaces", "\"${DIRS[@]}\""),
            ("DIRS=(~/{x,workspaces})", "\"${DIRS[@]}\""),
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"DIRS[0]=~/workspaces; find "${DIRS[@]}" -name ws1 -delete"#,
            r#"DIRS[0]=~/workspaces; find "${DIRS[@]}" -name 'my-*' -delete"#,
        ],
    );
}

#[test]
fn an_extra_reading_never_softens_the_plain_one() {
    let home = Home::new();
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        PROVEN,
        &[
            "DIRS[0]=build; rm -rf \"${DIRS[@]}\"; rm -rf crowded",
            "DIRS=({a,b}); rm -rf \"${DIRS[@]}\"; rm -rf ~/workspaces/ws1",
        ],
    );
}

#[test]
fn an_index_that_grows_without_end_asks_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let doubling = "A[0]=\"${A[@]}${A[@]}\"; ".repeat(40);
    let grown = format!("A[0]='x '; {doubling}");
    assert_quick(&home, &cwd, None, &format!("{grown}echo \"${{A[@]}}\""));
    let doubling = "A[0]=$B$B; B=${A[0]}$B; ".repeat(40);
    let grown = format!("B='x '; {doubling}");
    assert_quick(&home, &cwd, UNPROVEN, &format!("{grown}rm -rf $B"));
    let many = "A=(\"${A[@]}\" {a,b}); ".repeat(400);
    let verdict = home.verdict(&format!("{many}rm -rf \"${{A[@]}}\""), &cwd);
    assert_ne!(verdict, PROVEN);
    let proven = format!("{grown}rm -rf ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &proven);
}

#[test]
fn a_command_in_a_variable_is_refused_like_its_typed_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"CMD=(rm -rf ~/workspaces/ws1); "${CMD[@]}""#,
            r#"CMD=(rm -rf ~/workspaces/ws1); ${CMD[@]}"#,
            r#"CMD=(rm -rf); "${CMD[@]}" ~/workspaces/ws1"#,
            r#"CMD=(rm -rf); "${CMD[@]}" ~/workspaces/{old,ws1}"#,
            r#"CMD[0]=rm; CMD[1]=~/workspaces/ws1; "${CMD[@]}""#,
            r#"CMD=(mv ~/workspaces/{ws1,old}); "${CMD[@]}" /srv/elsewhere"#,
            r#"CMD="rm -rf $HOME/workspaces/ws1"; $CMD"#,
            r#"CMD="rm -rf"; W=ws1; $CMD ~/workspaces/$W"#,
            "RM=rm; $RM -rf ~/workspaces/ws1",
            "RM=rm; ${RM} -rf ~/workspaces/ws1",
            "RM=rm; \"$RM\" -rf ~/workspaces/ws1",
            "RM=rm; /bin/$RM -rf ~/workspaces/ws1",
            "RM=/bin/rm; $RM -rf ~/workspaces/ws1 2>/dev/null",
            "RM=$HOME/bin/rm; $RM -rf ~/workspaces/ws1",
            "MV=mv; $MV ~/workspaces/ws1 /srv/elsewhere",
            "T=trash; $T ~/workspaces/ws1",
            "F=find; $F ~/workspaces/ws1 -delete",
            "S=rsync; $S -a --delete empty/ ~/workspaces/ws1/",
            "RM=rm; if true; then $RM -rf ~/workspaces/ws1; fi",
            "RM=rm; ( $RM -rf ~/workspaces/ws1 )",
            "RM=rm; ($RM -rf ~/workspaces/ws1)",
            "RM=rm; ls && $RM -rf ~/workspaces/ws1 || true",
            "RM=rm; cd ~/workspaces && $RM -rf ws1",
            "for c in ls rm; do $c -rf ~/workspaces/ws1; done",
            r#"CMD=(rm -rf); for d in old ws1; do "${CMD[@]}" ~/workspaces/$d; done"#,
        ],
    );
}

#[test]
fn a_command_in_a_variable_is_refused_behind_a_wrapper() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "RM=rm; sudo $RM -rf ~/workspaces/ws1",
            "RM=rm; A=1 env B=2 $RM -rf ~/workspaces/ws1",
            r#"CMD=(rm -rf ~/workspaces/ws1); sudo -n "${CMD[@]}""#,
            "S=sudo; $S rm -rf ~/workspaces/ws1",
            "S=sudo; RM=rm; $S $RM -rf ~/workspaces/ws1",
            "RM=rm; echo ~/workspaces/ws1 | xargs $RM -rf",
            r#"CMD=(rm -rf); echo ~/workspaces/ws1 | xargs -0 "${CMD[@]}""#,
            r#"CMD="xargs rm -rf"; echo ~/workspaces/ws1 | $CMD"#,
            "RM=rm; echo ~/workspaces/ws1 | xargs -n 1 $RM -rf",
            "RM=rm; echo ~/workspaces/ws1 | xargs -I {} $RM -rf {}",
            r#"CMD=(bash -c "rm -rf ~/workspaces/ws1"); "${CMD[@]}""#,
            r#"OPTS="-n 5"; nice $OPTS rm -rf ~/workspaces/ws1"#,
            "X=; $X rm -rf ~/workspaces/ws1",
            "RM=rm; sh <<EOF\n$RM -rf ~/workspaces/ws1\nEOF",
            "X=xargs; RM=rm; echo ~/workspaces/ws1 | $X $RM -rf",
            "RM=rm; find ~/workspaces -name ws1 | xargs $RM -rf",
            r#"CMD="rm -rf ~/workspaces/ws1"; eval "$CMD""#,
            r#"CMD="rm -rf ~/workspaces/ws1"; eval $CMD"#,
            r#"CMD="rm -rf ~/workspaces/ws1"; eval -- "$CMD" 2>/dev/null"#,
            r#"CMD=(rm -rf ~/workspaces/ws1); eval "${CMD[@]}""#,
            r#"CMD=(rm -rf ~/workspaces/ws1); eval "${CMD[*]}""#,
            r#"CMD="rm -rf ~/workspaces/ws1"; bash -c "$CMD""#,
            r#"CMD="rm -rf ~/workspaces/ws1"; sudo sh -c "$CMD""#,
            r#"CMD="rm -rf ~/workspaces/ws1"; bash -c "bash -c '$CMD'""#,
            r#"CMD='cd ~/workspaces && rm -rf "ws1"'; eval "$CMD""#,
            r#"CMD='cd ~/workspaces && rm -rf "ws1"'; bash -c "$CMD""#,
            r#"CMD="cd ~/workspaces && rm -rf 'ws1'"; zsh -lc "$CMD""#,
            r#"D=~/workspaces/ws1; CMD='rm -rf "$D"'; eval "$CMD""#,
            r#"RM=rm; bash -c "$RM -rf ~/workspaces/ws1""#,
        ],
    );
}

#[test]
fn quoted_text_given_to_eval_is_refused_like_its_typed_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"eval "rm -rf ~/workspaces/ws1""#,
            "eval 'rm -rf ~/workspaces/ws1'",
            r#"command eval "rm -rf ~/workspaces/ws1""#,
            r#"eval "cd ~/workspaces && rm -rf ws1""#,
            r#"eval "cd ~/workspaces" "&& rm -rf ws1""#,
            r#"eval "rm -rf ~/workspaces/{old,ws1}""#,
            r#"eval "for w in old ws1; do rm -rf ~/workspaces/\$w; done""#,
            r#"D=~/workspaces/ws1; eval "rm -rf \"$D\"""#,
            r#"D=~/workspaces/ws1; eval 'rm -rf "$D"'"#,
            r#"(eval "rm -rf ~/workspaces/ws1")"#,
            r#"if true; then eval "rm -rf ~/workspaces/ws1"; fi"#,
            r#"eval "eval 'rm -rf ~/workspaces/ws1'""#,
        ],
    );
}

#[test]
fn a_command_the_guard_does_not_read_in_full_asks() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"CMD=(rm); CMD+=(-rf ~/workspaces/ws1); "${CMD[@]}""#,
            r#"CMD=(rm x); "${CMD[0]}" -rf ~/workspaces/ws1"#,
            "RM=r; RM+=m; $RM -rf ~/workspaces/ws1",
            r#"CMD=(xargs); CMD+=(rm -rf); echo ~/workspaces/ws1 | "${CMD[@]}""#,
            r#"D=build; CMD='rm -rf "$D"'; D=~/workspaces/ws1; eval "$CMD""#,
            r#"D=~/workspaces/ws1; CMD='rm -rf "$D"'; D=build; eval "$CMD""#,
            r#"D=build; CMD='rm -rf "$D"'; D=~/workspaces/ws1; bash -c "$CMD""#,
            r#"eval "$(cat setup.sh); rm -rf ~/workspaces/ws1""#,
        ],
    );
}

#[test]
fn a_command_in_a_variable_that_removes_no_workspace_stays_clear() {
    let home = Home::new();
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        None,
        &[
            "GIT=git; $GIT rm -r docs",
            "GIT=git; $GIT rm -r .",
            "$GIT rm -r .",
            "$GIT mv a b",
            "eval \"$(ssh-agent -s)\"",
            "eval \"$(cat env.sh)\"; rm -rf build",
            r#"CMD="rm -rf ~/workspaces/ws1"; echo "$CMD""#,
            r#"CMD=(rm -rf ~/workspaces/ws1); echo "${CMD[@]}""#,
            r#"CMD=(rm -rf ~/workspaces/ws1); printf '%s\n' "${CMD[*]}""#,
            r#"CMD='rm -rf ~/workspaces/ws1'; echo "$CMD" > notes.txt"#,
            "RM=rm; $RM -rf build",
            "RM=rm; $RM -rf ~/workspaces/ws1/data/tmp",
            r#"CMD=(cargo build --release); "${CMD[@]}"; rm -rf dist"#,
            r#"RUN="docker run --rm"; $RUN -v ~/workspaces/ws1:/w alpine ls"#,
            "BIN=$HOME/bin/tool; $BIN clean ~/workspaces/ws1",
            r#"eval "echo rm -rf ~/workspaces/ws1""#,
            r#"eval "rm -rf build""#,
            r#"CMD="rm -rf build"; bash -c "$CMD""#,
            "RM=rm; $RM -rf crowded",
            "ls build | xargs $TOOL",
            r#"DRY="echo would run:"; $DRY rm -rf ~/workspaces/ws1"#,
            r#"CMD="echo 'rm -rf ~/workspaces/ws1'"; eval "$CMD""#,
            r#"MSG="fix: eval rm -rf ~/workspaces/ws1"; git commit -m "$MSG""#,
            "RM=rm; ls -d build/* | xargs $RM -rf",
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"CMD="rm -rf build && cd .. && make"; eval "$CMD""#,
            r#"CMD="rm -rf build && cd .. && make"; bash -c "$CMD""#,
            r#"CMD="cd /tmp/build && rm -rf ."; eval "$CMD""#,
            r#"eval "cd /tmp/build && rm -rf .""#,
            "GIT=git; $GIT rm -r .",
        ],
    );
}

#[test]
fn a_command_that_grows_without_end_asks_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let again = r#"eval "$A"; "#.repeat(20);
    let command = format!("A='{again}'; eval \"$A\"");
    assert_quick(&home, &cwd, UNPROVEN, &command);
    let again = r#"bash -c "$A"; "#.repeat(20);
    let command = format!("A='{again}'; bash -c \"$A\"");
    assert_quick(&home, &cwd, UNPROVEN, &command);
    let proven = format!("{command}; rm -rf ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &proven);
    let doubling = "X=\"$X$X\"; ".repeat(40);
    let grown = format!("X='rm -rf build '; {doubling}");
    assert_quick(&home, &cwd, UNPROVEN, &format!("{grown}$X"));
    assert_quick(&home, &cwd, UNPROVEN, &format!("{grown}eval \"$X\""));
    let many = r#""${CMD[@]}" ~/workspaces/old; "#.repeat(500);
    let command = format!("CMD=(rm -rf); {many}\"${{CMD[@]}}\" ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &command);
    let format = "x".repeat(60_000);
    let command = format!("printf '{format}%s' {}| sh", "a ".repeat(30_000));
    assert_quick(&home, &cwd, UNPROVEN, &command);
}

#[test]
fn text_that_is_no_command_never_stops_the_scan() {
    let home = Home::new();
    home.assert_all(
        "project",
        None,
        &[
            ")é $x",
            "é);( $x",
            "D=(]x); echo $D",
            "cat > notes.md <<'EOF'\n)é $x eval\n'\nEOF",
        ],
    );
    let command = ")é $x; rm -rf ~/workspaces/ws1";
    home.assert_all("project", PROVEN, &[command]);
}

#[test]
fn a_default_that_names_a_workspace_asks() {
    let home = Home::new();
    let default = "\"${WS:-$HOME/workspaces/ws1}\"";
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            ("true", default),
            ("true", "${WS:-~/workspaces/ws1}"),
            ("true", "\"${WS-$HOME/workspaces/ws1}\""),
            ("true", "\"${WS:=$HOME/workspaces/ws1}\""),
            ("true", "\"${WS=$HOME/workspaces/ws1}\""),
            ("true", "\"${WS:-\"$HOME/workspaces/ws1\"}\""),
            ("true", "${WS:-\"$HOME\"/workspaces/ws1}"),
            ("true", "\"${1:-$HOME/workspaces/ws1}\""),
            ("true", "\"${ROOT:-$HOME/workspaces}/ws1\""),
            ("true", "\"${A:-${B:-$HOME/workspaces/ws1}}\""),
            ("true", "\"${WS:+$HOME/workspaces/ws1}\""),
            ("true", "\"${DIRS[@]:-$HOME/workspaces/ws1}\""),
            ("N=ws1", "\"${ROOT:-$HOME/workspaces}/$N\""),
            ("D=~/workspaces/ws1", "\"${WS:-$D}\""),
            ("D=~/work; D+=spaces/ws1", "\"${WS:-$D}\""),
            ("DIRS=(~/workspaces/ws1)", "\"${WS:-${DIRS[@]}}\""),
            ("WS=\"\"", default),
            ("WS=\"\"", "\"${WS:=$HOME/workspaces/ws1}\""),
            ("WS=$(cat name)", default),
            ("WS=build; WS=$X", default),
            ("WS=\"${WS:-$HOME/workspaces/ws1}\"", "\"$WS\""),
            ("export WS=\"${WS:-$HOME/workspaces/ws1}\"", "\"$WS\""),
            (": \"${WS:=$HOME/workspaces/ws1}\"", "\"$WS\""),
            (": \"${WS:=$HOME/workspaces}\"; WS+=/ws1", "\"$WS\""),
            ("DIRS=(\"${WS:-$HOME/workspaces/ws1}\")", "\"${DIRS[@]}\""),
            ("DIRS[0]=\"${WS:-$HOME/workspaces/ws1}\"", "\"${DIRS[@]}\""),
        ],
    );
}

#[test]
fn a_default_after_an_assignment_that_may_not_count_asks() {
    let home = Home::new();
    let default = "\"${WS:-$HOME/workspaces/ws1}\"";
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            ("WS=build; unset WS", default),
            ("WS=build; unset -v WS", "\"${WS-$HOME/workspaces/ws1}\""),
            ("WS=build make", default),
            ("[ -d x ] && WS=build", default),
            ("[ -d x ] || WS=build", default),
            ("if [ -d x ]; then WS=build; fi", default),
            ("if [ -d x ]; then\nWS=build\nfi", default),
            ("( WS=build )", default),
            ("WS=build | cat", default),
            ("WS=build &", default),
            ("echo build | WS=build", default),
            ("WS=build; [ -d x ] && WS=", default),
            ("while read -r x; do WS=build; done", default),
        ],
    );
}

#[test]
fn a_default_asks_in_each_place_a_command_may_hold_it() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "RM=\"${RM:-rm}\"; $RM -rf ~/workspaces/ws1",
            "${RM:-rm} -rf ~/workspaces/ws1",
            "sudo ${RM:-/bin/rm} -rf ~/workspaces/ws1",
            "echo ~/workspaces/ws1 | xargs ${RM:-rm} -rf",
            "echo \"${WS:-$HOME/workspaces/ws1}\" | xargs rm -rf",
            "bash -c \"rm -rf ${WS:-$HOME/workspaces/ws1}\"",
            "bash -c 'rm -rf \"${WS:-$HOME/workspaces/ws1}\"'",
            "eval 'rm -rf \"${WS:-$HOME/workspaces/ws1}\"'",
            "eval \"rm -rf ${WS:-$HOME/workspaces/ws1}\"",
            "CMD='rm -rf \"${WS:-$HOME/workspaces/ws1}\"'; eval \"$CMD\"",
            "sh <<EOF\nrm -rf \"${WS:-$HOME/workspaces/ws1}\"\nEOF",
            "echo \"$(rm -rf \"${WS:-$HOME/workspaces/ws1}\")\"",
            "for d in build \"${WS:-$HOME/workspaces/ws1}\"; do rm -rf \"$d\"; done",
            "for d in build; do rm -rf \"${WS:-$HOME/workspaces/ws1}\"; done",
            "if true; then rm -rf \"${WS:-$HOME/workspaces/ws1}\"; fi",
            "(rm -rf \"${WS:-$HOME/workspaces/ws1}\")",
            "rm -rf \"${WS:-$HOME/workspaces/ws1}\" 2>/dev/null",
            "rm -rf ~/workspaces/{old,\"${WS:-ws1}\"}",
            "f() {\n  local d=\"${1:-$HOME/workspaces/ws1}\"\n  rm -rf \"$d\"\n}\nf \"$1\"",
            "rsync -a --delete empty/ \"${WS:-$HOME/workspaces/ws1}/\"",
            "mv ${OPTS:--v} \"${WS:-$HOME/workspaces/ws1}\" /srv/elsewhere",
        ],
    );
    // A call with no arguments surely uses the default.
    home.assert_all(
        "project",
        PROVEN,
        &["f() {\n  local d=\"${1:-$HOME/workspaces/ws1}\"\n  rm -rf \"$d\"\n}\nf"],
    );
}

#[test]
fn an_empty_default_drops_a_command_word() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "${SUDO:-} rm -rf ~/workspaces/ws1",
            "${SUDO-} rm -rf ~/workspaces/ws1",
            "SUDO=${SUDO:-}; $SUDO rm -rf ~/workspaces/ws1",
            "SUDO=\"${SUDO:-}\"; ${SUDO} rm -rf ~/workspaces/ws1",
            "env ${SUDO:-} rm -rf ~/workspaces/ws1",
            "echo ~/workspaces/ws1 | ${SUDO:-} xargs rm -rf",
            "${DRY_RUN:+echo} rm -rf ~/workspaces/ws1",
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "${SUDO:-} rm -rf build",
            "${GIT:-git} rm -r .",
            "SUDO=\"${SUDO:-}\"; $SUDO rm -rf ~/workspaces/ws1/data/tmp",
            "$SUDO ls ~/workspaces/ws1",
        ],
    );
}

#[test]
fn a_default_finds_a_registered_workspace_in_a_folder_too_large_to_search() {
    let home = Home::new();
    for n in 0..2100 {
        std::fs::create_dir_all(home.at("workspaces").join(format!("a{n}"))).unwrap();
    }
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "find \"${ROOT:-$HOME/workspaces}\" -name ws1 -delete",
            "rm -rf \"${ROOT:-$HOME/workspaces}\"",
        ],
    );
}

#[test]
fn a_default_that_names_no_workspace_stays_clear() {
    let home = Home::new();
    crowd(&home, "crowded");
    let default = "\"${WS:-$HOME/workspaces/ws1}\"";
    assert_deletes(
        &home,
        None,
        &[
            ("true", "\"${OUT:-build}\""),
            ("true", "\"${OUT:-$HOME/out}\""),
            ("true", "\"${TMPDIR:-/tmp}/build-x\""),
            ("true", "\"${WS:-$HOME/workspaces/ws1}/data/tmp\""),
            ("true", "\"${OUT:-crowded}\""),
            ("OUT=\"${OUT:-$HOME/out}\"", "\"$OUT\""),
            (": \"${OUT:=$HOME/out}\"", "\"$OUT\""),
            ("WS=build", default),
            ("export WS=build", default),
            ("declare -r WS=build", default),
            ("A=x WS=build", default),
            ("WS=\"${WS:-build}\"", default),
            ("WS=\"build/$X\"", default),
            ("WS=\"\"; WS=build", default),
            ("unset WS; WS=build", default),
            ("WS=\"\"", "build/\"${WS:+../../../workspaces/ws1}\""),
            ("WS=\"\"", "build/\"${WS-../../../workspaces/ws1}\""),
            (": \"${WS:=$HOME/workspaces/ws1}\"", "build"),
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "echo \"${WS:-$HOME/workspaces/ws1}\"; rm -rf build",
            "ls \"${WS:-$HOME/workspaces/ws1}\" | wc -l",
            "for d in \"${WS:-build}\"; do rm -rf \"${d:-$HOME/workspaces/ws1}\"; done",
            "PORT=\"${PORT:-3000}\"; npm run dev -- --port \"$PORT\"",
            "set -euo pipefail\nOUT=\"${1:-dist}\"\nrm -rf \"$OUT\"\nmkdir -p \"$OUT\"",
            "echo '${WS:-~/workspaces/ws1}' | xargs echo; rm -rf build",
            "CMD='rm -rf \"${WS:-$HOME/workspaces/ws1}\"'; echo \"$CMD\"",
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            "TMP_OUT=\"${TMP_OUT:-}\"; rm -f \"$TMP_OUT\"",
            "rm -f \"${TMP_OUT:-}\"",
            "rm -rf \"${OUT:-build}\"",
            "OUT=\"${OUT:-$PWD/build}\"; rm -rf \"$OUT\"",
            "${SUDO:-} rm -rf build",
            "rm ${VERBOSE:+-v} build/x",
            "rm -f \"${FILE:-notes.txt}\" && mv a \"${B:-b}\"",
        ],
    );
}

#[test]
fn a_default_never_softens_the_plain_reading() {
    let home = Home::new();
    crowd(&home, "crowded");
    let beside = "rm -rf \"${WS:-$HOME/workspaces/ws1}\"";
    home.assert_all(
        "project",
        PROVEN,
        &[
            &format!("{beside}; rm -rf ~/workspaces/ws1"),
            &format!("{beside}; rm -rf crowded"),
            &format!("{beside}; RM=rm; $RM -rf ~/workspaces/ws1"),
            "RM=rm; $RM -rf \"${OUT:-build}\" ~/workspaces/ws1",
            "WS=~/workspaces/ws1; rm -rf \"$WS\" \"${WS:-build}\"",
        ],
    );
}

#[test]
fn a_default_that_grows_without_end_asks_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let doubling = "A=\"${X:-$A$A}\"; ".repeat(40);
    let grown = format!("A='x '; {doubling}");
    assert_quick(&home, &cwd, UNPROVEN, &format!("{grown}rm -rf $A"));
    assert_quick(&home, &cwd, None, &format!("{grown}echo \"$A\""));
    let proven = format!("{grown}rm -rf $A; rm -rf ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &proven);
    let nested = format!("{}build{}", "${X:-".repeat(40), "}".repeat(40));
    let verdict = home.verdict(&format!("rm -rf \"{nested}\""), &cwd);
    assert_ne!(verdict, PROVEN);
    let many = "rm -rf \"${X:-$HOME/out}\"; ".repeat(1500);
    assert_quick(&home, &cwd, None, &many);
}

#[test]
fn a_changed_value_that_names_a_workspace_asks() {
    let home = Home::new();
    let below = "F=~/workspaces/ws1/data";
    let relative = "F=../workspaces/ws1/data";
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            (below, "\"${F%/*}\""),
            (below, "${F%/*}"),
            (below, "\"${F%/data}\""),
            (below, "\"${F%\\/*}\""),
            (below, "\"${F%/[a-e]???}\""),
            (below, "\"${F%/[!x]*}\""),
            (below, "\"${F:h}\""),
            (below, "\"${F/\\/data/}\""),
            (below, "\"${F/%\\/data}\""),
            (below, "\"${F//\\/data/}/\""),
            ("F=~/workspaces/ws1/data/tmp", "\"${F:h:h}\""),
            ("F=~/workspaces/ws1/data; D=\"${F%/*}\"", "\"$D\""),
            ("F=\"$HOME/workspaces/ws1/data\"", "\"${F%/*}\""),
            ("N=ws1; F=~/workspaces/$N/data", "\"${F%/*}\""),
            ("F=~/workspaces; F+=/ws1/data", "\"${F%/*}\""),
            ("F=~/workspaces/ws1:x:y", "\"${F%%:*}\""),
            ("F=old:$HOME/workspaces/ws1", "\"${F#*:}\""),
            ("F=a:b:$HOME/workspaces/ws1", "\"${F##*:}\""),
            ("F=~/workspaces/old-ws", "\"${F/old-ws/ws1}\""),
            ("N=ws1; F=~/workspaces/old-ws", "\"${F/old-ws/$N}\""),
            ("F=../workspaces/ws1", "\"${F/#../$HOME}\""),
            ("F=~/@/@/workspaces/ws1", "\"${F//\\/@/}\""),
            (relative, "\"${F:0:17}\""),
            (relative, "\"${F:0:-5}\""),
            ("F=xx../workspaces/ws1", "\"${F:2}\""),
            ("F=xx../workspaces/ws1", "\"${F: -17}\""),
            ("F=\"${1:-$HOME/workspaces/ws1/data}\"", "\"${F%/*}\""),
            (below, "\"${D:-${F%/*}}\""),
        ],
    );
}

#[test]
fn a_change_to_each_word_of_a_list_asks() {
    let home = Home::new();
    assert_deletes(
        &home,
        UNPROVEN,
        &[
            ("L=(~/workspaces/ws1/data)", "\"${L[@]%/*}\""),
            ("L=(build/x ~/workspaces/ws1/data)", "\"${L[@]%/*}\""),
            ("L=(build/x ~/workspaces/ws1/data)", "${L[*]%/*}"),
            ("L=(build/x ~/workspaces/ws1/data)", "\"${L[1]%/*}\""),
            ("L[0]=~/workspaces/ws1/data", "\"${L[@]%/*}\""),
            (
                "L=(build/x ~/workspaces/ws1/data); D=(\"${L[@]%/*}\")",
                "\"${D[@]}\"",
            ),
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "L=(a/x ~/workspaces/ws1/data); for d in \"${L[@]%/*}\"; do rm -rf \"$d\"; done",
            "L=(a/x ~/workspaces/ws1/data); for d in \"${L[@]}\"; do rm -rf \"${d%/*}\"; done",
        ],
    );
}

#[test]
fn a_changed_value_asks_in_each_place_a_command_may_hold_it() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "for f in ~/workspaces/{old,ws1}/data; do rm -rf \"${f%/*}\"; done",
            "F=~/workspaces/ws1/data; bash -c \"rm -rf ${F%/*}\"",
            "bash -c 'F=~/workspaces/ws1/data; rm -rf \"${F%/*}\"'",
            "F=~/workspaces/ws1/data; eval 'rm -rf \"${F%/*}\"'",
            "F=~/workspaces/ws1/data; CMD='rm -rf \"${F%/*}\"'; eval \"$CMD\"",
            "F=~/workspaces/ws1/data; echo \"${F%/*}\" | xargs rm -rf",
            "F=~/workspaces/ws1/data; RM=rm; $RM -rf \"${F%/*}\"",
            "RM=rm.old; ${RM%.old} -rf ~/workspaces/ws1",
            "F=~/workspaces/ws1/data; rsync -a --delete empty/ \"${F%/*}/\"",
            "F=~/workspaces/ws1/data && rm -rf \"${F%/*}\" 2>/dev/null",
        ],
    );
    home.assert_all("workspaces", UNPROVEN, &["F=ws1.zip; rm -rf \"${F%.zip}\""]);
    home.assert_all("workspaces/ws1", UNPROVEN, &["F=build; rm -rf \"${F:h}\""]);
}

#[test]
fn a_changed_value_that_names_no_workspace_stays_clear() {
    let home = Home::new();
    crowd(&home, "crowded");
    assert_deletes(
        &home,
        None,
        &[
            ("F=src/app/main.rs", "\"${F%/*}\""),
            ("F=src/app/main.rs; DIR=\"${F%/*}\"", "\"$DIR/tmp\""),
            ("F=~/workspaces/ws1/data/tmp/x", "\"${F%/*}\""),
            ("F=~/workspaces/ws1/data", "\"${F%/*}/build\""),
            ("F=~/workspaces/ws1/data; DIR=\"${F%/*}\"", "\"$DIR/tmp\""),
            ("F=build.tar.gz", "\"${F%%.*}\""),
            ("VERSION=v1.2.3", "\"dist/${VERSION#v}\""),
            ("F=build/a-b", "\"${F//-/_}\""),
            ("F=build/output", "\"${F:0:5}\""),
            ("F=crowded/x", "\"${F%/*}\""),
            ("F=$X", "\"${F%/*}\""),
            ("true", "\"${F%/*}\""),
            ("F=$(ls)/x", "\"${F%/*}\""),
            ("L=(build/x dist/y)", "\"${L[@]%/*}\""),
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "F=~/workspaces/ws1/data; echo \"${F%/*}\"; rm -rf build",
            "F=~/workspaces/ws1/data; echo \"${#F} ${F^^} ${F@Q}\"; rm -rf build",
            "cd \"${0%/*}\" && rm -rf build",
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            "for f in *.zip; do rm -rf \"${f%.zip}\"; done",
            "for f in *.zip; do unzip -d \"${f%.zip}\" \"$f\"; rm -rf \"${f%.*}\"; done",
            "for f in data/*.bak; do mv \"$f\" \"${f%.bak}\"; done",
            "F=build/x; rm -rf \"${F%/*}\"",
            "F=build; rm -rf \"${F%/*}\"",
            "S=.zip; F=a.zip; rm -rf \"${F%\"$S\"}\"",
        ],
    );
}

#[test]
fn a_changed_value_that_grows_without_end_is_read_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let doubling = "A=\"${A%y}${A%y}\"; ".repeat(40);
    let grown = format!("A='x '; {doubling}");
    assert_quick(&home, &cwd, UNPROVEN, &format!("{grown}rm -rf $A"));
    assert_quick(&home, &cwd, None, &format!("{grown}echo \"$A\""));
    let proven = format!("{grown}rm -rf $A; rm -rf ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &proven);
    let long = "a".repeat(20_000);
    let slow = format!("A={long}; rm -rf \"${{A//a*a*b/}}\"");
    let started = Instant::now();
    assert_ne!(home.verdict(&slow, &cwd), PROVEN);
    assert!(started.elapsed() < Duration::from_secs(10));
    let many = "F=build/x; rm -rf \"${F%/*}\"; ".repeat(1000);
    assert_quick(&home, &cwd, None, &many);
}

#[test]
fn a_script_with_a_redirect_after_it_is_refused() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null",
            "bash -c 'rm -rf ~/workspaces/ws1' > log.txt",
            "bash -c 'rm -rf ~/workspaces/ws1' >log.txt 2>&1",
            "bash -c 'rm -rf ~/workspaces/ws1' 2>&1 | tail -1",
            "bash -c 'rm -rf ~/workspaces/ws1' &> log.txt",
            "2>/dev/null bash -c 'rm -rf ~/workspaces/ws1'",
            "bash 2>/dev/null -c 'rm -rf ~/workspaces/ws1'",
            "sudo sh -c \"rm -rf ~/workspaces/ws1\" </dev/null",
            "(bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null)",
            "if true; then bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null; fi",
            "bash -c 'cd ~/workspaces && rm -rf ws1' 2>/dev/null",
            "bash -c 'rm -rf \"$0\"/ws1 ~/workspaces/ws1' x > log.txt",
            "CMD='rm -rf ~/workspaces/ws1'; bash -c \"$CMD\" 2>/dev/null",
            "bash -c \"bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null\" 2>/dev/null",
            "if true; then bash -c 'rm -rf ~/workspaces/ws1'; fi",
            "{ bash -c 'rm -rf ~/workspaces/ws1'; }",
            "for d in a b; do sh -c 'rm -rf ~/workspaces/ws1'; done",
            "if bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null; then ls; fi",
        ],
    );
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        None,
        &[
            "bash -c 'rm -rf build' 2>/dev/null",
            "bash -c 'rm -rf crowded' 2>/dev/null",
            "bash -c 'echo rm -rf ~/workspaces/ws1' > log.txt",
            "bash -c 'make' > ~/workspaces/ws1/log.txt",
        ],
    );
}

#[test]
fn a_function_that_starts_with_the_delete_is_refused() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "f() { rm -rf ~/workspaces/ws1; }; f",
            "f () { rm -rf ~/workspaces/ws1; }; f",
            "f(){ rm -rf ~/workspaces/ws1; }; f",
            "f() (rm -rf ~/workspaces/ws1); f",
            "function f { rm -rf ~/workspaces/ws1; }; f",
            "function f() { rm -rf ~/workspaces/ws1; }; f",
            "if true; then f() { rm -rf ~/workspaces/ws1; }; f; fi",
            "f() { RM=rm; $RM -rf ~/workspaces/ws1; }; f",
            "f() { bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null; }; f",
        ],
    );
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        None,
        &[
            "f() { rm -rf build; }; f",
            "f() { echo rm -rf ~/workspaces/ws1; }; f",
            "DIRS=() ; rm -rf build",
            "clean() { rm -rf \"$1\"; }; clean build",
        ],
    );
    let kept = "f() { cd /srv; }; rm -rf .";
    home.assert_all("workspaces/ws1", PROVEN, &[kept]);
    let kept = "f() { WS=build; }; rm -rf \"${WS:-$HOME/workspaces/ws1}\"";
    home.assert_all("project", UNPROVEN, &[kept]);
}

#[test]
fn a_folder_too_large_to_search_counts_as_in_the_typed_command() {
    let home = Home::new();
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        PROVEN,
        &[
            "rm -rf crowded",
            r#"CMD="rm -rf crowded"; eval "$CMD""#,
            r#"eval "rm -rf crowded""#,
            "f() { rm -rf crowded; }; f",
            "echo 'rm -rf crowded' | sh",
        ],
    );
}

#[test]
fn an_extra_pass_follows_functions_traps_and_branches() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "f() { bash -c 'rm -rf \"$1\"' _ ~/workspaces/ws1; }; f",
            "bash -c 'f() { rm -rf ~/workspaces/ws1; }; f' 2>/dev/null",
            "case $x in a) D=~/workspaces/ws1 bash -c 'rm -rf \"$D\"';; esac",
            "f() { L=(rm -rf); \"${L[@]}\" ~/workspaces/ws1; }; f",
            "F=f; f() { rm -rf ~/workspaces/ws1; }; $F",
            "RM=rm; X=xarg; X+=s; $RM -rf ~/workspaces/ws1 | $X rm",
            "trap 'D=~/workspaces/ws1 bash -c \"rm -rf \\$D\"' EXIT",
            "L=(~/workspaces/{old,ws1}); trap 'rm -rf \"${L[@]}\"' EXIT",
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "f() { rm -rf \"${WS:-$HOME/workspaces/ws1}\"; }; f",
            "trap 'rm -rf \"${WS:-$HOME/workspaces/ws1}\"' EXIT",
            "case $x in a) rm -rf \"${WS:-$HOME/workspaces/ws1}\";; esac",
            "F=~/workspaces/ws1/x; f() { rm -rf \"${F%/*}\"; }; f",
            "echo 'rm -rf \"${WS:-$HOME/workspaces/ws1}\"' | cat | sh",
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "f() { rm -rf \"${WS:-$HOME/workspaces/ws1}\"; }",
            "f() { rm -rf \"${OUT:-build}\"; }; f",
            "trap 'rm -rf \"${TMP_DIR:-/tmp/x}\"' EXIT",
            "case $x in a) bash -c 'rm -rf \"$1\"' _ build;; esac",
        ],
    );
}

#[test]
fn an_extra_pass_over_a_long_or_nested_command_is_quick() {
    let home = Home::new();
    let cwd = home.at("project");
    let extra = "RM=rm; ";
    // Sized to catch a blowup in the extra pass. A debug build reads each
    // nested eval in about a millisecond, so 5,000 of them overran a slow runner.
    let pipe = format!("{extra}{} sh", "$RM a | cat |".repeat(1_000));
    let calls: String = (0..400)
        .map(|n| format!("f{n}() {{ $RM ${{D:-a}}; f{}; }}\n", n + 1))
        .collect();
    let evals = format!("{extra}{}$RM -rf \"${{D:-a}}\"", "eval ".repeat(2_000));
    for command in [pipe, format!("{extra}{calls}f0"), evals] {
        let started = Instant::now();
        let head: String = command.chars().take(40).collect();
        assert_ne!(home.verdict(&command, &cwd), PROVEN, "{head}");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(10), "{head} took {took:?}");
    }
}

#[test]
fn a_bracket_glued_to_the_first_word_hides_nothing() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"(D=~/workspaces/ws1; rm -rf "$D")"#,
            r#"((D=~/workspaces/ws1; rm -rf "$D"))"#,
            "(RM=rm; $RM -rf ~/workspaces/ws1)",
            r#"(L=(~/workspaces/ws1); rm -rf "${L[@]}")"#,
            "(sudo bash -c 'cd ~/workspaces && rm -rf ws1')",
            r#"(D=~/workspaces/ws1 bash -c 'rm -rf "$D"')"#,
            r#"({ (D=~/workspaces/ws1; rm -rf "$D"); })"#,
            r#"(! (D=~/workspaces/ws1; rm -rf "$D"))"#,
            r#"if true; then (D=~/workspaces/ws1; rm -rf "$D"); fi"#,
            r#"ls && (D=~/workspaces/ws1; rm -rf "$D")"#,
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[r#"(F=~/workspaces/ws1/x; rm -rf "${F%/*}")"#],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"(D=build; rm -rf "$D")"#,
            "(cd build && rm -rf *)",
            "((n = 3)); rm -rf build",
            r#"L=(~/workspaces/ws1); echo "${L[@]}""#,
            "(sudo bash -c 'cd build && rm -rf ws1')",
        ],
    );
}

#[test]
fn a_value_set_in_a_subshell_ends_with_it() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"RM=rm; D=~/workspaces/ws1; (D=build; make); $RM -rf "$D""#,
            r#"RM=rm; D=~/workspaces/ws1; ( D=build; make ); $RM -rf "$D""#,
            r#"D=~/workspaces/ws1; ( D=build; make ); rm -rf "$D""#,
            r#"D=~/workspaces/ws1; (D=a; (D=b; make); make) && rm -rf "$D""#,
            r#"D=~/workspaces/ws1; ((D=a; make); rm -rf "$D")"#,
            r#"(D=~/workspaces/ws1; case $x in a) make;; (b) rm -rf "$D";; esac)"#,
            r#"for D in ~/workspaces/ws1; do (D=build; make); rm -rf "$D"; done"#,
            r#"f() (D=build; make); D=~/workspaces/ws1; f; rm -rf "$D""#,
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[r#"D=~/workspaces/ws1/; (D=build; make); rm -rf "${D%/}""#],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"D=build; (D=~/workspaces/ws1; ls "$D"); rm -rf "$D""#,
            r#"RM=rm; D=build; (D=~/workspaces/ws1; ls "$D"); $RM -rf "$D""#,
            r#"D=build; (cd sub && ls); rm -rf "$D""#,
            r#"(D=~/workspaces/ws1; ls "$D"); rm -rf "$D""#,
        ],
    );
}

#[test]
fn many_subshells_beside_many_variables_are_read_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let names: String = (0..500).map(|n| format!("V{n}=1;")).collect();
    let apart = format!("{names}{}ls", "(V=1);".repeat(1_000));
    let nested = format!("{names}{}V=1{}", "(".repeat(2_000), ")".repeat(2_000));
    for command in [apart, nested] {
        let started = Instant::now();
        assert_ne!(home.verdict(&command, &cwd), PROVEN);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn a_list_or_a_format_that_builds_later_text_is_read() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"CMD=(cd ~/workspaces "&&" rm -rf ws1); eval "${CMD[@]}""#,
            r#"CMD=(cd ~/workspaces "&&" rm -rf ws1); echo "${CMD[@]}" | sh"#,
            r#"CMD=(rm -rf ~/workspaces/ws1); trap "${CMD[*]}" EXIT"#,
            "printf 'rm -rf %s\n' ~/workspaces/ws1 | sh",
        ],
    );
    let asks = [
        r#"CMDS=("rm -rf ~/workspaces/ws1"); eval "${CMDS[0]}""#,
        r#"CMDS=(ls "rm -rf ~/workspaces/ws1"); eval "${CMDS[1]}""#,
        r#"CMDS=("rm -rf ~/workspaces/ws1"); echo "${CMDS[0]}" | sh"#,
        r#"CMDS=("rm -rf ~/workspaces/ws1"); bash <<< "${CMDS[0]}""#,
        "printf 'rm -rf %q\n' ~/workspaces/ws1 | sh",
        "printf '%q ' rm -rf ~/workspaces/ws1 | sh",
        "printf 'rm -rf %-20s\n' ~/workspaces/ws1 | sh",
        "printf 'rm -rf %ls\n' ~/workspaces/ws1 | sh",
        "printf '%d; rm -rf %s\n' 3 ~/workspaces/ws1 | sh",
    ];
    for command in asks {
        let verdict = home.verdict(command, &home.at("project"));
        assert!(verdict == PROVEN || verdict == UNPROVEN, "{command}");
    }
    home.assert_all(
        "project",
        PROVEN,
        &[
            "echo 'rm -rf ~/workspaces/ws1' | cat preamble.sh - | sh",
            "echo 'rm -rf ~/workspaces/ws1' | cat - | sh",
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"CMDS=("rm -rf build"); eval "${CMDS[0]}""#,
            "printf 'rm -rf %q\n' build | sh",
            "printf '%q\n' ~/workspaces/ws1 | sh",
        ],
    );
}

#[test]
fn text_sent_into_a_shell_is_refused_like_its_typed_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "echo \"rm -rf ~/workspaces/ws1\" | sh",
            "echo rm -rf ~/workspaces/ws1 | bash",
            "echo 'cd ~/workspaces && rm -rf ws1' | bash -s",
            "echo -e 'set -e\\nrm -rf ~/workspaces/ws1' | bash -e -",
            "echo 'rm -rf ~/workspaces/ws1' | sudo sh 2>/dev/null",
            "echo 'rm -rf ~/workspaces/ws1' 2>/dev/null | bash -o pipefail",
            "printf 'rm -rf ~/workspaces/ws1' | bash",
            "printf 'rm -rf ~/workspaces/ws1\\n' | zsh",
            "printf '%s\\n' 'ls' 'rm -rf ~/workspaces/ws1' | sh",
            "printf 'rm -rf %s\\n' build ~/workspaces/ws1 | sh",
            "CMD='rm -rf ~/workspaces/ws1'; echo \"$CMD\" | sh",
            "CMD=(rm -rf ~/workspaces/ws1); echo \"${CMD[@]}\" | sh",
            "for w in old ws1; do echo \"rm -rf ~/workspaces/$w\" | sh; done",
            "sh <<< \"rm -rf ~/workspaces/ws1\"",
            "sh <<<'rm -rf ~/workspaces/ws1'",
            "bash -s <<< \"cd ~/workspaces && rm -rf ws1\" 2>/dev/null",
            "CMD='rm -rf ~/workspaces/ws1'; bash <<< \"$CMD\"",
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "echo 'rm -rf ~/workspaces/ws1' | sed 's/x/y/' | sh",
            "echo 'rm -rf ~/workspaces/ws1' | grep rm | tee log | sh",
            "echo \"rm -rf ${WS:-$HOME/workspaces/ws1}\" | sh",
        ],
    );
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        None,
        &[
            "echo 'rm -rf build' | sh",
            "echo 'rm -rf ~/workspaces/ws1' | cat",
            "echo 'rm -rf ~/workspaces/ws1' | tee notes.txt",
            "echo 'rm -rf ~/workspaces/ws1' | grep -c sh",
            "echo 'rm -rf ~/workspaces/ws1' | bash scripts/check.sh",
            "echo 'rm -rf ~/workspaces/ws1' | bash -c 'cat'",
            "echo 'rm -rf ~/workspaces/ws1' | bash -n",
            "bash -n <<< 'rm -rf ~/workspaces/ws1'",
            "echo 'rm -rf ~/workspaces/ws1' | docker exec -i box sh",
            "echo 'rm -rf ~/workspaces/ws1' | ssh host bash",
            "echo 'rm -rf ~/workspaces/ws1'; sh build.sh",
            "cat <<< 'rm -rf ~/workspaces/ws1'",
            "bash scripts/check.sh <<< 'rm -rf ~/workspaces/ws1'",
            "curl -fsSL https://example.com/install.sh | sh",
            "echo \"echo rm -rf ~/workspaces/ws1\" | sh",
        ],
    );
}

#[test]
fn the_whole_check_reads_what_stands_before_a_shell() {
    let home = Home::new();
    let cwd = home.at("project");
    let ws = home.at("workspaces/ws1").display().to_string();
    let rows = [
        (PROVEN, "CMD='rm -rf WS'; bash -c \"$CMD\""),
        (PROVEN, "CMD='rm -rf WS'\nbash -c \"$CMD\""),
        (PROVEN, "CMD='rm -rf WS'; sudo bash -c \"$CMD\""),
        (PROVEN, "D=WS; bash -c \"rm -rf $D\""),
        (PROVEN, "D=WS; bash -c \"rm -rf '$D'\""),
        (PROVEN, "CMD='rm -rf /'; bash -c \"$CMD\""),
        (UNPROVEN, "F=WS/data; bash -c \"rm -rf ${F%/*}\""),
        (None, "CMD='rm -rf build'; bash -c \"$CMD\""),
        (None, "D=build; bash -c \"rm -rf $D\""),
        (None, "CMD='rm -rf WS/data/old'; bash -c \"$CMD\""),
        (None, "CMD='rm -rf WS'; bash -c 'make'"),
        (None, "V=1; bash -c 'make && rm -rf build'"),
        (PROVEN, "D=WS bash -c 'rm -rf \"$D\"'"),
        (PROVEN, "D=/ bash -c 'rm -rf \"$D\"'"),
        (UNPROVEN, "rm -rf \"${D:-/}\""),
        (PROVEN, "sudo D=/ bash -c 'rm -rf \"$D\"'"),
        (PROVEN, "bash -c 'rm -rf \"$1\"' _ WS"),
        (PROVEN, "bash -c 'rm -rf \"$1\"' _ /"),
        (PROVEN, "bash -c 'rm -rf \"$0\"' /"),
        (PROVEN, "sudo bash -c 'rm -rf \"$@\"' _ /"),
        (UNPROVEN, "F=WS/data bash -c 'rm -rf \"${F%/*}\"'"),
        (None, "D=WS bash -c 'make && rm -rf build'"),
        (None, "bash -c 'rm -rf \"$1\"' _ build"),
        (None, "bash -c 'rm -rf \"$1/data/old\"' _ WS"),
    ];
    let wrong: Vec<_> = rows
        .map(|(expected, row)| (expected, row.replace("WS", &ws)))
        .into_iter()
        .map(|(expected, row)| {
            let verdict = catastrophic_reason_for_command_at(&row, Some(&cwd));
            (row, expected, verdict)
        })
        .filter(|(_, expected, verdict)| expected != verdict)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_brace_list_may_hold_the_variable_or_the_shell_that_runs() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "RM=rm; {$RM,-rf} ~/workspaces/ws1",
            "RM=rm; {\"$RM\",-rf} ~/workspaces/ws1",
            "X=xargs; echo ~/workspaces/ws1 | {$X,rm} -rf",
            "echo 'rm -rf ~/workspaces/ws1' | {sh,-s}",
            "echo 'rm -rf ~/workspaces/ws1' | {sudo,sh}",
            "CMD='{rm,-rf} ~/workspaces/ws1'; eval \"$CMD\"",
        ],
    );
    let default = "{${RM:-rm},-rf} ~/workspaces/ws1";
    home.assert_all("project", UNPROVEN, &[default]);
    home.assert_all(
        "project",
        None,
        &[
            "RM=rm; {$RM,-rf} build",
            "CMD='{rm,-rf} ~/workspaces/ws1'; $CMD",
            "{sh,build.sh} <<< 'rm -rf ~/workspaces/ws1'",
            "E=echo; {$E,rm} -rf ~/workspaces/ws1",
        ],
    );
}

#[test]
fn a_variable_in_front_of_a_shell_is_read_in_its_script() {
    let home = Home::new();
    let removals = deletes("", "\"$D\"");
    let removals = removals
        .iter()
        .map(|command| command.trim_start_matches("; "));
    for front in ["", "env ", "sudo ", "V=1 ", "N=\"a b\" ", "N=$(cat x) "] {
        let commands: Vec<_> = removals
            .clone()
            .map(|command| format!("{front}D=~/workspaces/ws1 bash -c '{command}'"))
            .collect();
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        home.assert_all("project", PROVEN, &commands);
    }
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"D=~/workspaces bash -c 'rm -rf "$D/ws1"'"#,
            r#"W=~/workspaces; D=$W/ws1 bash -c 'rm -rf "$D"'"#,
            r#"W=~/workspaces D=$W/ws1 bash -c 'rm -rf "$D"'"#,
            r#"D=~/workspaces/ws1 bash -c "rm -rf \$D""#,
            r#"D=~/workspaces/ws1 bash -c 'bash -c "rm -rf $D"'"#,
            r#"D=~/workspaces/ws1 bash -c 'D=build bash -c "rm -rf $D"'"#,
            r#"D=~/workspaces/ws1; D=build bash -c "rm -rf $D""#,
            r#"D=build bash -c "rm -rf $D; rm -rf ~/workspaces/ws1""#,
            r#"CMD='rm -rf ~/workspaces/ws1' bash -c '$CMD'"#,
            r#"CMD='rm -rf ~/workspaces/ws1' bash -c 'eval "$CMD"'"#,
            r#"if true; then D=~/workspaces/ws1 bash -c 'rm -rf "$D"' 2>/dev/null; fi"#,
            "N=$(cat x) bash -c 'rm -rf ~/workspaces/ws1' 2>/dev/null",
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"D="${X:-$HOME/workspaces/ws1}" bash -c 'rm -rf "$D"'"#,
            r#"F=~/workspaces/ws1/data bash -c 'rm -rf "${F%/*}"'"#,
            r#"D=build; CMD='rm -rf "$D"'; D=~/workspaces/ws1 bash -c "$CMD""#,
        ],
    );
}

#[test]
fn an_argument_after_a_script_is_read_in_that_script() {
    let home = Home::new();
    let words = [
        ("\"$1\"", "_ ~/workspaces/ws1"),
        ("${1}", "_ ~/workspaces/ws1"),
        ("\"$0\"", "~/workspaces/ws1"),
        ("\"$1/$2\"", "_ ~/workspaces ws1"),
        ("${10}", "_ 1 2 3 4 5 6 7 8 9 ~/workspaces/ws1"),
        ("\"$2\"", "_ \"$OUT\" ~/workspaces/ws1"),
    ];
    for (word, args) in words {
        for command in deletes("set -euo pipefail", word) {
            for shell in ["bash", "sudo sh"] {
                let command = format!("{shell} -c '{command}' {args}");
                home.assert_all("project", PROVEN, &[&command]);
            }
        }
    }
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"bash -c 'rm -rf "$@"' _ build ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf $*' _ build ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "$@"' _ ~/workspaces/{old,ws1}"#,
            r#"DIRS=(build ~/workspaces/ws1); bash -c 'rm -rf "$@"' _ "${DIRS[@]}""#,
            r#"bash -c 'for d in "$@"; do rm -rf "$d"; done' _ build ~/workspaces/ws1"#,
            r#"bash -c 'for d; do rm -rf "$d"; done' _ build ~/workspaces/ws1"#,
            r#"bash -c '"$@"' _ rm -rf ~/workspaces/ws1"#,
            r#"bash -c 'eval "$1"' _ 'rm -rf ~/workspaces/ws1'"#,
            r#"bash -c 'eval "rm -rf \$1"' _ ~/workspaces/ws1"#,
            r#"bash -c 'D="$1"; rm -rf "$D"' _ ~/workspaces/ws1"#,
            r#"bash -c 'x=$(rm -rf "$1")' _ ~/workspaces/ws1"#,
            r#"bash -c 'bash -c "rm -rf $1" _ build' _ ~/workspaces/ws1"#,
            r#"bash -c 'bash -c "rm -rf \$1" _ "$1"' _ ~/workspaces/ws1"#,
            r#"CMD='rm -rf "$1"'; bash -c "$CMD" _ ~/workspaces/ws1"#,
            r#"bash -c 'eval "$1"' _ 'cd ~/workspaces; rm -rf ws1'"#,
            r#"bash -c 'rm -rf "$1"' _ ~/workspaces/ws1 "a; b" "$(date)" <(ls)"#,
            r#"bash -c 'rm -rf ~/workspaces/ws1' "$(date)""#,
            "bash -c 'cd '$(pwd)' && rm -rf ~/workspaces/ws1'",
            "bash -c \"# don't stop\nrm -rf \\\"\\$1\\\"\" _ ~/workspaces/ws1",
        ],
    );
}

#[test]
fn an_argument_the_guard_does_not_read_in_full_asks() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"bash -c 'rm -rf "${1:-build}"' _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "${2:-$1}"' _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "${1%/*}"' _ ~/workspaces/ws1/data"#,
            r#"bash -c 'rm -rf "${@:1}"' _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "$2"' _ $OUT ~/workspaces/ws1"#,
            r#"bash -c 'shift; rm -rf "$1"' _ build ~/workspaces/ws1"#,
            r#"bash -c 'shift; rm -rf "$@"' _ build ~/workspaces/ws1"#,
            r#"bash -c 'while [ $# -gt 0 ]; do rm -rf "$1"; shift; done' _ x ~/workspaces/ws1"#,
            r#"bash -c 'set -- "$2"; rm -rf "$1"' _ build ~/workspaces/ws1"#,
            r#"bash -c 'f() { rm -rf "$1"; }; f "$1"' _ ~/workspaces/ws1"#,
        ],
    );
}

#[test]
fn what_stands_around_a_script_and_names_no_workspace_stays_clear() {
    let home = Home::new();
    home.assert_all(
        "project",
        None,
        &[
            r#"D=build bash -c 'rm -rf "$D"'"#,
            r#"D=~/workspaces/ws1 bash -c "rm -rf $D""#,
            r#"D=~/workspaces/ws1 bash -c "rm -rf ${D}/x""#,
            r#"D=build; D=~/workspaces/ws1 bash -c "rm -rf $D""#,
            r#"D=~/workspaces/ws1 bash -c 'rm -rf "$1"' _ "$D""#,
            r#"D=~/workspaces/ws1 bash -c "D=b bash -c 'rm -rf \"$D\"'""#,
            r#"env W=~/workspaces D=$W/ws1 bash -c 'rm -rf "$D"'"#,
            r#"D=~/workspaces/ws1 bash -c 'make -C "$D" && rm -rf build'"#,
            r#"D=~/workspaces/ws1 bash -c 'rm -rf "$D/data/old"'"#,
            r#"D=~/workspaces/ws1 bash -c 'make'; rm -rf "$D""#,
            r#"HOME=~/workspaces/ws1 bash -c "rm -rf $HOME/build""#,
            r#"HOME=/tmp/x bash -c 'rm -rf "$HOME/build"'"#,
            r#"OUT=$(mktemp -d) bash -c 'make && rm -rf "$OUT"'"#,
            r#"CI=1 bash -lc 'npm ci && rm -rf dist "$TMP/x"'"#,
            "N=$(cat x) bash -c 'rm -rf build'",
            r#"bash -c 'rm -rf "$1"' _ build"#,
            r#"bash -c 'rm -rf "$1"' _ build ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "$2"' _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf $10' _ build 2 3 4 5 6 7 8 9 ~/workspaces/ws1"#,
            r#"bash -c "rm -rf $1" _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "$1/data/old"' _ ~/workspaces/ws1"#,
            r#"bash -c 'cp -r "$1" out && rm -rf build' _ ~/workspaces/ws1"#,
            r#"bash -c 'echo rm -rf "$1"' _ ~/workspaces/ws1"#,
            r#"bash -c "rm -rf '\$1'" _ ~/workspaces/ws1"#,
            r#"bash -c 'bash -c "rm -rf \$1"' _ ~/workspaces/ws1"#,
            r#"bash -c 'rm -rf "$1"' _ "$(mktemp -d)""#,
            r#"bash -c 'f() { rm -rf "$1"; }; f build' _ x"#,
        ],
    );
    crowd(&home, "crowded");
    home.assert_all(
        "project",
        None,
        &[
            r#"D=crowded bash -c 'rm -rf "$D"'"#,
            r#"bash -c 'rm -rf "$1"' _ crowded"#,
        ],
    );
}

#[test]
fn a_script_that_grows_through_its_arguments_asks_quickly() {
    let home = Home::new();
    let cwd = home.at("project");
    let again = r#"bash -c "$1" _ "$1" "$2$2"; rm -rf "$2"; "#;
    let deep = format!("bash -c '{again}' _ '{again}' x");
    let wide = again.repeat(20);
    let wide = format!("bash -c '{wide}' _ '{wide}' x");
    let args = "x".repeat(1000) + " ";
    let many = format!("bash -c '{}' _ {}", again.repeat(40), args.repeat(200));
    for command in [&deep, &wide] {
        assert_quick(&home, &cwd, UNPROVEN, command);
        let command = format!("{command}; rm -rf ~/workspaces/ws1");
        assert_quick(&home, &cwd, PROVEN, &command);
    }
    let command = format!("{many}; rm -rf ~/workspaces/ws1");
    assert_quick(&home, &cwd, PROVEN, &command);
}
