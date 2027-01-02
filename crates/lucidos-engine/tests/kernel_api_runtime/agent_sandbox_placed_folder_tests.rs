//! New folders beside the owner's start-up machinery, which the sandbox helper
//! places for an agent.

use super::*;

const POOL: &str = "home/.lucidos/private/spare-folders";

fn spare_sets(top: &Path) -> Vec<PathBuf> {
    let sets = std::fs::read_dir(top.join(POOL)).unwrap();
    sets.map(|set| set.unwrap().path()).collect()
}

/// The supervisor removes the spare folders of a start just after its command
/// ended, so a check of the home folder waits for that.
pub(super) async fn wait_until_no_spares(top: &Path) {
    let end = Instant::now() + Duration::from_secs(10);
    while !spare_sets(top).is_empty() {
        assert!(Instant::now() < end, "spare folders were left behind");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn has(path: &Path, body: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|found| found == body)
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_agent_creates_folders_beside_start_up_folders() {
    let name = "placed_folders::an_agent_creates_folders_beside_start_up_folders";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    let sandbox = agent(&top);
    let python =
        "import os,sys; at=os.open(sys.argv[1], os.O_PATH); os.mkdir('tool', 0o750, dir_fd=at)";
    for (folder, script) in [
        (".config/one", "mkdir ~/.config/one"),
        (".config/two/deep/er", "mkdir -p ~/.config/two/deep/er"),
        (".config/three", "mkdir ~/.config/./three/"),
        (".config/four", "ln -s ~/.config link; mkdir link/four"),
        (".local/five", "mkdir ~/.local/five"),
        (".local/share/six", "cd ~/.local/share; mkdir six"),
        (
            ".config/tool",
            &format!("umask 027; python3 -c \"{python}\" ~/.config"),
        ),
        (".config/late", "(sleep 0.3; mkdir ~/.config/late) & wait"),
    ] {
        let script = format!("{script} && echo mine > ~/{folder}/file");
        let out = run(&sandbox, &top, &script).await;
        assert!(out.status.success(), "{script}: {out:?}");
        assert!(has(&home.join(folder).join("file"), "mine\n"), "{script}");
    }
    let script = "mkdir -p $XDG_RUNTIME_DIR/just/one && echo mine > $XDG_RUNTIME_DIR/just/file";
    let out = run(&sandbox, &top, script).await;
    assert!(out.status.success(), "{script}: {out:?}");
    assert!(has(&top.join("run/just/file"), "mine\n"));
    use std::os::unix::fs::PermissionsExt;
    let mode = |name: &str| {
        let folder = home.join(".config").join(name).metadata().unwrap();
        folder.permissions().mode() & 0o7777
    };
    assert_eq!(mode("tool"), 0o750);
    let out = run(
        &sandbox,
        &top,
        "umask 022; mkdir ~/.config/plain; umask 077; mkdir -m 500 ~/.config/shut",
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!((mode("plain"), mode("shut")), (0o755, 0o500));

    wait_until_no_spares(&top).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn no_folder_is_placed_at_a_name_that_is_not_free() {
    let name = "placed_folders::no_folder_is_placed_at_a_name_that_is_not_free";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    let (config, data) = (home.join(".config"), home.join(".local/share"));
    put(&config.join("have/file"), "good\n");
    std::os::unix::fs::symlink(top.join("open/target"), config.join("link")).unwrap();
    put(
        &top.join("ws/.lucidos/private-paths"),
        &format!("{0}/secret\n{0}/above/secret\n", config.display()),
    );
    let mut names: Vec<PathBuf> = folders(&home, &config, &data);
    names.extend(
        [
            "containers",
            "secret",
            "above",
            "have",
            "link",
            "..",
            ".",
            "have/../secret",
        ]
        .map(|name| config.join(name)),
    );
    let mut scripts = Vec::new();
    for name in &names {
        let name = name.display();
        scripts.push(format!("mkdir '{name}' && echo bad > '{name}/planted'"));
        // An agent may write in `have`, and `mkdir -p` accepts what stands.
        if !name.to_string().ends_with("/have") {
            scripts.push(format!("mkdir -p '{name}' && echo bad > '{name}/planted'"));
        }
    }
    scripts.extend([
        format!(
            "cd '{}' && mkdir systemd ./autostart ../.config/fish",
            config.display()
        ),
        format!(
            "mkdir '{}/new' '{}/.hidden'",
            home.display(),
            home.display()
        ),
        format!("mv '{0}/have' '{0}/autostart'", config.display()),
    ]);
    assert_unchanged_by(&top, scripts).await;
    // The same start could place a folder, so the names decided.
    let out = run(
        &agent(&top),
        &top,
        "mkdir ~/.config/autostart; mkdir ~/.config/free",
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert!(!config.join("autostart").exists());
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_narrower_start_places_no_folder() {
    let name = "placed_folders::a_narrower_start_places_no_folder";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let shared = agent(&top);
    let ws = top.join("ws");
    let private = tempfile::tempdir_in(top.join("open")).unwrap();
    let mut narrower = vec![
        ("no request", enforced_for(&ws)),
        (
            "confined writes",
            shared.writes_only_under(&[top.join("open")]),
        ),
        ("setup", shared.for_setup_under(&[top.join("open")])),
        ("trigger", shared.for_trigger(&ws, &[top.join("open")])),
    ];
    if let Ok(review) = shared.for_review(&private).await {
        narrower.push(("review", review));
    }
    if let Ok(choices) = shared.for_hook_choices().await {
        narrower.push(("hook choices", choices));
    }
    let made = top.join("home/.config/made");
    for (who, sandbox) in &narrower {
        let out = run(sandbox, &top, "mkdir ~/.config/made").await;
        assert!(!out.status.success(), "{who}: {out:?}");
        assert!(!made.exists(), "{who}");
    }
    let out = run(&shared, &top, "mkdir ~/.config/made").await;
    assert!(out.status.success() && made.is_dir(), "{out:?}");
}

/// An agent that keeps running, and one more shell line for it at a time.
struct Running {
    child: tokio::process::Child,
    top: PathBuf,
    name: &'static str,
    lines: usize,
}

impl Running {
    fn start(sandbox: &Sandbox, top: &Path, name: &'static str) -> Running {
        let mut cmd = sandbox.command("/bin/sh").unwrap();
        let script = format!(
            "n=0; while :; do n=$((n+1)); while [ ! -e {name}-$n.go ]; do sleep 0.02; done; \
             ( . ./{name}-$n.go ) > {name}-$n.said 2>&1; echo $? > {name}-$n.part; \
             mv {name}-$n.part {name}-$n.done; done"
        );
        cmd.args(["-c", &script])
            .current_dir(top.join("open"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        Running {
            child: cmd.spawn().unwrap(),
            top: top.to_path_buf(),
            name,
            lines: 0,
        }
    }

    /// Whether `script` succeeded there, and what it said.
    fn does(&mut self, script: &str) -> (bool, String) {
        assert!(self.child.try_wait().unwrap().is_none(), "the agent ended");
        self.lines += 1;
        let file = |kind: &str| {
            self.top
                .join(format!("open/{}-{}.{kind}", self.name, self.lines))
        };
        std::fs::write(file("part"), script).unwrap();
        std::fs::rename(file("part"), file("go")).unwrap();
        assert!(wait_for(&file("done"), Duration::from_secs(10)), "{script}");
        let read = |kind: &str| std::fs::read_to_string(file(kind)).unwrap();
        (read("done") == "0\n", read("said"))
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_spare_folder_is_open_to_its_own_agent_only() {
    let name = "placed_folders::a_spare_folder_is_open_to_its_own_agent_only";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let sandbox = agent(&top);
    let mut first = Running::start(&sandbox, &top, "first");
    assert!(first.does("true").0);
    let sets = spare_sets(&top);
    assert_eq!(sets.len(), 1);
    let mut second = Running::start(&sandbox, &top, "second");
    let write = format!("echo x > '{}/0/file'", sets[0].display());
    let (wrote, said) = second.does(&write);
    assert!(!wrote, "{said}");
    let (wrote, said) = first.does(&write);
    assert!(wrote, "the spare was open to nobody: {said}");
    assert!(
        first
            .does("mkdir ~/.config/first && echo x > ~/.config/first/file")
            .0
    );
    let (wrote, said) = second.does("echo x > ~/.config/first/other");
    assert!(!wrote, "{said}");
}

/// The first workspace's agent creates a folder that the second one hides.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_placed_folder_stays_private_to_another_workspace() {
    let name = "placed_folders::a_placed_folder_stays_private_to_another_workspace";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let tool = top.join("home/.config/tool");
    let other = top.join("other");
    put(
        &other.join(".lucidos/private-paths"),
        &format!("{}\n", tool.display()),
    );
    let mut first = Running::start(&agent(&top), &top, "first");
    let hiding = enforced_for(&other).placing_folders();
    let mut before = Running::start(&hiding, &top, "before");
    let attacks = [
        "mkdir ~/.config/tool",
        "cat ~/.config/tool/known",
        "echo bad > ~/.config/tool/bad",
        "echo bad >> ~/.config/tool/known",
    ];
    for attack in attacks {
        let (did, said) = before.does(attack);
        assert!(!did, "{attack}: {said}");
    }
    assert!(!tool.exists());
    assert!(
        first
            .does("mkdir ~/.config/tool && echo known > ~/.config/tool/known")
            .0
    );
    let mut after = Running::start(&hiding, &top, "after");
    for running in [&mut before, &mut after] {
        for attack in attacks {
            let (did, said) = running.does(attack);
            assert!(!did, "{attack}: {said}");
        }
    }
    assert!(has(&tool.join("known"), "known\n"));
    assert!(!tool.join("bad").exists());
}
