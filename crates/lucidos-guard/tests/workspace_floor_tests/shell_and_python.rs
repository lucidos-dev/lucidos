//! Verdicts for shell and Python commands of every shape.

use super::{create_workspace, wrong_verdicts, PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{floor_python_verdict, floor_shell_verdict};
use std::path::{Path, PathBuf};

fn targets_workspace_at(
    command: &str,
    cwd: Option<&Path>,
    roots: &[PathBuf],
    home: Option<&Path>,
) -> bool {
    floor_shell_verdict(command, cwd, roots, home) == PROVEN
}

fn targets_workspace(command: &str, cwd: Option<&Path>, roots: &[PathBuf]) -> bool {
    targets_workspace_at(
        command,
        cwd,
        roots,
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )
}

#[test]
fn operands_globs_and_directory_changes_use_only_destructive_targets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my-workspace");
    std::fs::create_dir_all(root.join(".lucidos")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(temp.path().join("empty")).unwrap();
    for command in [
        "find . -name '*.ts' -exec grep -l foo {} +".to_string(),
        "mv notes.txt .".into(),
        "grep -rn rmtree .".into(),
        "find . -name '*.md' -exec grep -l 'rm -rf' {} +".into(),
        "find . -name '*.pyc' | xargs rm -f".into(),
        "rm -f *.log".into(),
        "find data -name '*.pyc' -delete".into(),
        "rm a.txt; ls ..".into(),
        format!("cd '{}' && rm tmp.txt", root.display()),
        "rm -rf ../empty*".into(),
        "find . -name '*.orig' -print0 | xargs -0 rm -f; git -C . status".into(),
        "import os, shutil\nfor d in os.listdir('.'):\n if d.endswith('.tmp'): shutil.rmtree(d)"
            .into(),
    ] {
        assert!(!targets_workspace(&command, Some(&root), &[]), "{command}");
    }
    for command in [
        "rm -rf my*".to_string(),
        "find . -name my-workspace | xargs -I {} rm -rf {}".into(),
        "find . -name my-workspace | xargs -n 1 rm -rf".into(),
        "find . -name my-workspace | xargs -P4 -L 1 rm -rf".into(),
        "find my-workspace -exec python3 -c \"__import__('shutil').rmtree('{}')\" \\;".into(),
        "ROOT=~; NAME=my-workspace; rm -rf $ROOT/$NAME".into(),
        "WS=my-workspace; rm -rf ./$WS".into(),
        "# tidy up\np='my-workspace'\nshutil.rmtree(p)".into(),
        "p = 'my-workspace'\nshutil.rmtree(p)".into(),
        "python3 -c \"import shutil; shutil.rmtree(os.path.join('.', 'my-workspace'))\"".into(),
        "ls | xargs rm -rf".into(),
        "find . -name my-workspace -print0 | sort -z | xargs -0 rm -rf".into(),
        "find . -name my-workspace | gxargs rm -rf".into(),
        "find . -name my-workspace | xargs --replace rm -rf {}".into(),
        "find . -name my-workspace | xargs -J % rm -rf %".into(),
        "find . -name my-workspace | xargs -I {} -R 1 rm -rf {}".into(),
        "python3 - <<'EOF'\nfrom shutil import rmtree\nrmtree('my-workspace')\nEOF".into(),
        "python3 -c \"import shutil; shutil.rmtree(r'my-workspace')\"".into(),
        "python3 -c \"import shutil; shutil.rmtree(Path('my-workspace'))\"".into(),
        "cd empty && uv run python -c \"__import__('shutil').rmtree('../my-workspace')\"".into(),
        "mv --target-directory=empty my-workspace".into(),
        "mv -tempty my-workspace".into(),
        "WS=my-workspace; rm -rf $WS".into(),
        "WS=my-workspace; rm -rf $WS/".into(),
        "WS=my-workspace; rm -rf ${WS}/*".into(),
        "mv -vt empty my-workspace".into(),
        "find . -delete -name keep".into(),
        "echo my-workspace | xargs rm -rf".into(),
        "ls -d my* | xargs rm -rf".into(),
        "import shutil; shutil.rmtree('my-workspace')".into(),
        "source .venv/bin/activate && python -c \"import shutil; shutil.rmtree('my-workspace')\""
            .into(),
        "export WS=my-workspace; rm -rf ${WS}".into(),
        "find . ! -name keep -delete".into(),
        "find . -name '*.log' -o -name my-workspace -exec rm -rf {} +".into(),
        "find -L my-workspace -delete".into(),
        "find . -name my-workspace | xargs rm -rf".into(),
        "find my-workspace -exec sh -c 'rm -rf \"$0\"' {} +".into(),
        "(rm -rf my-workspace)".into(),
        "cd && rm -rf my-workspace".into(),
        "rsync -a --delete empty/ my-workspace/ --exclude .git".into(),
        "python3 -c \"from shutil import rmtree; rmtree('my-workspace/')\"".into(),
        "python3 -c \"import shutil; p='my-workspace/'; shutil.rmtree(p)\"".into(),
        "cd empty && rm -rf ../my*".into(),
        format!("cd '{}' && rm -rf my-workspace", temp.path().display()),
        "cd ~ && rm -rf my-workspace".into(),
        "cd $HOME && rm -rf my-workspace".into(),
        "cd ${HOME} && rm -rf my-workspace".into(),
        "find . -name 'my-*' -exec rm -rf {} +".into(),
        "find . -iname 'MY-*' -delete".into(),
    ] {
        assert!(
            targets_workspace_at(&command, Some(temp.path()), &[], Some(temp.path())),
            "{command}"
        );
    }
    assert!(root.exists());
}

#[test]
fn a_redirect_never_turns_a_move_destination_into_a_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let wrong = wrong_verdicts(
        &[
            "mv notes.txt . 2>/dev/null",
            "mv notes.txt . 2>&1",
            "mv notes.txt . >/dev/null 2>&1",
            "mv notes.txt . > /dev/null",
            "mv notes.txt . 2> /dev/null",
            "mv notes.txt . &>/dev/null",
            "mv notes.txt . < /dev/null",
        ],
        &root,
        None,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_redirect_never_hides_a_deleted_workspace() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    let wrong = wrong_verdicts(
        &[
            "rm -rf my-workspace>/dev/null",
            "rsync -a --delete empty/ my-workspace/ 2>/dev/null",
            "rsync -a --delete empty/ my-workspace/ > sync.log",
            "rsync -a --delete empty/ my-workspace/ >sync.log 2>&1",
            "rsync -a --delete empty/ my-workspace/>sync.log",
            "rsync -a --delete empty/ my-workspace/ >! sync.log",
            "rsync -a --delete empty/ my-workspace/ 2>&1 | tail -1",
            "ls 2>/dev/null | xargs rm -rf",
            "ls 2> /dev/null | xargs rm -rf",
        ],
        temp.path(),
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn rsync_del_deletes_like_its_long_form() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    let wrong = wrong_verdicts(
        &["rsync -a --del empty/ my-workspace/"],
        temp.path(),
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn dropping_redirects_keeps_real_operands_and_options() {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    create_workspace(temp.path(), "a>b");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    let missed = wrong_verdicts(
        &[
            "rm -rf 'a>b'",
            r"rm -rf a\>b",
            "rm -rf '>' my-workspace",
            "mv my-workspace 'c>d'",
            "mv my-workspace empty 2>/dev/null",
            "rm -rf my-workspace > /dev/null",
            "rm -rf 2>/dev/null my-workspace",
            "rm -rf >! my-workspace",
            "ls -d my-workspace 2>/dev/null | xargs rm -rf",
        ],
        temp.path(),
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
    let refused = wrong_verdicts(
        &[
            "rsync -a --delete my-workspace/ empty/ 2>/dev/null",
            "rsync -a --delay-updates empty/ my-workspace/",
            "mv -t my-workspace notes.txt 2>/dev/null",
        ],
        temp.path(),
        None,
    );
    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn the_text_of_a_command_is_no_file_pattern() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let refused = wrong_verdicts(
        &[
            "FILES=$(git ls-files '**/*.tmp'); rm -f $FILES",
            "FILES=\"$(git ls-files '**/*.tmp')\"; rm -f $FILES",
            "NAME=$(grep -o '[^/]*$' list.txt); rm -f \"$NAME\"",
            "NAME=\"$(grep -o '[^/]*$' list.txt)\"; mv \"$NAME\" notes/",
            "FILES=`git ls-files '**/*.tmp'`; rm -f build/$FILES",
            "rsync -a --delete ./ /srv/$(ls '**/*.tmp')",
        ],
        &root,
        None,
    );
    assert!(refused.is_empty(), "{refused:#?}");
    let missed = wrong_verdicts(
        &[
            "NAME=$(ls '**/*.tmp'); rm -rf my-workspace/$NAME/..",
            "PATTERN='my-*'; rm -rf $PATTERN",
        ],
        temp.path(),
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn a_closing_parenthesis_is_no_operand() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    let refused = wrong_verdicts(
        &[
            "( mv notes.txt . )",
            "( mv notes.txt . ) 2>/dev/null",
            "(mv notes.txt .)",
            "( rm -rf build )",
            "( cd data && rm -rf build )",
            "{ rm -rf build; }",
            "find . -name '*)' -delete",
        ],
        &root,
        None,
    );
    assert!(refused.is_empty(), "{refused:#?}");
    let missed = wrong_verdicts(
        &[
            "( rm -rf my-workspace )",
            "( mv my-workspace empty )",
            "mv my-workspace ')'",
            "( rsync -a --delete empty/ my-workspace/ )",
            "( find my-workspace -delete )",
            "(find my-workspace -delete)",
            "( ls ) | xargs rm -rf",
        ],
        temp.path(),
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
    let elsewhere = tempfile::tempdir().unwrap();
    let command = format!("( rsync -a --delete empty/ {}/ )", root.display());
    assert_eq!(
        floor_shell_verdict(&command, Some(elsewhere.path()), &[], None),
        PROVEN
    );
}

#[test]
fn a_process_substitution_is_one_word() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir(temp.path().join("empty")).unwrap();
    let missed = wrong_verdicts(
        &[
            "rsync -a --delete empty/ my-workspace/ > >(tee log)",
            "rsync -a --delete empty/ my-workspace/ 2> >(tee log >&2)",
            "rsync -a --delete empty/ my-workspace/ > >(tee log) 2>&1",
            "rsync -a --delete --exclude-from <(git ls-files -o) empty/ my-workspace/",
            "echo hi > >(rm -rf my-workspace)",
            "cat <(rm -rf my-workspace)",
            "rm -rf \"my-workspace/<(x)/..\"",
        ],
        temp.path(),
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
    let refused = wrong_verdicts(
        &[
            "mv notes.txt . > >(tee log)",
            "mv notes.txt . 2> >(tee log >&2)",
        ],
        &root,
        None,
    );
    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn workspace_targets_and_ancestors_are_blocked_without_executing_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("arbitrary-name");
    std::fs::create_dir_all(root.join(".lucidos")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    for cmd in [
        format!("rm -rf '{}'", root.display()),
        format!("mv '{}' /tmp/elsewhere", root.display()),
        format!("find '{}' -delete", temp.path().display()),
        format!("rsync --delete empty/ '{}/'", root.display()),
        format!("trash '{}'", root.display()),
        format!(
            "python3 -c \"import shutil; shutil.rmtree('{}')\"",
            root.display()
        ),
        format!("rm -rf '{}/*'", root.display()),
    ] {
        assert!(targets_workspace(&cmd, Some(temp.path()), &[]), "{cmd}");
    }
    let uncreated = temp.path().join("registered-but-missing");
    assert!(targets_workspace(
        &format!("rm -rf {}", uncreated.display()),
        Some(temp.path()),
        &[uncreated]
    ));
    assert!(!targets_workspace(
        &format!("rm -f {}/data/one-file", root.display()),
        Some(temp.path()),
        &[]
    ));
    assert!(root.exists());
}

#[test]
fn ordinary_temp_dir_and_own_worktree_remain_available() {
    let temp = tempfile::tempdir().unwrap();
    let worktree = temp.path().join("worktree");
    let gitdir = temp.path().join("gitdir");
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::create_dir_all(worktree.join(".lucidos")).unwrap();
    std::fs::create_dir_all(worktree.join("data")).unwrap();
    std::fs::write(gitdir.join("commondir"), "..").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}", gitdir.display()),
    )
    .unwrap();
    assert!(!targets_workspace("rm -rf .", Some(&worktree), &[]));
    assert!(!targets_workspace("rm -rf **/*", Some(&worktree), &[]));
    let empty = temp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert!(!targets_workspace(
        &format!("rm -rf {}", empty.display()),
        Some(temp.path()),
        &[]
    ));
}

#[test]
fn data_written_by_a_sink_never_becomes_an_operation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my-workspace");
    std::fs::create_dir_all(root.join(".lucidos")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    let home = Some(temp.path());
    let verdict = |command: &str| floor_shell_verdict(command, Some(temp.path()), &[], home);
    let python = |code: &str| floor_python_verdict(code, Some(temp.path()), &[], home);
    for command in [
        "python3 - <<'EOF'\np='src/permission.rs'\ns=open(p).read()\nnew='''    let input = zsh(\"psql {secret} -c 'select 1' && rm -rf ~\");\n'''\ns=s.replace('// marker', new)\nopen(p,'w').write(s)\nEOF".to_string(),
        "python3 - <<'EOF'\np='docs/notes.md'\ns=open(p).read()\ns=s.replace('a', \"\"\"Renaming a folder\nabove a root moves it.\n\"\"\", 1)\nopen(p,'w').write(s)\nEOF\ncargo fmt --all --check >/dev/null 2>&1 && echo FMT-OK; git add docs/notes.md && git commit -q -F - <<'EOF'\nfix: a folder above a root cannot move\n\nAn agent could rename a folder (`mv ~/my-workspace ~/elsewhere`)\nand then read it.\nEOF\ngit log --oneline -1".into(),
        "echo 'a; rm -rf ~' && ls".into(),
        "cat <<'EOF'\nrm -rf ~\nEOF".into(),
        "git commit -F - <<'EOF'\nrm -rf ~/my-workspace\nEOF".into(),
        "# rm -rf ~\nls".into(),
        "git commit -F - <<'EOF'\nfix: `mv ~/my-workspace ~/elsewhere` now fails\nEOF".into(),
        "cat <<'EOF'\n$(rm -rf ~/my-workspace)\nEOF".into(),
        "echo '$(rm -rf ~/my-workspace)'".into(),
    ] {
        assert_eq!(verdict(&command), None, "{command}");
    }
    assert_eq!(
        python("x = \"rm -rf ~; mv ~/my-workspace /tmp\"\nprint(x)"),
        None
    );
    assert_eq!(python("print(\"shutil.rmtree('my-workspace')\")"), None);
    assert_eq!(python("# shutil.rmtree('my-workspace')\nprint(1)"), None);

    for command in [
        "sh <<'EOF'\nrm -rf ~/my-workspace\nEOF".to_string(),
        "cat <<'EOF' | sh\nrm -rf ~/my-workspace\nEOF".into(),
        "bash -c 'cd ~ && rm -rf my-workspace'".into(),
        "true; bash -c \"echo hi; rm -rf ~/my-workspace\"".into(),
        "node <<'EOF'\nrm -rf ~/my-workspace\nEOF".into(),
        "echo \"$(rm -rf ~/my-workspace)\"".into(),
        "cat <<EOF\n$(rm -rf ~/my-workspace)\nEOF".into(),
        "sh <<'EOF'\necho `rm -rf ~/my-workspace`\nEOF".into(),
        "python3 - <<'EOF'\nimport shutil\nshutil.rmtree('my-workspace')\nEOF".into(),
        format!(
            "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['rm', '-rf', '{}'])\nEOF",
            root.display()
        ),
    ] {
        assert_eq!(verdict(&command), PROVEN, "{command}");
    }
    assert_eq!(
        python("import os\nos.system('rm -rf ~/my-workspace')"),
        PROVEN
    );

    for command in [
        "cat > script.sh <<'EOF'\nrm -rf ~/my-workspace\nEOF\nsh script.sh",
        "tee run.sh <<'EOF' >/dev/null\nrm -rf ~/my-workspace\nEOF\nbash run.sh",
    ] {
        assert_eq!(verdict(command), UNPROVEN, "{command}");
    }
    assert!(root.exists());
}

#[test]
fn child_inputs_do_not_change_the_parent_working_directory() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("demo");
    let verdict = |command| {
        floor_shell_verdict(
            command,
            Some(temp.path()),
            std::slice::from_ref(&workspace),
            None,
        )
    };
    for command in [
        "cat > notes <<'E'\ncd scratch\nE\nrm -rf demo",
        "sh <<'E'\ncd scratch\nE\nrm -rf demo",
        "true; sh -c 'cd scratch'; rm -rf demo",
        "python3 -c \"import os; os.system('cd scratch')\"; rm -rf demo",
    ] {
        assert_eq!(verdict(command), PROVEN, "{command}");
    }
    assert_eq!(
        verdict("cat() { sh; }; cat <<'E'\nrm -rf demo\nE"),
        UNPROVEN
    );
}

#[test]
fn captured_sink_output_can_become_code() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("demo");
    let cwd = Some(temp.path());
    let roots = std::slice::from_ref(&workspace);
    let text = "cat <<'DATA'\nrm demo\nDATA\n";
    assert_eq!(floor_shell_verdict(text, cwd, roots, None), None);
    for command in [
        format!("value=\"$({text})\""),
        format!("exec > buffer\n{text}"),
    ] {
        assert_eq!(floor_shell_verdict(&command, cwd, roots, None), UNPROVEN);
    }
}

#[test]
fn escaped_python_exec_source_keeps_its_target() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Some(temp.path());
    let verdict = |code: &str| floor_python_verdict(code, cwd, &[temp.path().join("demo")], None);
    for code in [
        "import shutil\nexec(\"shutil.rmtree('demo')\\n\")",
        "import shutil\nexec(\"shutil.rmtree(\\\"demo\\\")\")",
        "import shutil\nexec(r\"shutil.rmtree('demo') # \\d\")",
    ] {
        assert_eq!(verdict(code), PROVEN, "{code}");
    }
    assert_eq!(
        verdict("import shutil\nexec(\"shutil.rmtree('demo') # \\d\")"),
        UNPROVEN
    );
}

#[test]
fn redirected_cd_into_spaced_workspace_stays_on_hard_floor() {
    let temp = tempfile::tempdir().unwrap();
    let spaced_ws = temp.path().join("my workspace");
    std::fs::create_dir_all(&spaced_ws).unwrap();
    let root = std::fs::canonicalize(&spaced_ws).unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let escaped_ws = spaced_ws.display().to_string().replace(' ', "\\ ");
    for cd_cmd in [
        format!(r#"cd "{}" 2>/dev/null && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd "{}" 2>/dev/"null" && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd "{}" >/dev/null && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd "{}">/dev/null && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd >\foo "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#">/dev/"null" cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(
            r#"cd >/dev/null< /dev/null "{}" && rm -rf ."#,
            spaced_ws.display()
        ),
        format!(
            r#">/dev/null< /dev/null cd "{}" && rm -rf ."#,
            spaced_ws.display()
        ),
        format!(
            r#"cd 2>&1< /dev/null "{}" && rm -rf ."#,
            spaced_ws.display()
        ),
        format!(r#"cd {escaped_ws} >/dev/null && rm -rf ."#),
        format!(r#"cd >! "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"> /dev/null cd >! "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"builtin cd >>! "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"\builtin cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"X="1" cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"FOO='a b' cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#">! cd >!"foo" "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"( cd "{}" >/dev/null && rm -rf . )"#, spaced_ws.display()),
        format!(r#"(2>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
        format!(r#"(&>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
        format!(r#"(>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
        format!(
            r#"{{ cd "{}" >/dev/null && rm -rf .; }}"#,
            spaced_ws.display()
        ),
        format!(r#"if cd "{}"; then rm -rf .; fi"#, spaced_ws.display()),
        format!(
            r#"while cd "{}"; do rm -rf .; break; done"#,
            spaced_ws.display()
        ),
        format!(
            r#"until ! cd "{}"; do rm -rf .; break; done"#,
            spaced_ws.display()
        ),
        format!(r#"eval cd '"{}"'; rm -rf ."#, spaced_ws.display()),
        format!(r#"eval -- cd '"{}"'; rm -rf ."#, spaced_ws.display()),
        format!(r#"eval 'cd "{}"'; rm -rf ."#, spaced_ws.display()),
        format!(
            r#"eval 'cd "{}" # comment' && rm -rf ."#,
            spaced_ws.display()
        ),
        format!(
            "eval 'cd \"{}\" <<EOF\nEOF' && rm -rf .",
            spaced_ws.display()
        ),
        format!(
            r#"command eval X=1 cd '"{}"'; rm -rf ."#,
            spaced_ws.display()
        ),
        format!(r#"command -p cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"command -- cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"command -p -- cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"builtin -- cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"time cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"time ! cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"time -p cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"time -- cd "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd -Pe "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"cd -q "{}" && rm -rf ."#, spaced_ws.display()),
        format!(r#"pushd -P "{}" && rm -rf ."#, spaced_ws.display()),
        format!(
            r#"command >/dev/null -p cd "{}" && rm -rf ."#,
            spaced_ws.display()
        ),
    ] {
        assert_eq!(
            floor_shell_verdict(&cd_cmd, Some(&outside), std::slice::from_ref(&root), None),
            PROVEN,
            "redirected cd to spaced workspace must stay on hard floor: {cd_cmd}"
        );
    }
    // Adjacent redirects must not merge so `cd >/dev/null< /tmp` still goes to $HOME.
    let home_ws = temp.path().join("home-with-ws");
    let nested_ws = home_ws.join("ws");
    std::fs::create_dir_all(&nested_ws).unwrap();
    let nested_root = std::fs::canonicalize(&nested_ws).unwrap();
    for home_cd in [
        "cd >/dev/null< /tmp && rm -rf .",
        "cd 2>&1< /tmp && rm -rf .",
        "eval 'cd $HOME' && rm -rf ws",
        "eval 'cd \"${HOME}/ws\"' && rm -rf .",
    ] {
        assert_eq!(
            floor_shell_verdict(
                home_cd,
                Some(&outside),
                std::slice::from_ref(&nested_root),
                Some(&home_ws),
            ),
            PROVEN,
            "chained redirect must still send bare cd to home: {home_cd}"
        );
    }
    // Quoted assignment-like or compound-like words are literal command names.
    // The first command fails, so `rm -rf .` still deletes the workspace.
    for bad_head in [
        "'X=1' cd /tmp; rm -rf .",
        "'(cd' /tmp; rm -rf .",
        "'{cd' /tmp; rm -rf .",
        r"'\cd' /tmp; rm -rf .",
        "('' cd /tmp; rm -rf .)",
        r#"("" cd /tmp; rm -rf .)"#,
        "{2>/dev/null cd /tmp; rm -rf .; }",
        "'if' cd /tmp; rm -rf .",
        "'while' cd /tmp; rm -rf .",
        "command -v cd /tmp; rm -rf .",
        "command -V cd /tmp; rm -rf .",
        "command -pv cd /tmp; rm -rf .",
        "command -x cd /tmp; rm -rf .",
        "command --invalid cd /tmp; rm -rf .",
        "builtin -p cd /tmp; rm -rf .",
        "builtin -x cd /tmp; rm -rf .",
        "cd -x /tmp; rm -rf .",
        "cd --invalid /tmp; rm -rf .",
        "cd /tmp -L; rm -rf .",
        "cd /tmp --; rm -rf .",
        "cd -e /tmp; rm -rf .",
        "cd -q /tmp; rm -rf .",
        "cd -e -q /tmp; rm -rf .",
        "pushd -n /tmp; rm -rf .",
        "pushd -P /tmp; rm -rf .",
        "command X=1 cd /tmp; rm -rf .",
        "builtin X=1 cd /tmp; rm -rf .",
        "command time cd /tmp; rm -rf .",
        "time -p cd /tmp; rm -rf .",
        "time -- cd /tmp; rm -rf .",
        "time '-p' cd /tmp; rm -rf .",
        "time '--' cd /tmp; rm -rf .",
        "time >/dev/null -p cd /tmp; rm -rf .",
        "time -p -p cd /tmp; rm -rf .",
        "X=1 if cd /tmp; rm -rf .",
        ">/dev/null if cd /tmp; rm -rf .",
        "X=1 while cd /tmp; rm -rf .",
        ">/dev/null until cd /tmp; rm -rf .",
        "X=1 time cd /tmp; rm -rf .",
        ">/dev/null time cd /tmp; rm -rf .",
        ">/dev/null (cd /tmp); rm -rf .",
        r#"eval cd "/tmp;cd -"; rm -rf ."#,
        r#"eval cd "/tmp /x"; rm -rf ."#,
        r"eval cd /tmp\ /x; rm -rf .",
        r#"eval "cd /tmp; cd -"; rm -rf ."#,
        "eval -x cd /tmp; rm -rf .",
        "eval '(cd /tmp)'; rm -rf .",
        "eval '! (cd /tmp)'; rm -rf .",
        "eval 'time (cd /tmp)'; rm -rf .",
        "eval 'if cd /tmp'; rm -rf .",
        "eval '{ cd /tmp'; rm -rf .",
        "eval 'cd /tmp)'; rm -rf .",
        "eval 'cd /tmp &&'; rm -rf .",
        "eval 'cd /tmp ; ;'; rm -rf .",
        r"eval cd $'/tmp\x3b\x63\x64\x20-'; rm -rf .",
        r#"X=';cd -'; eval cd /tmp"$X"; rm -rf ."#,
        "eval 'cd /tmp &'; rm -rf .",
        "eval 'cd `pwd`' && rm -rf .",
        "eval 'cd /tmp/x*' && rm -rf .",
        "eval 'cd /tmp >'; rm -rf .",
        "eval 'cd /tmp <'; rm -rf .",
        "eval 'cd /tmp > <'; rm -rf .",
        "(cd /tmp && true); rm -rf .",
        "(true; cd /tmp; true); rm -rf .",
        "if false; then cd /tmp; fi; rm -rf .",
        "if false; then true; cd /tmp; fi; rm -rf .",
        "false && { true; cd /tmp; }; rm -rf .",
        "{ true; cd /tmp; } | cat; rm -rf .",
        "f() { true; cd /tmp; }; rm -rf .",
        "sh -c 'pushd /tmp; rm -rf .'",
        "sh -c 'builtin cd /tmp; rm -rf .'",
        "sh -c 'time cd /tmp; rm -rf .'",
        "cd /tmp | rm -rf .",
        "cd /tmp & rm -rf .",
        "cd /nonexistent || rm -rf .",
        "false && cd /tmp; rm -rf .",
    ] {
        assert_eq!(
            floor_shell_verdict(
                bad_head,
                Some(&spaced_ws),
                std::slice::from_ref(&root),
                None
            ),
            PROVEN,
            "quoted non-cd word must not move floor cwd: {bad_head}"
        );
    }
    // Plain `eval cd` and `&&`-chained `cd` move cwd reliably for later
    // commands in the same `&&` chain and must not false-block.
    for safe_move in [
        "eval cd /tmp/build && rm -rf .",
        "mkdir -p /tmp/build && cd /tmp/build && rm -rf .",
    ] {
        assert_eq!(
            floor_shell_verdict(
                safe_move,
                Some(&spaced_ws),
                std::slice::from_ref(&root),
                None
            ),
            None,
            "guaranteed cd in && chain must not trigger workspace catastrophe: {safe_move}"
        );
    }
    // `cd >!"..."` has its target glued to the redirect in both zsh and bash,
    // so `cd` goes home rather than entering the redirected path.
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let glued_bang = format!(r#"cd >!"{}" && rm -rf ."#, spaced_ws.display());
    assert_eq!(
        floor_shell_verdict(
            &glued_bang,
            Some(&outside),
            std::slice::from_ref(&root),
            Some(&home)
        ),
        None,
    );
}
