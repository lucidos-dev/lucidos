use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const REFUSED_WRITE: &str = "Sandbox refused a write to ";

/// What the system says about a write that the sandbox, or anyone else, refused.
const REFUSALS: [&str; 3] = [
    "Permission denied",
    "Operation not permitted",
    "Read-only file system",
];

/// What an agent reads beside a refusal that names another workspace.
pub const OTHER_WORKSPACE_REFUSED: &str = "The sandbox keeps other workspaces read-only. \
     Use `lucidos` commands with `--workspace`. \
     Only the user can delete a workspace, in the workspace picker.";

/// Names the workspaces the sandbox closes to a process, as a path list. A hook
/// in the sandbox reads it, since the registry of workspaces is hidden there.
pub const OTHER_WORKSPACES_ENV: &str = "LUCIDOS_READ_ONLY_WORKSPACES";

/// Under the size Linux allows one variable, with room to spare.
const MAX_ENV_BYTES: usize = 64 * 1024;

/// The workspaces one sandbox closes, for the text of a refusal and nothing else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtherWorkspaces {
    closed: Vec<PathBuf>,
    /// Folders inside a closed one that the sandbox opens again.
    open: Vec<PathBuf>,
}

impl OtherWorkspaces {
    /// `open` names folders inside a `closed` one that the sandbox opens again.
    pub fn new(closed: Vec<PathBuf>, open: Vec<PathBuf>) -> Self {
        Self { closed, open }
    }

    /// Read back what [`Self::env_value`] wrote, in a process of the workspace `own`.
    pub fn from_env(value: Option<OsString>, own: Option<PathBuf>) -> Self {
        let real = own.as_deref().and_then(|path| path.canonicalize().ok());
        let real = real.filter(|real| Some(real) != own.as_ref());
        Self {
            closed: value
                .map(|value| std::env::split_paths(&value).collect())
                .unwrap_or_default(),
            open: own.into_iter().chain(real).collect(),
        }
    }

    /// `None` when there is nothing to name.
    pub fn env_value(&self) -> Option<OsString> {
        let mut size = 0;
        let fitting = self.closed.iter().filter(|path| {
            let len = path.as_os_str().len() + 1;
            let fits = size + len <= MAX_ENV_BYTES && std::env::join_paths([path]).is_ok();
            size += if fits { len } else { 0 };
            fits
        });
        std::env::join_paths(fitting)
            .ok()
            .filter(|value| !value.is_empty())
    }

    /// The text for an agent when a line of `output` refuses a write and names
    /// another workspace.
    pub fn note(&self, output: &str) -> Option<&'static str> {
        if self.closed.is_empty() || output.contains(OTHER_WORKSPACE_REFUSED) {
            return None;
        }
        output
            .lines()
            .filter(|line| REFUSALS.iter().any(|refusal| line.contains(refusal)))
            .any(|line| self.is_named_in(line))
            .then_some(OTHER_WORKSPACE_REFUSED)
    }

    pub fn annotated(&self, output: String) -> String {
        match self.note(&output) {
            Some(note) => format!("{output}\n\n{note}"),
            None => output,
        }
    }

    /// The deepest folder named at one place in `line` decides.
    fn is_named_in(&self, line: &str) -> bool {
        let goes_on = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
        line.match_indices('/').any(|(at, _)| {
            if line[..at].ends_with(goes_on) {
                return false;
            }
            let deepest = |roots: &[PathBuf]| {
                roots
                    .iter()
                    .filter_map(|root| root.to_str())
                    .filter(|root| {
                        line[at..]
                            .strip_prefix(root)
                            .is_some_and(|rest| !rest.starts_with(goes_on))
                    })
                    .map(str::len)
                    .max()
            };
            deepest(&self.closed) > deepest(&self.open)
        })
    }
}

pub fn refused_path(output: &str) -> Option<&Path> {
    const VERBS: [&str; 3] = [
        "cannot create directory ",
        "cannot create ",
        "cannot touch ",
    ];
    output.lines().rev().find_map(|line| {
        let path = if let Some(path) = line.strip_prefix(REFUSED_WRITE) {
            path
        } else if line.starts_with("PermissionError:") || line.starts_with("OSError:") {
            REFUSALS.iter().find_map(|refusal| {
                let (_, path) = line.split_once(&format!("{refusal}: "))?;
                let quote = path.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
                let path = path.strip_prefix(quote)?.strip_suffix(quote)?;
                (!path.contains(['\\', quote])).then_some(path)
            })?
        } else {
            let location = REFUSALS
                .iter()
                .find_map(|refusal| line.strip_suffix(&format!(": {refusal}")))?;
            let location = location
                .split_once(": ")
                .map_or(location, |(prefix, rest)| {
                    let has_line_number = rest.split_once(": ").is_some_and(|(line, _)| {
                        line.strip_prefix("line ")
                            .unwrap_or(line)
                            .parse::<u32>()
                            .is_ok()
                    });
                    if prefix.starts_with('/') && !has_line_number {
                        location
                    } else if has_line_number {
                        rest.split_once(": ").map_or(rest, |(_, path)| path)
                    } else {
                        rest
                    }
                });
            let path = VERBS
                .iter()
                .find_map(|verb| location.strip_prefix(verb))
                .unwrap_or(location);
            path.strip_prefix('\'')
                .and_then(|p| p.strip_suffix('\''))
                .or_else(|| path.strip_prefix('"').and_then(|p| p.strip_suffix('"')))
                .unwrap_or(path)
        };
        let path = Path::new(path);
        path.is_absolute().then_some(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn others(closed: &[&str], open: &[&str]) -> OtherWorkspaces {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect();
        OtherWorkspaces::new(paths(closed), paths(open))
    }

    #[test]
    fn a_refusal_that_names_another_workspace_is_explained() {
        let others = others(&["/w/other"], &[]);
        for line in [
            "rm: cannot remove '/w/other/data/note.md': Permission denied",
            "rm: cannot remove '/w/other': Read-only file system",
            "sh: 1: cannot create /w/other/x: Permission denied",
            "PermissionError: [Errno 1] Operation not permitted: '/w/other/data'",
            "mv: cannot move '/w/other' to '/tmp/gone': Permission denied",
        ] {
            assert_eq!(others.note(line), Some(OTHER_WORKSPACE_REFUSED), "{line}");
        }
        for line in [
            "rm: cannot remove '/w/other-two/data': Permission denied",
            "rm: cannot remove '/x/w/other/data': Permission denied",
            "cat: /w/other/none: No such file or directory",
            "Permission denied\n/w/other",
        ] {
            assert_eq!(others.note(line), None, "{line}");
        }
    }

    #[test]
    fn the_deepest_workspace_named_in_a_refusal_decides() {
        let refusal = |path: &str| format!("rm: cannot remove '{path}': Permission denied");
        let inner = others(&["/w/outer"], &["/w/outer/inner"]);
        assert!(inner.note(&refusal("/w/outer/data")).is_some());
        assert!(inner.note(&refusal("/w/outer/inner/.lucidos")).is_none());
        let outer = others(&["/w/own/inner"], &["/w/own"]);
        assert!(outer.note(&refusal("/w/own/inner/data")).is_some());
        assert!(outer.note(&refusal("/w/own/.lucidos/grants")).is_none());
    }

    #[test]
    fn a_note_is_added_once() {
        let others = others(&["/w/other"], &[]);
        let refusal = "rm: cannot remove '/w/other': Permission denied";
        let once = others.annotated(refusal.to_string());
        assert!(once.ends_with(OTHER_WORKSPACE_REFUSED));
        assert_eq!(others.annotated(once.clone()), once);
    }

    #[test]
    fn the_variable_carries_the_workspaces_and_stays_small_enough_to_start() {
        let named = others(&["/w/a", "/w/b:c", "/w/d"], &[]);
        let read = OtherWorkspaces::from_env(named.env_value(), Some("/w/a/own".into()));
        assert_eq!(read, others(&["/w/a", "/w/d"], &["/w/a/own"]));
        assert_eq!(others(&[], &[]).env_value(), None);
        let many: Vec<String> = (0..9_000).map(|i| format!("/w/workspace-{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(others(&many, &[]).env_value().unwrap().len() <= MAX_ENV_BYTES);
    }

    #[test]
    fn refusal_diagnostics_require_a_path() {
        assert_eq!(
            refused_path("sh: /outside/a b: Permission denied"),
            Some(Path::new("/outside/a b"))
        );
        assert_eq!(
            refused_path("PermissionError: [Errno 1] Operation not permitted: '/outside/file'"),
            Some(Path::new("/outside/file"))
        );
        assert_eq!(
            refused_path("sh: 1: cannot create /outside/a: Read-only file system"),
            Some(Path::new("/outside/a"))
        );
        assert_eq!(
            refused_path("OSError: [Errno 30] Read-only file system: '/outside/file'"),
            Some(Path::new("/outside/file"))
        );
        assert_eq!(
            refused_path("touch: cannot touch '/outside/b': Read-only file system"),
            Some(Path::new("/outside/b"))
        );
        assert_eq!(
            refused_path("mkdir: cannot create directory '/outside/c': Permission denied"),
            Some(Path::new("/outside/c"))
        );
        assert_eq!(
            refused_path("OSError: [Errno 28] No space left on device: '/outside/file'"),
            None
        );
        assert_eq!(refused_path("Permission denied"), None);
        assert_eq!(refused_path("sh: ../outside/file: Permission denied"), None);
        assert_eq!(
            refused_path("/workspace/script.sh: 1: cannot create /outside/a: b: Permission denied"),
            Some(Path::new("/outside/a: b"))
        );
        assert_eq!(
            refused_path(
                "PermissionError: [Errno 13] Permission denied: '/outside/a' -> '/elsewhere/b'"
            ),
            None
        );
        assert_eq!(
            refused_path("open: /outside/file: No such file or directory"),
            None
        );
    }
}
