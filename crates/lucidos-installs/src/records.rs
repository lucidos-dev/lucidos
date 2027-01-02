//! One record per headless install, in the private subtree.
//!
//! The scan knows only the default prefix. Each gateway and `install.sh` record
//! their own, so the agent sandbox can protect an install at any prefix.
//! `lucidos_record_install` in `scripts/lib/storage_root.sh` writes the same shape.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DIR_NAME: &str = "installs";

const PREFIX_KEY: &str = "prefix=";
const DATA_KEY: &str = "data=";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRecord {
    pub prefix: PathBuf,
    pub data_dir: PathBuf,
}

impl InstallRecord {
    fn render(&self) -> io::Result<String> {
        for path in [&self.prefix, &self.data_dir] {
            let one_line = path
                .to_str()
                .is_some_and(|text| !text.contains(['\n', '\r']));
            if !path.is_absolute() || !one_line {
                return Err(invalid(format!("cannot record {}", path.display())));
            }
        }
        Ok(format!(
            "{PREFIX_KEY}{}\n{DATA_KEY}{}\n",
            self.prefix.display(),
            self.data_dir.display()
        ))
    }

    fn parse(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        Some(InstallRecord {
            prefix: value(PREFIX_KEY)?,
            data_dir: value(DATA_KEY)?,
        })
    }
}

pub fn runtime_dir(prefix: &Path) -> PathBuf {
    prefix.join("runtime")
}

pub fn read() -> io::Result<Vec<InstallRecord>> {
    match lucidos_home::private_entry(DIR_NAME) {
        Some(dir) => read_in(&dir),
        None => Ok(Vec::new()),
    }
}

pub fn read_in(dir: &Path) -> io::Result<Vec<InstallRecord>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let text = match std::fs::read_to_string(entry.path()) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let record = InstallRecord::parse(&text).ok_or_else(|| {
            invalid(format!(
                "{} is not an install record",
                entry.path().display()
            ))
        })?;
        if !records.contains(&record) {
            records.push(record);
        }
    }
    Ok(records)
}

/// Record the install that `exe` runs from. `None` when it is no headless install.
pub fn record_running(exe: &Path, data_dir: &Path) -> io::Result<Option<InstallRecord>> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let Some(prefix) = headless_prefix(&real(exe)) else {
        return Ok(None);
    };
    let record = InstallRecord {
        prefix,
        data_dir: real(data_dir),
    };
    write_in(&lucidos_home::ensure_private_entry(DIR_NAME)?, &record)?;
    Ok(Some(record))
}

pub fn write_in(dir: &Path, record: &InstallRecord) -> io::Result<()> {
    let text = record.render()?;
    lucidos_home::ensure_storage_root(dir)?;
    if read_in(dir)?.contains(record) {
        return Ok(());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let name = format!("install-{}-{nanos}", std::process::id());
    let staged = dir.join(format!(".{name}"));
    std::fs::write(&staged, text)?;
    std::fs::rename(&staged, dir.join(name))
}

/// The prefix of a `<prefix>/runtime/lucidos-<version>-<triple>/<program>`.
pub fn headless_prefix(exe: &Path) -> Option<PathBuf> {
    let release = exe.parent()?;
    crate::runtime_dir_version(release)?;
    let runtime = release.parent()?;
    let prefix = runtime.parent()?;
    (runtime == runtime_dir(prefix)).then(|| prefix.to_path_buf())
}

/// The folder that holds the installed program `exe`: its headless runtime, its
/// macOS bundle, or else its own folder. A source build has none, because agents
/// and engine git work in the checkout around it.
pub fn program_dir(exe: &Path) -> Option<PathBuf> {
    if let Some(prefix) = headless_prefix(exe) {
        return Some(runtime_dir(&prefix));
    }
    let bundle = exe
        .ancestors()
        .find(|dir| dir.extension().is_some_and(|ext| ext == "app"));
    if let Some(bundle) = bundle {
        return Some(bundle.to_path_buf());
    }
    let built_from_source = exe.components().any(|part| {
        part.as_os_str() == lucidos_home::source_builds::LAUNCH_DIR || part.as_os_str() == "target"
    });
    if built_from_source {
        return None;
    }
    exe.parent().map(Path::to_path_buf)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
