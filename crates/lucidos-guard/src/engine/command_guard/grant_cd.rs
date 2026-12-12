use std::path::{Component, Path, PathBuf};

use super::shell_syntax::{self, StrictCommand};
use super::{is_code_injecting_env_name, is_env_var_name, may_name_git_metadata, OnDisk};
use crate::core::shell::BashDirectoryResolution;

const MAX_CWDS: usize = 16;

/// INVARIANT: Credit only moves and stdin filters proved on the original Bash AST.
/// The grant tokenizer must name the same heads in the same order.
pub(super) fn safe_segments(
    source: &str,
    segments: &[(String, String)],
    disk: OnDisk<'_>,
    resolution: BashDirectoryResolution,
) -> Option<Vec<bool>> {
    if resolution == BashDirectoryResolution::Unproven {
        return None;
    }
    let parsed = shell_syntax::parse_shell(source);
    let commands = shell_syntax::read_grant_layout(&parsed).ok()?;
    let mut segments = segments.iter();
    let mut safe = Vec::new();
    let mut cwds = disk.cwds.to_vec();
    let mut prefix_can_change_state = false;
    for command in &commands {
        let Some(head) = command.head() else {
            if !is_plain_scalar_assignment(command, source) {
                return None;
            }
            prefix_can_change_state = true;
            continue;
        };
        let (_, grant_head) = segments.next()?;
        if head != grant_head
            || source.get(command.words[0].range.clone())? != head
            || !head
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            || !command.assignments.is_empty()
            || command.literal_heredoc.is_some()
        {
            return None;
        }
        let settled = match head {
            "cd" => {
                if prefix_can_change_state || !command.redirects.is_empty() {
                    return None;
                }
                let target = cd_operand(command, source, resolution)?;
                // A failed, skipped or piped move can leave the old cwd in effect.
                for index in 0..cwds.len() {
                    let destination = directory_below_root(disk.root, &cwds[index], target)?;
                    if !cwds.contains(&destination) {
                        if cwds.len() == MAX_CWDS {
                            return None;
                        }
                        cwds.push(destination);
                    }
                }
                true
            }
            "pushd" | "popd" => return None,
            "tail" if reads_only_stdin(command, source) => true,
            _ => {
                prefix_can_change_state = true;
                false
            }
        };
        safe.push(settled);
    }
    segments.next().is_none().then_some(safe)
}

fn cd_operand<'a>(
    command: &StrictCommand,
    source: &'a str,
    resolution: BashDirectoryResolution,
) -> Option<&'a Path> {
    let [operand] = command.args() else {
        return None;
    };
    let raw = source.get(operand.range.clone())?;
    let target = if let Some(quote @ ('\'' | '"')) = raw.chars().next() {
        raw.strip_prefix(quote)?.strip_suffix(quote)?
    } else {
        raw
    };
    if target.is_empty()
        || target.starts_with(['-', '~'])
        || target.contains([
            '\\', '$', '`', '*', '?', '[', ']', '{', '}', '\'', '"', '\n',
        ])
        || target != operand.text
    {
        return None;
    }
    let path = Path::new(target);
    (path.is_absolute()
        || path.starts_with(".")
        || resolution == BashDirectoryResolution::CurrentDirectory)
        .then_some(path)
}

fn directory_below_root(root: &Path, cwd: &Path, target: &Path) -> Option<PathBuf> {
    let (mut path, relative) = if target.is_absolute() {
        (root.to_path_buf(), target.strip_prefix(root).ok()?)
    } else {
        (cwd.to_path_buf(), target)
    };
    for part in relative.components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(name) if !may_name_git_metadata(&name.to_string_lossy(), false) => {
                path.push(name);
            }
            _ => return None,
        }
        if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
            return None;
        }
    }
    Some(path)
}

fn is_plain_scalar_assignment(command: &StrictCommand, source: &str) -> bool {
    let [(name, _)] = command.assignments.as_slice() else {
        return false;
    };
    let Some((written_name, value)) = source[command.range.clone()].split_once('=') else {
        return false;
    };
    written_name == name
        && is_env_var_name(name)
        && !is_code_injecting_env_name(name)
        && !name.starts_with("BASH")
        && !matches!(
            name.as_str(),
            "CDPATH" | "GLOBIGNORE" | "POSIXLY_CORRECT" | "PWD" | "OLDPWD"
        )
        && (value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-/".contains(&b))
            || value
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
                .is_some_and(|v| !v.contains('\'')))
}

fn reads_only_stdin(command: &StrictCommand, source: &str) -> bool {
    command.redirects.is_empty()
        && match command.args() {
            [] => true,
            [count] => source[count.range.clone()]
                .strip_prefix('-')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
            _ => false,
        }
}
