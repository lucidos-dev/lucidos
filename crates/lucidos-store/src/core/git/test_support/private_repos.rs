//! Repositories in an open folder that take their files from a private one.

use std::path::{Path, PathBuf};

use crate::core::git::git_ran_ok;

pub struct PrivateRepos {
    _root: tempfile::TempDir,
    /// The folder the owner marked private. It holds the repository `diary`.
    pub private: PathBuf,
    /// Each open repository that reaches into `diary`, with its shape.
    pub reaching: Vec<(&'static str, PathBuf)>,
    /// An open repository that reaches nothing private.
    pub open: PathBuf,
}

async fn git(args: &[&str], dir: &Path) {
    git_ran_ok(args, dir).await.unwrap();
}

/// A repository on `main` that also reads as a plugin.
async fn plugin_repository(dir: &Path, id: &str) {
    std::fs::create_dir_all(dir.join("knowhow")).unwrap();
    let manifest =
        format!("id = \"{id}\"\nversion = \"0.1.0\"\nname = \"{id}\"\ndescription = \"Test\"\n");
    std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
    std::fs::write(
        dir.join("knowhow/guide.md"),
        "---\nname: Guide\n---\nBody\n",
    )
    .unwrap();
    git(&["init", "-b", "main"], dir).await;
    git(&["config", "user.name", "Test"], dir).await;
    git(&["config", "user.email", "test@example.com"], dir).await;
    git(&["add", "."], dir).await;
    git(&["commit", "-m", "init"], dir).await;
    git(&["gc"], dir).await;
}

/// A git folder at `dir/.git` with `diary`'s refs and an empty object store.
fn copied_refs(dir: &Path, diary: &Path) -> PathBuf {
    let own = dir.join(".git");
    std::fs::create_dir_all(own.join("objects/info")).unwrap();
    std::fs::create_dir_all(own.join("refs")).unwrap();
    for name in ["HEAD", "config", "packed-refs"] {
        std::fs::copy(diary.join(name), own.join(name)).unwrap();
    }
    own
}

impl PrivateRepos {
    /// Marks the private folder private for `workspace`.
    pub async fn new(workspace: &Path) -> Self {
        let repos = Self::unmarked().await;
        let listed = lucidos_home::private::replace_paths(
            &lucidos_home::private::workspace_paths_file(workspace),
            &[],
            std::slice::from_ref(&repos.private),
        );
        assert!(listed.unwrap());
        repos
    }

    /// The same repositories before the owner marks the folder private.
    pub async fn unmarked() -> Self {
        // The sandbox lists each folder above a private path, and `/tmp` can
        // hold a hundred thousand entries.
        let build = std::env::current_exe().unwrap();
        let root = tempfile::tempdir_in(build.ancestors().nth(2).unwrap()).unwrap();
        let top = root.path().canonicalize().unwrap();
        let (private, shared) = (top.join("vault"), top.join("shared"));
        let diary = private.join("diary");
        plugin_repository(&diary, "diary").await;
        let store = diary.join(".git");
        let link = |target: PathBuf, at: PathBuf| std::os::unix::fs::symlink(target, at).unwrap();
        let named = |shape: &str| shared.join(format!("{shape}.git"));

        let pointer = named("git-file");
        std::fs::create_dir_all(&pointer).unwrap();
        std::fs::write(
            pointer.join(".git"),
            format!("gitdir: {}\n", store.display()),
        )
        .unwrap();

        let linked = named("linked-folders");
        std::fs::create_dir_all(linked.join(".git")).unwrap();
        for name in ["HEAD", "config", "packed-refs"] {
            std::fs::copy(store.join(name), linked.join(".git").join(name)).unwrap();
        }
        for name in ["objects", "refs"] {
            link(store.join(name), linked.join(".git").join(name));
        }

        let alternates = named("alternates");
        let own = copied_refs(&alternates, &store);
        let borrowed = format!("# borrowed\n{}\n", store.join("objects").display());
        std::fs::write(own.join("objects/info/alternates"), borrowed).unwrap();

        let chained = named("chained-alternates");
        let own = copied_refs(&chained, &store);
        std::fs::write(
            own.join("objects/info/alternates"),
            "../../../alternates.git/.git/objects\n",
        )
        .unwrap();

        let pack = named("linked-pack");
        let own = copied_refs(&pack, &store);
        link(store.join("objects/pack"), own.join("objects/pack"));

        let worktree = named("worktree");
        let at = worktree.to_str().unwrap();
        git(&["worktree", "add", "-b", "side", at], &diary).await;

        let open = named("open");
        plugin_repository(&open, "open").await;
        Self {
            _root: root,
            private,
            reaching: [
                ("git-file", pointer),
                ("linked-folders", linked),
                ("alternates", alternates),
                ("chained-alternates", chained),
                ("linked-pack", pack),
                ("worktree", worktree),
            ]
            .into(),
            open,
        }
    }
}
