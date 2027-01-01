//! Git config handed to a child through `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`
//! and `GIT_CONFIG_VALUE_<n>`. Git 2.31 and newer read them; older git ignores
//! them.

use std::ffi::{OsStr, OsString};

use crate::core::command_setup::CommandSetup;
use crate::core::git::AUTO_MAINTENANCE_OFF;

const COUNT: &str = "GIT_CONFIG_COUNT";

/// The variables that hand git exactly `pairs`, in order.
pub fn git_config_vars<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    let mut count = 0usize;
    for (key, value) in pairs {
        vars.push((format!("GIT_CONFIG_KEY_{count}"), key.to_string()));
        vars.push((format!("GIT_CONFIG_VALUE_{count}"), value.to_string()));
        count += 1;
    }
    vars.push((COUNT.to_string(), count.to_string()));
    vars
}

/// Hand git `pairs` after the ones `cmd` already passes, replacing any earlier
/// entry with the same key. Applying the same pairs twice changes nothing.
///
/// INVARIANT: The pairs `cmd` passes come from its own override when it sets
/// `GIT_CONFIG_COUNT`, otherwise from this process. A site that clears its
/// environment calls [`git_config_vars`] or
/// [`keep_auto_maintenance_off_after_clear`] instead, or the inherited pairs,
/// which can hold credentials, would come back.
pub fn append_git_config(cmd: &mut impl CommandSetup, pairs: &[(&str, &str)]) {
    append_to(cmd, Inherits::Yes, pairs);
}

/// Whether a command inherits this process's environment.
#[derive(Clone, Copy)]
enum Inherits {
    Yes,
    /// The site called `env_clear`, so only the command's own variables count.
    No,
}

fn append_to(cmd: &mut impl CommandSetup, inherits: Inherits, pairs: &[(&str, &str)]) {
    let existing = passed_pairs(cmd, inherits);
    let kept = existing
        .iter()
        .filter(|(key, _)| !pairs.iter().any(|(new, _)| new.eq_ignore_ascii_case(key)))
        .map(|(key, value)| (key.as_str(), value.as_str()));
    let merged: Vec<(&str, &str)> = kept.chain(pairs.iter().copied()).collect();
    for (name, value) in git_config_vars(merged) {
        cmd.env(name, value);
    }
}

/// Re-append [`AUTO_MAINTENANCE_OFF`] when `cmd` overrides `GIT_CONFIG_COUNT`,
/// so a later layer of variables cannot drop it.
pub fn keep_auto_maintenance_off(cmd: &mut impl CommandSetup) {
    if overridden(cmd, COUNT).is_some() {
        append_git_config(cmd, &AUTO_MAINTENANCE_OFF);
    }
}

/// Append [`AUTO_MAINTENANCE_OFF`] to a command that called `env_clear` and then
/// set its own variables. A removal after `env_clear` leaves no trace, so the
/// pairs are always appended.
pub fn keep_auto_maintenance_off_after_clear(cmd: &mut impl CommandSetup) {
    append_to(cmd, Inherits::No, &AUTO_MAINTENANCE_OFF);
}

fn passed_pairs(cmd: &impl CommandSetup, inherits: Inherits) -> Vec<(String, String)> {
    let read = |name: &str| -> Option<OsString> {
        match (overridden(cmd, COUNT), inherits) {
            (Some(_), _) | (None, Inherits::No) => overridden(cmd, name).flatten(),
            (None, Inherits::Yes) => std::env::var_os(name),
        }
    };
    let Some(count) = read(COUNT).and_then(|count| count.to_str()?.trim().parse::<usize>().ok())
    else {
        return Vec::new();
    };
    (0..count)
        .map_while(|n| {
            let key = read(&format!("GIT_CONFIG_KEY_{n}"))?;
            let value = read(&format!("GIT_CONFIG_VALUE_{n}")).unwrap_or_default();
            Some((
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            ))
        })
        .collect()
}

/// `Some(None)` when `cmd` removes `name`, `Some(Some(_))` when it sets it.
fn overridden(cmd: &impl CommandSetup, name: &str) -> Option<Option<OsString>> {
    cmd.as_std()
        .get_envs()
        .find(|(key, _)| *key == OsStr::new(name))
        .map(|(_, value)| value.map(OsStr::to_owned))
}

#[cfg(test)]
#[path = "git_config_env_tests.rs"]
mod tests;
