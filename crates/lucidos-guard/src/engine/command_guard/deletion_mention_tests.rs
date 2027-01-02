use super::deletion_mention::{
    deletion_target, DELETE_WORDS, DROP_PROGRAM, DROP_STATEMENT, HOME_WORDS,
};
use crate::paths::RegisteredWorkspace;
use std::path::Path;

const NOTES: Option<&str> = Some("the workspace “Notes”");
const TESTS: Option<&str> = Some("the workspace “My tests”");
const HOME: Option<&str> = Some("your home folder");
const DISK: Option<&str> = Some("the whole disk");

fn registered() -> Vec<RegisteredWorkspace> {
    [
        ("notes", "Notes", "/home/user/workspaces/notes"),
        (
            "e2e-test",
            "My tests",
            "/Users/me/Library/Application Support/lucidos/tests",
        ),
    ]
    .map(|(id, name, dir)| RegisteredWorkspace {
        id: id.into(),
        name: name.into(),
        dir: dir.into(),
    })
    .into()
}

fn found(text: &str) -> Option<String> {
    deletion_target(text, Some(Path::new("/home/user")), registered)
}

#[test]
fn a_delete_word_beside_a_workspace_path_asks() {
    for command in [
        "rm -rf /home/user/workspaces/notes",
        "sudo /bin/rm -rf '/home/user/workspaces/notes/'",
        "rm -rf /home/user/workspaces/notes/*",
        "cd /tmp && rm -rf \\\n  /home/user/workspaces/notes",
        "find /home/user/workspaces/notes -delete",
        "rsync -a --delete empty/ /home/user/workspaces/notes/",
        "bash -c \"rm -rf /home/user/workspaces/notes\"",
        "shutil.rmtree('/home/user/workspaces/notes')",
        "subprocess.run(['rm', '-rf', '/home/user/workspaces/notes'])",
        "ssh host 'rmdir /home/user/workspaces/notes'",
    ] {
        assert_eq!(found(command).as_deref(), NOTES, "{command}");
    }
    for command in [
        "rm -rf '/Users/me/Library/Application Support/lucidos/tests'",
        "rm -rf /Users/me/Library/Application\\ Support/lucidos/tests",
    ] {
        assert_eq!(found(command).as_deref(), TESTS, "{command}");
    }
}

#[test]
fn ordinary_work_near_a_workspace_does_not_ask() {
    for command in [
        "ls /home/user/workspaces/notes",
        "rm /home/user/workspaces/notes/data/artifacts/old.md",
        "rm -rf /home/user/workspaces/notes/.lucidos/scratch",
        "rm -rf /home/user/workspaces/notes-old",
        "rm -rf /home/user/workspaces/notes.bak",
        "rm -rf /mnt/home/user/workspaces/notes",
        "cd /home/user/workspaces/notes && rm data/old.md",
        "docker run --rm -v /home/user/workspaces/notes:/w alpine ls /w",
        "echo farm /home/user/workspaces/notes",
        "rm -rf /home/user/workspaces/other",
    ] {
        assert_eq!(found(command), None, "{command}");
    }
}

#[test]
fn a_delete_word_beside_the_home_folder_asks() {
    for command in [
        "find ~ -delete",
        "find ~/ -mindepth 1 -delete",
        "rm -r \"$HOME\"/*",
        "sudo rm -r ${HOME}/",
        "rm -r '/home/user'",
        "shutil.rmtree('/home/user/')",
        "true && find \"$HOME\" -type f -delete",
    ] {
        assert_eq!(found(command).as_deref(), HOME, "{command}");
    }
}

#[test]
fn a_delete_word_beside_the_disk_root_asks() {
    for command in [
        "find / -xdev -delete",
        "shutil.rmtree('/')",
        "subprocess.run(['rm', '-r', '/'])",
        "rm -r \"/\"*",
        "rm -r //",
    ] {
        assert_eq!(found(command).as_deref(), DISK, "{command}");
    }
}

#[test]
fn ordinary_work_near_the_home_folder_or_the_root_does_not_ask() {
    assert_eq!(
        deletion_target("rm -rf /home/user", Some(Path::new("/home/u")), registered),
        None
    );
    for command in [
        "ls ~",
        "find / -name '*.log'",
        "ls ~ && rm old.md",
        "rm ~/Downloads/old.zip",
        "rm -rf \"$HOME\"/Downloads/x",
        "rm -rf ${HOME}/.cache/pip",
        "rm -rf ~/$NAME",
        "rm -rf ~other",
        "rm -rf $HOMEBREW",
        "rm -rf /home/user+old",
        "rm -rf /home/user/.cache",
        "rm -rf /mnt/home/user",
        "rm -rf /tmp/build",
        "rm -rf ./* ../old/",
        "rm -rf \"$DIR\"/* ${DIR}/ $DIR/",
        "rm -f build/*.o",
        "docker run --rm -v /:/host alpine ls /host",
        "dropdb -h / scratch",
        "(root / 'old.json').unlink()",
        "shutil.rmtree(root / name)",
        "shutil.rmtree(Path.home() / '.cache' / 'pip')",
        "grep -r \"rm -rf /\" logs/",
        "// The rest may hold `--delete`.",
    ] {
        assert_eq!(found(command), None, "{command}");
    }
}

#[test]
fn a_home_folder_that_is_no_full_path_is_ignored() {
    for home in ["", "user"] {
        let home = Some(Path::new(home));
        assert_eq!(deletion_target("rm -r user", home, Vec::new), None);
    }
}

#[test]
fn a_dropped_workspace_database_asks() {
    for command in [
        "docker exec pg dropdb -U lucidos lucidos_notes",
        "docker exec pg /usr/bin/dropdb -U lucidos --force lucidos_notes",
        "psql -c \"DROP DATABASE lucidos_notes\"",
        "psql -c 'drop database if exists \"lucidos_notes\";'",
        "echo 'DROP DATABASE lucidos_notes' | docker exec -i pg psql",
        "dropdb --maintenance-db=postgres://u@h/postgres lucidos_notes",
        "cur.execute('DROP DATABASE lucidos_notes')",
    ] {
        assert_eq!(found(command).as_deref(), NOTES, "{command}");
    }
    let quoted = "docker exec pg psql -c 'DROP DATABASE \"lucidos_e2e-test\"'";
    assert_eq!(found(quoted).as_deref(), TESTS);
}

#[test]
fn another_database_does_not_ask() {
    for command in [
        "docker exec pg dropdb -U lucidos scratch",
        "psql -c 'DROP DATABASE lucidos_scratch'",
        "psql -c 'DROP DATABASE lucidos_notes_old'",
        "psql lucidos_notes -c 'DROP TABLE drafts'",
        "psql lucidos_notes -c 'select 1'",
        "pg_dump lucidos_notes",
    ] {
        assert_eq!(found(command), None, "{command}");
    }
}

#[test]
fn a_command_without_a_delete_word_never_reads_the_registry() {
    let unread = || panic!("read the registry");
    assert_eq!(
        deletion_target("ls /home/user/workspaces/notes", None, unread),
        None
    );
}

#[test]
fn the_check_never_grows() {
    const WHY: &str = "The small check is closed: the sandbox protects workspaces, and a missed \
                       form is not a bug here. See \
                       docs/adr/0988-os-blocks-workspace-deletion.md.";
    let lines = include_str!("deletion_mention.rs").lines().count();
    assert!(lines <= 120, "{lines} lines. {WHY}");
    let words = "rm rmdir unlink shred trash rmtree -delete --delete";
    assert_eq!(DELETE_WORDS.join(" "), words, "{WHY}");
    assert_eq!(HOME_WORDS, ["~", "$HOME", "${HOME}"], "{WHY}");
    assert_eq!(DROP_PROGRAM, "dropdb", "{WHY}");
    assert_eq!(DROP_STATEMENT, ["DROP", "DATABASE"], "{WHY}");
}
