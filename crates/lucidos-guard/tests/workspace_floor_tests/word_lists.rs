//! Verdicts for braces, loops and names the guard cannot read.

use super::{create_workspace, PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{floor_shell_concern, floor_shell_verdict, Catastrophe};
use std::path::{Path, PathBuf};

/// A home folder whose `workspaces` holds the registered `ws1` and
/// `my-workspace`, beside ordinary folders.
pub(super) struct Home {
    dir: tempfile::TempDir,
    roots: Vec<PathBuf>,
}

impl Home {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = dir.path().join("workspaces");
        let roots = ["ws1", "my-workspace"]
            .map(|name| create_workspace(&workspaces, name))
            .map(|root| root.canonicalize().unwrap())
            .to_vec();
        for folder in ["workspaces/empty", "project/build", "project/empty"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        Self { dir, roots }
    }

    pub(super) fn at(&self, folder: &str) -> PathBuf {
        self.dir.path().join(folder)
    }

    pub(super) fn verdict(&self, command: &str, cwd: &Path) -> Option<Catastrophe> {
        floor_shell_verdict(command, Some(cwd), &self.roots, Some(self.dir.path()))
    }

    pub(super) fn assert_all(
        &self,
        folder: &str,
        expected: Option<Catastrophe>,
        commands: &[&str],
    ) {
        let cwd = self.at(folder);
        let wrong: Vec<_> = commands
            .iter()
            .map(|command| (command, self.verdict(command, &cwd)))
            .filter(|(_, verdict)| *verdict != expected)
            .collect();
        assert!(wrong.is_empty(), "expected {expected:?}: {wrong:#?}");
    }
}

/// `{x0,x1,…}` with `count` names, then `more` items.
fn long_list(count: usize, more: &str) -> String {
    let names: Vec<_> = (0..count).map(|n| format!("x{n}")).collect();
    format!("{{{}{more}}}", names.join(","))
}

#[test]
fn a_brace_form_is_refused_like_its_spelled_out_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "rm -rf ~/workspaces/{ws1,old}",
            "rm -rf ~/workspaces/{old,ws1}/",
            "rm -rf ~/workspaces/{old,ws1}>/dev/null",
            "(rm -rf ~/workspaces/{old,ws1})",
            "rm -rf ~/{x,workspaces/{old,ws1}}",
            "rm -rf ~/{downloads,workspaces}",
            "rm -rf \"$HOME\"/workspaces/{ws1,old}",
            "rm -rf $HOME/workspaces/{ws1,old}",
            "rm -rf ~/workspaces/\"my\"{-workspace,x}",
            "rm -rf ~/workspaces/{\"my-workspace\",'x'}",
            "rm -rf ~/workspaces/{my-workspace,}/data/..",
            "rm -rf ~/workspaces/ws{1,2}",
            "rm -rf ~/workspaces/{w*,x}",
            "rm -rf ~/workspaces/ws1/{*,.git}",
            "trash ~/workspaces/{ws1,old}",
            "mv ~/workspaces/{ws1,old} /tmp/elsewhere",
            "mv ~/workspaces/ws1{,-old}",
            "find ~/workspaces/{ws1,old} -delete",
            "find ~/workspaces/{ws1,old} | xargs rm -rf",
            "echo ~/workspaces/{ws1,old} | xargs rm -rf",
            "printf '%s\\n' ~/workspaces/{ws1,old} | xargs rm -rf",
            "rsync -a --delete empty/ ~/workspaces/{old,ws1}/",
            "rsync -a --delete ~/workspaces/{empty,ws1}/",
            "rsync -a --remove-source-files ~/workspaces/{ws1,old}/ /srv/backup/",
            "bash -c 'rm -rf ~/workspaces/{ws1,old}'",
            "W=ws1; rm -rf ~/workspaces/{$W,old}",
        ],
    );
    home.assert_all("workspaces", PROVEN, &["cd empty && rm -rf ../{ws1,x}"]);
}

#[test]
fn braces_around_the_command_word_are_spelled_out() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "{rm,-rf} ~/workspaces/ws1",
            "{rm,-r,-f} ~/workspaces/ws1",
            "{,rm,\"-rf\"} ~/workspaces/ws1",
            "{rm,-rf,~/workspaces/ws1}",
            "({rm,-rf} ~/workspaces/ws1)",
            "(({rm,-rf} ~/workspaces/ws1); ls)",
            "true && {rm,-rf} ~/workspaces/{ws1,old}",
            "if true; then {rm,-rf} ~/workspaces/ws1; fi",
            "{,rm} -rf ~/workspaces/ws1",
            "{sudo,rm} -rf ~/workspaces/ws1",
            "sudo {rm,-rf} ~/workspaces/ws1",
            "{mv,~/workspaces/ws1,/tmp/elsewhere}",
            "{r,}m -rf ~/workspaces/ws1",
            "bash -c '{rm,-rf} ~/workspaces/ws1'",
            "for w in ws1 old; do {rm,-rf} ~/workspaces/$w; done",
            "echo ~/workspaces/ws1 | xargs {rm,-rf}",
            "echo ~/workspaces/ws1 | {xargs,rm,-rf}",
            "echo ~/workspaces/ws1 | ({xargs,rm,-rf})",
            "echo ~/workspaces/ws1 | xargs sh -c '{rm,-rf} \"$@\"' _",
            "{echo,~/workspaces/ws1} | xargs rm -rf",
            "find ~/workspaces/ws1 -exec {rm,-rf} {} +",
            "{find,~/workspaces/ws1,-delete}",
            "{rsync,-a,--delete} empty/ ~/workspaces/ws1/",
        ],
    );
    home.assert_all("project", UNPROVEN, &["{rm,-rf} ~/workspaces/$w"]);
    home.assert_all(
        "project",
        None,
        &[
            "'{rm,-rf}' ~/workspaces/ws1",
            "\"{rm,-rf}\" ~/workspaces/ws1",
            "\\{rm,-rf\\} ~/workspaces/ws1",
            "echo ~/workspaces/ws1 | xargs '{rm,-rf}'",
            "{rm,-rf} build",
            "({rm,-rf} build)",
            "{echo,rm} -rf ~/workspaces/ws1",
            "ls | xargs {rm,-rf}",
            "{ ls; }",
        ],
    );
}

#[test]
fn a_loop_is_refused_like_its_spelled_out_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "for w in ws1 old; do rm -rf ~/workspaces/$w; done",
            "for w in old ws1; do rm -rf ~/workspaces/$w; done",
            "for w in old ws1 x; do rm -rf \"$HOME/workspaces/${w}\"; done",
            "for w in old ws1\ndo\n  echo $w\n  rm -rf ~/workspaces/$w\ndone",
            "for w in {ws1,old}; do rm -rf ~/workspaces/$w; done",
            "for w in ws{1,2}; do rm -rf ~/workspaces/$w; done",
            "for w in ~/workspaces/*; do rm -rf \"$w\"; done",
            "for w in ~/workspaces/{ws1,old}; do rm -rf $w; done",
            "for w in ws1 old; do mv ~/workspaces/$w /tmp/elsewhere; done",
            "for s in {-old,\"\"}; do rm -rf ~/workspaces/ws1$s; done",
            "for w in ws1 old; do rsync -a --delete empty/ ~/workspaces/$w/; done",
            "for w in ws1 old; do echo ~/workspaces/$w | xargs rm -rf; done",
            "for w in ws1 old; do D=~/workspaces/$w; rm -rf $D; done",
            "for w in ws1 old; do echo done; rm -rf ~/workspaces/$w; done",
            "for a in x w; do for b in y s1; do rm -rf ~/workspaces/$a$b; done; done",
            "true && for w in ws1 old; do rm -rf ~/workspaces/$w; done",
            "(for w in ws1 old; do rm -rf ~/workspaces/$w; done)",
            "bash -c 'for w in ws1 old; do rm -rf ~/workspaces/$w; done'",
            "LIST='ws1 old'; for w in $LIST; do rm -rf ~/workspaces/$w; done",
            "LIST=(old ws1); for w in \"${LIST[@]}\"; do rm -rf ~/workspaces/$w; done",
            "N='old ws1'; L=($N); for w in \"${L[@]}\"; do rm -rf ~/workspaces/$w; done",
            "for w in old workspaces; do rm -rf $w; cd ..; done",
            "for w in old ws1; do echo $w; done; rm -rf ~/workspaces/$w",
            "for w in old ws1; do if true; then rm -rf ~/workspaces/$w; fi; done",
        ],
    );
}

#[test]
fn a_loop_runs_to_its_own_done() {
    let home = Home::new();
    let inside = [
        "case $w in\nx) for f in 1 2; do ls; done;;\nesac",
        "case $w in\ndone) ls;;\nesac",
        "case $w in\n(done) ls;;\nesac",
        "case $w in\nfor) ls;;\nif | x) ls;;\nesac",
        "S=(done failed)",
        "S=(\ndone\nfailed\n)",
        "S=(for x)",
        "[[ $s =~ ^(done|failed)$ ]]",
        "[[ $s =~ ^(failed|done)$ ]]",
        "((done))",
        "for ((i=0;i<3;i++)); do ls; done",
        "echo ${x:-(}",
        "while read f; do ls; done<list",
    ]
    .map(|step| format!("for w in ws1 old; do {step}; rm -rf ~/workspaces/$w; done"));
    let inside: Vec<&str> = inside.iter().map(String::as_str).collect();
    home.assert_all("project", PROVEN, &inside);
    let after = [
        "case $w in ws1) echo skip;; esac; done",
        "case $w in esac; done",
        "echo for if; done",
        "(( case += 1 )); done",
        "case $w in for) ls;; x|if) ls;; esac; done",
        "f() { ls; }; if f; then if f; then ls; fi fi; done>log",
    ]
    .map(|body| format!("for w in ws1 old; do {body}; rm -rf ~/workspaces/$w"));
    let after: Vec<&str> = after.iter().map(String::as_str).collect();
    home.assert_all("project", None, &after);
    home.assert_all(
        "project",
        PROVEN,
        &[
            "for w in ws1 old; do (rm -rf ~/workspaces/$w) done",
            "for w in ws1 old; do if true; then (rm -rf ~/workspaces/$w) fi done",
            "for v in a b; do for w in ws1 old; do (rm -rf ~/workspaces/$w) done done",
            "for v in ws1 old; do for w in a b; do (rm -rf ~/workspaces/$v) done done",
            "for v in ws1 old; do if ls; then for w in a b; do (rm -rf ~/workspaces/$v) done fi done",
            "for w in ws1 old; do ls; (ls) done; rm -rf ~/workspaces/ws1",
        ],
    );
    home.assert_all(
        "project",
        None,
        &["for w in ws1 old; do (ls) done; rm -rf ~/workspaces/$w"],
    );
}

#[test]
fn a_loop_that_ends_after_a_command_closes_one_part() {
    let home = Home::new();
    home.assert_all(
        "workspaces",
        PROVEN,
        &[
            "if false; then for w in a b; do (ls) done; cd /srv; fi; rm -rf ws1",
            "if false; then for w in a b c; do for v in a b; do (ls) done done; cd /srv; fi; rm -rf ws1",
            "((for w in a b; do cd empty; (ls) done); cd /srv); rm -rf ws1",
        ],
    );
}

#[test]
fn a_keyword_after_a_subshell_starts_a_command_of_its_own() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "(for w in old x ws1; do rm -rf $w; cd ~/workspaces; (ls) done)",
            "(for w in old x ws1; do rm -rf $w; cd ~/workspaces; if ls; then (ls) fi done)",
            "if (ls) then rm -rf ~/workspaces/ws1; fi",
            "if ls; then (ls) else rm -rf ~/workspaces/ws1; fi",
            "while (ls) do rm -rf ~/workspaces/ws1; done",
            "for w in ws1; do (echo ~/workspaces/$w) done | xargs rm -rf",
            "if ls; then (echo ~/workspaces/ws1) fi | xargs rm -rf",
            "f() { (ls) }; rm -rf ~/workspaces/ws1",
            "f() { (rm -rf ~/workspaces/ws1) }; f",
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "for d in a b; do (cd $d && make) done; rm -rf build",
            "if (ls) then rm -rf build; fi",
            "echo done; (echo fi) ; rm -rf build",
        ],
    );
}

#[test]
fn a_loop_carries_its_folder_into_the_next_round() {
    let home = Home::new();
    home.assert_all(
        "project/build",
        PROVEN,
        &[
            "for w in old tmp workspaces; do rm -rf $w; cd ..; done",
            "for w in old tmp workspaces; do rm -rf $w; cd .. || exit; done",
            "for w in old tmp workspaces; do (cd /srv && ls); rm -rf $w; cd ..; done",
            "for w in old tmp workspaces; do (cd /srv); rm -rf $w; cd ..; done",
            "for w in old tmp workspaces; do cd /srv | cat; rm -rf $w; cd ..; done",
            "for i in 1 2; do true; cd ..; done; rm -rf workspaces",
            "(for i in 1 2; do cd ..; done; rm -rf workspaces)",
            "for i in 1 2; do for j in 1; do cd ..; done; done; rm -rf workspaces",
        ],
    );
    home.assert_all(
        "workspaces",
        PROVEN,
        &[
            "for w in ws1 old; do (cd /srv && ls); rm -rf $w; done",
            "for w in ws1 old x; do cd empty || true; cd ..; rm -rf $w; done",
        ],
    );
}

#[test]
fn a_loop_whose_folder_is_unsure_asks() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "for w in old ws1; do rm -rf $w; cd ~/workspaces || cd /tmp; done",
            "for w in old ws1; do rm -rf $w; cd ~/workspaces; cd missing; done",
            "for w in old ws1; do rm -rf $w; if true; then cd ~/workspaces; else cd /srv; fi; done",
            "for d in a b; do cd $d; rm -rf *; cd ..; done",
            "for d in a b; do if [ -d $d ]; then cd $d; rm -rf *; cd ..; fi; done",
            "for d in a b; do mkdir -p $d && cd $d; rm -rf *; cd ..; done",
        ],
    );
    let kept = [
        "if false; then cd /srv || exit; else ls; fi",
        "if false; then cd /srv || exit; fi>log",
        "while read f; do cd /srv || exit; done<list",
        "while read f; do cd /srv || break; done",
        "for i in 1 2; do cd /srv || break; done",
        "(cd /srv || exit; ls)",
        "true && (cd /srv && ls) && true",
        "{ cd /srv || exit; ls; } | cat",
        "case $w in\nold)\ncd /srv || exit;;\nesac",
        "(case $w in\nold)\ncd /srv || exit;;\nesac)",
        "case $w in\ndone) ls;;\nesac",
        "case $w in\nx)\ncd /srv || exit;;\nfi)\nls;;\nesac",
        "if false; then echo check if ok; cd /srv || exit; fi",
        "ls | cd /srv || exit",
        "cd /srv || exit & ls",
        "cd /srv || exit | cat",
        "! cd /srv || exit",
        "true || cd /srv || exit",
    ]
    .map(|step| {
        format!("for w in old ws1; do {step}; rm -rf $w; cd ~/workspaces; cd missing; done")
    });
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    home.assert_all("project", UNPROVEN, &kept);
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "for w in old ws1; do rm -rf $w; cd ~/workspaces || cd /tmp || exit; done",
            "for w in old ws1; do rm -rf $w; if true; then cd ~/workspaces; else cd /srv || exit; fi; done",
            "for w in old ws1; do rm -rf $w; cd ~/workspaces && cd missing; done",
            "for w in old ws1; do rm -rf $w; ls || cd ~/workspaces && cd missing; done",
            "for w in old ws1; do rm -rf $w; cd ~/workspaces; cd missing || continue; done",
            "for w in old ws1; do rm -rf $w; cd ~/workspaces; cd /srv || exit; (ls) done",
            "for v in old ws1; do rm -rf $v; for w in a b; do cd ~/workspaces; cd /srv || exit; (ls) done done",
            "for w in old ws1; do if false; then cd /srv || exit; else rm -rf $w; fi; cd ~/workspaces; cd missing; done",
            "for w in old ws1; do if false; then cd /srv || exit; elif true; then rm -rf $w; fi; cd ~/workspaces; cd missing; done",
            "for w in old ws1; do case $w in\nold)\ncd /srv || exit;;\nws1)\nrm -rf $w;;\nesac; cd ~/workspaces; cd missing; done",
        ],
    );
    home.assert_all(
        "project/build",
        UNPROVEN,
        &["for i in 1 2 3; do cd .. || break; done; rm -rf workspaces"],
    );
    let folder = home.at("");
    let command = "for w in old x ws1; do rm -rf $w; cd workspaces; done";
    assert_eq!(home.verdict(command, &folder), UNPROVEN);
}

#[test]
fn a_loop_that_walks_through_folders_stays_clear() {
    let home = Home::new();
    home.assert_all(
        "project",
        None,
        &[
            "for d in api web; do cd $d; npm test; cd ..; done",
            "for d in a b c; do cd $d; rm -rf node_modules; cd ..; done",
            "for d in a b c; do cd $d; make; cd ..; done; cd dist && make",
            "for d in a b c d e f g h i; do (cd $d && npm test); done",
            "for n in 1 2 3 4 5 6 7 8 9; do cd ..; done",
            "for d in a b c; do for e in x y z; do cd $d/$e; make; cd ..; done; done",
            "for d in a b; do cd $d || continue; rm -rf *; cd ..; done",
            "for d in a b; do cd $d && rm -rf \"$x\" && cd ..; done",
            "for d in a b c; do (cd $d && rm -rf *); done",
            "for d in a b; do if [ -d $d ]; then cd $d || continue; rm -rf node_modules; cd ..; fi; done",
        ],
    );
}

#[test]
fn a_delete_after_a_case_pattern_is_refused() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "case $x in a) rm -rf ~/workspaces/ws1;; esac",
            "case $x in (a) rm -rf ~/workspaces/ws1;; esac",
            "case $x in a|b) rm -rf ~/workspaces/ws1;; esac",
            "case $x in (a|b) rm -rf ~/workspaces/ws1;; esac",
            "case $x in a) ls;; b) rm -rf ~/workspaces/ws1;; esac",
            "case $x in a) ls;; (b) rm -rf ~/workspaces/ws1;; esac",
            "case $x in a) ls;& b) rm -rf ~/workspaces/ws1;; esac",
            "case $x in\na) rm -rf ~/workspaces/ws1;;\nesac",
            "case $x in\n  a)\n    ls\n    ;;\n  (b) rm -rf ~/workspaces/ws1 ;;\nesac",
            "case $x in \"a b\") rm -rf ~/workspaces/ws1;; esac",
            "case $x in done) rm -rf ~/workspaces/ws1;; esac",
            "case $x in @(a|b)) rm -rf ~/workspaces/ws1;; esac",
            "case $x in a) case $y in b) rm -rf ~/workspaces/ws1;; esac;; esac",
            "case $x in a) (rm -rf ~/workspaces/ws1);; esac",
            "case $x in a) { rm -rf ~/workspaces/ws1; };; esac",
            "case $x in a) bash -c 'rm -rf ~/workspaces/ws1';; esac",
            "case $x in a) for w in old ws1; do rm -rf ~/workspaces/$w; done;; esac",
            "case $x in a) echo ~/workspaces/ws1 | xargs rm -rf;; esac",
            "case $x in a) echo ~/workspaces/ws1;; b) ls;; esac | xargs rm -rf",
            "case $x in a) cd ~/workspaces; rm -rf ws1;; esac",
            "(case $x in a) rm -rf ~/workspaces/ws1;; esac)",
            "P=~/workspaces; case $x in a) P+=/ws1; rm -rf $P;; esac",
        ],
    );
    home.assert_all(
        "workspaces",
        PROVEN,
        &[
            "case $x in a) cd /srv;; esac; rm -rf ws1",
            "case $x in\na)\ncd /srv\n;;\nesac\nrm -rf ws1",
            "case $x in\na) cd /srv;;\nesac\nrm -rf ws1",
            "(case $x in a) cd /srv;; esac; rm -rf ws1)",
            "(case $x in\na)\ncd /srv;;\nesac\nrm -rf ws1)",
        ],
    );
}

#[test]
fn a_called_function_is_refused_like_its_body() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "f() { rm -rf ~/workspaces/ws1; }; f",
            "f(){ rm -rf ~/workspaces/ws1; }; f",
            "f () { rm -rf ~/workspaces/ws1; }; f",
            "f() ( rm -rf ~/workspaces/ws1 ); f",
            "f() (rm -rf ~/workspaces/ws1); f",
            "f()\n{\n  rm -rf ~/workspaces/ws1\n}\nf",
            "function f { rm -rf ~/workspaces/ws1; }; f",
            "function f() { rm -rf ~/workspaces/ws1; }; f",
            "() { rm -rf ~/workspaces/ws1; }",
            "my-clean() { rm -rf ~/workspaces/ws1; }; my-clean now",
            "f() { bash -c 'rm -rf ~/workspaces/ws1'; }; f",
            "f() { for w in old ws1; do rm -rf ~/workspaces/$w; done; }; f",
            "f() { case $1 in a) rm -rf ~/workspaces/ws1;; esac; }; f a",
            "f() { case $1 in (a) ls;; (b) rm -rf ~/workspaces/ws1;; esac; }; f b",
            "case $x in a) f() { rm -rf ~/workspaces/ws1; }; f;; esac",
            "f() { rm -rf ~/workspaces/ws1; }; (f)",
            "f() { rm -rf ~/workspaces/ws1; }; ls && f",
            "f() { rm -rf ~/workspaces/ws1; }; if ls; then f; fi",
            "f() { rm -rf ~/workspaces/ws1; }; case $x in a) f;; esac",
            "f() { rm -rf ~/workspaces/ws1; }; x=$(f)",
            "f() { rm -rf ~/workspaces/ws1; }; g() { f; }; g",
            "g() { f() { rm -rf ~/workspaces/ws1; }; }; g; f",
            "bash -c 'f() { rm -rf ~/workspaces/ws1; }; f'",
            "f() { rm -rf \"$W\"; }; W=~/workspaces/ws1; f",
            "f() { rm -rf ws1; }; cd ~/workspaces; f",
            "go() { cd ~/workspaces; }; go; rm -rf ws1",
            "if ls; then f() { rm -rf ~/workspaces/ws1; }; else f() { ls; }; fi; f",
            "f() { local dir=build; ls; }; dir=~/workspaces/ws1; f; rm -rf \"$dir\"",
            "f() { dir=build; ls; }; dir=~/workspaces/ws1; (f); rm -rf \"$dir\"",
        ],
    );
    home.assert_all(
        "project/build",
        PROVEN,
        &["up() { cd ..; }; for i in 1 2; do up; done; rm -rf workspaces"],
    );
}

#[test]
fn patterns_and_functions_that_spare_the_workspaces_stay_clear() {
    let home = Home::new();
    let calls = |line: &str| line.repeat(12);
    let log = format!("log() {{ echo \"$1\"; }}\n{}", calls("log hi\n"));
    let build_and_stay = format!(
        "build() {{ cd \"$ROOT/$1\"; make; }}\n{}",
        calls("build a\n")
    );
    let build_and_return = format!("build() {{ cd $1; make; cd ..; }}\n{}", calls("build a\n"));
    home.assert_all(
        "project",
        None,
        &[
            "f() { rm -rf ~/workspaces/ws1; }",
            "function f { rm -rf ~/workspaces/ws1; }",
            "f() { rm -rf ~/workspaces/ws1; }; g() { f; }",
            "f() { rm -rf ~/workspaces/ws1; }; g() { ls $(f); }",
            "f() { ls; f; }; f",
            "f() { g; }; g() { f; }; f",
            "while [ $# -gt 0 ]; do case $1 in -v|--verbose) V=1; shift;; --out) OUT=$2; shift 2;; *) break;; esac; done",
            "cleanup() { rm -rf build/tmp; }; make; cleanup",
            "clean() { rm -rf \"$1\"; }; clean build",
            "case $x in clean) rm -rf build;; *) make;; esac",
            "L=(); rm -rf build",
            "L=(); L+=(); rm -rf build",
            "case $x in a) echo rm -rf ~/workspaces/ws1;; esac",
            "case $x in rm) ls ~/workspaces/ws1;; esac",
            "f() { rm -rf ~/workspaces/ws1; }; case $x in f) ls;; esac",
            &log,
            &build_and_stay,
            &build_and_return,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            "clean() { rm -rf ./*; }; cd /tmp/build && clean",
            "clean() { rm -rf ./*; }\nmain() {\n  cd /tmp/build\n  clean\n}\nmain",
            "clean() { rm -rf ./*; }\nmain() {\n  cd /tmp/build && clean\n}\nmain",
        ],
    );
}

#[test]
fn a_command_that_changes_folder_often_stays_clear() {
    let home = Home::new();
    let in_subshell = "t() { (cd crates/app && npx vitest run \"$1\"); }; ";
    let in_chain = "t() { ls && (cd crates/app && npx vitest run \"$1\") && ls; }; ";
    let in_pipe = "t() { ls | (cd crates/app && npx vitest run \"$1\"); }; ";
    let calls = "t a; t b; t c; t d; t e; t f; t g; t h";
    let and_back = "build() { cd src && make; cd ..; }; ";
    let branches = "case $1 in api) cd api && npm test;; web) cd web && npm test;; \
                    cli) cd cli && cargo test;; docs) cd docs && make;; esac";
    let subshells =
        "(cd a && make); (cd b && make); (cd c && make); (cd d && make); (cd e && make)";
    let many: String = (0..40).map(|n| format!("(cd d{n} && make); ")).collect();
    home.assert_all(
        "project",
        None,
        &[
            &format!("{in_subshell}{calls}"),
            &format!("{in_subshell}{calls}; rm -rf build"),
            &format!("{in_chain}{calls}; rm -rf build"),
            &format!("{in_pipe}{calls}; rm -rf build"),
            &format!("{in_subshell}for f in a b c d e f g h; do t $f; done"),
            &format!("{in_subshell}for f in a b c d e f g h; do t $f; done; rm -rf build"),
            &format!("{and_back}for d in api web cli; do cd $d; build; cd ..; done"),
            &format!("{and_back}{}", "build; ".repeat(12)),
            branches,
            &format!("{branches}; rm -rf build"),
            subshells,
            &many,
            &format!("{many}rm -rf /srv/build ~/project/build"),
        ],
    );
}

#[test]
fn a_relative_delete_after_too_many_folders_asks() {
    let home = Home::new();
    let many: String = (0..40).map(|n| format!("(cd d{n} && make); ")).collect();
    let in_function: String = (0..40).map(|n| format!("cd d{n} || true; ")).collect();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            &format!("{many}rm -rf build"),
            &format!("f() {{ {in_function}}}; f; rm -rf build"),
            &format!("{many}bash -c 'rm -rf build'"),
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            &format!("{many}rm -rf ~/workspaces/ws1"),
            &format!("{many}cd ~/workspaces; rm -rf ws1"),
            "t() { (cd ~/workspaces && rm -rf ws1); }; t",
            "t() { (cd /srv && ls); cd ~/workspaces; }; t; rm -rf ws1",
            "t() ( cd ~/workspaces; rm -rf ws1 ); t",
        ],
    );
}

#[test]
fn a_called_function_keeps_each_folder_its_delete_may_run_in() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "clean() { ls | (cd workspaces && rm -rf ws1); }; cd ~; clean",
            "clean() { ls | { cd workspaces; rm -rf ws1; }; }; cd ~; clean",
            "clean() { ls | while read x; do cd workspaces; rm -rf ws1; done; }; cd ~; clean",
            "clean() { ls | cd workspaces; rm -rf ws1; }; cd ~; clean",
            "clean() { rm -rf ws1; }; main() { ls | (cd ~/workspaces && clean); }; cd /srv; main",
            "clean() { false && cd /srv && (ls); rm -rf ws1; }; cd ~/workspaces; clean",
            "clean() { false && cd /srv && (cd a && ls); rm -rf ws1; }; cd ~/workspaces; clean",
            "clean() { false && cd /srv && (cd a; ls); rm -rf ws1; }; cd ~/workspaces; clean",
            "clean() { false && cd /srv && (ls) && ls; rm -rf ws1; }; cd ~/workspaces; clean",
        ],
    );
}

#[test]
fn a_function_read_past_its_limits_asks() {
    let home = Home::new();
    let wide: String = (0..7)
        .map(|n| format!("f{n}() {{ {}}}\n", format!("f{}; ", n + 1).repeat(8)))
        .collect();
    let deep: String = (0..12)
        .map(|n| format!("f{n}() {{ f{}; }}\n", n + 1))
        .collect();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            &format!("{wide}f7() {{ ls; }}\nf0"),
            &format!("{deep}f12() {{ ls; }}\nf0"),
        ],
    );
}

#[test]
fn text_that_a_shell_will_run_is_read() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "eval 'rm -rf ~/workspaces/ws1'",
            "eval \"rm -rf ~/workspaces/ws1\"",
            "eval 'rm -rf' '~/workspaces/ws1'",
            "eval -- 'rm -rf ~/workspaces/ws1'",
            "eval 'ls; rm -rf ~/workspaces/ws1'",
            "eval 'cd ~/workspaces && rm -rf ws1'",
            "command eval 'rm -rf ~/workspaces/ws1'",
            "(eval 'rm -rf ~/workspaces/ws1')",
            "if ls; then eval 'rm -rf ~/workspaces/ws1'; fi",
            "case $x in a) eval 'rm -rf ~/workspaces/ws1';; esac",
            "f() { eval 'rm -rf ~/workspaces/ws1'; }; f",
            "eval 'eval \"rm -rf ~/workspaces/ws1\"'",
            "C='rm -rf ~/workspaces/ws1'; eval \"$C\"",
            "C='rm -rf ~/workspaces/ws1'; eval $C",
            "D=~/workspaces/ws1; eval 'rm -rf \"$D\"'",
            "for w in old ws1; do eval \"rm -rf ~/workspaces/$w\"; done",
            "f() { rm -rf ~/workspaces/ws1; }; eval 'f now'",
            "echo 'rm -rf ~/workspaces/ws1' | sh",
            "echo rm -rf ~/workspaces/ws1 | bash",
            "echo -n 'rm -rf ~/workspaces/ws1' | sh",
            "echo -e 'ls\\nrm -rf ~/workspaces/ws1' | sh",
            "echo 'ls\\nrm -rf ~/workspaces/ws1' | sh",
            "echo 'rm -rf ~/workspaces/ws1' | sudo sh",
            "echo 'rm -rf ~/workspaces/ws1' | bash -s",
            "echo 'rm -rf ~/workspaces/ws1' | bash -s -- a b",
            "echo 'rm -rf ~/workspaces/ws1' | bash -eo pipefail",
            "echo 'rm -rf ~/workspaces/ws1' | bash -",
            "echo 'rm -rf ~/workspaces/ws1' | bash 2>/dev/null",
            "echo 'rm -rf ~/workspaces/ws1' | tee log | sh",
            "echo 'rm -rf ~/workspaces/ws1' | cat | sh",
            "(echo 'rm -rf ~/workspaces/ws1') | sh",
            "echo 'rm -rf ~/workspaces/ws1' | (sh)",
            "C='rm -rf ~/workspaces/ws1'; echo \"$C\" | sh",
            "cd ~/workspaces && echo 'rm -rf ws1' | sh",
            "printf 'rm -rf ~/workspaces/ws1' | sh",
            "printf 'rm -rf ~/workspaces/ws1\\n' | sh",
            "printf 'rm -rf %s\\n' ~/workspaces/ws1 | sh",
            "printf 'rm -rf %s\\n' ~/workspaces/old ~/workspaces/ws1 | sh",
            "printf '%s\\n' 'rm -rf ~/workspaces/ws1' | sh",
            "printf '%s ' rm -rf ~/workspaces/ws1 | sh",
            "printf '%b' 'ls\\nrm -rf ~/workspaces/ws1' | sh",
            "echo 'rm -rf ~/workspaces/ws1' | bash /dev/stdin",
            "echo 'rm -rf ~/workspaces/ws1' | env -i bash -x",
            "echo 'rm -rf ~/workspaces/ws1' |& sh",
            "bash -s <<< 'rm -rf ~/workspaces/ws1'",
            "bash <<< 'rm -rf ~/workspaces/ws1'",
            "bash <<<'rm -rf ~/workspaces/ws1'",
            "C='rm -rf ~/workspaces/ws1'; bash <<< \"$C\"",
            "cat <<< 'rm -rf ~/workspaces/ws1' | sh",
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "printf '%q\\n' 'rm -rf ~/workspaces/ws1' | sh",
            "eval \"rm -rf ~/workspaces/$w\"",
        ],
    );
}

#[test]
fn a_trap_refuses_at_the_end_and_asks_before() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "trap 'rm -rf ~/workspaces/ws1' EXIT",
            "trap -- 'rm -rf ~/workspaces/ws1' EXIT INT",
            "trap \"rm -rf ~/workspaces/ws1\" EXIT; make",
            "D=~/workspaces/ws1; trap \"rm -rf $D\" EXIT",
            "trap 'rm -rf \"$D\"' EXIT; D=~/workspaces/ws1",
            "trap 'rm -rf ws1' EXIT; cd ~/workspaces",
            "bash -c \"trap 'rm -rf ~/workspaces/ws1' EXIT; make\"",
            "cleanup() { rm -rf ws1; }; trap cleanup EXIT; cd ~/workspaces",
            "trap cleanup EXIT; cleanup() { rm -rf ~/workspaces/ws1; }",
            "setup() { trap 'rm -rf ws1' EXIT; }; setup; cd ~/workspaces",
            "trap 'eval \"rm -rf ~/workspaces/ws1\"' EXIT",
            "case $x in a) trap 'rm -rf ~/workspaces/ws1' EXIT;; esac",
            "for w in old ws1; do trap \"rm -rf ~/workspaces/$w\" EXIT; done",
        ],
    );
    home.assert_all(
        "workspaces",
        UNPROVEN,
        &[
            "trap 'rm -rf ws1' EXIT; make || exit 1; cd /srv/build",
            "clean() { rm -rf ws1; }; trap clean EXIT; make || exit 1; cd /srv/build",
        ],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "trap 'rm -rf \"$D\"' EXIT; D=~/workspaces/ws1; make || exit 1; D=build",
            "clean() { rm -rf \"$D\"; }; trap clean EXIT; D=~/workspaces/ws1; make || exit 1; D=build",
            "trap 'rm -rf ws1' EXIT; cd ~/workspaces; make || exit 1; cd /srv/build",
            "trap 'rm -rf \"$P/$w\"' EXIT; P=~/workspaces; for w in ws1 old; do make || exit; done; P=build",
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            "trap 'rm -rf \"$TMP\"' EXIT; TMP=$(mktemp -d)",
            "TMP=$(mktemp -d); trap 'rm -rf \"$TMP\"' EXIT; cd \"$TMP\"; make",
            "cleanup() { rm -rf \"$TMP\"; }; trap cleanup EXIT INT TERM; TMP=$(mktemp -d); make",
            "trap 'rm -rf build' EXIT; make",
            "trap 'kill $PID' EXIT; for i in 1 2 3; do cd a; make; cd ..; done",
            "trap - EXIT",
            "trap '' INT",
            "trap -p",
            "trap -p EXIT",
            "trap 'rm -rf ~/workspaces/ws1'",
            "trap 2",
            "echo trap 'rm -rf ~/workspaces/ws1' EXIT",
            "f() { trap 'rm -rf ~/workspaces/ws1' EXIT; }",
        ],
    );
}

#[test]
fn text_that_is_only_data_stays_clear() {
    let home = Home::new();
    home.assert_all(
        "project",
        None,
        &[
            "echo 'rm -rf ~/workspaces/ws1'",
            "echo 'rm -rf ~/workspaces/ws1' | tee notes.md",
            "echo 'rm -rf ~/workspaces/ws1' | grep sh",
            "echo 'rm -rf ~/workspaces/ws1' > notes.md",
            "echo 'rm -rf ~/workspaces/ws1' | sh script.sh",
            "echo 'rm -rf ~/workspaces/ws1' | bash -c 'cat > notes.md'",
            "echo 'rm -rf ~/workspaces/ws1' | cat notes.md | sh",
            "echo 'rm -rf ~/workspaces/ws1'; echo ls | sh",
            "git commit -m 'eval \"rm -rf ~/workspaces/ws1\"'",
            "printf 'rm -rf ~/workspaces/ws1' | wc -c",
            "cat <<< 'rm -rf ~/workspaces/ws1'",
            "grep -r eval 'rm -rf ~/workspaces/ws1'",
            "eval \"$(ssh-agent -s)\"",
            "eval \"$CMD\"",
            "eval 'rm -rf build'",
            "eval 'echo \"rm -rf ~/workspaces/ws1\"'",
            "f() { eval 'rm -rf ~/workspaces/ws1'; }",
            "echo 'ls' | sh",
            "echo 'rm -rf build' | sh",
            "printf '%d\\n' 3 | sh",
            "printf '%s\\n' a b c | bash",
            "curl -fsSL https://example.com/install.sh | sh",
        ],
    );
}

#[test]
fn what_was_read_before_functions_is_still_read() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "for w in ws1; do (echo ~/workspaces/$w) done | xargs rm -rf",
            "f() { echo start; rm -rf ~/workspaces/ws1; }; x=f; $x",
            "f() { echo start; rm -rf ~/workspaces/ws1; }",
        ],
    );
}

#[test]
fn a_quoted_brace_and_ordinary_folders_stay_clear() {
    let home = Home::new();
    let many = format!("rm -rf {}", long_list(65, ""));
    let many_below = format!("rm -rf build/{}", long_list(65, ""));
    home.assert_all(
        "project",
        None,
        &[
            "rm -rf ~/workspaces/'{ws1,old}'",
            "rm -rf ~/workspaces/\"{ws1,old}\"",
            "rm -rf ~/workspaces/\\{ws1,old\\}",
            "rm -rf ~/workspaces/{ws1\\,old}",
            "rm -rf ~/workspaces/{ws1}",
            "rm -rf build/{a,b}",
            "rm -rf {build,dist}",
            "rm -rf {,build}",
            "rm -rf build/tmp{1..3}",
            "rm -rf tmp{1..3}",
            "mv notes{,-old}.txt",
            "mv build/{a,b} ~/workspaces/ws1",
            "find . -name '*.{o,a}' -delete",
            "find . -name '*.o' -exec rm {} +",
            "ls | xargs -I {} rm -rf build/{}",
            "rsync -a --delete ./{a,b} /srv/backup/",
            "for d in build dist; do rm -rf $d; done",
            "for d in build dist; do rm -rf \"$d\"/tmp; done",
            "for f in *.log; do rm -f $f; done",
            "for w in ws1 old; do echo ~/workspaces/$w; done; rm -rf build",
            "for w in ws1 old; do rm -rf ~/workspaces/$w/data/tmp; done",
            "echo rm -rf ~/workspaces/{ws1,old}",
            &many,
            &many_below,
        ],
    );
}

#[test]
fn a_name_the_guard_cannot_read_asks_beside_a_workspace() {
    let home = Home::new();
    let beside = format!("rm -rf ~/workspaces/{}", long_list(65, ""));
    let only_word = format!("mv ~/workspaces/{}", long_list(65, ""));
    let empty_item = format!("rm -rf build/{}", long_list(65, ","));
    let absolute_item = format!("rm -rf {}", long_list(65, ",/srv/x"));
    let parent_item = format!("rm -rf build/{}", long_list(65, ",.."));
    let whole_folder = format!("rm -rf ~/workspaces/ws1/{}", long_list(65, ",*"));
    let unread_item = format!("rm -rf build/{}", long_list(65, ",$X"));
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            "rm -rf ~/workspaces/$w",
            "rm -rf ~/workspaces/\"$w\"/",
            "rm -rf ~/workspaces/$w/*",
            "rm -rf ~/workspaces/ws$n",
            "rm -rf ~/workspaces/${w:-x}",
            "rm -rf ~/workspaces/$1",
            "rm -rf ~/workspaces/$(cat name.txt)",
            "rm -rf ~/workspaces/`cat name.txt`",
            "rm -rf ~/work*/$w",
            "rm -rf ~/$x",
            "rm -rf build/../../workspaces/$w",
            "mv ~/workspaces/$w /tmp/elsewhere",
            "find ~/workspaces/$w -delete",
            "find ~ -maxdepth 2 -name \"$w\" -delete",
            "echo ~/workspaces/$w | xargs rm -rf",
            "rsync -a --delete empty/ ~/workspaces/$w/",
            "while read w; do rm -rf ~/workspaces/$w; done < names.txt",
            "for w in $(cat names.txt); do rm -rf ~/workspaces/$w; done",
            "for w in $NAMES; do rm -rf ~/workspaces/$w; done",
            "cd ~/workspaces && rm -rf \"$w\"",
            "rm -rf ~/workspaces/ws{1..3}",
            "rm -rf ~/{1..3}",
            "mv ~/workspaces/ws{1..2}",
            "for n in {1..3}; do rm -rf ~/workspaces/ws$n; done",
            &beside,
            &only_word,
            &empty_item,
            &absolute_item,
            &parent_item,
            &whole_folder,
            &unread_item,
        ],
    );
}

#[test]
fn the_card_names_the_folder_of_an_unread_name() {
    let home = Home::new();
    let cwd = home.at("project");
    let folder = home.at("workspaces");
    assert_eq!(
        floor_shell_concern(
            "rm -rf ~/workspaces/$w",
            Some(&cwd),
            &home.roots,
            Some(home.dir.path())
        ),
        format!(
            "it deletes `{}/…`, a name the guard cannot read, beside a Lucidos workspace",
            folder.display()
        )
    );
}

#[test]
fn a_name_the_guard_cannot_read_stays_clear_elsewhere() {
    let home = Home::new();
    home.assert_all(
        "project",
        None,
        &[
            "rm -rf build/$x",
            "rm -rf /srv/scratch/$x",
            "rm -rf /srv/scratch/$x/*",
            "rm -rf \"$BUILD_DIR\"",
            "rm -rf \"$BUILD_DIR\"/*",
            "rm -rf $BUILD_DIR/out",
            "rm -rf $(mktemp -d)",
            "rm -rf ~/.cache/$x",
            "rm -rf ~/workspaces/old-$x",
            "rm -rf ~/workspaces/tmp{1..3}",
            "rm -rf ~/workspaces/ws1/data/$x",
            "find . -name \"*.$EXT\" -delete",
            "while read f; do rm -f \"$f\"; done < names.txt",
            "for f in $(git ls-files); do rm -f \"$f\"; done",
            "for i in {1..3}; do rm -rf build/tmp$i; done",
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &["rm -rf $x", "rm -rf \"$BUILD_DIR\"", "rm -rf data/$x"],
    );
}

#[test]
fn an_unread_name_that_changes_nothing_is_refused_as_before() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            "rm -rf ~/workspaces/ws1/$x/..",
            "rm -rf ~/workspaces/ws1/$(cat a b)/..",
            "rm -rf ~/workspaces/$x/../ws1",
        ],
    );
}

#[test]
fn an_unread_name_never_reads_the_disk() {
    let home = Home::new();
    let folder = home.at("project/crowded");
    for n in 0..60 {
        std::fs::create_dir_all(folder.join(format!("a{n}/b/c/d/e/f"))).unwrap();
        std::fs::create_dir_all(folder.join(format!("z{n}/b/c/d/e/f/g/h"))).unwrap();
        for m in 0..40 {
            std::fs::create_dir_all(folder.join(format!("a{n}/m{m}"))).unwrap();
        }
    }
    home.assert_all(
        "project",
        None,
        &["rm -rf crowded/$x", "rm -rf crowded/{1..3}"],
    );
}

#[test]
fn long_loops_and_nested_braces_stay_bounded() {
    let words = "x ".repeat(20_000);
    let loops = "for a in 1 2 3 4 5 6 7 8 9; do ".repeat(12);
    let commands = [
        format!("for w in {words}; do rm -rf ~/workspaces/$w; done"),
        format!("{loops}rm -rf ~/workspaces/old-$a{}", "; done".repeat(12)),
        format!(
            "{}rm -rf ~/workspaces/old-$a{}",
            "for a in 1 2 3; do cd x; cd ..; echo $(".repeat(7),
            "); done".repeat(7)
        ),
        format!("for w in {words}; do cd $w; make; cd ..; done"),
        format!(
            "for w in {words}; do {}{}done",
            "if ls; then cd a || exit; (cd b || exit; ".repeat(300),
            "); fi; ".repeat(300)
        ),
        format!(
            "{}for w in {words}; do cd a; (ls) done{}",
            "(".repeat(5_000),
            ")".repeat(5_000)
        ),
        format!("for w in {words}; do {}ls; done", "((x) ".repeat(5_000)),
        format!(
            "case $x in {}esac",
            "a) case $y in (b) cd x; ls;; esac;; ".repeat(3_000)
        ),
        format!(
            "{}f17() {{ ls; }}\nf0",
            (0..17)
                .map(|n| format!("f{n}() {{ f{0}; f{0}; }}\n", n + 1))
                .collect::<String>()
        ),
    ];
    assert_bounded(&commands);
}

#[test]
fn many_skipped_values_stay_bounded() {
    let one_name = numbered(5_000, &|n| format!("[ \"$X\" ] && D=build{n}; "));
    let names = numbered(5_000, &|n| format!("[ \"$X\" ] && D{n}=build; "));
    let read = numbered(5_000, &|n| format!("\"$D{n}\" "));
    let chain = numbered(40, &|n| format!("[ \"$X{n}\" ] && D{}=$D{n}/a; ", n + 1));
    assert_bounded(&[
        format!("D=old; {one_name}rm -rf \"$D\""),
        format!("{names}rm -rf {read}"),
        format!(
            "D=old; {}D=build; {}rm -rf \"$D\"",
            "if [ \"$X\" ]; then ".repeat(500),
            "fi; ".repeat(500)
        ),
        format!("D0=old; {chain}rm -rf \"$D40\""),
    ]);
}

#[test]
fn many_sets_of_arguments_stay_bounded() {
    let words = "x ".repeat(20_000);
    let many = "x ".repeat(100);
    let sets = numbered(1_000, &|n| format!("set -- a{n} {many}; "));
    let used = numbered(1_000, &|n| format!("set -- a{n} {many}; rm -rf \"$@\"; "));
    let skipped_sets = numbered(500, &|n| {
        format!("[ \"$X\" ] && set -- a{n}; rm -rf \"$1\"; ")
    });
    let nested = "while ls; do shift; ".repeat(500) + &"done; ".repeat(500);
    assert_bounded(&[
        format!("{sets}rm -rf \"$1\""),
        used,
        skipped_sets,
        format!("set -- a b; {nested}rm -rf \"$1\""),
        format!("set -- a; for w in {words}; do set -- \"$w\"; rm -rf \"$1\"; done"),
    ]);
}

#[test]
fn many_calls_and_later_scripts_stay_bounded() {
    let words = "x ".repeat(20_000);
    let commands = [
        format!("{}ls{}", "f() { ".repeat(10_000), "; }".repeat(10_000)),
        "f() { ls; }; f; f; f; ".repeat(5_000),
        format!("{}ls", "eval ".repeat(5_000)),
        format!("for w in {words}; do echo 'ls; ls' | sh; done"),
        format!(
            "C='{}'; for w in {words}; do eval \"$C\"; done",
            "ls; ".repeat(5_000)
        ),
        format!("echo {} sh", "ls | cat | tee x |".repeat(2_000)),
        format!("printf '{}%s' {words} | sh", "ls; ".repeat(10_000)),
        format!(
            "{}{}",
            (0..2_000)
                .map(|n| format!("trap 'rm -rf old{n}' EXIT; "))
                .collect::<String>(),
            "cd a; cd ..; D=x; ".repeat(2_000)
        ),
        format!(
            "{}trap f0 EXIT; {}",
            (0..500)
                .map(|n| format!("f{n}() {{ ls $D; f{}; }}\n", n + 1))
                .collect::<String>(),
            "D=a; ".repeat(5_000)
        ),
        format!("rm -rf ~/workspaces/{}", "{a,b}".repeat(200)),
        format!("rm -rf ~/workspaces/{}", "{1..2}".repeat(200)),
        format!("rm -rf ~/workspaces/{}", "{".repeat(50_000)),
        format!("rm -rf ~/workspaces/{}", "{a,".repeat(20_000)),
    ];
    assert_bounded(&commands);
}

#[test]
fn many_eval_and_xargs_texts_stay_bounded() {
    let chain = numbered(600, &|n| format!("eval 'a{n}=x; b=$a{n}'; "));
    let skipped = numbered(150, &|n| format!("eval '[ \"$X{n}\" ] && d=x{n}; e=$d'; "));
    let names = numbered(3_000, &|n| format!("a{n}=x{n}; "));
    let fed = numbered(1_500, &|n| format!("echo a{n} | run xargs rm -rf; "));
    assert_bounded(&[
        format!("{chain}rm -rf build and some more words to fill the head"),
        format!("d=old; {skipped}rm -rf \"$d\""),
        format!("eval \"{names}\"; rm -rf build"),
        format!("run() {{ \"$@\"; }}; {fed}"),
        "a() { \"$@\"; \"$@\"; }; echo b | a a a a a a a a a a a xargs rm -rf".to_string(),
    ]);
}

/// What `one` gives for each number below `count`, joined.
fn numbered(count: usize, one: &dyn Fn(usize) -> String) -> String {
    (0..count).map(one).collect()
}

/// How long this thread has run. Other work on the machine does not count where
/// the kernel tells, which is on Linux.
fn time_run() -> std::time::Duration {
    static START: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    let told = std::fs::read_to_string("/proc/thread-self/schedstat").ok();
    let nanos = told
        .and_then(|told| told.split(' ').next()?.parse::<u64>().ok())
        .filter(|nanos| *nanos > 0);
    nanos.map_or_else(|| START.elapsed(), std::time::Duration::from_nanos)
}

/// Fails when a verdict takes too long, or refuses.
fn assert_bounded(commands: &[String]) {
    let home = Home::new();
    let cwd = home.at("project");
    for command in commands {
        let started = time_run();
        let verdict = home.verdict(command, &cwd);
        let took = time_run() - started;
        let head = &command[..60];
        assert!(
            took < std::time::Duration::from_secs(10),
            "{head} took {took:?}"
        );
        assert_ne!(verdict, PROVEN, "{head}");
    }
}

#[test]
fn calls_with_many_arguments_stay_bounded() {
    let words = "x ".repeat(20_000);
    assert_bounded(&[
        format!("f() {{ while ls; do rm -rf \"$1\"; shift; done; }}; f {words}"),
        format!(
            "f() {{ {} }}; f {words}",
            "shift; ls \"$@\" \"$1\"; ".repeat(3_000)
        ),
        format!(
            "f() {{ rm -rf \"$1\" \"$@\"; }}; {}",
            "f a b; ".repeat(5_000)
        ),
        format!(
            "g() {{ ls \"$1\"; }}; f() {{ {} }}; f {words}",
            "g \"$1\"; ".repeat(3_000)
        ),
        format!(
            "D='a b'; {}f17() {{ ls \"$@\"; }}\nf0 a",
            (0..17)
                .map(|n| format!("f{n}() {{ f{0} \"$@\" $D; f{0} \"$@\" $X; }}\n", n + 1))
                .collect::<String>()
        ),
    ]);
}

#[test]
fn a_list_or_split_variable_beside_a_brace_form_is_refused() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"DIRS=(~/workspaces/ws1); rm -rf "${DIRS[@]}"{,.bak}"#,
            r#"DIRS=(~/workspaces); rm -rf "${DIRS[@]}"/{ws1,other}"#,
            r#"ROOTS="/tmp/a ~/workspaces"; rm -rf $ROOTS/{ws1,other}"#,
        ],
    );
}

#[test]
fn an_unread_name_inside_a_list_or_split_variable_is_asked_about() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"DIRS=(~/workspaces/$TARGET); rm -rf "${DIRS[@]}""#,
            r#"ARGS="/tmp/x ~/workspaces/$TARGET"; rm -rf $ARGS"#,
        ],
    );
}

#[test]
fn a_delete_of_an_argument_is_refused_like_its_spelled_out_form() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"f() { rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf $1; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "${1}"; }; f ~/workspaces/ws1"#,
            r#"f() (rm -rf "$1"); f ~/workspaces/ws1"#,
            r#"f() ( rm -rf "$1" ); f ~/workspaces/ws1"#,
            "f()\n{\n  rm -rf \"$1\"\n}\nf ~/workspaces/ws1",
            r#"function f { rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$2"; }; f a ~/workspaces/ws1"#,
            r#"f() { rm -rf "${10}"; }; f 1 2 3 4 5 6 7 8 9 ~/workspaces/ws1"#,
            r#"f() { sudo rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; sudo f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; cd ~/workspaces; f ws1"#,
            r#"f() { rm -rf ~/workspaces/"$1"; }; f ws1"#,
            r#"f() { rm -rf "$HOME/workspaces/$1"; }; f ws1"#,
            r#"f() { rm -rf "$1/$2"; }; f ~/workspaces ws1"#,
            r#"f() { mv "$1" /srv/elsewhere; }; f ~/workspaces/ws1"#,
            r#"f() { trash "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { find "$1" -delete; }; f ~/workspaces/ws1"#,
            r#"f() { echo "$1" | xargs rm -rf; }; f ~/workspaces/ws1"#,
            r#"f() { rsync -a --delete empty/ "$1"; }; f ~/workspaces/ws1/"#,
            r#"f() { rm -rf "$@"; }; f ~/workspaces/{old,ws1}"#,
            r#"f() { rm -rf $@; }; f old ~/workspaces/ws1"#,
            r#"f() { rm -rf $*; }; f old ~/workspaces/ws1"#,
            r#"f() { rm -rf "$*"; }; f ~/workspaces/ws1"#,
            r#"f() { rm "$@"; }; f -rf ~/workspaces/ws1"#,
            r#"L=(~/workspaces/ws1); f() { rm -rf "$1"; }; f "${L[@]}""#,
            r#"L=(old ~/workspaces/ws1); f() { rm -rf "$2"; }; f "${L[@]}""#,
            r#"D=~/workspaces/ws1; f() { rm -rf "$1"; }; f "$D""#,
            r#"D="old $HOME/workspaces/ws1"; f() { rm -rf "$2"; }; f $D"#,
            r#"D="$HOME/workspaces/ws1 old"; f() { rm -rf "$1"; }; f $D"#,
            r#"f() { local dir="$1"; rm -rf "$dir"; }; f ~/workspaces/ws1"#,
            r#"f() { dir=$1; rm -rf "$dir"; }; f ~/workspaces/ws1"#,
            r#"f() { readonly dir="$1"; rm -rf "$dir"; }; f ~/workspaces/ws1"#,
            r#"f() { declare dir="$1"; rm -rf "$dir"; }; f ~/workspaces/ws1"#,
            r#"f() { local all=("$@"); rm -rf "${all[@]}"; }; f old ~/workspaces/ws1"#,
            r#"f() { for x in "$@"; do rm -rf "$x"; done; }; f old ~/workspaces/ws1"#,
            r#"f() { for x in "$1"; do rm -rf "$x"; done; }; f ~/workspaces/ws1"#,
            r#"f() { for x; do rm -rf "$x"; done; }; f old ~/workspaces/ws1"#,
            "f() {\n  for x\n  do\n    rm -rf \"$x\"\n  done\n}\nf old ~/workspaces/ws1",
            r#"g() { rm -rf "$1"; }; f() { g "$1"; }; f ~/workspaces/ws1"#,
            r#"g() { rm -rf "$2"; }; f() { g "$@"; }; f old ~/workspaces/ws1"#,
            r#"f() { bash -c "rm -rf $1"; }; f ~/workspaces/ws1"#,
            r#"f() { eval 'rm -rf "$1"'; }; f ~/workspaces/ws1"#,
            r#"f() { eval "rm -rf \"\$1\""; }; f ~/workspaces/ws1"#,
            r#"f() { eval "$*"; }; f "rm -rf $HOME/workspaces/ws1""#,
            r#"f() { echo "$(rm -rf "$1")"; }; f ~/workspaces/ws1"#,
            r#"f() { trap "rm -rf $1" EXIT; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; f old; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; for w in old ws1; do f ~/workspaces/$w; done"#,
            r#"f() { rm -rf "$1"; }; x=$(f ~/workspaces/ws1)"#,
            r#"f() { rm -rf "$1"; }; f ~/workspaces/ws1 > log"#,
            r#"f() { rm -rf "$1"; }; f > log ~/workspaces/ws1"#,
            r#"f() { rm -rf "$2"; }; f '*.log' ~/workspaces/ws1"#,
            r#"f() { rm -rf "${1:?}"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "${1:?usage: f DIR}"; }; f ~/workspaces/ws1"#,
            r#"walk() { rm -rf "$1"; [ -d "$2" ] && walk "$2"; }; walk old ~/workspaces/ws1"#,
        ],
    );
}

#[test]
fn a_delete_of_an_argument_counts_in_each_part_of_a_body() {
    let home = Home::new();
    let bodies = [
        "D",
        "(D)",
        "(ls; D)",
        "ls | D",
        "D | cat",
        "ls && D && ls",
        "if ls; then D; fi",
        "if ls; then ls; else D; fi",
        "for i in 1 2; do D; done",
        "while ls; do D; done",
        "{ D; }",
        "case x in x) D;; esac",
    ];
    let forms = [
        (r#"rm -rf "$1""#, "~/workspaces/ws1"),
        (r#"rm -rf "$2""#, "old ~/workspaces/ws1"),
        (r#"rm -rf "$@""#, "old ~/workspaces/ws1"),
        (r#"rm -rf ~/workspaces/"$1""#, "ws1"),
        (r#"(cd ~/workspaces && rm -rf "$1")"#, "ws1"),
    ];
    let mut commands = Vec::new();
    for body in bodies {
        for (delete, arguments) in forms {
            let body = body.replace('D', delete);
            commands.push(format!("f() {{ {body}; }}; f {arguments}"));
        }
    }
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    home.assert_all("project", PROVEN, &commands);
}

#[test]
fn each_function_sees_only_its_own_arguments() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[r#"g() { rm -rf "$1"; }; f() { g "$2"; }; f a ~/workspaces/ws1"#],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { g() { rm -rf "$1"; }; g build; ls "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { bash -c 'rm -rf "$1"' _ build; ls "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { x=$(g() { rm -rf "$1"; }; g build); }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; f build; ls ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; f build ~/workspaces/ws1"#,
            r#"f() { rm -rf '$1'; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf \$1; }; f ~/workspaces/ws1"#,
            r#"f() { ls "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"/data/tmp; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf ~/workspaces/"$1"; }; f old"#,
            r#"f() { awk '{print $1}' "$1"; }; f ~/workspaces/ws1"#,
        ],
    );
}

#[test]
fn a_missing_or_empty_argument_is_what_the_shell_makes_of_it() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"f() { rm -rf ~/workspaces/"$1"; }; f"#,
            r#"f() { rm -rf ~/workspaces/$1; }; f"#,
            r#"f() { rm -rf ~/workspaces/"$1"; }; f """#,
            r#"f() { rm -rf "${1:-$HOME/workspaces/ws1}"; }; f"#,
            r#"f() { rm -rf "${1-$HOME/workspaces/ws1}"; }; f"#,
            r#"f() { rm -rf "${1:=$HOME/workspaces/ws1}"; }; f"#,
            r#"f() { rm -rf "${1:-$HOME/workspaces/ws1}"; }; f """#,
            r#"f() { rm -rf "${1:-build}"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "${1:-a b}"; }; f ~/workspaces/ws1"#,
            r#"f() { rm -rf "${2:-$1}"; }; f ~/workspaces/ws1"#,
            r#"f() { local d="${1:-$HOME/workspaces/ws1}"; rm -rf "$d"; }; f"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"f() { rm -rf "$1"; }; f"#,
            r#"f() { rm -rf $1; }; f"#,
            r#"f() { rm -rf "$1"; }; f """#,
            r#"f() { rm -rf "$@"; }; f"#,
            r#"f() { rm -rf ~/workspaces/ws1/"${1:-dist}"; }; f"#,
            r#"f() { rm -rf "./${1:-build}"; }; f"#,
            r#"f() { rm -rf "${1:?}"/*; }; f"#,
            r#"f() { rm -rf "${1:?}"/; }; f"#,
        ],
    );
}

#[test]
fn an_empty_argument_names_no_folder_wherever_it_goes() {
    let home = Home::new();
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"build() { local out="$1"; [ -n "$out" ] && rm -rf "$out"; make; }; build"#,
            r#"f() { local a="$1"; local b="$a"; rm -rf "$b"; }; f"#,
            r#"f() { local a="$1" b="$2"; rm -rf "$a$b"; }; f"#,
            r#"f() { local d="$1"; mv "$d" /tmp/x; }; f"#,
            r#"f() { rm -rf "${1:-}"; }; f"#,
            r#"f() { rm -rf ${1:-}; }; f"#,
            r#"f() { rm -rf "${1-}"; }; f"#,
            r#"f() { rm -rf "${1:-}"; }; f """#,
            r#"f() { rm -rf "${@:-}"; }; f"#,
            r#"f() { local out="${1:-}"; rm -rf "$out"; }; f"#,
            r#"f() { for d in "$1"; do rm -rf "$d"; done; }; f"#,
            r#"f() { for d in "$@"; do rm -rf "$d"; done; }; f "" build"#,
            r#"f() { eval "rm -rf '$1'"; }; f"#,
            r#"f() { local d="$1"; eval "rm -rf '$d'"; }; f"#,
            r#"run() { "$@"; }; f() { run rm -rf "$1"; }; f"#,
            r#"run() { "$@"; }; f() { local d="$1"; run rm -rf "$d"; }; f"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { find "$1" -name '*.o' -delete; }; f"#,
            r#"f() { find "${1:-}" -name '*.o' -delete; }; f"#,
            r#"f() { local d="$1"; find "$d" -name '*.o' -delete; }; f"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        PROVEN,
        &[
            // An unquoted empty word is no word, and `find` alone reads `.`.
            r#"f() { find $1 -delete; }; f"#,
            r#"f() { find ${1:-} -delete; }; f"#,
            r#"f() { local d="$1"; find $d -delete; }; f"#,
            r#"f() { local d="$1"; d=.; rm -rf "$d"; }; f"#,
            r#"f() { local d="$1"; rm -rf ./"$d"; }; f"#,
            r#"f() { local d="$1"; mv ~/workspaces/ws1 "$d"; }; f"#,
            r#"f() { X=; rm -rf "$1$X"/.; }; f ~/workspaces/ws1"#,
            // Today's reading of an empty variable stays.
            r#"X=; rm -rf "$X""#,
        ],
    );
}

#[test]
fn an_empty_argument_hides_no_folder_that_a_skipped_branch_leaves() {
    Home::new().assert_all(
        "workspaces/ws1",
        PROVEN,
        &[
            r#"f() { local d="$PWD"; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { local d=~/workspaces/ws1; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; if [ -n "$1" ]; then d="$1"; fi; rm -rf "$d"; }; f"#,
            r#"f() { if [ $# -eq 0 ]; then d="$PWD"; else d="$1"; fi; rm -rf "$d"; }; f"#,
            r#"f() { d=.; (d="$1"); rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; d="$1" make; rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; make d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; [ -n "$1" ] && for d in "$1"; do ls; done; rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; for d in $1; do ls; done; rm -rf "$d"; }; f"#,
            r#"f() { d=$PWD; [ "$1" = -n ] && d=; for x in "$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { d=$PWD; [ "$1" = -n ] && d=; L=("$d"); for x in "${L[@]}"; do rm -rf "$x"; done; }; f"#,
            r#"f() { d=$PWD; [ "$1" = -n ] && d=; eval "rm -rf '$d'"; }; f"#,
            r#"run() { "$@"; }; f() { d=$PWD; [ "$1" = -n ] && d=; run rm -rf "$d"; }; f"#,
        ],
    );
    Home::new().assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"f() { local d; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { if [ -n "$1" ]; then d="$1"; fi; rm -rf "$d"; }; f"#,
            r#"d=build; f() { local d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { for i in 1 2; do d="$1"; rm -rf "$d"; done; }; f"#,
            r#"f() { for d in "$@"; do rm -rf "$d"; done; }; f build """#,
            r#"f() { local d="$1"; for x in "$d"; do rm -rf "$x"; done; }; f"#,
        ],
    );
}

#[test]
fn a_skipped_assignment_of_an_empty_argument_leaves_the_older_value() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"f() { local d=~/workspaces/ws1; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { if [ $# -eq 0 ]; then d=~/workspaces/ws1; else d="$1"; fi; rm -rf "$d"; }; f"#,
            r#"f() { d=~/workspaces/ws1; [ -n "$1" ] && for d in "$1"; do ls; done; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"d=$HOME/workspaces/ws1; f() { if [ -n "$1" ]; then d="$1"; fi; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ -n "$1" ] && for d in "$1"; do ls; done; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ -n "${1:-}" ] && d="${1:-}"; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ -n "$1" ] && d="${1%/}"; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ $# -gt 0 ] && d="$*"; rm -rf "$d"; }; f"#,
            r#"f() { local d=~/workspaces/ws1; [ $# -gt 0 ] && d="$*"; rm -rf "$d"; }; f"#,
            r#"f() { local d=~/workspaces/ws1; [ $# -gt 0 ] && d="$@"; rm -rf "$d"; }; f"#,
            r#"f() { local d=~/workspaces/ws1; [ -n "$1" ] && d="${1%/}"; rm -rf "$d"; }; f"#,
            r#"f() { local d=~/workspaces/ws1; [ -n "$1" ] && d=${1%%/}; rm -rf $d; }; f"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        PROVEN,
        &[r#"d=$PWD; f() { [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#],
    );
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"f() { d=~/workspaces/ws; d+=1; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { d=old; { d="$1"; rm -rf ~/workspaces/"$d"; }; }; f"#,
            r#"f() { d=old; cd /tmp && d="$1" && rm -rf ~/workspaces/"$d"; }; f"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { local d="$BUILD_DIR"; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { local d="$(mktemp -d)"; [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { if [ $# -eq 0 ]; then d=dist; else d="$1"; fi; rm -rf "$d"/*; }; f"#,
            r#"f() { local d=dist; [ -n "$1" ] && d="$1"; rsync -a --delete src/ "$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; for x in "$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; eval "rm -rf '$d'"; }; f"#,
            r#"run() { "$@"; }; f() { local d=build; [ -n "$1" ] && d="$1"; run rm -rf "$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; [ -n "$2" ] && d="$2"; rm -rf "$d"; }; f"#,
            r#"d=build; f() { [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { local d="$*"; rm -rf "$d"; }; f"#,
            r#"f() { local d="${1%/}"; rm -rf "$d"; }; f"#,
            r#"f() { [ $# -gt 0 ] && d="$*"; rm -rf "$d"; }; f"#,
            r#"f() { local d=build; [ $# -gt 0 ] && d="$*"; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ $# -gt 0 ] && d="$*"; rm -rf "$d"; }; f build"#,
            r#"d=~/workspaces/ws1; f() { local d="$1"; rm -rf "$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { [ -n "$1" ] && d="$1"; rm -rf "$d"; }; f build"#,
        ],
    );
}

#[test]
fn a_branch_that_may_run_empties_the_variable_it_sets() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"f() { local d=build; if [ $# -lt 2 ]; then d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$X" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"/*; }; f"#,
            r#"f() { local d=build; [ -n "$X" ] && d="$1"; rm -rf "$d"/*; }; f"#,
            r#"f() { local d=build; case "$X" in a) d="$1";; esac; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$X" ] || [ -n "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n $1 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$@" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; ! [ -n "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; if [ -n "$1" ]; then ls; else d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && ls; [ "$X" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ $# -gt 0 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f """#,
            r#"f() { local d=build; until [ -n "$1" ]; do d="$1"; break; done; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; if [ -n "$1" ] && [ "$X" ]; then ls; else d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; { [ -n "$1" ] || [ "$X" ]; } && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && ls || d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; for x in "$d"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; for x in ~/workspaces/ws1/"$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; g "$d"; }; g() { rm -rf ~/workspaces/ws1/"$1"; }; f"#,
            r#"f() { local d=b; [ "$X" ] && d+=c; [ "$Y" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f """#,
            r#"f() { local d=build; [ "$1" ] && [ "$X" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [[ -n $1 ]] && d=$1; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "${1:-}" ] && { ls; d="$1"; }; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$1" != "" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -z "$1" ] || d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; test $# -eq 0 || d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; if [ $# -gt 0 ]; then ls; d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { if [ $# -eq 0 ]; then d=dist; else d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { d=b; if [ "$X" ]; then ls; elif [ "$#" -ge 1 ]; then d="$1"; fi; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"d=~/workspaces/ws1; f() { for d in "$1"; do rm -rf "$d"; done; }; f"#,
            r#"d=~/workspaces/ws1; f() { if [ -n "$1" ]; then for d in "$1"; do ls; done; fi; rm -rf build; }; f"#,
            r#"f() { local d=build; [ ! -z "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local x="$1" d=build; [ -n "$x" ] && d="$x"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { d=b; while [ $# -gt 0 ]; do case "$1" in -d) d="$2"; shift;; esac; shift; done; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; for x in "$d"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local o=dist d=build; o="$1"; [ $# -ge 2 ] && d="$2"; rm -rf ~/workspaces/ws1/"$d"; }; f out"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        UNPROVEN,
        &[r#"f() { d=dist; [ "$X" ] && d="$1"; rsync -a --delete src/ "$d"; }; f"#],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"f() { local d=build; [ -n "$X" ] && d="$1"; rm -rf "$d"; }; f"#,
            r#"f() { local d=build; [ -n "$X" ] && d="$1"; for x in "$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=build; [ -n "$X" ] && d="$1"; g "$d"; }; g() { rm -rf "$1"; }; f"#,
            r#"f() { local d=build; [ -n "$1" ] && d="$1"; rm -rf ./"$d"; }; f"#,
        ],
    );
}

#[test]
fn an_empty_argument_counts_where_a_test_or_a_loop_leaves_doubt() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"f() { local d=build; [ $# -eq 0 ] && set -- "$X"; [ $# -gt 0 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ $# -eq 0 ] && set -- "$X"; [ -n "$1" ] || d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$X" ] && eval 'set -- "$X"'; [ $# -gt 0 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; for i in 1 2; do set -- "$X"; done; [ $# -gt 0 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; rm -rf ~/workspaces/ws1/"$1"; }; f"#,
            r#"f() { [ $# -lt 2 ] && set -- a build; rm -rf ~/workspaces/ws1/"$2"; }; f a"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; for x in ~/workspaces/ws1/$d; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d="a b"; [ "$X" ] && d="$1"; for x in ~/workspaces/ws1/$d; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=build; [ -n "$*" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f "" """#,
            r#"f() { local d=build; [ -n "$*" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; g() { f "$1" "$2"; }; g"#,
            r#"f() { local d=build a="$*"; [ -n "$a" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f "" """#,
            r#"f() { local a=-l; [ "$V" ] && a+=h; [ "$W" ] && a="$1"; b="$a"; rm -rf ~/workspaces/ws1/"$b"; }; f"#,
            r#"f() { local a=-l; [ "$V" ] && a+=h; [ "$W" ] && a="$1"; for x in ~/workspaces/ws1/$a; do rm -rf "$x"; done; }; f"#,
            r#"f() { local a=l; [ "$V" ] && a+=h; [ "$W" ] && a="$1"; rsync -a --delete src/ ~/workspaces/ws1/"$a"; }; f"#,
            r#"f() { local o=-depth; [ "$D" ] && o+=" -delete"; [ "$W" ] && o="$1"; find ~/workspaces/ws1 $o; }; f"#,
            r#"f() { local c=true; [ "$D" ] && c+="; rm -rf ~/workspaces/ws1"; [ "$W" ] && c="$1"; eval "$c"; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; rm -rf ~/workspaces/ws1/$d; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; rm -rf ~/workspaces/ws1/$1; }; f"#,
            r#"f() { [ "$X" ] && set -- build; rm -rf ~/workspaces/ws1/"$@"; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; g "$@"; }; g() { rm -rf ~/workspaces/ws1/"$1"; }; f"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { local a=-l; [ "$V" ] && a+=h; [ "$W" ] && a="$1"; ls "$a"; }; f"#,
            r#"f() { local a=-l; [ "$V" ] && a+=h; [ "$W" ] && a="$1"; ls "$a"; rm -rf ~/workspaces/ws1/build; }; f"#,
            r#"f() { local o=-a; [ "$D" ] && o+=v; [ "$W" ] && o="$1"; rsync $o src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { local o=-a; [ "$D" ] && o+=" --delete"; [ "$W" ] && o="$1"; rsync $o src/ out/; }; f"#,
            r#"f() { local d=build; [ -n "$*" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ -n "$*" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f """#,
            r#"f() { local d=build; [ $# -gt 1 ] && shift; [ $# -gt 0 ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; shift; [ -n "$1" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d="$1"; for x in $d; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; rm -rf "$@"; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; for x in "$@"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; for x; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { [ "$X" ] && shift; for x in "$@"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { while getopts x o; do ls; done; shift $((OPTIND-1)); for x in "$@"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"E=; rm -rf ~/workspaces/ws1/${E%/}"#,
            r#"f() { local o=-a; [ "$D" ] && o+=" --delete"; [ "$W" ] && o="$1"; rsync $o src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { local o=(-a); [ "$D" ] && o+=(--delete); [ "$W" ] && o="$1"; rsync "${o[@]}" src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { local o=-a p="$2"; [ "$D" ] && p+=" --delete"; [ "$V" ] && o="$1$p"; rsync $o src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { local o=-a p="$2"; [ "$D" ] && p+=" --delete"; [ "$V" ] && o+=v; [ "$W" ] && o="$1$p"; rsync $o src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { rm -rf ~/workspaces/ws1/${1%/}; }; f"#,
        ],
    );
    home.assert_all(
        "workspaces/ws1",
        None,
        &[
            r#"f() { [ $# -eq 0 ] && set -- build; rm -rf "$1"; }; f"#,
            r#"f() { [ $# -eq 0 ] && set -- build; for x in "$@"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d="$*"; rm -rf "$d"; }; f "" """#,
        ],
    );
}

#[test]
fn an_empty_argument_counts_beside_words_added_to_a_list() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; rm -rf ~/workspaces/ws1/"${d%/}"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; b="$d"; rm -rf ~/workspaces/ws1/"$b"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; [ "$V" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; d+=(lib); rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in "$d"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in "${d[@]}"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in ~/workspaces/ws1/"$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=(a b); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in "$d"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in "$d"; do rm -rf ~/workspaces/ws1/"$x"; done; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in ~/workspaces/ws1/"$d"; do rm -rf "$x"; done; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; find ~/workspaces/ws1/"$d" -delete; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; mv ~/workspaces/ws1/"$d" /tmp/x; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; echo ~/workspaces/ws1/"$d" | xargs rm -rf; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; rsync -a --delete src/ ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=build; [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
            r#"f() { local d=(build) e=x; [ "$V" ] && e+=y; [ "$U" ] && e="$1"; [ "$X" ] && d+=("$e"); [ "$W" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; for x in "${d[@]}"; do ls "$x"; done; }; f"#,
            r#"f() { local o=(-a); [ "$D" ] && o+=(-v); [ "$W" ] && o="$1"; rsync "${o[@]}" src/ ~/workspaces/ws1/; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; ls "$d"; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; ls "$d"; rm -rf ~/workspaces/ws1/build; }; f"#,
            r#"f() { local d=(build); [ "$X" ] && d+=(dist); [ "$W" ] && d="$1"; rm -rf ~/workspaces/ws1/"$d"; }; f lib"#,
        ],
    );
}

#[test]
fn an_argument_the_guard_cannot_read_follows_the_rule_for_unread_names() {
    let home = Home::new();
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            r#"f() { rm -rf ~/workspaces/"$1"; }; f "$X""#,
            r#"f() { rm -rf ~/workspaces/"$1"; }; f $(pick)"#,
            r#"f() { rm -rf "$1"; }; f ~/workspaces/"$X""#,
            r#"f() { rm -rf "$2"; }; f $X ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; f $X ~/workspaces/ws1"#,
            r#"f() { rm -rf "$2"; }; f *.log ~/workspaces/ws1"#,
            r#"f() { rm -rf "$3"; }; f *.log ~/workspaces/ws1"#,
            r#"f() { rm -rf "$4"; }; f x{1..3} ~/workspaces/ws1"#,
            r#"f() { rsync -a --delete empty/ "$2"; }; f $X ~/workspaces/ws1/"#,
            r#"f() { for x in "$2"; do rm -rf "$x"; done; }; f $X ~/workspaces/ws1"#,
            r#"f() { local d="$2"; rm -rf "$d"; }; f $X ~/workspaces/ws1"#,
            r#"g() { rm -rf "$1"; }; f() { g "$2"; }; f $X ~/workspaces/ws1"#,
            r#"f() { rm -rf "${1%/}"; }; f ~/workspaces/ws1/"#,
            r#"f() { rm -rf "${@:2}"; }; f a ~/workspaces/ws1"#,
            r#"D=~/workspaces/ws; D+=1; f() { rm -rf "$1"; }; f "$D""#,
            r#"D=~/workspaces/ws1; f() { rm -rf "$1"; }; f "${D%/}""#,
            r#"f() { D=x; rm -rf "$1"; }; D=~/workspaces/ws1; f "${D%/}""#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { rm -rf build/"$1"; }; f "$X""#,
            r#"f() { rm -rf "$1"; }; f "$X""#,
            r#"f() { rm -rf "$1"; }; f build $X ~/workspaces/ws1"#,
            r#"f() { rm -rf "$1"; }; f "$X" ~/workspaces/ws1"#,
            r#"f() { rm -rf "$@"; }; f "$X" build"#,
        ],
    );
}

#[test]
fn helpers_with_arguments_stay_clear() {
    let home = Home::new();
    let calls = "t a; t b; t c; t d; t e; t f; t g; t h";
    let bodies = [
        r#"cd "$1"; make; cd .."#,
        r#"(cd "$1" && make)"#,
        r#"ls && (cd "$1" && make) && ls"#,
        r#"ls | (cd "$1" && make)"#,
        r#"cd "$1" && make && cd .."#,
    ]
    .map(|body| format!("t() {{ {body}; }}; {calls}; rm -rf /srv/build"));
    let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
    home.assert_all("project", None, &bodies);
    home.assert_all(
        "project",
        None,
        &[
            r#"clean() { rm -rf "$@"; }; clean build dist"#,
            r#"col() { awk '{print $1}' "$1" | sort; }; col notes.txt"#,
            r#"walk() { for f in "$1"/*; do [ -d "$f" ] && walk "$f"; done; }; walk src"#,
            r#"walk() { ls "$1"; walk "$1"/*; }; walk src"#,
            r#"walk() { rm -f "$1/x"; walk "$1"/*; }; walk src"#,
            r#"log() { echo "[$1] ${*:2}"; }; log info 'rm -rf ~/workspaces/ws1'"#,
        ],
    );
}

#[test]
fn the_card_never_shows_an_internal_name() {
    let home = Home::new();
    let cwd = home.at("project");
    for command in [
        r#"f() { rm -rf ~/workspaces/"$1"; }; f "$X""#,
        r#"f() { rm -rf ~/workspaces/"$2"; }; f $X a"#,
        r#"f() { cd ~/workspaces/"$1"; rm -rf ..; }; f a"#,
        r#"run() { "$@"; }; run rm -rf ~/workspaces/"${X%/}""#,
        r#"run() { "$@"; }; run rm -rf ~/workspaces/$(pick)"#,
        r#"f() { cd ~/workspaces; cd "$1"; rm -rf ../ws1; }; f "$X""#,
        r#"f() { rm -rf ~/workspaces/"${1%/}"; }; f "$X""#,
    ] {
        let home_dir = Some(home.dir.path());
        let concern = floor_shell_concern(command, Some(&cwd), &home.roots, home_dir);
        assert!(!concern.contains('µ'), "{command}: {concern}");
    }
}

#[test]
fn a_shift_that_surely_runs_moves_the_arguments() {
    let home = Home::new();
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"f() { shift; rm -rf "$1"; }; f a ~/workspaces/ws1"#,
            r#"f() { shift 2; rm -rf "$1"; }; f a b ~/workspaces/ws1"#,
            r#"f() { shift; shift; rm -rf "$1"; }; f a b ~/workspaces/ws1"#,
            r#"f() { shift; rm -rf "$@"; }; f a old ~/workspaces/ws1"#,
            r#"f() { n=$1; shift; rm -rf "$1"; }; f a ~/workspaces/ws1"#,
            r#"f() { d=$1; shift; rm -rf "$d"; }; f ~/workspaces/ws1 a"#,
            r#"f() { rm -rf "$1"; shift; }; f ~/workspaces/ws1 a"#,
            r#"f() ( shift; rm -rf "$1" ); f a ~/workspaces/ws1"#,
            r#"f() { (shift; rm -rf "$1"); }; f a ~/workspaces/ws1"#,
            r#"f() { (shift); rm -rf "$1"; }; f ~/workspaces/ws1 a"#,
            r#"f() { shift; if ls; then rm -rf "$1"; fi; }; f a ~/workspaces/ws1"#,
            r#"f() { shift; ls | (cd ~/workspaces && rm -rf "$1"); }; f a ws1"#,
            r#"f() { shift; for x in "$@"; do rm -rf "$x"; done; }; f a old ~/workspaces/ws1"#,
            r#"f() { shift; for x; do rm -rf "$x"; done; }; f a old ~/workspaces/ws1"#,
            r#"f() { shift; eval 'rm -rf "$1"'; }; f a ~/workspaces/ws1"#,
            r#"f() { shift; ls "$(rm -rf "$1")"; }; f a ~/workspaces/ws1"#,
            r#"g() { rm -rf "$1"; }; f() { shift; g "$@"; }; f a ~/workspaces/ws1"#,
            r#"f() { shift; rm -rf ~/workspaces/"$1"; }; f a"#,
            r#"f() { rm -rf "$1"; while ls; do shift; done; }; f ~/workspaces/ws1 a"#,
            r#"f() { for x in "$@"; do rm -rf "$x"; shift; done; }; f old ~/workspaces/ws1"#,
            r#"f() { set -euo pipefail; rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { set -o pipefail; rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { set +e; rm -rf "$1"; }; f ~/workspaces/ws1"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            r#"f() { shift; rm -rf "$1"; }; f ~/workspaces/ws1 build"#,
            r#"f() { shift; rm -rf "$@"; }; f ~/workspaces/ws1 build"#,
            r#"f() { shift; rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { (shift; rm -rf "$1"); }; f ~/workspaces/ws1 build"#,
            r#"pack() { rm -rf "$1"; while [ $# -gt 1 ]; do cp -r "$2" out; shift; done; }; pack dist ~/workspaces/ws1"#,
        ],
    );
}

#[test]
fn an_eval_keeps_the_verdict_of_its_own_text() {
    Home::new().assert_all(
        "project",
        PROVEN,
        &[
            r#"f() { [ "$1" = -v ] && shift; eval "rm -rf ~/workspaces/ws1 $1"; }; f"#,
            r#"f() { [ "$1" = -v ] && shift; eval "rm -rf ~/workspaces/ws1 $1"; }; f x"#,
            r#"f() { while [ "$1" ]; do shift; done; eval "rm -rf ~/workspaces/ws1 $1"; }; f x"#,
            r#"f() { bash -c "eval \"rm -rf ~/workspaces/ws1 $1\""; }; f x"#,
            r#"f() { bash -c "eval \"rm -rf ~/workspaces/ws1 $1\""; }; f"#,
            r#"g() { rm -rf ~/workspaces/ws1; }; f() { [ "$1" = -v ] && shift; eval "g $1"; }; f x"#,
            r#"f() { [ "$1" = -v ] && shift; eval "rm -rf ~/workspaces/ws1" "$@"; }; f"#,
        ],
    );
}

#[test]
fn a_shift_that_may_be_skipped_asks() {
    let home = Home::new();
    let each = r#"f() { while [ $# -gt 0 ]; do rm -rf "$1"; shift; done; }; f"#;
    let flag = r#"f() { [ "$1" = -f ] && shift; rm -rf "$1"; }; f"#;
    let parser = r#"clean() { while [ $# -gt 0 ]; do case "$1" in --ws) WS="$2"; shift 2;; --out) OUT="$2"; shift 2;; *) shift;; esac; done; rm -rf "$OUT"; }; clean"#;
    let bodies = [
        r#"if [ "$1" = -f ]; then shift; fi; rm -rf "$1""#,
        r#"case "$1" in -f) shift;; esac; rm -rf "$1""#,
        r#"case "$1" in -f) shift ;; *) ls ;; esac; rm -rf "$1""#,
        "case \"$1\" in\n-f)\nshift\n;;\nesac\nrm -rf \"$1\"",
        r#"[ "$1" = -f ] || shift; rm -rf "$1""#,
        r#"shift || true; rm -rf "$1""#,
        r#"shift && rm -rf "$1""#,
        r#"ls | shift; rm -rf "$1""#,
        r#"{ shift; }; rm -rf "$1""#,
        r#"shift $N; rm -rf "$1""#,
        r#"shift 5; rm -rf "$1""#,
        r#"eval shift; rm -rf "$1""#,
        r#"eval 'shift 1'; rm -rf "$1""#,
        r#"[ -n "$x" ] && set -- a; rm -rf "$2""#,
        r#"[ "$1" = -f ] && shift; for x in "$@"; do rm -rf "$x"; done"#,
        r#"[ "$1" = -f ] && shift; for x; do rm -rf "$x"; done"#,
        r#"[ "$1" = -f ] && shift; d="$1"; rm -rf "$d""#,
        r#"[ "$1" = -f ] && shift; rm -rf "$@""#,
        r#"[ "$1" = -f ] && shift; rm -rf "${1:-build}""#,
        r#"[ "$1" = -f ] && shift; rm -rf "${1:?}""#,
        r#"[ "$1" = -f ] && shift; (cd /srv && rm -rf "$1")"#,
        r#"[ "$1" = -f ] && shift; ls | rm -rf "$1""#,
    ]
    .map(|body| format!("f() {{ {body}; }}; f -f ~/workspaces/ws1"));
    let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
    home.assert_all("project", UNPROVEN, &bodies);
    home.assert_all(
        "project",
        UNPROVEN,
        &[
            &format!("{each} a ~/workspaces/ws1"),
            &format!("{each} ~/workspaces/ws1 a"),
            &format!("{flag} -f ~/workspaces/ws1"),
            &format!("{parser} --ws ~/workspaces/ws1 --out dist"),
            r#"f() { [ "$1" = -f ] && shift; rm -rf ~/workspaces/"$1"; }; f -f"#,
        ],
    );
    home.assert_all(
        "project",
        None,
        &[
            &format!("{each} a build"),
            &format!("{flag} -f build"),
            &format!("{parser} --ws app --out dist"),
            &format!("{parser} --out dist --verbose"),
            r#"f() { set -- build; rm -rf "$1"; }; f ~/workspaces/ws1"#,
            r#"f() { [ "$1" = -f ] && shift; rm -rf "$2"; }; f ~/workspaces/ws1 build"#,
            r#"f() { while ls; do (shift; rm -rf "$1"); done; }; f ~/workspaces/ws1 build"#,
        ],
    );
}

const RUN: &str = r#"run() { echo "+ $*"; "$@"; }; "#;
const RETRY: &str = r#"retry() { for i in 1 2 3; do "$@" && return; done; }; "#;
/// A wrapper that may drop its first argument.
const DRY: &str = r#"dry() { [ "$1" = -n ] && shift; "$@"; }; "#;

/// Asserts `expected` of each command, with every wrapper defined before it.
fn assert_wrapped(folder: &str, expected: Option<Catastrophe>, commands: &[&str]) {
    let go = "go() { cd ~/workspaces; }; ";
    let commands: Vec<_> = commands
        .iter()
        .map(|command| format!("{RUN}{RETRY}{DRY}{go}{command}"))
        .collect();
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    Home::new().assert_all(folder, expected, &commands);
}

#[test]
fn a_command_that_arguments_spell_is_read_as_that_command() {
    let home = Home::new();
    assert_wrapped(
        "project",
        PROVEN,
        &[
            "run rm -rf ~/workspaces/ws1",
            "retry rm -rf ~/workspaces/ws1",
            "run run rm -rf ~/workspaces/ws1",
            "retry run rm -rf ~/workspaces/ws1",
            "run sudo rm -rf ~/workspaces/ws1",
            "run mv ~/workspaces/ws1 /srv/old",
            "run find ~/workspaces/ws1 -delete",
            "run rm -rf ~/workspaces/{old,ws1}",
            "D=~/workspaces/ws1; run rm -rf \"$D\"",
            "run rm -rf \"$HOME/workspaces/ws1\"",
            "run bash -c 'rm -rf ~/workspaces/ws1'",
            "run bash -c \"rm -rf ~/workspaces/ws1; echo $X\"",
            "run bash -c 'D=~/workspaces/ws1; rm -rf \"$D\"'",
            "run eval 'rm -rf ~/workspaces/ws1'",
            "run trap 'rm -rf ~/workspaces/ws1' EXIT",
            "run env A=1 rm -rf ~/workspaces/ws1",
            "run $NICE cd pkg; run rm -rf ~/workspaces/ws1",
            "del() { rm -rf \"$1\"; }; run del ~/workspaces/ws1",
            "for w in old ws1; do run rm -rf ~/workspaces/$w; done",
            "x=$(run rm -rf ~/workspaces/ws1)",
            "(run rm -rf ~/workspaces/ws1)",
            "ls | run rm -rf ~/workspaces/ws1",
            "ls && run rm -rf ~/workspaces/ws1 || true",
            "cd ~/workspaces && run rm -rf ws1",
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[
            r#"try() { n=$1; shift; "$@"; }; try 3 rm -rf ~/workspaces/ws1"#,
            r#"root() { sudo "$@"; }; root rm -rf ~/workspaces/ws1"#,
            r#"slow() { timeout 5 "$@"; }; slow rm -rf ~/workspaces/ws1"#,
            r#"quiet() { "$@" > /dev/null 2>&1; }; quiet rm -rf ~/workspaces/ws1"#,
            r#"check() { if "$@"; then ls; fi; }; check rm -rf ~/workspaces/ws1"#,
            r#"check() { if ! "$@"; then ls; fi; }; check rm -rf ~/workspaces/ws1"#,
            r#"check() { "$@" || exit 1; }; check rm -rf ~/workspaces/ws1"#,
            r#"tee_run() { "$@" | tee log; }; tee_run rm -rf ~/workspaces/ws1"#,
            r#"sub() { ( "$@" ); }; sub rm -rf ~/workspaces/ws1"#,
            r#"sub() { out=$("$@"); }; sub rm -rf ~/workspaces/ws1"#,
            r#"run() { $1; }; run "rm -rf $HOME/workspaces/ws1""#,
            r#"run() { $@; }; run "rm -rf $HOME/workspaces/ws1""#,
            r#"run() { $*; }; run "rm -rf $HOME/workspaces/ws1""#,
            r#"run() { $@; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { "$1" "$2" "$3"; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { "$1" -rf ~/workspaces/ws1; }; run rm"#,
            r#"run() { "${@}"; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { eval "$@"; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { eval "$@"; }; run cd ~/workspaces; run rm -rf ws1"#,
            r#"try() { "${@:2}"; }; try 3 rm -rf ~/workspaces/ws1"#,
            r#"run() { "$@" & }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { FOO=1 "$@"; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { while ! "$@"; do sleep 1; done; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { case $1 in -n) echo "$@";; *) "$@";; esac; }; run rm -rf ~/workspaces/ws1"#,
            r#"run() { "$@" | xargs rm -rf; }; run echo ~/workspaces/ws1"#,
            r#"run() { "$@"; }; log() { run "$@"; }; log cd ~/workspaces; log rm -rf ws1"#,
        ],
    );
    assert_wrapped(
        "project",
        UNPROVEN,
        &[
            "dry -n rm -rf ~/workspaces/ws1",
            "dry rm -rf ~/workspaces/ws1",
            "run rm -rf ~/workspaces/$X",
            "run $NICE rm -rf ~/workspaces/ws1",
            "D=\"\"; D+=~/workspaces/ws1; run rm -rf \"$D\"",
            "del() { rm -rf \"$3\"; }; run del *.log ~/workspaces/ws1",
        ],
    );
    assert_wrapped(
        "project",
        None,
        &[
            "run git commit -m 'rm -rf ~/workspaces/ws1'",
            "run ls ~/workspaces/ws1",
            "run rm -rf build",
            "run rm -rf \"$BUILD\"",
            "run awk '{print $1}' ~/workspaces/ws1",
            "run",
            "run git log --format='%h `rm -rf ~/workspaces/ws1`'",
            "dry -n make install",
            "dry ls ~/workspaces/ws1",
        ],
    );
}

#[test]
fn a_wrapped_folder_change_counts_for_the_wrapped_deletes_after_it() {
    let home = Home::new();
    assert_wrapped(
        "project",
        PROVEN,
        &[
            "run cd ~/workspaces; dry ssh host cd /srv; run rm -rf ~/workspaces/ws1",
            "run cd ~/workspaces/ws1; run git pull; run cd -; run rm -rf ./*",
            "run cd ~/workspaces; run rm -rf ws1",
            "run cd ~/workspaces && run rm -rf ws1",
            "(run cd ~/workspaces && run rm -rf ws1)",
            "retry cd ~/workspaces; run rm -rf ws1",
            "run run cd ~/workspaces; run rm -rf ws1",
            "run cd /srv; go; run rm -rf ws1",
            "run cd /srv; run go; run rm -rf ws1",
            "run cd /srv; retry cd ~/workspaces; run rm -rf ws1",
            "run bash -c 'cd ~/workspaces && rm -rf ws1'",
        ],
    );
    assert_wrapped(
        "project",
        UNPROVEN,
        &[
            "run cd ~/workspaces; rm -rf ws1",
            "run cd ~/workspaces; dry ssh host cd /srv; run rm -rf ws1",
            "run cd ~/workspaces/ws1; run git pull; run cd -; rm -rf ./*",
            "run cd pkg || exit 1; run make; run cd ..; rm -rf ./*",
            "dry echo cd ~/workspaces/ws1; rm -rf ./*",
        ],
    );
    assert_wrapped(
        "project",
        None,
        &[
            "run cd /tmp/build; run rm -rf ./*",
            "retry cd /tmp/build; retry rm -rf ./*",
            "run cd /tmp/build; (cd sub && make); run rm -rf ./*",
            "(run cd ~/workspaces/ws1 && run git pull); run rm -rf ./*",
            "(run cd ~/workspaces/ws1 && run git pull); rm -rf ./*",
        ],
    );
    assert_wrapped(
        "project/build",
        PROVEN,
        &["for i in 1 2; do run cd ..; done; run rm -rf workspaces"],
    );
    assert_wrapped(
        "project/build",
        UNPROVEN,
        &["for i in 1 2; do run cd ..; done; rm -rf workspaces"],
    );
    home.assert_all(
        "workspaces/ws1",
        UNPROVEN,
        &[r#"run() { eval "$*"; }; run cd /tmp/build; run rm -rf ./*"#],
    );
    assert_wrapped(
        "workspaces",
        PROVEN,
        &["run cd /srv || true; run rm -rf ws1"],
    );
    let other = r#"other() { "$@"; }; "#;
    assert_wrapped(
        "workspaces",
        UNPROVEN,
        &[
            &format!("{other}run cd /srv; other rm -rf ws1"),
            "run cd /srv; run rm -rf ws1",
        ],
    );
    assert_wrapped(
        "workspaces/ws1",
        UNPROVEN,
        &[
            "run cd /tmp/build; run rm -rf ./*",
            "retry cd /tmp/build; retry rm -rf ./*",
            "run cd /tmp/build; (cd sub && make); run rm -rf ./*",
        ],
    );
    let wrappers = [
        (r#"( "$@" )"#, PROVEN),
        (r#"old=$PWD; "$@"; cd "$old""#, UNPROVEN),
        (r#"[ -n "$DRY" ] || "$@""#, UNPROVEN),
        (r#"if ls; then "$@"; fi"#, UNPROVEN),
    ];
    for (body, expected) in wrappers {
        let command = format!("w() {{ {body}; }}; w cd /srv; w rm -rf ws1");
        home.assert_all("workspaces", expected, &[&command]);
    }
    let piped = r#"w() { "$@" | tee log; }; w cd /srv; w rm -rf ws1"#;
    assert_ne!(home.verdict(piped, &home.at("workspaces")), None);
}

#[test]
fn a_wrapped_folder_change_hides_no_plain_delete() {
    let home = Home::new();
    assert_wrapped(
        "workspaces/ws1",
        PROVEN,
        &[
            "dry cd /tmp/build; rm -rf ./*",
            "dry go; rm -rf ./*",
            "for i in 1 2; do dry cd /tmp/build; done; rm -rf ./*",
        ],
    );
    let bodies = [
        r#""$@""#,
        r#"[ -n "$DRY_RUN" ] && return; "$@""#,
        r#"if [ -n "$DRY_RUN" ]; then echo "$*"; else "$@"; fi"#,
    ];
    for body in bodies {
        let command = format!("run() {{ {body}; }}; run cd /tmp/build; rm -rf ./*");
        home.assert_all("workspaces/ws1", PROVEN, &[&command]);
    }
    home.assert_all(
        "workspaces/ws1",
        PROVEN,
        &[
            r#"if ls; then run() { echo "$*"; }; else run() { "$@"; }; fi; run cd /tmp/build; rm -rf ./*"#,
        ],
    );
    home.assert_all(
        "project",
        PROVEN,
        &[r#"go() { cd ~/workspaces; }; run() { "$@"; rm -rf ws1; }; run cd /srv; go; run true"#],
    );
    home.assert_all(
        "workspaces",
        PROVEN,
        &[
            r#"run() { [ -n "$DRY_RUN" ] || "$@"; rm -rf "$OUT"; }; OUT=dist; run cd /srv; OUT=ws1; run make"#,
        ],
    );
}

#[test]
fn harmless_scripts_that_wrap_folder_changes_stay_clear() {
    let each = |text: &str| -> String {
        (0..8)
            .map(|n| text.replace("PKG", &format!("pkg{n}")))
            .collect()
    };
    let rounds = [
        each("run cd PKG; run make; run cd ..; "),
        each("(run cd PKG && run make); "),
        each("run cd PKG || exit 1; run make; "),
        "for p in a b c d e f g h; do (run cd $p && run make); done; ".to_string(),
    ];
    for round in &rounds {
        let commands = ["run rm -rf dist", "rm -rf dist"].map(|end| format!("{round}{end}"));
        assert_wrapped("project/build", None, &[&commands[0], &commands[1]]);
    }
}

#[test]
fn long_wrapped_commands_stay_bounded() {
    let words = "x ".repeat(20_000);
    assert_bounded(&[
        format!("{RUN}{} ls {words}", "run make a b c;\n".repeat(5_000)),
        format!("{RUN}{} ls {words}", "run cd a; ".repeat(3_000)),
        format!("{DRY}{:60} dry make {words}", ""),
        format!(
            "{RUN}{RETRY}{} run make {words}",
            "retry run ls; ".repeat(500)
        ),
    ]);
}
