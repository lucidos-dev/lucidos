//! Verdicts for `rsync` commands that empty or move a workspace.

use super::{create_workspace, wrong_verdicts, PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{floor_shell_verdict, Catastrophe};
use std::path::Path;

/// The commands whose verdict differs from `expected`, run beside a
/// workspace called `my-workspace` and an `empty` folder.
fn wrong(commands: &[String], expected: Option<Catastrophe>) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    wrong_in(temp.path(), commands, expected)
}

fn wrong_in(cwd: &Path, commands: &[String], expected: Option<Catastrophe>) -> Vec<String> {
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    wrong_verdicts(&commands, cwd, expected)
        .into_iter()
        .map(String::from)
        .collect()
}

fn owned(commands: &[&str]) -> Vec<String> {
    commands.iter().map(|c| c.to_string()).collect()
}

#[test]
fn a_destination_read_in_full_is_refused() {
    let wrong = wrong(
        &owned(&[
            "OPTS='--exclude x'; rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS=; rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS='-a --delete'; rsync $OPTS empty/ my-workspace/",
            "A='-a'; OPTS=\"$A --delete\"; rsync $OPTS empty/ my-workspace/",
            "WS=my-workspace; rsync -a --delete empty/ $WS/",
            "WS=my-workspace; rsync -a --delete empty/ \"$WS\"",
            "PAIR='empty/ my-workspace/'; rsync -a --delete 'sources/'$PAIR",
            "PAIR='empty/ my-workspace/'; rsync -a --delete \"\"$PAIR",
            "A=my-workspace; B=$A; A=empty; rsync -a --delete empty/ $B/",
            "rsync -a --delete $SOURCE my-workspace/",
            "rsync -a --delete $(cat sources) my-workspace/",
            "rsync -a --delete --exclude \"$PATTERN\" empty/ my-workspace/",
            "rsync -a --delete empty/ --exclude \"$PATTERN\" my-workspace/",
            "rsync -a --delete --unlisted value empty/ my-workspace/",
            "rsync -a --delete empty/ --unlisted=value my-workspace/",
            "rsync -a --delete empty/ my-workspace/ -e 'ssh -p 22'",
            "rsync -a --delete -- empty/ my-workspace/",
            "OPTS=\"-av --delete --log-file=/tmp/x-$(date +%F).log\"; rsync $OPTS empty/ my-workspace/",
            "OPTS=\"--exclude $(cat name)\"; rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS=\"-a --delete --exclude $1\"; rsync $OPTS empty/ my-workspace/",
            "OPTS=\"--delete --exclude ${X:-foo}\"; rsync $OPTS empty/ my-workspace/",
            "OPTS=\"--delete ${X:+--exclude $X}\"; rsync $OPTS empty/ my-workspace/",
            "rsync -a --exclude x --delete empty/ my-workspace/",
            "rsync -a --delete --exclude '-n' empty/ my-workspace/",
            "rsync -a --delete --exclude --dry-run empty/ my-workspace/",
            "rsync -a --delete -- -n my-workspace/",
            "rsync -a --delete -- --dry-run my-workspace/",
        ]),
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_dry_run_asks_rather_than_refuses() {
    let wrong = wrong(
        &owned(&[
            "rsync -a --delete --dry-run empty/ my-workspace/",
            "rsync -a --delete --dry empty/ my-workspace/",
            "rsync -avn --delete empty/ my-workspace/",
            "rsync -n -a --delete empty/ my-workspace/",
            "rsync -a --delete empty/ my-workspace/ -n",
            "PRUNE=--delete; rsync -a --dry-run \"$PRUNE\" empty/ my-workspace/",
        ]),
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_variable_keeps_the_value_it_was_assigned() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let refused = wrong_in(
        &root,
        &owned(&["BASE=.; DEST=$BASE; rsync -a --delete data/ $DEST/"]),
        PROVEN,
    );
    assert!(refused.is_empty(), "{refused:#?}");
    let elsewhere = wrong_in(
        &root,
        &owned(&["BASE=/srv/backup; DEST=$BASE; BASE=.; rsync -a --delete data/ \"$DEST/\""]),
        None,
    );
    assert!(elsewhere.is_empty(), "{elsewhere:#?}");
}

#[test]
fn a_dollar_the_shell_keeps_as_text_is_never_filled() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let wrong = wrong_in(
        &root,
        &owned(&[
            "ROOT=.; DEST='$ROOT'; rsync -a --delete staging/ \"$DEST/\"",
            "ROOT=.; DEST=\\$ROOT; rsync -a --delete staging/ \"$DEST/\"",
            "ROOT=.; DEST=\"\\$ROOT\"; rsync -a --delete staging/ $DEST/",
        ]),
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn variables_that_grow_without_end_ask_and_stay_small() {
    let nested = |first: &str| {
        let mut command = format!("ROOT=my-workspace; WS=$ROOT; A={first}");
        for (name, inner) in [("B", "$A"), ("C", "$B"), ("D", "$C"), ("E", "$D")] {
            command.push_str(&format!("; {name}={}", inner.repeat(200)));
        }
        command
    };
    let long_value = "x".repeat(18_000);
    let growing = wrong(
        &[
            format!("{}; rsync $E empty/ my-workspace/", nested("x")),
            format!("{}; rsync $E empty/ my-workspace/", nested("'x '")),
            format!(
                "{}; rsync -a --delete $E empty/ $(echo my-workspace)",
                nested("")
            ),
            format!("{}; F=$E; rsync -a --delete empty/ $F", nested(&long_value)),
            format!("A={long_value}; rm -rf {}", "$A".repeat(1000)),
            format!("A={long_value}; rm -rf {}", " \"$A\"".repeat(1000)),
            format!("A={long_value}; rm -rf {} x", " \"$A\"".repeat(1000)),
        ],
        UNPROVEN,
    );
    assert!(growing.is_empty(), "{growing:#?}");
    let excludes = "--exclude build ".repeat(2000);
    let long = wrong(
        &[format!(
            "OPTS='-a --delete {excludes}'; rsync $OPTS empty/ my-workspace/"
        )],
        PROVEN,
    );
    assert!(long.is_empty(), "a long option list is read in full");
    let after = wrong(
        &[format!(
            "{}; rsync $E a b; rm -rf my-workspace",
            nested("x")
        )],
        PROVEN,
    );
    assert!(after.is_empty(), "a folder named in full is still refused");
    let empty = wrong(
        &[format!("{}; rsync -a --delete $E empty/ $WS", nested(""))],
        PROVEN,
    );
    assert!(empty.is_empty(), "values filled at assignment stay exact");
}

/// ADR 0804: a delete option the scan cannot read is no parsed deletion.
#[test]
fn a_delete_option_the_scan_cannot_read_asks() {
    let wrong = wrong(
        &owned(&[
            "rsync -a ${PRUNE:+--delete --delete-excluded} empty/ my-workspace/",
            "rsync -a ${PRUNE:+--delete} empty/ my-workspace/",
            "PRUNE=''; rsync -a ${PRUNE:+--delete} empty/ my-workspace/",
            "rsync -a ${PRUNE:+--del} empty/ my-workspace/",
            "rsync ${X:+-v --delete} empty/ my-workspace/",
            "rsync $(echo -a --delete) empty/ my-workspace/",
            "OPTS=${X:+-v --delete}; rsync -a $OPTS empty/ my-workspace/",
            "OPTS=$(echo -a --delete); rsync $OPTS empty/ my-workspace/",
            "rsync -a empty/ $X --delete my-workspace/",
            "rsync -a --unlisted --delete empty/ my-workspace/",
            "rsync -a $OPTS --delete empty/ my-workspace/",
            "rsync -a \"$OPT\" --delete empty/ my-workspace/",
            "OPTS=(-a ${X:+--delete}); rsync \"${OPTS[@]}\" empty/ my-workspace/",
        ]),
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_variable_with_a_space_is_read_as_either_shell_reads_it() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my workspace");
    let wrong = wrong_in(
        temp.path(),
        &owned(&[
            "WS='my workspace'; rsync -a --delete empty/ $WS",
            "WS='my workspace'; rsync -a --delete empty/ \"$WS\"",
        ]),
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_doubtful_destination_asks() {
    let wrong = wrong(
        &owned(&[
            "rsync -a --delete empty/ my-workspace/ $OPTS",
            "rsync -a --delete empty/ my-workspace/ \"$OPTS\"",
            "rsync -a --delete empty/ my-workspace/ ${OPTS:-}",
            "rsync -a --delete empty/ my-workspace/ \"${OPTS[@]}\"",
            "OPTS=(--exclude x); rsync -a --delete empty/ my-workspace/ \"${OPTS[@]}\"",
            "OPTS=(--exclude x); rsync -a --delete empty/ my-workspace/ $OPTS",
            "rsync -a --delete empty/ my-workspace/ $OPTS $MORE",
            "rsync -a --delete empty/ my-workspace/ $OPTS $MORE \"$@\"",
            "rsync -a --delete empty/ my-workspace/ $FLAG '*.log'",
            "rsync -a --delete empty/ my-workspace/ $(cat options)",
            "rsync -a --delete empty/ my-workspace/ $(cat some options)",
            "rsync -a --delete empty/ my-workspace/ `cat some options`",
            "rsync -a --delete empty/ my-workspace/ --unlisted value",
            "rsync -a --delete empty/ my-workspace/ -avQ value",
            "rsync -a --delete empty/ --unlisted my-workspace/",
            "rsync -a --delete empty/ --exclude $PATTERN my-workspace/",
            "rsync -a --delete empty/ $(echo my-workspace)",
            "rsync -a --delete empty/ $(echo my-workspace)/",
            "rsync -a --delete $(echo empty/ my-workspace/)",
            "rsync -a --delete sources/$(echo empty/ my-workspace/)",
            "rsync -a --delete 'sources/'$(echo empty/ my-workspace/)",
            "rsync -a --delete sources/${X:-empty/ my-workspace/}",
            "PAIR=\"$(echo empty/ my-workspace/)\"; rsync -a --delete sources/$PAIR",
            "PAIR=\"$(echo empty/ my-workspace/)\"; rsync -a --delete 'sources/'$PAIR",
            "rsync -a --delete empty/ \"empty/$(echo ../my-workspace)\"",
            "OPTS=$(cat options); rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS=\"$(cat options)\"; rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS=`cat options`; rsync -a --delete empty/ my-workspace/ $OPTS",
            "OPTS=${X:+--exclude x}; rsync -a --delete empty/ my-workspace/ $OPTS",
            "A=$(cat options); B=$A; rsync -a --delete empty/ my-workspace/ $B",
            "rsync -a --delete empty/ my-workspace/ ${X:+--exclude \"$X\"}",
            "rsync -a --delete empty/ my-workspace/ ${X:+--exclude x}",
            "rsync -a --delete empty/ my-workspace/ ${X:+--exclude $(cat name)}",
            "rsync -a --delete empty/ my-workspace/ ${OPTS[@]+\"${OPTS[@]}\"}",
            "rsync -a --delete empty/ my-workspace/ \"${OPTS[@]+\"${OPTS[@]}\"}\"",
            "rsync -a --delete empty/ ${DEST:-\"my-workspace\"}",
        ]),
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_doubling_variable_stays_bounded() {
    let doubling = "A=$A$A; ".repeat(64);
    let missed = wrong(
        &[format!(
            "A=x; {doubling}rsync -a --delete empty/ $A my-workspace/"
        )],
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
    let doubling = "O=\"$O $O\"; ".repeat(64);
    let missed = wrong(
        &[format!(
            "O=--delete; {doubling}rsync -a $O empty/ my-workspace/"
        )],
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn a_full_scope_leaves_later_assignments_unread() {
    let doubling = "A=$A$A; ".repeat(20);
    let missed = wrong(
        &owned(&[
            &format!("A=x; {doubling}DEST=my-workspace; rsync -a --delete empty/ \"$DEST\""),
            &format!("A=x; {doubling}O=--delete; rsync -a $O empty/ my-workspace/"),
        ]),
        UNPROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn many_copies_of_a_large_value_stay_bounded() {
    let copies = " \"$A\"".repeat(64);
    let doubling = "A=$A$A; ".repeat(16);
    let missed = wrong(
        &[format!(
            "A=x; {doubling}rsync -a --delete empty/{copies} my-workspace/"
        )],
        UNPROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn many_output_words_after_a_long_prefix_stay_bounded() {
    let prefix = "p".repeat(4096);
    let words = " a".repeat(4096);
    let missed = wrong(
        &[format!(
            "P={prefix}; rsync -a --delete empty/ my-workspace/ \"$P\"$(echo{words})"
        )],
        UNPROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn a_long_option_list_keeps_its_delete() {
    let excludes = " --exclude=cache".repeat(512);
    let wrong = wrong(
        &[format!(
            "OPTS=\"--delete{excludes}\"; rsync -a $OPTS empty/ my-workspace/"
        )],
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn an_ordinary_sync_stays_clear() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let inside = wrong_in(
        &root,
        &owned(&[
            "rsync -a --delete ./ /srv/backup/",
            "rsync -a --delete ./ $BACKUP_DIR",
            "rsync -a --delete ./ \"$BACKUP_DIR\"",
            "rsync -a --delete ./ $BACKUP_DIR/data",
            "rsync -a --delete ./ $(mktemp -d)",
            "rsync -a --delete ./ $(mktemp -d)/",
            "rsync -a --delete ./ host:backup/",
            "rsync -a --delete --exclude .git ./ $BACKUP_DIR",
            "rsync -a --delete data/ data-copy/",
            "rsync -a --delete dist/ data/apps/demo/ $OPTS",
            "for d in apps triggers; do rsync -a --delete ./$d /srv/backup/$d; done",
            "for d in apps triggers; do rsync -a --delete $d /srv/backup/; done",
            "rsync -a ./ ../my-workspace/",
            "rsync -a ${X:+--delay-updates} ./ ../my-workspace/",
            "DEST=$(mktemp -d); rsync -a --delete ./ $DEST",
            "DEST=$(mktemp -d); rsync -a --delete ./ \"$DEST/data\"",
            "rsync -a --delete ./ ${X:+--exclude \"$X\"} /srv/backup/",
            "rsync -a --delete ./ /srv/backup/ ${OPTS[@]+\"${OPTS[@]}\"}",
            "rsync -a --delete ./ /srv/backup/ --exclude '${X:+a b}'",
            "dir=../backup; dest=$dir; dir=.; rsync -a --delete \"$dir/\" \"$dest/\"",
            "rsync -a --delete ./ \"/srv/backups/$(git -C . rev-parse --short HEAD)/\"",
            "V=$(git -C . rev-parse --short HEAD); rsync -a --delete ./ \"/srv/backups/$V/\"",
            "V=$(git -C . rev-parse --short HEAD); rsync -a --delete ./ /srv/'backups'/\"$V\"/",
            "D=$(date +%F); V=$(git -C . rev-parse --short HEAD); rsync -a --delete ./ \"/srv/backups/$D/$V/\"",
            "rsync -a --delete ./ \"/srv/backups/$(date +%F)/$(git -C . rev-parse --short HEAD)/\"",
        ]),
        None,
    );
    assert!(inside.is_empty(), "{inside:#?}");
    let beside = wrong(
        &owned(&[
            "rsync -a --delete my-workspace/ empty/",
            "rsync -a --delete my-workspace/ empty/ --exclude my-workspace",
            "rsync -a --delete my-workspace/ $BACKUP_DIR",
            "rsync -a --delete my-workspace/",
            "OPTS='--exclude my-workspace'; rsync -a --delete my-workspace/ empty/ $OPTS",
            "rsync -a --exclude --delete empty/ my-workspace/",
            "rsync -a --exclude=--delete empty/ my-workspace/",
            "PATTERN='--delete*'; rsync -a --exclude \"$PATTERN\" empty/ my-workspace/",
            "rsync -a -- --delete my-workspace/",
        ]),
        None,
    );
    assert!(beside.is_empty(), "{beside:#?}");
}

#[test]
fn moving_the_files_out_of_a_workspace_is_refused() {
    let moves: Vec<String> = ["--remove-source-files", "--remove-sent-files"]
        .iter()
        .flat_map(|option| {
            [
                format!("rsync -a {option} my-workspace/ elsewhere/"),
                format!("rsync -a {option} my-workspace elsewhere/"),
                format!("rsync -a my-workspace/ elsewhere/ {option}"),
                format!("rsync -a {option} empty/ my-workspace/ elsewhere/"),
                format!("rsync -a {option} my-workspace/ empty/ elsewhere/"),
                format!("rsync -a {option} my-workspace/ host:backup/"),
                format!("rsync -a {option} my-workspace/* elsewhere/"),
                format!("rsync -a {option} ./ /srv/elsewhere/"),
                format!("rsync -a {option} my-workspace/ $DEST"),
                format!("rsync -a {option} my-workspace/ elsewhere/ $OPTS"),
                format!("rsync -a {option} --exclude \"$PATTERN\" my-workspace/ $DEST"),
                format!("OPTS='-a --no-perms {option}'; rsync $OPTS my-workspace/ elsewhere/"),
                format!("rsync -a {option} $SOURCE my-workspace/ elsewhere/"),
                format!("rsync -a {option} --exclude .git my-workspace/ elsewhere/"),
                format!("rsync -a {option} --exclude --include my-workspace/ elsewhere/"),
                format!("OPTS='-a {option}'; rsync $OPTS my-workspace/ elsewhere/"),
                format!("rsync -a ${{MOVE:+{option}}} my-workspace/ elsewhere/"),
                format!("rsync -a {option} ${{X:+-n}} my-workspace/ elsewhere/"),
                format!("WS=my-workspace; rsync -a {option} $WS/ elsewhere/"),
            ]
        })
        .collect();
    let wrong = wrong(&moves, PROVEN);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_doubtful_move_asks() {
    let mut moves = owned(&[
        "rsync -a --remove-source-files --unlisted my-workspace/ elsewhere/",
        "rsync -a --remove-source-files empty/ my-workspace/ $OPTS",
        "rsync -a --remove-source-files empty/ --exclude $PATTERN my-workspace/ elsewhere/",
        "rsync -a --remove-source-files --exclude $PATTERN my-workspace/ $DEST",
        "rsync -a --remove-source-files --exclude=$PATTERN my-workspace/ $DEST",
        "rsync -a --remove-source-files $(echo my-workspace) elsewhere/",
        "rsync -a --remove-source-files $(echo my-workspace/ elsewhere/)",
        "rsync -a --remove-source-files $(echo my-workspace/ /srv)/\"backup\"",
        "rsync -a --remove-source-files `echo my-workspace/ /srv`/\"backup\" >! log",
        "BOTH=$(echo my-workspace/ /srv); rsync -a --remove-source-files $BOTH/\"backup\"",
        "rsync -an --remove-source-files my-workspace/ elsewhere/",
        "rsync -a --remove-source-files my-workspace/ elsewhere/ --dry-run",
        "OPTS='-a --remove-source-files -n'; rsync $OPTS my-workspace/ elsewhere/",
    ]);
    for pick in [
        "--files-from list",
        "--files-from=list",
        "--include '*.log'",
        "--include='*.log'",
        "--include-from list",
        "--filter '+ *.log'",
        "-f '+ *.log'",
        "-vf '+ *.log'",
        "-F",
        "-vF",
        "--min-size 1G",
        "--max-size=1K",
    ] {
        moves.push(format!(
            "rsync -a --remove-source-files {pick} my-workspace/ elsewhere/"
        ));
    }
    moves.push(
        "OPTS='-a --include=*.log --exclude=*'; \
         rsync --remove-source-files $OPTS my-workspace/ elsewhere/"
            .into(),
    );
    let wrong = wrong(&moves, UNPROVEN);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_move_that_leaves_the_workspace_whole_stays_clear() {
    let beside = wrong(
        &owned(&[
            "rsync -a --remove-source-files empty/ my-workspace/",
            "rsync -a --remove-source-files empty/ $(echo my-workspace)",
            "rsync -a --remove-source-files $SOURCE my-workspace/",
            "rsync -a --remove-source-files my-workspace/",
            "rsync -a --remove-source-files my-workspace/data/exports/ elsewhere/",
            "rsync -a --exclude --remove-source-files my-workspace/ elsewhere/",
            "rsync -a my-workspace/ elsewhere/",
        ]),
        None,
    );
    assert!(beside.is_empty(), "{beside:#?}");
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let inside = wrong_in(
        &root,
        &owned(&[
            "rsync -a --remove-source-files data/exports/ /srv/backup/",
            "rsync -a --remove-source-files data/exports/ $BACKUP_DIR",
            "rsync -a --remove-source-files data/exports/ \"$(cd .. && pwd)/backup/\"",
            "rsync -a --remove-source-files data/exports/ \"$(cd .. && pwd)\"/backup/",
            "DEST=$(cd .. && pwd); rsync -a --remove-source-files data/exports/ \"$DEST/backup/\"",
            "rsync -a --remove-source-files /srv/inbox/ ./",
            "rsync -a --remove-source-files host:inbox/ ./",
        ]),
        None,
    );
    assert!(inside.is_empty(), "{inside:#?}");
}

/// Each option that empties a folder, with the operands that make it empty
/// `my-workspace`.
const EMPTYING: [(&str, &str); 3] = [
    ("--delete", "empty/ my-workspace/"),
    ("--remove-source-files", "my-workspace/ elsewhere/"),
    ("--remove-sent-files", "my-workspace/ elsewhere/"),
];

#[test]
fn an_option_in_a_list_counts() {
    let mut commands = Vec::new();
    for (option, folders) in EMPTYING {
        for reference in [
            "\"${OPTS[@]}\"",
            "${OPTS[@]}",
            "${OPTS[*]}",
            "$OPTS",
            "${OPTS[@]+\"${OPTS[@]}\"}",
        ] {
            for list in [
                format!("OPTS=(-a {option})"),
                format!("OPTS=( -a {option} )"),
                format!("OPTS=(\n  -a\n  {option}\n)"),
                format!("OPTS=(\n  -a # all\n  {option} # and empty\n)"),
                format!("declare -a OPTS=(-a {option})"),
                format!("OPTS=(-a --exclude 'a b)' {option})"),
                format!("OPTS=(-a); OPTS+=({option})"),
                format!("OPTS=-a; OPTS+=({option})"),
                format!("OPTS+=(-a {option})"),
                format!("OPTS=(-a); if [ -n \"$X\" ]; then OPTS+=({option}); fi"),
                format!("OPTS=(-a); [ -n \"$X\" ] && OPTS+=({option})"),
                format!("BASE=({option}); OPTS=(-a \"${{BASE[@]}}\")"),
            ] {
                commands.push(format!("{list}; rsync {reference} {folders}"));
            }
            // ADR 0804: a delete option the scan cannot read asks instead.
            if option != "--delete" {
                let list = format!("OPTS=(-a ${{X:+{option}}})");
                commands.push(format!("{list}; rsync {reference} {folders}"));
            }
        }
        for text in [
            format!("OPTS=-a; OPTS+=' {option}'"),
            format!("OPTS+=' {option}'"),
            format!("OPTS=-a; if [ -n \"$X\" ]; then OPTS+=' {option}'; fi"),
            format!("OPTS=-a; OPTS+=' {option} -n'"),
            format!("OPTS=-a; OPTS+=' -v'; OPTS+=' {option}'"),
        ] {
            commands.push(format!("{text}; rsync $OPTS {folders}"));
        }
        commands.push(format!(
            "OPTS=(\n  -a\n  {option}\n)\nrsync \"${{OPTS[@]}}\" {folders} >! log"
        ));
        commands.push(format!(
            "OPTS=(-a {option}); OPTS+=(-n); rsync \"${{OPTS[@]}}\" {folders}"
        ));
    }
    commands.extend(owned(&[
        "OPTS=(-a --remove-source-files); rsync \"${OPTS[@]}\" my-workspace/ \"$DEST\"",
        "OPTS=(-n); rsync -a --delete \"${OPTS[@]}\" empty/ my-workspace/",
    ]));
    let wrong = wrong(&commands, PROVEN);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_place_of_a_list_gives_the_verdict() {
    let place = |option: &str, first: &str, second: &str| {
        [
            format!("OPTS=(-a {option}); rsync \"${{OPTS[@]}}\" {first} {second}"),
            format!("OPTS=(-a {option}); rsync {first} \"${{OPTS[@]}}\" {second}"),
            format!("OPTS=(-a {option}); rsync {first} {second} \"${{OPTS[@]}}\""),
        ]
    };
    let [before, between, after] = place("--delete", "empty/", "my-workspace/");
    let moves = place("--remove-source-files", "my-workspace/", "elsewhere/");
    let refused = wrong(&[&[before], &moves[..]].concat(), PROVEN);
    assert!(refused.is_empty(), "{refused:#?}");
    let asks = wrong(&[between, after], UNPROVEN);
    assert!(asks.is_empty(), "{asks:#?}");
}

#[test]
fn a_doubt_from_a_list_or_added_text_asks() {
    let wrong = wrong(
        &owned(&[
            "OPTS=(-a --delete empty/ my-workspace/); rsync \"${OPTS[@]}\"",
            "DST=(my-workspace/); rsync -a --delete empty/ \"${DST[@]}\"",
            "BASE=(my-workspace/); DST=(\"${BASE[@]}\"); rsync -a --delete empty/ \"${DST[@]}\"",
            "SRCS=(my-workspace/ empty/); rsync -a --remove-source-files \"${SRCS[@]}\" elsewhere/",
            "OPTS=(-a --remove-source-files my-workspace/ elsewhere/); rsync \"${OPTS[@]}\"",
            "OPTS=(empty/ --delete); rsync -a \"${OPTS[@]}\" my-workspace/ \"$X\"",
            "OPTS=(-a --delete -n); rsync \"${OPTS[@]}\" empty/ my-workspace/",
            "OPTS=(-a --remove-source-files -n); rsync \"${OPTS[@]}\" my-workspace/ elsewhere/",
            "OPTS=(-a --include '*.log'); rsync --remove-source-files \"${OPTS[@]}\" my-workspace/ elsewhere/",
            "WS=my-; WS+=workspace; rsync -a --delete empty/ $WS",
            "WS=my-; WS+=workspace; rsync -a --remove-source-files $WS elsewhere/",
            "OPTS=-n; OPTS+=' -a --delete'; rsync $OPTS empty/ my-workspace/",
        ]),
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_list_keeps_the_words_it_was_assigned() {
    let asks = wrong(
        &owned(&[
            "A=my-workspace; OPTS=(\"$A\"); A=empty; rsync -a --delete empty/ \"${OPTS[@]}\"",
            "WS=my-workspace; DST=(\"$WS\"); WS=/tmp/x; rsync -a --delete empty/ \"${DST[@]}\"",
            "PAIR='empty/ my-workspace/'; OPTS=('sources/'$PAIR); rsync -a --delete \"${OPTS[@]}\"",
            "WS=my-; WS+=workspace; DST=(\"$WS\"); rsync -a --delete empty/ \"${DST[@]}\"",
            "BASE=(my-workspace/); DST=(\"${BASE[@]}\"); BASE=(/tmp/x/); rsync -a --delete empty/ \"${DST[@]}\"",
            "BASE=(my-workspace/); DST=\"${BASE[@]}\"; BASE=(/tmp/x/); rsync -a --delete empty/ \"$DST\"",
        ]),
        UNPROVEN,
    );
    assert!(asks.is_empty(), "{asks:#?}");
    let refused = wrong(
        &owned(&["DEST=my-workspace; ENV=(-a DEST=/tmp/safe); rm -rf \"$DEST\""]),
        PROVEN,
    );
    assert!(
        refused.is_empty(),
        "a list word sets no variable: {refused:#?}"
    );
    let clear = wrong(
        &owned(&["MODE=-v; OPTS=(-a \"$MODE\"); MODE=--delete; rsync \"${OPTS[@]}\" empty/ my-workspace/"]),
        None,
    );
    assert!(clear.is_empty(), "{clear:#?}");
}

#[test]
fn a_value_set_from_itself_keeps_its_words() {
    let mut refused = Vec::new();
    for (option, folders) in EMPTYING {
        let use_list = format!("rsync \"${{OPTS[@]}}\" {folders}");
        let again = "OPTS=(\"${OPTS[@]}\" -v); ";
        refused.extend([
            format!("OPTS=(-a {option}); {again}{use_list}"),
            format!("OPTS=(-a {option}); {}{use_list}", again.repeat(6)),
            format!("OPTS=(-a {option}); OPTS=($OPTS -v); {use_list}"),
            format!("OPTS=(-a); OPTS+=({option}); {again}{use_list}"),
            format!("X='-a {option}'; OPTS=($X -v); {use_list}"),
            format!("OPTS='-a {option}'; OPTS=\"$OPTS -v\"; rsync $OPTS {folders}"),
        ]);
    }
    let missed = wrong(&refused, PROVEN);
    assert!(missed.is_empty(), "{missed:#?}");
    let asks = wrong(
        &owned(&[
            "OPTS=(-a --delete); OPTS=(\"${OPTS[@]%/}\"); rsync \"${OPTS[@]}\" empty/ my-workspace/",
            &format!(
                "OPTS=(-a --delete); {}rsync \"${{OPTS[@]}}\" empty/ my-workspace/",
                "OPTS=(\"${OPTS[@]}\" \"${OPTS[@]}\"); ".repeat(40)
            ),
        ]),
        UNPROVEN,
    );
    assert!(asks.is_empty(), "{asks:#?}");
    let clear = wrong(
        &owned(&[
            "OPTS=(\"${OPTS[@]}\" -v); rsync \"${OPTS[@]}\" my-workspace/ empty/",
            "B=(\"${A[@]}\"); A=(\"${B[@]}\"); rsync -a \"${A[@]}\" my-workspace/ empty/",
            "OPTS=(-a); OPTS=(\"${OPTS[@]}\" -v); rsync \"${OPTS[@]}\" empty/ my-workspace/",
            "D=my-workspace; D=\"$D/build\"; rm -rf \"$D\"",
            "D=my-workspace; D=\"${D%/}/build\"; rm -rf \"$D\"",
        ]),
        None,
    );
    assert!(clear.is_empty(), "{clear:#?}");
}

/// A list that grows spends none of the bytes the other values may take.
#[test]
fn a_growing_list_keeps_a_later_folder_refused() {
    let commands: Vec<String> = [
        "A=$A$A; ",
        "A=(\"${A[@]}\" \"${A[@]}\"); ",
        "A+=(\"${A[@]}\"); ",
    ]
    .iter()
    .map(|grow| format!("WS=my-workspace; A=x; {}rm -rf $WS", grow.repeat(40)))
    .chain([format!(
        "A=x; {}WS=my-workspace; rm -rf $WS",
        "A+=(\"${A[@]}\"); ".repeat(400)
    )])
    .collect();
    let wrong = wrong(&commands, PROVEN);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn added_text_never_hides_the_shorter_path() {
    let commands: Vec<String> = [
        "rm -rf \"$DEST\"",
        "mv \"$DEST\" /srv/elsewhere",
        "rsync -a --delete empty/ \"$DEST\"",
        "rsync -a --remove-source-files \"$DEST\" elsewhere/",
    ]
    .iter()
    .map(|last| {
        format!("DEST=my-workspace; if [ -n \"$X\" ]; then DEST+=/data/apps/demo; fi; {last}")
    })
    .collect();
    let wrong = wrong(&commands, PROVEN);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn lists_that_grow_without_end_ask_and_stay_small() {
    let mut nested = String::from("A=(x)");
    for (name, inner) in [("B", "A"), ("C", "B"), ("D", "C"), ("E", "D")] {
        let reference = format!("\"${{{inner}[@]}}\" ").repeat(200);
        nested.push_str(&format!("; {name}=({reference})"));
    }
    let mut added = format!("A={}", "x".repeat(1000));
    added.push_str("; A+=$A$A$A$A$A$A$A$A".repeat(40).as_str());
    let wrong = wrong(
        &[
            format!("{nested}; rsync \"${{E[@]}}\" empty/ my-workspace/"),
            format!("{added}; rsync $A$A$A$A$A$A$A$A empty/ my-workspace/"),
        ],
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "too much text to read asks");
}

#[test]
fn an_ordinary_sync_with_a_list_stays_clear() {
    let wrong = wrong(
        &owned(&[
            "OPTS=(-a --delete); rsync \"${OPTS[@]}\" my-workspace/ empty/",
            "OPTS=(-a --delete); rsync \"${OPTS[@]}\" my-workspace/ \"$BACKUP_DIR\"",
            "OPTS=(-a); rsync \"${OPTS[@]}\" my-workspace/ empty/",
            "OPTS=(--exclude my-workspace); rsync -a --delete my-workspace/ empty/ \"${OPTS[@]}\"",
            "SRCS=(my-workspace/ empty/); rsync -a --delete \"${SRCS[@]}\" elsewhere/",
            "DST=(my-workspace/); rsync -a --remove-source-files empty/ \"${DST[@]}\"",
            "OPTS=(--exclude --remove-source-files); rsync -a \"${OPTS[@]}\" my-workspace/ elsewhere/",
            "OPTS=(-a --remove-source-files); rsync \"${OPTS[@]}\" my-workspace/data/exports/ elsewhere/",
            "OPTS=(-a --remove-source-files); rsync \"${OPTS[@]}\" empty/ my-workspace/",
            "OPTS=(-a --delete); OPTS=(-a); rsync \"${OPTS[@]}\" empty/ my-workspace/",
            "OPTS=(-a --delete); rsync -a \"${#OPTS[@]}\" empty/ my-workspace/",
            "OPTS='(-a --delete)'; rsync -a empty/ my-workspace/",
            "DEST=/srv/backup; DEST+=/; rsync -a --delete my-workspace/ $DEST",
            "OPTS=-a; OPTS+=' -v'; rsync $OPTS empty/ my-workspace/",
        ]),
        None,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_home_folder_is_known() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    for command in [
        "rsync -a --delete empty/ $HOME",
        "rsync -a --delete empty/ ${HOME}/my-workspace/",
        "WS=$HOME/my-workspace; rsync -a --delete empty/ $WS/",
        "WS=~/my-workspace; rsync -a --delete empty/ $WS/",
    ] {
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            floor_shell_verdict(command, Some(elsewhere.path()), &[], Some(temp.path())),
            PROVEN,
            "{command}"
        );
    }
}
