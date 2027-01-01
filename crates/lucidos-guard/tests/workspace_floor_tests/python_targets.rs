//! Verdicts for the folders that Python code deletes.

use super::{create_workspace, PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{floor_python_verdict, Catastrophe};
use std::path::Path;

fn python_verdict(code: &str, cwd: &Path, home: Option<&Path>) -> Option<Catastrophe> {
    floor_python_verdict(code, Some(cwd), &[], home)
}

/// The code whose verdict differs from `expected`, run beside a workspace
/// called `my-workspace`, which is also in the home folder.
fn wrong(codes: &[&str], expected: Option<Catastrophe>) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir_all(temp.path().join("my-workspace/target/deep")).unwrap();
    codes
        .iter()
        .filter(|code| python_verdict(code, temp.path(), Some(temp.path())) != expected)
        .map(|code| code.to_string())
        .collect()
}

#[test]
fn a_folder_below_a_workspace_is_judged_as_itself() {
    let wrong = wrong(
        &[
            "ROOT = Path('my-workspace')\nshutil.rmtree(ROOT / 'target')",
            "ROOT = 'my-workspace'\nshutil.rmtree(ROOT + '/target')",
            "ROOT = 'my-workspace'\nshutil.rmtree(os.path.join(ROOT, 'target'))",
            "ROOT = 'my-workspace'\nshutil.rmtree(Path(ROOT, 'target', 'deep'))",
            "ROOT = 'my-workspace'\nT = os.path.join(ROOT, 'target')\nshutil.rmtree(T)",
            "ROOT = Path('my-workspace')\nT = ROOT / 'target'\nshutil.rmtree(T)",
            "ROOT = Path('my-workspace')\nT = ROOT / 'target'\nshutil.rmtree(str(T / 'deep'))",
            "ROOT = 'my-workspace'\nROOT += '/target'\nshutil.rmtree(ROOT)",
            "ROOT = Path('my-workspace')\nROOT /= 'target'\nshutil.rmtree(ROOT)",
            "shutil.rmtree(Path('my-workspace') / 'target', ignore_errors=True)",
            "shutil.rmtree(\n    Path('my-workspace')\n    / 'target',\n)",
            "shutil.rmtree(Path('~/my-workspace').expanduser() / 'target')",
            "shutil.rmtree(os.path.expanduser('~/my-workspace') + '/target')",
            "shutil.rmtree(Path('my-workspace/target/deep').parent)",
            "shutil.rmtree(Path('~/build/..').expanduser().parent)",
            "def clean():\n    shutil.rmtree(ROOT / 'target')\nROOT = Path('my-workspace')\nclean()",
            "shutil.rmtree('my-' 'other')",
            "t = os.path.abspath('scratch')\nshutil.rmtree(os.path.join('my-workspace', t))",
            "shutil.rmtree(Path('my-workspace') / Path('scratch').resolve())",
            "shutil.rmtree(Path('my-workspace') / Path('scratch').absolute())",
        ],
        None,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_workspace_read_in_full_is_refused() {
    let wrong = wrong(
        &[
            "shutil.rmtree(os.path.expanduser('~/my-workspace'))",
            "p = os.path.expanduser('~/my-workspace')\nshutil.rmtree(p)",
            "p = '~/my-workspace'\nshutil.rmtree(os.path.expanduser(p))",
            "shutil.rmtree(Path('~/my-workspace').expanduser())",
            "p = Path('~/my-workspace').expanduser()\nshutil.rmtree(p)",
            "shutil.rmtree(Path('staging') / Path('~/my-workspace').expanduser())",
            "shutil.rmtree(os.path.join('staging', os.path.expanduser('~/my-workspace')))",
            "p = os.path.expanduser('~/my-workspace')\nshutil.rmtree(Path('staging', p))",
            "shutil.rmtree(Path('my-workspace'))",
            "p = Path('my-workspace')\nshutil.rmtree(p)",
            "shutil.rmtree(pathlib.Path('my-workspace').resolve())",
            "p = pathlib.Path('my-workspace')\nshutil.rmtree(p.resolve())",
            "p = 'my-workspace'\np = os.path.abspath(p)\nshutil.rmtree(p)",
            "shutil.rmtree('my-workspace', ignore_errors=True)",
            "shutil.rmtree(path='my-workspace')",
            "shutil.rmtree('''my-workspace''')",
            "shutil.rmtree('my-' 'workspace')",
            "shutil.rmtree(('my-workspace'))",
            "shutil.rmtree(\n    'my-workspace'  # the cleanup target\n)",
            "BASE = Path('.')\nshutil.rmtree(BASE / 'my-workspace')",
            "NAME = 'my-workspace'\nshutil.rmtree('./' + NAME)",
            "ROOT = Path('my-workspace')\nT = ROOT / 'target'\nshutil.rmtree(T.parent)",
            "shutil.rmtree(Path('my-workspace/target').absolute().parent)",
            "shutil.rmtree(Path('my-workspace/target').parent.resolve(strict=True))",
            "shutil.rmtree(Path('my-workspace').resolve().parent)",
            "shutil.rmtree(str(Path('my-workspace')))",
            "shutil.rmtree(os.path.join('elsewhere', os.path.expanduser('.'), '..', 'my-workspace'))",
            "shutil.rmtree(os.path.join('elsewhere', os.path.abspath('my-workspace')))",
        ],
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_parent_of_an_absolute_path_is_the_real_folder() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let verdict = |code: &str| python_verdict(code, &root.join("data"), None);
    for folder in [
        "os.path.abspath('.')",
        "os.path.realpath('.')",
        "os.path.abspath(os.path.normpath('.'))",
    ] {
        assert_eq!(
            verdict(&format!("shutil.rmtree(Path({folder}).parent)")),
            PROVEN,
            "{folder}"
        );
        assert_eq!(
            verdict(&format!("shutil.rmtree(Path({folder}) / 'cache')")),
            None
        );
    }
}

#[test]
fn an_absolute_path_is_read_as_python_builds_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir_all(root.join("target/deep")).unwrap();
    let verdict = |code: &str| python_verdict(code, &root.join("target"), None);
    for code in [
        "shutil.rmtree(Path('..') / os.path.abspath('.'))",
        "shutil.rmtree(Path('..') / Path('.').resolve())",
        "shutil.rmtree(os.path.join('..', os.path.abspath('.')))",
        "shutil.rmtree(Path('deep/..').absolute().parent)",
    ] {
        assert_eq!(verdict(code), None, "{code}");
    }
    assert_eq!(
        verdict("shutil.rmtree(Path('deep/..').resolve().parent)"),
        PROVEN
    );
    let from_deep = |code: &str| python_verdict(code, &root.join("target/deep"), None);
    for code in [
        "shutil.rmtree(Path('.').absolute().parent.parent)",
        "shutil.rmtree((Path('.').absolute().parent / 'x').parent.parent)",
        "shutil.rmtree(Path(os.path.normpath(Path('..').absolute())).parent)",
    ] {
        assert_eq!(from_deep(code), PROVEN, "{code}");
    }
}

#[cfg(unix)]
#[test]
fn only_a_resolved_path_has_the_parent_of_its_link_target() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir_all(temp.path().join("releases/1")).unwrap();
    std::os::unix::fs::symlink(temp.path().join("releases/1"), root.join("current")).unwrap();
    let wrong = |folders: &[&str], expected: Option<Catastrophe>| -> Vec<String> {
        folders
            .iter()
            .map(|folder| format!("shutil.rmtree(({folder}).parent)"))
            .filter(|code| python_verdict(code, temp.path(), Some(temp.path())) != expected)
            .collect()
    };
    let missed = wrong(
        &[
            "Path('my-workspace/current')",
            "Path(os.path.abspath('my-workspace/current'))",
            "Path('my-workspace/current').absolute()",
            "Path('~/my-workspace/current').expanduser()",
            "Path('my-workspace').resolve() / 'current'",
            "Path(os.path.realpath('my-workspace')) / 'current'",
        ],
        PROVEN,
    );
    assert!(missed.is_empty(), "{missed:#?}");
    let refused = wrong(
        &[
            "Path('my-workspace/current').resolve()",
            "Path(os.path.realpath('my-workspace/current'))",
        ],
        None,
    );
    assert!(refused.is_empty(), "{refused:#?}");
}

#[cfg(unix)]
#[test]
fn abspath_and_normpath_drop_a_dot_dot_before_the_link_is_followed() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir_all(root.join("build")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::os::unix::fs::symlink(root.join("data"), root.join("build/link")).unwrap();
    let verdict = |code: &str| python_verdict(code, &root, None);
    for code in [
        "shutil.rmtree(os.path.abspath('build/link/..'))",
        "shutil.rmtree(os.path.normpath('build/link/..'))",
        "shutil.rmtree(Path(os.path.abspath('build/link/..')))",
        "p = os.path.normpath('build/./link/../')\nshutil.rmtree(p)",
        "shutil.rmtree(os.path.normpath(Path('build').resolve() / 'link' / '..'))",
        "shutil.rmtree(os.path.abspath(Path('build').resolve() / 'link/..'))",
        "shutil.rmtree(os.path.normpath(Path('build/').resolve() / 'link' / '..'))",
        "shutil.rmtree(os.path.normpath(str(Path('build//').resolve()) + '/link/..'))",
    ] {
        assert_eq!(verdict(code), None, "{code}");
    }
    for code in [
        "shutil.rmtree('build/link/..')",
        "shutil.rmtree(os.path.realpath('build/link/..'))",
        "shutil.rmtree(os.path.abspath('build/..'))",
        "shutil.rmtree(os.path.normpath('build/link/../..'))",
        "shutil.rmtree(Path(os.path.abspath('build/link/..')).parent)",
        "shutil.rmtree(os.path.normpath(Path('build').resolve() / '..'))",
        "shutil.rmtree(os.path.normpath(Path('build').resolve() / 'link' / '..' / '..'))",
        "shutil.rmtree(os.path.normpath(Path('build/link').resolve() / '..'))",
    ] {
        assert_eq!(verdict(code), PROVEN, "{code}");
    }
}

/// Text glued onto a name changes that name, so its parent is the folder
/// that holds the name. After `.resolve()` that is the real folder.
#[cfg(unix)]
#[test]
fn a_name_with_text_glued_on_has_the_folder_of_that_name_as_parent() {
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    std::fs::create_dir_all(root.join("build/sub")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::os::unix::fs::symlink(root.join("data"), root.join("build/link")).unwrap();
    let verdict = |code: &str| python_verdict(code, &root, None);
    for code in [
        "shutil.rmtree(Path(str(Path('build/sub').resolve()) + 'x').parent)",
        "shutil.rmtree(str(Path('build').resolve()) + '/cache')",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + '/x').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + '/' + name).parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x' + '/y').parent)",
        "shutil.rmtree(Path('build/' + name).parent)",
        "shutil.rmtree(Path('build/sub' + name).parent)",
        "shutil.rmtree(Path(os.path.join('build', name)).parent)",
        "shutil.rmtree((Path('build') / name).parent)",
        "shutil.rmtree((Path('build/link').resolve() / name).parent)",
        "p = Path('build')\np /= name\nshutil.rmtree(p.parent)",
    ] {
        assert_eq!(verdict(code), None, "{code}");
    }
    for code in [
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x').parent)",
        "shutil.rmtree(Path(str(Path('build/link/').resolve()) + 'x').parent)",
        "shutil.rmtree(Path(str(Path('build').resolve()) + 'x').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x' + 'y').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x/').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x//').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x/./').parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + '.').parent)",
        "p = str(Path('build/link').resolve())\np += '.bak'\nshutil.rmtree(Path(p).parent)",
        "shutil.rmtree(os.path.normpath(str(Path('build/link').resolve()) + 'x/..'))",
    ] {
        assert_eq!(verdict(code), PROVEN, "{code}");
    }
    for code in [
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + name).parent)",
        "shutil.rmtree(Path(str(Path('build/link').resolve()) + 'x/' + name).parent)",
        "shutil.rmtree(Path('build' + name).parent)",
    ] {
        assert_eq!(verdict(code), UNPROVEN, "{code}");
    }
}

#[test]
fn a_parent_above_the_home_folder_is_the_real_folder() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("people/me");
    std::fs::create_dir_all(&home).unwrap();
    create_workspace(temp.path(), "my-workspace");
    let elsewhere = tempfile::tempdir().unwrap();
    for folder in [
        "Path('~').expanduser().parent.parent / 'my-workspace'",
        "Path('~/').expanduser().parent.parent / 'my-workspace'",
        "Path('~/notes').expanduser().parent.parent.parent / 'my-workspace'",
    ] {
        assert_eq!(
            python_verdict(
                &format!("shutil.rmtree({folder})"),
                elsewhere.path(),
                Some(&home)
            ),
            PROVEN,
            "{folder}"
        );
    }
}

#[test]
fn a_partly_read_path_asks_at_the_part_that_was_read() {
    let wrong = wrong(
        &[
            "ROOT = Path('my-workspace')\nshutil.rmtree(ROOT / name)",
            "ROOT = Path('my-workspace')\nT = ROOT / name\nshutil.rmtree(T)",
            "ROOT = Path('my-workspace')\nshutil.rmtree(ROOT / name / 'target')",
            "ROOT = Path('my-workspace')\nshutil.rmtree((ROOT / name).parent)",
            "ROOT = 'my-workspace'\nshutil.rmtree(ROOT + suffix)",
            "ROOT = 'my-workspace'\nshutil.rmtree(os.path.join(ROOT, name))",
            "ROOT = 'my-workspace'\nshutil.rmtree(os.path.join(ROOT, f'{name}'))",
            "shutil.rmtree('my-workspace' if really else 'target')",
            "ROOT = 'my-workspace'\nROOT = pick(ROOT)\nshutil.rmtree(ROOT)",
            "def clean():\n    shutil.rmtree(ROOT)\nROOT = Path('my-workspace')\nclean()",
            "def clean():\n    shutil.rmtree(A)\n    shutil.rmtree(B)\nA = 'x'\nB = 'my-workspace'\nclean()",
        ],
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_value_from_another_branch_asks() {
    let wrong = wrong(
        &[
            "p = 'my-workspace'\nif dry:\n    p = 'scratch'\nshutil.rmtree(p)",
            "if a:\n    p = 'my-workspace'\nelse:\n    p = 'scratch'\nshutil.rmtree(p)",
            "if a:\n    p = 'my-workspace'\nelif b:\n    p = 'x'\nelse:\n    p = 'y'\nshutil.rmtree(p)",
            "p = 'my-workspace'\nfor x in y:\n    p = 'scratch'\nshutil.rmtree(p)",
            "p = 'my-workspace'\nwhile x:\n    p = 'scratch'\nshutil.rmtree(p)",
            "p = 'my-workspace'\ntry:\n    p = 'scratch'\nexcept OSError:\n    pass\nshutil.rmtree(p)",
            "p = 'my-workspace'\ndef other():\n    p = 'scratch'\nshutil.rmtree(p)",
            "p = 'my-workspace'\nif dry:\n    p = 'scratch'\nq = Path(p)\nshutil.rmtree(q)",
            "p = 'my-'\nif dry:\n    p = 'scratch'\np += 'workspace'\nshutil.rmtree(p)",
            "a = '.'\nb = 'my-workspace'\nif x:\n    a = 'o'\nif y:\n    b = 'z'\nshutil.rmtree(Path(a) / b)",
            "a = '.'\nb = 'y'\nif x:\n    a = 'o'\nif y:\n    b = 'my-workspace'\nshutil.rmtree(Path(a) / b)",
            "if a:\n    p = 'my-workspace'\nelse:\n    p = pick()\nshutil.rmtree(p)",
            "if a:\n\tp = 'my-workspace'\nelse:\n\tp = 'scratch'\nshutil.rmtree(p)",
        ],
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_loop_can_carry_a_value_past_a_later_one() {
    let wrong = wrong(
        &[
            "p = 'scratch'\nfor i in r:\n    if i:\n        p = 'my-workspace'\n    else:\n        shutil.rmtree(p)",
            "for i in r:\n    if i:\n        p = 'my-workspace'\n    else:\n        shutil.rmtree(p)",
            "for d in r:\n    if d:\n        p = 'my-workspace'\n        break\n    p = 'scratch'\nshutil.rmtree(p)",
            "for d in r:\n    p = 'my-workspace'\n    if d: break\n    p = 'scratch'\nshutil.rmtree(p)",
            "for d in r:\n    p = 'my-workspace'\n    if d:\n        continue\n    p = 'scratch'\nshutil.rmtree(p)",
        ],
        UNPROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_value_that_surely_was_replaced_stays_out() {
    let wrong = wrong(
        &[
            "p = 'my-workspace'\np = 'scratch'\nshutil.rmtree(p)",
            "if a:\n    p = 'my-workspace'\np = 'scratch'\nshutil.rmtree(p)",
            "if a:\n    p = 'my-workspace'\nelse:\n    p = 'scratch'\n    shutil.rmtree(p)",
            "if a:\n    p = 'my-workspace'\nelse:\n    shutil.rmtree(p)",
            "p = 'scratch'\nif a:\n    p = 'my-workspace'\nelif b:\n    shutil.rmtree(p)",
            "def a():\n    p = 'my-workspace'\ndef b():\n    p = 'scratch'\n    shutil.rmtree(p)",
            "def a():\n    p = 'my-workspace'\np = 'scratch'\ndef b():\n    shutil.rmtree(p)",
            "p = 'my-workspace'\nfor x in y:\n    if x: break\np = 'scratch'\nshutil.rmtree(p)",
            "for d in r:\n    p = 'my-workspace'\n    if d: continue\n    p = 'scratch'\n    shutil.rmtree(p)",
            "p = 'my-workspace'\nif dry:\n    p = 'scratch'\n    shutil.rmtree(p)",
            "p = 'my-workspace'\np: str = 'scratch'\nshutil.rmtree(p)",
            "p = 'my-workspace'\nfor p in ['a', 'b']:\n    shutil.rmtree(p)",
            "make(\n    p='my-workspace',\n)\np = 'scratch'\nshutil.rmtree(p)",
        ],
        None,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn more_forms_of_assignment_are_read() {
    let proven = wrong(
        &[
            "p: Path = Path('my-workspace')\nshutil.rmtree(p)",
            "p: 'Path' = 'my-workspace'\nshutil.rmtree(p)",
            "if dry:\n    p: str = 'my-workspace'\nshutil.rmtree(p)",
            "p = 'my-workspace'\nif dry: p = 'scratch'\nshutil.rmtree(p)",
        ],
        PROVEN,
    );
    assert!(proven.is_empty(), "{proven:#?}");
    let unproven = wrong(
        &[
            "p = 'scratch'\nif really: p = 'my-workspace'\nshutil.rmtree(p)",
            "if a: p = 'scratch'\nelse: p = 'my-workspace'\nshutil.rmtree(p)",
            "for p in ['scratch', 'my-workspace']:\n    shutil.rmtree(p)",
            "for p in ('my-workspace', 'scratch'):\n    shutil.rmtree(p)",
            "for p in ['scratch', 'my-workspace']: shutil.rmtree(p)",
            "for p in [\n    'scratch',\n    'my-workspace',\n]:\n    shutil.rmtree(p)",
            "ROOT = Path('.')\nfor n in ['a', 'my-workspace']:\n    shutil.rmtree(ROOT / n)",
            "for p in ['my-workspace']:\n    print(p)\nshutil.rmtree(p)",
            "with Path('my-workspace') as p:\n    shutil.rmtree(p)",
            "with open('x') as f, Path('my-workspace') as p:\n    shutil.rmtree(p)",
            "def clean():\n    shutil.rmtree(p)\nif x: p = 'my-workspace'\nclean()",
        ],
        UNPROVEN,
    );
    assert!(unproven.is_empty(), "{unproven:#?}");
}

/// A folder called `large` that is too large to search. The home folder is
/// elsewhere.
struct LargeFolder {
    temp: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl LargeFolder {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        for n in 0..2_100 {
            std::fs::create_dir_all(temp.path().join(format!("large/{n}"))).unwrap();
        }
        let home = tempfile::tempdir().unwrap();
        Self { temp, home }
    }

    fn verdict(&self, code: &str, roots: &[std::path::PathBuf]) -> Option<Catastrophe> {
        floor_python_verdict(code, Some(self.temp.path()), roots, Some(self.home.path()))
    }

    /// Each of `codes` finds only a registered workspace in the folder.
    fn assert_needs_a_real_find(&self, codes: &[&str]) {
        let root = self.temp.path().canonicalize().unwrap().join("large/0");
        for code in codes {
            assert_eq!(self.verdict(code, &[]), None, "{code}");
            let found = self.verdict(code, std::slice::from_ref(&root));
            assert!(found.is_some(), "{code}");
        }
    }
}

#[test]
fn a_large_folder_that_only_an_extra_value_names_needs_a_real_find() {
    let large = LargeFolder::new();
    large.assert_needs_a_real_find(&[
        "p = 'large'\nif full:\n    p = 'dist'\nshutil.rmtree(p)",
        "p: str = 'large'\nshutil.rmtree(p)",
        "for p in ['large', 'dist']:\n    shutil.rmtree(p)",
    ]);
    assert_eq!(large.verdict("p = 'large'\nshutil.rmtree(p)", &[]), PROVEN);
}

#[test]
fn a_step_to_a_folder_above_or_beside_is_followed() {
    let wrong_proven = wrong(
        &[
            "shutil.rmtree(Path('my-workspace/target/deep').parents[1])",
            "shutil.rmtree(Path('my-workspace/target').parents[0])",
            "shutil.rmtree(Path('my-workspace/target/deep').resolve().parents[ 1 ])",
            "shutil.rmtree(Path('x/y/z').parents[2] / 'my-workspace')",
            "shutil.rmtree(Path('scratch').with_name('my-workspace'))",
            "p = Path('scratch').resolve()\nshutil.rmtree(p.with_name('my-workspace'))",
            "shutil.rmtree(Path('.').joinpath('my-workspace'))",
            "shutil.rmtree(Path('x').joinpath('..', 'my-workspace'))",
            "shutil.rmtree(Path('scratch').with_stem('my-workspace'))",
            "shutil.rmtree(Path('my-workspace.bak').with_suffix(''))",
        ],
        PROVEN,
    );
    assert!(wrong_proven.is_empty(), "{wrong_proven:#?}");
    let wrong_clear = wrong(
        &[
            "shutil.rmtree(Path('my-workspace').with_name('scratch'))",
            "shutil.rmtree(Path('my-workspace').with_suffix('.bak'))",
            "shutil.rmtree(Path('my-workspace').with_stem('scratch'))",
            "shutil.rmtree(Path('my-workspace').joinpath('target'))",
            "shutil.rmtree(Path('my-workspace/target/deep/x').parents[1])",
            "shutil.rmtree(Path('scratch/x').with_name(name))",
        ],
        None,
    );
    assert!(wrong_clear.is_empty(), "{wrong_clear:#?}");
    let wrong_unproven = wrong(
        &[
            "shutil.rmtree(Path('my-workspace/target/deep').parents[n])",
            "shutil.rmtree(Path('my-workspace/target/deep').parents[-2])",
            "shutil.rmtree(Path('my-workspace/target/deep').resolve().parents[n])",
            "shutil.rmtree(Path('x/y').parents[n] / 'my-workspace')",
            "shutil.rmtree(Path('scratch').with_name(name))",
            "shutil.rmtree(Path('my-workspace').joinpath(name))",
        ],
        UNPROVEN,
    );
    assert!(wrong_unproven.is_empty(), "{wrong_unproven:#?}");
}

#[test]
fn a_large_folder_that_only_a_new_step_names_needs_a_real_find() {
    LargeFolder::new().assert_needs_a_real_find(&[
        "shutil.rmtree(Path('large/1/2').parents[1])",
        "shutil.rmtree(Path('x').with_name('large'))",
    ]);
}

#[test]
fn the_home_and_current_folder_are_read() {
    let wrong = wrong(
        &[
            "shutil.rmtree(Path.home() / 'my-workspace')",
            "shutil.rmtree(pathlib.Path.home().joinpath('my-workspace'))",
            "shutil.rmtree(str(Path.home()) + '/my-workspace')",
            "shutil.rmtree(os.path.join(Path.home(), 'my-workspace'))",
            "shutil.rmtree(Path('x') / Path.home() / 'my-workspace')",
            "HOME = Path.home()\nshutil.rmtree(HOME / 'my-workspace')",
            "shutil.rmtree(Path.cwd() / 'my-workspace')",
            "shutil.rmtree(pathlib.Path.cwd())",
            "shutil.rmtree(os.path.join(os.getcwd(), 'my-workspace'))",
            "shutil.rmtree(os.getcwd() + '/my-workspace')",
        ],
        PROVEN,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
    let temp = tempfile::tempdir().unwrap();
    let root = create_workspace(temp.path(), "my-workspace");
    let verdict = |code: &str| python_verdict(code, &root.join("data"), None);
    assert_eq!(verdict("shutil.rmtree(Path.cwd().parent)"), PROVEN);
    assert_eq!(verdict("shutil.rmtree(Path.cwd().parents[0])"), PROVEN);
    assert_eq!(verdict("shutil.rmtree(Path.cwd() / 'cache')"), None);
    assert_eq!(
        verdict("shutil.rmtree(os.path.dirname(os.getcwd()))"),
        PROVEN
    );
}

#[test]
fn dirname_follows_its_text_rule() {
    let proven = wrong(
        &[
            "shutil.rmtree(os.path.dirname('my-workspace/target'))",
            "shutil.rmtree(os.path.dirname('my-workspace/'))",
            "shutil.rmtree(os.path.dirname('my-workspace//target'))",
            "shutil.rmtree(os.path.dirname('my-workspace/.'))",
            "shutil.rmtree(os.path.dirname('my-workspace/target/..') + '/..')",
            "shutil.rmtree(os.path.dirname(os.path.abspath('my-workspace/target')))",
            "shutil.rmtree(os.path.dirname(os.path.dirname('my-workspace/target/deep')))",
            "shutil.rmtree(os.path.join(os.path.dirname('x'), 'my-workspace'))",
            "shutil.rmtree(os.path.dirname(os.path.expanduser('~/my-workspace/x')))",
        ],
        PROVEN,
    );
    assert!(proven.is_empty(), "{proven:#?}");
    let clear = wrong(
        &[
            "shutil.rmtree(os.path.dirname('my-workspace/target/'))",
            "shutil.rmtree(os.path.dirname('my-workspace/target/..'))",
            "shutil.rmtree(os.path.dirname('scratch/my-workspace'))",
        ],
        None,
    );
    assert!(clear.is_empty(), "{clear:#?}");
}

#[test]
fn a_large_folder_below_a_common_start_needs_a_real_find() {
    let large = LargeFolder::new();
    large.assert_needs_a_real_find(&[
        "shutil.rmtree(Path.cwd() / 'large')",
        "shutil.rmtree(os.path.dirname('large/x'))",
    ]);
    let home_holds = floor_python_verdict(
        "shutil.rmtree(Path.home())",
        Some(large.home.path()),
        &[],
        Some(&large.temp.path().join("large")),
    );
    assert_eq!(home_holds, PROVEN);
}
