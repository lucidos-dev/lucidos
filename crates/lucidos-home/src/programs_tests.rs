use super::*;
use std::os::unix::fs::symlink;

/// A folder whose own files count as the administrator's, except below `open`.
struct Machine {
    top: tempfile::TempDir,
}

impl Machine {
    fn new() -> Machine {
        let top = tempfile::tempdir().unwrap();
        for folder in ["system", "open"] {
            std::fs::create_dir(top.path().join(folder)).unwrap();
        }
        Machine { top }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.top.path().canonicalize().unwrap().join(path)
    }

    fn put(&self, path: &str, text: &str) -> PathBuf {
        let file = self.at(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    fn replaceable(&self, path: &Path) -> bool {
        let open = self.at("open");
        replaceable_by(path, &|at, _| at.starts_with(&open))
    }

    fn look_up(&self, name: &str, folders: &[&str]) -> Found {
        let path = std::env::join_paths(folders.iter().map(|folder| self.at(folder))).unwrap();
        look_up(name, &path, &|program| self.replaceable(program))
    }
}

#[test]
fn a_planted_program_is_skipped_for_the_next_one() {
    let machine = Machine::new();
    let planted = machine.put("open/git", "planted");
    let good = machine.put("system/git", "good");
    let found = machine.look_up("git", &["open", "system"]);
    assert_eq!(found, Found::Fixed(good));
    assert_eq!(
        machine.look_up("git", &["open"]),
        Found::Replaceable(planted)
    );
    assert_eq!(machine.look_up("ps", &["open", "system"]), Found::Missing);
}

#[test]
fn a_link_is_as_replaceable_as_anything_on_its_way() {
    let machine = Machine::new();
    machine.put("open/real", "planted");
    machine.put("system/deep/real", "good");
    let link = |from: &str, to: &Path| {
        let from = machine.at(from);
        symlink(to, &from).unwrap();
        from
    };
    let out = link("system/out", &machine.at("open/real"));
    assert!(machine.replaceable(&out));
    let back = link("open/back", &machine.at("system/deep/real"));
    assert!(machine.replaceable(&back));
    // The last target is fixed, and one link on the way to it is not.
    let through = link("system/through", &back);
    assert!(machine.replaceable(&through));
    let fine = link("system/fine", Path::new("deep/../deep/real"));
    assert!(!machine.replaceable(&fine));
    let round = link("system/round", Path::new("round"));
    assert!(machine.replaceable(&round));
}

#[test]
fn a_file_of_this_user_is_replaceable_even_when_it_is_read_only() {
    let machine = Machine::new();
    let file = machine.put("system/tool", "x");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o555)).unwrap();
    let meta = std::fs::symlink_metadata(&file).unwrap();
    assert!(changeable(meta.uid().max(1), &file, &meta) || meta.uid() == 0);
}

#[test]
fn root_keeps_the_tools_that_only_root_can_change() {
    // A user namespace, as in the agent sandbox, shows root's files as nobody's.
    const NOBODY: u32 = 65534;
    if std::fs::symlink_metadata("/").unwrap().uid() == NOBODY {
        eprintln!("not verified: this process cannot see which files root owns");
        return;
    }
    let of_root = |path: &str| {
        let path = Path::new(path);
        let meta = std::fs::symlink_metadata(path).unwrap();
        changeable(0, path, &meta)
    };
    assert!(!of_root("/"));
    assert!(!of_root("/usr/bin"));
    assert!(of_root("/tmp/.") || cfg!(target_os = "macos"));
}

#[test]
fn a_relative_or_missing_program_counts_as_replaceable() {
    assert!(is_replaceable(Path::new("bin/git")));
    assert!(is_replaceable(Path::new("/no/such/program")));
}

#[test]
fn the_tools_of_this_system_are_found_and_start() {
    let out = system("sh").unwrap().args(["-c", "echo ok"]).output();
    assert_eq!(out.unwrap().stdout, b"ok\n");
    let error = system("no-such-program").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_saved_copy_runs_and_keeps_what_it_was() {
    let machine = Machine::new();
    let installed = machine.put("open/op", "#!/bin/sh\necho good\n");
    let folder = machine.at("system");
    let copy = save_copy_in(&folder, "op", &installed).unwrap();
    machine.put("open/op", "#!/bin/sh\necho planted\n");
    assert_eq!(Command::new(&copy).output().unwrap().stdout, b"good\n");
    let trusted = Trusted {
        program: copy.clone(),
        installed: Some(installed.clone()),
    };
    let advice = trusted.advice("op").unwrap();
    assert!(advice.contains("lucidos trust-program op"), "{advice}");
    save_copy_in(&folder, "op", &installed).unwrap();
    assert_eq!(Command::new(&copy).output().unwrap().stdout, b"planted\n");
    assert_eq!(trusted.advice("op"), None);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn a_failed_copy_leaves_the_earlier_one() {
    let machine = Machine::new();
    let copy = machine.put("system/op", "good");
    let gone = machine.at("open/gone");
    assert!(save_copy_in(&machine.at("system"), "op", &gone).is_err());
    assert_eq!(std::fs::read(&copy).unwrap(), b"good");
}

#[test]
fn a_sandboxed_start_goes_through_the_engine_without_a_secret() {
    let env = [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/u"),
        ("XDG_CONFIG_HOME", "/home/u/.config"),
        ("OPENAI_API_KEY", "marker"),
        ("LUCIDOS_DATABASE_URL", "marker"),
        ("CLOUDSDK_AUTH_ACCESS_TOKEN", "marker"),
        ("HTTPS_PROXY", "http://proxy:3128"),
        ("CLOUDSDK_PROXY_PORT", "3128"),
        ("SSL_CERT_FILE", "/etc/company.pem"),
    ];
    let env = env.map(|(name, value)| (name.into(), value.into()));
    let command = sandboxed_by(
        Path::new("/opt/lucidos-engine"),
        Path::new("/home/u/bin/gcloud"),
        env.into_iter(),
    );
    assert_eq!(command.get_program(), "/opt/lucidos-engine");
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [SANDBOXED_COMMAND, "/home/u/bin/gcloud"]);
    let mut names: Vec<_> = command.get_envs().map(|(name, _)| name).collect();
    names.sort();
    let kept = [
        "CLOUDSDK_PROXY_PORT",
        "HOME",
        "HTTPS_PROXY",
        "PATH",
        "SSL_CERT_FILE",
        "XDG_CONFIG_HOME",
    ];
    assert_eq!(names, kept);
}
