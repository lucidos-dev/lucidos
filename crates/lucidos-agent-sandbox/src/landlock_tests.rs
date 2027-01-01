use super::*;

thread_local! {
    static JUDGED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn count_a_judgement() {
    JUDGED.set(JUDGED.get() + 1);
}

fn judgements(work: impl FnOnce()) -> usize {
    let before = JUDGED.get();
    work();
    JUDGED.get() - before
}

fn home() -> (tempfile::TempDir, PathBuf, Policy) {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    for dir in [
        ".lucidos/private/run",
        ".lucidos/venvs",
        ".lucidos/gateway/pgdata",
        ".lucidos/gateway/workspaces/ws/data",
        ".lucidos/gateway/workspaces/ws/.lucidos/worktrees",
        "projects",
    ] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
    }
    std::fs::write(top.join(".lucidos/local-token"), "t").unwrap();
    std::fs::write(
        top.join(".lucidos/gateway/workspaces/ws/.lucidos/ports"),
        "1",
    )
    .unwrap();
    let ws = top.join(".lucidos/gateway/workspaces/ws");
    let policy = Policy {
        hidden: vec![
            top.join(".lucidos/private"),
            top.join(".lucidos/local-token"),
            top.join(".lucidos/gateway"),
        ],
        open_within_hidden: vec![top.join(".lucidos/gateway/workspaces")],
        read_only: vec![ws.join(".lucidos")],
        writable_within_read_only: vec![ws.join(".lucidos/worktrees")],
        ..Policy::default()
    };
    (scratch, top, policy)
}

fn grant_of(grants: &[(PathBuf, Grant)], path: &Path) -> Option<Grant> {
    grants.iter().find(|(p, _)| p == path).map(|(_, g)| *g)
}

#[test]
fn hidden_roots_get_no_rule_and_their_siblings_get_everything() {
    let (_scratch, top, policy) = home();
    let grants = grants_from(&top, &policy).unwrap();
    let g = |rel: &str| grant_of(&grants, &top.join(rel));
    assert_eq!(g(".lucidos/private"), None);
    assert_eq!(g(".lucidos/private/run"), None);
    assert_eq!(g(".lucidos/local-token"), None);
    assert_eq!(g(".lucidos/gateway"), None);
    assert_eq!(g(".lucidos/gateway/pgdata"), None);
    assert_eq!(g(".lucidos/venvs"), Some(Grant::Full));
    assert_eq!(g("projects"), Some(Grant::Full));
}

#[test]
fn a_folder_above_a_hidden_root_may_only_list() {
    let (_scratch, top, policy) = home();
    let grants = grants_from(&top, &policy).unwrap();
    assert_eq!(grant_of(&grants, &top), Some(Grant::ListOnly));
    assert_eq!(
        grant_of(&grants, &top.join(".lucidos")),
        Some(Grant::ListOnly)
    );
}

#[test]
fn the_existing_e2e_root_is_writable_under_the_list_only_lucidos_home() {
    let (_scratch, top, policy) = home();
    let e2e_root = top.join(".lucidos/e2e-root");
    std::fs::create_dir(&e2e_root).unwrap();
    let grants = grants_from(&top, &policy).unwrap();
    assert_eq!(grant_of(&grants, &e2e_root), Some(Grant::Full));
    assert_eq!(
        grant_of(&grants, &top.join(".lucidos")),
        Some(Grant::ListOnly)
    );
}

#[test]
fn a_workspace_inside_a_hidden_data_dir_stays_usable() {
    let (_scratch, top, policy) = home();
    let grants = grants_from(&top, &policy).unwrap();
    let ws = top.join(".lucidos/gateway/workspaces/ws");
    assert_eq!(grant_of(&grants, &ws.join("data")), Some(Grant::Full));
    assert_eq!(
        grant_of(&grants, &ws.join(".lucidos/ports")),
        Some(Grant::Read)
    );
    assert_eq!(
        grant_of(&grants, &ws.join(".lucidos/worktrees")),
        Some(Grant::Full)
    );
    assert_eq!(grant_of(&grants, &ws.join(".lucidos")), Some(Grant::Read));
}

#[test]
fn a_link_gets_no_rule() {
    let (_scratch, top, policy) = home();
    std::os::unix::fs::symlink(top.join(".lucidos/private"), top.join("sneaky")).unwrap();
    let grants = grants_from(&top, &policy).unwrap();
    assert_eq!(grant_of(&grants, &top.join("sneaky")), None);
}

#[test]
fn each_abi_handles_what_it_defines() {
    assert_eq!(handled_rights(1), ABI1_RIGHTS);
    assert_eq!(handled_rights(2) & REFER, REFER);
    assert_eq!(handled_rights(4) & IOCTL_DEV, 0);
    assert_eq!(
        handled_rights(8),
        ABI1_RIGHTS | REFER | TRUNCATE | IOCTL_DEV
    );
    assert_eq!(Grant::ListOnly.rights(handled_rights(8)), READ_DIR);
}

#[test]
fn a_folder_opened_read_only_inside_a_hidden_root_is_the_only_one_readable_there() {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    for dir in ["pi/profiles/own", "pi/profiles/other", "pi/releases"] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
    }
    let policy = Policy {
        hidden: vec![top.join("pi/profiles")],
        read_only: vec![top.join("pi")],
        ..Policy::default()
    }
    .open_read_only(&top.join("pi/profiles/own"));
    let grants = grants_from(&top, &policy).unwrap();
    let g = |rel: &str| grant_of(&grants, &top.join(rel));
    assert_eq!(g("pi/profiles/own"), Some(Grant::Read));
    assert_eq!(g("pi/profiles/other"), None);
    assert_eq!(g("pi/releases"), Some(Grant::Read));
}

#[test]
fn a_folder_opened_writable_inside_a_read_only_root_gets_full_access_without_widening_siblings() {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    for dir in ["ws/.lucidos/frontend-preview", "ws/.lucidos/sandbox-bin"] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
    }
    let policy = Policy {
        read_only: vec![top.join("ws/.lucidos")],
        ..Policy::default()
    }
    .open_writable(&top.join("ws/.lucidos/frontend-preview"));
    let grants = grants_from(&top, &policy).unwrap();
    let g = |rel: &str| grant_of(&grants, &top.join(rel));
    assert_eq!(g("ws/.lucidos"), Some(Grant::Read));
    assert_eq!(g("ws/.lucidos/frontend-preview"), Some(Grant::Full));
    assert_eq!(g("ws/.lucidos/sandbox-bin"), Some(Grant::Read));
}

#[test]
fn a_folder_opened_writable_cannot_override_a_hidden_root() {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    for dir in [
        "gw/secret/sub",
        "gw/workspaces/ws/.lucidos/frontend-preview",
        "gw/workspaces/ws/.lucidos/sandbox-bin",
    ] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
    }
    let policy = Policy {
        hidden: vec![top.join("gw")],
        open_within_hidden: vec![top.join("gw/workspaces")],
        read_only: vec![top.join("gw/workspaces/ws/.lucidos")],
        ..Policy::default()
    }
    .open_writable(&top.join("gw/secret/sub"))
    .open_writable(&top.join("gw/workspaces/ws/.lucidos/frontend-preview"));
    let grants = grants_from(&top, &policy).unwrap();
    let g = |rel: &str| grant_of(&grants, &top.join(rel));
    assert_eq!(g("gw/secret"), None);
    assert_eq!(g("gw/secret/sub"), None);
    assert_eq!(
        g("gw/workspaces/ws/.lucidos/frontend-preview"),
        Some(Grant::Full)
    );
    assert_eq!(
        g("gw/workspaces/ws/.lucidos/sandbox-bin"),
        Some(Grant::Read)
    );
}

#[test]
fn guarded_folders_are_the_open_ones_above_a_protected_path() {
    let (_scratch, top, policy) = home();
    let ws = top.join(".lucidos/gateway/workspaces/ws");
    assert_eq!(
        guarded_folders(&policy, &top),
        [
            top.clone(),
            top.join(".lucidos"),
            top.join(".lucidos/gateway/workspaces"),
            ws.clone(),
        ]
    );
    assert_eq!(guarded_folders(&policy, &ws), std::slice::from_ref(&ws));
    assert!(guarded_folders(&policy, &ws.join("data")).is_empty());
    assert!(guarded_folders(&policy, &top.join("projects")).is_empty());
}

#[test]
fn a_folder_that_cannot_be_listed_stops_the_start() {
    let (_scratch, top, mut policy) = home();
    policy
        .hidden
        .push(top.join(".lucidos/venvs/a-file/below-it"));
    std::fs::write(top.join(".lucidos/venvs/a-file"), "x").unwrap();
    let refused = grants_from(&top, &policy).unwrap_err().to_string();
    assert!(refused.contains("cannot list"), "{refused}");
    assert!(refused.contains("a-file"), "{refused}");
}

/// Judges every entry on its own, with no shortcut for a folder.
fn judged_one_by_one(walk: &Walk, dir: &Path, out: &mut Vec<(PathBuf, Grant)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_symlink() {
            continue;
        }
        let child = entry.path();
        if let Some(grant) = walk.ancestor_grant(&child) {
            out.push((child.clone(), grant));
        }
        if child.is_dir() && walk.has_root_beneath(&child) {
            judged_one_by_one(walk, &child, out);
        }
    }
}

/// A repeatable sequence, so that a failing case can be run again.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % limit
    }

    fn path(&mut self, top: &Path) -> PathBuf {
        const NAMES: [&str; 5] = ["a", "ab", "b", "link", "missing"];
        let mut path = top.to_path_buf();
        for _ in 0..self.below(4) {
            path.push(NAMES[self.below(NAMES.len())]);
        }
        if self.below(5) == 0 {
            path.push("file");
        }
        path
    }

    fn paths(&mut self, top: &Path) -> Vec<PathBuf> {
        (0..self.below(3)).map(|_| self.path(top)).collect()
    }
}

fn plant(dir: &Path, depth: usize) {
    std::fs::write(dir.join("file"), "x").unwrap();
    std::os::unix::fs::symlink(dir, dir.join("link")).unwrap();
    if depth > 0 {
        for name in ["a", "ab", "b"] {
            std::fs::create_dir(dir.join(name)).unwrap();
            plant(&dir.join(name), depth - 1);
        }
    }
}

#[test]
fn judging_a_folder_once_gives_every_entry_the_grant_of_judging_it_alone() {
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    plant(&top, 3);
    let mut dice = Dice(1);
    let mut seen = [0usize; 3];
    for round in 0..2000 {
        let policy = Policy {
            hidden: dice.paths(&top),
            private: dice.paths(&top),
            open_within_hidden: dice.paths(&top),
            read_only: dice.paths(&top),
            kept_links: dice.paths(&top),
            writable_within_read_only: dice.paths(&top),
            write_scope: (dice.below(2) == 0).then(|| dice.paths(&top)),
            ..Policy::default()
        };
        let walk = Walk::new(&policy);
        let mut expected = Vec::new();
        if let Some(grant) = walk.ancestor_grant(&top) {
            expected.push((top.clone(), grant));
        }
        judged_one_by_one(&walk, &top, &mut expected);
        let mut actual = grants_from(&top, &policy).unwrap();
        for (_, grant) in &actual {
            seen[*grant as usize] += 1;
        }
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        actual.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(actual, expected, "round {round}: {policy:?}");
    }
    assert!(seen.iter().all(|count| *count > 100), "{seen:?}");
}

#[test]
fn unrelated_entries_cost_no_judgement() {
    let (_scratch, top, policy) = home();
    let judged_beside = |entries: usize| {
        for n in 0..entries {
            std::fs::create_dir_all(top.join(format!("crowd-{n}"))).unwrap();
        }
        judgements(|| {
            grants_from(&top, &policy).unwrap();
        })
    };
    assert_eq!(judged_beside(10), judged_beside(2000));
}
