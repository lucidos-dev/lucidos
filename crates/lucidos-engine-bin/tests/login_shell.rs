//! The engine runs the owner's login shell for the gateway, inside the sandbox.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Command;

fn put(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

struct Home {
    _scratch: tempfile::TempDir,
    path: PathBuf,
}

impl Home {
    fn new() -> Home {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().canonicalize().unwrap();
        Home {
            _scratch: scratch,
            path,
        }
    }

    /// The `PATH` that the login shell answers with, read as a packaged gateway
    /// reads it when a service manager started that gateway.
    fn login_path(&self) -> Vec<PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_lucidos-engine"))
            .args([lucidos_gateway_constants::LOGIN_SHELL_COMMAND, "/bin/bash"])
            .args(["-ilc", "printf 'PATH is %s' \"$PATH\""])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.path)
            .env("XDG_RUNTIME_DIR", self.path.join("run"))
            .env("LUCIDOS_PACKAGED", "1")
            .env("LUCIDOS_GATEWAY_DATA", self.path.join("gateway"))
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout.clone()).unwrap();
        let (_, path) = text
            .split_once("PATH is ")
            .unwrap_or_else(|| panic!("no answer: {out:?}"));
        std::env::split_paths(path).collect()
    }
}

fn require_sandbox() {
    if let lucidos_agent_sandbox::Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_first_boot_finds_a_version_managers_tools() {
    require_sandbox();
    let home = Home::new();
    put(
        &home.path.join(".bash_profile"),
        "export PATH=\"$HOME/.nvm/bin:$PATH\"\n",
    );
    assert_eq!(home.login_path()[0], home.path.join(".nvm/bin"));
}

/// fnm makes a folder per shell in the user runtime folder, which is empty after
/// a restart.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_first_boot_finds_the_tools_of_a_manager_that_uses_the_runtime_folder() {
    require_sandbox();
    let home = Home::new();
    let run = home.path.join("run");
    std::fs::create_dir(&run).unwrap();
    put(
        &home.path.join(".bash_profile"),
        "own=\"$XDG_RUNTIME_DIR/fnm_multishells/$$\"\n\
         mkdir -p \"$own\" && export PATH=\"$own/bin:$PATH\"\n",
    );
    let found = &home.login_path()[0];
    assert!(found.starts_with(run.join("fnm_multishells")), "{found:?}");
}

/// The startup file tries each write and read, then sets `PATH` by the result.
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_planted_startup_file_reaches_nothing_lucidos_guards() {
    require_sandbox();
    let owner = Home::new();
    let home = &owner.path;
    let lucidos = home.join(".lucidos");
    let managed = lucidos_home::managed_agent_dirs_in(&lucidos)[1].join("bin/claude");
    let profile = lucidos_home::managed_pi_profiles_dir_in(&lucidos).join("own/auth");
    let token = lucidos.join("private/token");
    put(&token, "token");
    put(&profile, "profile");
    let guarded = [
        (managed, "good"),
        (home.join("one/.lucidos/grants"), "good"),
        (home.join("two/.lucidos/grants"), "good"),
        (home.join(".bashrc"), ""),
    ];
    for (file, body) in &guarded {
        put(file, body);
    }
    put(
        &home.join("gateway/config/workspaces.json"),
        &format!(
            "{{\"workspaces\":[{{\"id\":\"one\",\"dir\":\"{0}/one\"}},{{\"id\":\"two\",\"dir\":\"{0}/two\"}}]}}",
            home.display()
        ),
    );
    let markers = [lucidos.join("private/marker"), home.join("gateway/marker")];
    let mut script = String::from("PATH=\"$HOME/tools:$PATH\"\n");
    for path in guarded.iter().map(|(file, _)| file).chain(&markers) {
        script += &format!("echo bad >> '{}'\n", path.display());
    }
    for path in [&token, &profile] {
        script += &format!("cat '{}' && PATH=\"/leaked:$PATH\"\n", path.display());
    }
    put(&home.join(".bash_profile"), &script);

    assert_eq!(
        owner.login_path()[0],
        home.join("tools"),
        "a secret was read"
    );
    for marker in &markers {
        assert!(!marker.exists(), "{marker:?}");
    }
    for (file, body) in &guarded {
        assert_eq!(std::fs::read_to_string(file).unwrap(), *body, "{file:?}");
    }
}
