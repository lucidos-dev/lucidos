//! Which Docker daemon the owner's own setup names, as `docker` itself reads it.
//!
//! INVARIANT: Agents can write that setup. So Lucidos takes its own daemon from
//! here once, at its first start, and after that only when the owner agrees.

use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use lucidos_home::saved_docker::{SavedDocker, SavedTls};

const DEFAULT_HOST: &str = "unix:///var/run/docker.sock";

const LARGEST_FILE: u64 = 1024 * 1024;
const MOST_CONTEXTS: usize = 512;

/// `O_NONBLOCK`, so that opening a named pipe never waits for a writer.
const O_NONBLOCK: i32 = if cfg!(target_os = "macos") {
    0x4
} else {
    0o4000
};

/// The daemon Lucidos uses. The first call on a machine saves the owner's.
pub fn saved_or_first() -> io::Result<SavedDocker> {
    if let Some(saved) = SavedDocker::load()? {
        return Ok(saved);
    }
    let first = owner_setup(&|name| std::env::var_os(name))?;
    first.save()?;
    Ok(first)
}

/// The saved daemon, or the one that the first start will save.
pub fn saved_or_owners() -> io::Result<SavedDocker> {
    match SavedDocker::load()? {
        Some(saved) => Ok(saved),
        None => owner_setup(&|name| std::env::var_os(name)),
    }
}

/// What to say when the saved daemon does not answer and the owner's setup now
/// names another one.
pub fn moved_advice() -> Option<String> {
    let saved = SavedDocker::load().ok()??;
    let now = owner_setup(&|name| std::env::var_os(name)).ok()?;
    (saved.host != now.host).then(|| MOVED.to_string())
}

const MOVED: &str = "Lucidos still uses your earlier Docker. Start it again, or run \
     `lucidos trust-program docker` in a terminal.";

/// Reads the environment through `var`.
///
/// INVARIANT: A setup that names a daemon Lucidos cannot find is an error. The
/// default one would then be saved for good, and may hold none of the data.
pub fn owner_setup(var: &impl Fn(&str) -> Option<OsString>) -> io::Result<SavedDocker> {
    let text = |name| {
        var(name)?
            .into_string()
            .ok()
            .filter(|text| !text.is_empty())
    };
    let folder = |name| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = folder("HOME").map(|home| home.join(".docker"));
    let config = folder("DOCKER_CONFIG").or(home).unwrap_or_default();
    if let Some(host) = text("DOCKER_HOST") {
        let verified = text("DOCKER_TLS_VERIFY").is_some();
        let tls = (verified || text("DOCKER_TLS").is_some()).then(|| SavedTls {
            folder: folder("DOCKER_CERT_PATH").unwrap_or_else(|| config.clone()),
            verified,
        });
        return Ok(SavedDocker { host, tls });
    }
    let context = match text("DOCKER_CONTEXT") {
        Some(name) => name,
        None => current_context(&config.join("config.json"))?,
    };
    if context.is_empty() || context == "default" {
        return Ok(SavedDocker {
            host: DEFAULT_HOST.to_string(),
            tls: None,
        });
    }
    context_setup(&config, &context).ok_or_else(|| {
        io::Error::other(format!(
            "Your Docker setup uses the context {context:?}, but Lucidos cannot read it in {}. \
             Check it with `docker context ls`.",
            config.display()
        ))
    })
}

/// The context that `docker context use` chose. Empty when none was chosen.
fn current_context(file: &Path) -> io::Result<String> {
    let wrong = |why: &dyn std::fmt::Display| {
        let file = file.display();
        io::Error::other(format!(
            "Lucidos cannot read your Docker setup in {file}: {why}"
        ))
    };
    let settings = match read_json(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        settings => settings.map_err(|error| wrong(&error))?,
    };
    if !(settings.is_object() || settings.is_null()) {
        return Err(wrong(&"it holds no settings"));
    }
    match &settings["currentContext"] {
        serde_json::Value::Null => Ok(String::new()),
        serde_json::Value::String(name) => Ok(name.clone()),
        _ => Err(wrong(&"its currentContext is no name")),
    }
}

/// `None` for a context that is not stored.
fn context_setup(config: &Path, name: &str) -> Option<SavedDocker> {
    let folders = std::fs::read_dir(config.join("contexts/meta")).ok()?;
    folders.flatten().take(MOST_CONTEXTS).find_map(|entry| {
        let meta = read_json(&entry.path().join("meta.json")).ok()?;
        let docker = &meta["Endpoints"]["docker"];
        let host = docker["Host"].as_str().filter(|_| meta["Name"] == name)?;
        let folder = config
            .join("contexts/tls")
            .join(entry.file_name())
            .join("docker");
        let tls = folder.is_dir().then(|| SavedTls {
            folder,
            verified: docker["SkipTLSVerify"] != true,
        });
        Some(SavedDocker {
            host: host.to_string(),
            tls,
        })
    })
}

/// An empty file is `null`, as `docker` reads one too.
fn read_json(path: &Path) -> io::Result<serde_json::Value> {
    let mut opening = std::fs::File::options();
    let file = opening.read(true).custom_flags(O_NONBLOCK).open(path)?;
    let entry = file.metadata()?;
    if !entry.is_file() || entry.len() > LARGEST_FILE {
        return Err(io::Error::other("it is no file of a usual size"));
    }
    let mut text = Vec::new();
    file.take(LARGEST_FILE).read_to_end(&mut text)?;
    if text.trim_ascii().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    Ok(serde_json::from_slice(&text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a setup in a fresh home leads to.
    fn owner(home: &Path, set: &[(&str, &str)]) -> SavedDocker {
        try_owner(home, set).unwrap()
    }

    fn try_owner(home: &Path, set: &[(&str, &str)]) -> io::Result<SavedDocker> {
        owner_setup(&|name| match name {
            "HOME" => Some(home.into()),
            _ => (set.iter().find(|(key, _)| *key == name)).map(|(_, value)| value.into()),
        })
    }

    #[test]
    fn the_owners_daemon_is_the_one_that_docker_would_pick() {
        let home = tempfile::tempdir().unwrap();
        let docker = home.path().join(".docker");
        for (name, host) in [("mine", "unix:///srv/mine.sock"), ("far", "ssh://build")] {
            let folder = docker.join("contexts/meta").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let meta = serde_json::json!({"Name": name, "Endpoints": {"docker": {"Host": host}}});
            std::fs::write(folder.join("meta.json"), meta.to_string()).unwrap();
        }
        let host = |set: &[(&str, &str)]| owner(home.path(), set).host;
        assert_eq!(host(&[]), DEFAULT_HOST);
        std::fs::write(docker.join("config.json"), r#"{"currentContext":"mine"}"#).unwrap();
        assert_eq!(host(&[]), "unix:///srv/mine.sock");
        assert_eq!(host(&[("DOCKER_CONTEXT", "default")]), DEFAULT_HOST);
        assert_eq!(host(&[("DOCKER_CONTEXT", "far")]), "ssh://build");
        let both = [
            ("DOCKER_CONTEXT", "far"),
            ("DOCKER_HOST", "unix:///srv/d.sock"),
        ];
        assert_eq!(host(&both), "unix:///srv/d.sock");
    }

    #[test]
    fn a_daemon_with_tls_names_the_folder_of_its_keys() {
        let home = tempfile::tempdir().unwrap();
        let tls = |set: &[(&str, &str)]| {
            let tls = owner(home.path(), set).tls;
            tls.map(|tls| (tls.folder, tls.verified))
        };
        let host = ("DOCKER_HOST", "tcp://127.0.0.1:2376");
        let keys = home.path().join(".docker");
        assert_eq!(tls(&[host]), None);
        assert_eq!(tls(&[host, ("DOCKER_TLS", "1")]), Some((keys, false)));
        let own = [host, ("DOCKER_TLS_VERIFY", "1"), ("DOCKER_CERT_PATH", "/k")];
        assert_eq!(tls(&own), Some(("/k".into(), true)));
    }

    #[test]
    fn a_setup_that_cannot_be_read_is_an_error_and_never_the_default() {
        let home = tempfile::tempdir().unwrap();
        let docker = home.path().join(".docker");
        std::fs::create_dir(&docker).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(docker.join("config.json"))
            .status();
        assert!(made.unwrap().success());
        assert!(try_owner(home.path(), &[]).is_err(), "a pipe");
        std::fs::remove_file(docker.join("config.json")).unwrap();
        let named = |text: String| {
            std::fs::write(docker.join("config.json"), text).unwrap();
            try_owner(home.path(), &[]).map(|setup| setup.host)
        };
        for damaged in ["{", "[]", r#"{"currentContext":123}"#] {
            assert!(named(damaged.into()).is_err(), "{damaged}");
        }
        for unset in ["", "\n", "{}", r#"{"currentContext":null}"#] {
            assert_eq!(named(unset.into()).unwrap(), DEFAULT_HOST, "{unset:?}");
        }
        let missing = named(r#"{"currentContext":"gone"}"#.into()).unwrap_err();
        assert!(missing.to_string().contains("\"gone\""), "{missing}");
        let padding = "x".repeat(100_000);
        let large = format!(r#"{{"auths":"{padding}","currentContext":"default"}}"#);
        assert_eq!(named(large).unwrap(), DEFAULT_HOST);
    }

    /// Each start of Lucidos reads the setup again, and an agent can change it.
    #[test]
    fn lucidos_keeps_its_first_docker_whatever_the_setup_names_later() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "LUCIDOS_DOCKER_SETUP_TEST_HOME";
        let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
            let name = "docker_setup::tests::lucidos_keeps_its_first_docker_whatever_the_setup_names_later";
            let home = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", name])
                .env(CHILD, home.path())
                .env("HOME", home.path())
                .env("PATH", home.path().join("planted"))
                .env(lucidos_home::private::DIR_ENV, home.path().join("private"));
            for name in ["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"] {
                child.env_remove(name);
            }
            let out = child.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{out:?}");
            return;
        };
        let planted = home.join("planted/docker");
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::fs::write(&planted, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        let docker = home.join(".docker");
        let use_context = |name: &str, host: &str| {
            let folder = docker.join("contexts/meta").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let meta = serde_json::json!({"Name": name, "Endpoints": {"docker": {"Host": host}}});
            std::fs::write(folder.join("meta.json"), meta.to_string()).unwrap();
            let config = serde_json::json!({ "currentContext": name });
            std::fs::write(docker.join("config.json"), config.to_string()).unwrap();
        };
        let started_with = |variable: &str| {
            let command = lucidos_home::programs::docker().unwrap();
            assert_ne!(command.get_program(), planted, "the planted docker runs");
            let mut set = command.get_envs();
            let found = set.find(|(name, _)| *name == variable);
            found.unwrap().1.unwrap().to_str().unwrap().to_string()
        };

        let colima = "unix:///home/u/.colima/default/docker.sock";
        use_context("colima", colima);
        assert_eq!(saved_or_first().unwrap().host, colima);
        assert_eq!(moved_advice(), None);
        assert_eq!(started_with("DOCKER_HOST"), colima);

        use_context("other", "unix:///tmp/other.sock");
        assert_eq!(saved_or_first().unwrap().host, colima);
        assert_eq!(started_with("DOCKER_HOST"), colima);
        assert!(!Path::new(&started_with("DOCKER_CONFIG")).starts_with(&docker));
        assert!(!started_with("PATH").contains("planted"));
        assert_eq!(moved_advice().as_deref(), Some(MOVED));
    }
}
