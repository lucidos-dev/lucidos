//! Deliberately has no CLI text input: no verified renewal outcome contract is
//! available here. A generic expiry error cannot identify the renewal cause or
//! confirm whether credentials were saved.
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, Default)]
pub(super) struct FailureObservation {
    profile: Option<Uuid>,
    thread: Uuid,
    pub(super) pid: Option<u32>,
}

impl FailureObservation {
    pub(super) fn from_command(cmd: &tokio::process::Command, thread: Uuid) -> Self {
        Self::resolve(cmd, thread, |key| std::env::var_os(key))
    }

    fn resolve(
        cmd: &tokio::process::Command,
        thread: Uuid,
        inherited: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let env = |key: &str| match cmd.as_std().get_envs().find(|(name, _)| *name == key) {
            Some((_, value)) => value.map(OsStr::to_os_string),
            None => inherited(key),
        };
        let profile = env("CLAUDE_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".claude"))
            });
        // INVARIANT: Hash only the resolved profile path, never emit its bytes.
        // Relative profiles need the final cwd; wrappers may still reroute it.
        let profile = profile.and_then(|path| {
            let path = if path.is_absolute() {
                path
            } else {
                let cwd = cmd.as_std().get_current_dir()?;
                if !cwd.is_absolute() {
                    return None;
                }
                cwd.join(path)
            };
            Some(Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                path.as_os_str().as_encoded_bytes(),
            ))
        });
        Self {
            profile,
            thread,
            pid: None,
        }
    }

    fn line(self, turn_result: bool) -> lucidos_diagnostic_log::Line {
        // Nil/zero are explicitly tagged as unavailable by the boolean fields.
        lucidos_diagnostic_log::line!(
            "Claude failure role=main-turn turn_result={} profile_id={} profile_known={} thread={} pid={} pid_known={} renewal_reason=unknown credential_save=unknown",
            turn_result,
            self.profile.unwrap_or_default(), self.profile.is_some(), self.thread,
            self.pid.unwrap_or_default(), self.pid.is_some()
        )
    }

    pub(super) fn record(self, turn_result: bool) {
        lucidos_core::typed_log_line("ClaudeCode", self.line(turn_result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(cmd: &tokio::process::Command) -> FailureObservation {
        FailureObservation::resolve(cmd, Uuid::nil(), |key| match key {
            "HOME" => Some("/synthetic/home".into()),
            "CLAUDE_CONFIG_DIR" => Some("/synthetic/inherited".into()),
            _ => None,
        })
    }

    #[test]
    fn final_environment_precedence_and_removal() {
        let mut cmd = tokio::process::Command::new("fake-claude");
        let inherited = profile(&cmd).profile;
        cmd.env("CLAUDE_CONFIG_DIR", "/synthetic/pinned");
        let pinned = profile(&cmd).profile;
        assert_ne!(inherited, pinned);
        cmd.env_remove("CLAUDE_CONFIG_DIR");
        let default = profile(&cmd).profile;
        assert_ne!(default, inherited);
        cmd.env("CLAUDE_CONFIG_DIR", "/synthetic/home/.claude");
        assert_eq!(default, profile(&cmd).profile);
        cmd.env("CLAUDE_CONFIG_DIR", "");
        assert_eq!(default, profile(&cmd).profile);
        cmd.env("HOME", "/synthetic/other");
        assert_ne!(default, profile(&cmd).profile);
    }

    #[test]
    fn relative_and_unavailable_profiles() {
        let mut cmd = tokio::process::Command::new("fake-claude");
        cmd.env("CLAUDE_CONFIG_DIR", "relative");
        assert!(profile(&cmd).profile.is_none());
        cmd.current_dir("/synthetic");
        let relative = profile(&cmd).profile;
        cmd.env("CLAUDE_CONFIG_DIR", "/synthetic/relative");
        assert_eq!(relative, profile(&cmd).profile);
        cmd.env_remove("HOME").env_remove("CLAUDE_CONFIG_DIR");
        assert!(profile(&cmd).profile.is_none());
    }

    #[test]
    fn arbitrary_path_and_failure_text_cannot_enter_record() {
        let mut cmd = tokio::process::Command::new("fake-claude");
        cmd.env(
            "CLAUDE_CONFIG_DIR",
            "/synthetic/sk-secret-marker?token=private",
        );
        let observation = profile(&cmd);
        // Exercise the same result parser as the driver, with synthetic CLI text.
        for fixture in [
            "OAuth session expired and could not be refreshed",
            "refresh rejected: invalid_grant",
            "credentials saved successfully",
            "permission denied saving credentials",
            "unrelated disk failure sk-secret-marker https://example.invalid/?token=private",
        ] {
            let raw = serde_json::json!({"type":"result", "subtype":"error_during_execution", "is_error":true, "errors":[fixture]}).to_string();
            let events = crate::claude_code::route_stdout_line(
                &mut crate::parse::CcStreamState::default(),
                &mut Default::default(),
                &mut crate::notes::NotesReminderDue::default(),
                &mut crate::claude_code::CcTurnTracker::default(),
                &raw,
            );
            assert!(events.iter().any(|event| matches!(
                event,
                crate::runtime::AgentEvent::Result { error: Some(_), .. }
            )));
            for destination in [
                lucidos_diagnostic_log::Destination::Owner,
                lucidos_diagnostic_log::Destination::Maintainer,
            ] {
                let rendered = observation.line(true).render(destination);
                assert!(rendered.contains("renewal_reason=unknown credential_save=unknown"));
                assert!(rendered.contains("role=main-turn"));
                assert!(!rendered.contains(fixture));
                assert!(!rendered.contains("sk-secret-marker"));
                assert!(!rendered.contains("/synthetic"));
                assert!(!rendered.contains("token="));
            }
        }
    }
}
