use crate::engine::review_verdict::{ReviewStatus, ReviewVerdict, VerdictOutcome};
use crate::engine::start_failure::AgentStartFailure;
use crate::runtime::agent_sandbox::{
    exact_write_scope_guidance, ExactWriteScopeUnavailable, LinuxSandboxUnavailable,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The error a session reports when its agent did not spawn. It keeps an
/// [`AgentStartFailure`], so the failed reply still carries the agent's exit.
pub(super) fn spawn_failed(error: BoxError) -> BoxError {
    const PREFIX: &str = "Failed to start the coding agent";
    match error.downcast::<AgentStartFailure>() {
        Ok(failure) => Box::new(AgentStartFailure {
            message: format!("{PREFIX}: {}", failure.message),
            exit: failure.exit,
        }),
        Err(other) => AgentStartFailure::startup(format!("{PREFIX}: {other}")),
    }
}

pub(super) fn exact_write_scope_refusal<'a>(
    error: &'a (dyn std::error::Error + Send + Sync + 'static),
) -> Option<&'a ExactWriteScopeUnavailable> {
    error
        .downcast_ref::<std::io::Error>()?
        .get_ref()?
        .downcast_ref::<ExactWriteScopeUnavailable>()
}

pub(super) fn unavailable_review(
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<VerdictOutcome> {
    let summary = if let Some(host) = error.downcast_ref::<LinuxSandboxUnavailable>() {
        format!(
            "{}. {}",
            host.0,
            ExactWriteScopeUnavailable::MissingLandlockTruncate
        )
    } else {
        exact_write_scope_guidance(exact_write_scope_refusal(error)?)
    };
    Some(VerdictOutcome::Unavailable(ReviewVerdict {
        status: ReviewStatus::Unable,
        summary,
        changed_files: vec![],
        findings: vec![],
    }))
}

#[cfg(test)]
mod guard_tests {
    #[test]
    fn review_drivers_propagate_the_sandbox_refusal() {
        for (driver, source) in [
            ("Pi", include_str!("../../../../lucidos-agent-pi/src/pi.rs")),
            (
                "Claude Code",
                include_str!("../../../../lucidos-agent-claude-code/src/claude_code.rs"),
            ),
            (
                "Copilot",
                include_str!("../../../../lucidos-agent-copilot/src/runtime.rs"),
            ),
        ] {
            let (_, result) = source.split_once(".for_review(&private)").expect(driver);
            let (before_return, _) = result.split_once('?').expect(driver);
            assert_eq!(
                before_return.trim(),
                ".await",
                "{driver} lost the review refusal type"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::start_failure::agent_exit_of;
    use crate::engine::thread_events::{CodingAgentExit, CodingAgentExitStage};

    #[test]
    fn host_refusal_becomes_an_unable_review_response() {
        use crate::engine::review_verdict::format_verdict_report;

        let reason = ExactWriteScopeUnavailable::MissingLandlockTruncate;
        let error = std::io::Error::other(reason.clone());
        let outcome = unavailable_review(&error).expect("typed review refusal");
        let VerdictOutcome::Unavailable(ref verdict) = outcome else {
            panic!("host refusal counted as a review: {outcome:?}");
        };
        assert_eq!(verdict.status, ReviewStatus::Unable);
        assert_eq!(verdict.summary, reason.to_string());
        assert!(verdict.changed_files.is_empty());
        assert!(verdict.findings.is_empty());
        assert_eq!(
            format_verdict_report("Codex", &outcome),
            format!("Codex review unavailable on this host. {reason}")
        );
        assert!(unavailable_review(&std::io::Error::other(reason.to_string())).is_none());
    }

    #[test]
    fn apparmor_review_refusal_names_the_executable_and_settings() {
        use crate::engine::review_verdict::format_verdict_report;
        use crate::runtime::agent_sandbox::MountNamespaceCause;

        let reason = ExactWriteScopeUnavailable::MountNamespaceUnavailable(
            MountNamespaceCause::AppArmorMissingProfile,
        );
        let outcome = unavailable_review(&std::io::Error::other(reason)).unwrap();
        let report = format_verdict_report("Codex", &outcome);
        let exe = crate::paths::published_engine_exe().unwrap();
        assert!(report.contains(exe.to_str().unwrap()), "{report}");
        assert!(
            report.contains("Settings → Permissions → Agent sandbox"),
            "{report}"
        );
        assert!(!report.contains("abi <abi/4.0>"), "{report}");
    }

    #[test]
    fn host_without_landlock_gets_exact_review_guidance() {
        let reason = "Landlock is built but disabled";
        let error = LinuxSandboxUnavailable(reason.into());
        let VerdictOutcome::Unavailable(verdict) =
            unavailable_review(&error).expect("typed review refusal")
        else {
            panic!("host refusal counted as a review");
        };
        assert!(verdict.summary.contains(reason));
        assert!(verdict
            .summary
            .contains("Linux 6.2 or later with Landlock enabled"));
        assert!(!verdict.summary.contains("turns off"));
    }

    #[test]
    fn a_boxed_start_failure_gives_back_its_exit_and_prints_its_message() {
        let exit = CodingAgentExit {
            stage: CodingAgentExitStage::Startup,
            code: Some(1),
        };
        let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(AgentStartFailure {
            message: "no login".into(),
            exit,
        });
        assert_eq!(boxed.to_string(), "no login");
        assert_eq!(agent_exit_of(boxed.as_ref()), Some(exit));
    }

    #[test]
    fn a_failed_spawn_keeps_the_start_failure_it_carried() {
        let exit = CodingAgentExit {
            stage: CodingAgentExitStage::Startup,
            code: None,
        };
        let failure = spawn_failed(Box::new(AgentStartFailure {
            message: "Invalid Pi installation".into(),
            exit,
        }));
        assert_eq!(
            failure.to_string(),
            "Failed to start the coding agent: Invalid Pi installation"
        );
        assert_eq!(agent_exit_of(failure.as_ref()), Some(exit));
    }

    #[test]
    fn a_failed_spawn_without_an_exit_marks_the_input_unread() {
        let failure = spawn_failed("No such file or directory".into());
        assert_eq!(
            failure.to_string(),
            "Failed to start the coding agent: No such file or directory"
        );
        assert_eq!(
            agent_exit_of(failure.as_ref()),
            Some(CodingAgentExit {
                stage: CodingAgentExitStage::Startup,
                code: None
            })
        );
    }

    #[test]
    fn a_plain_error_carries_no_exit() {
        let plain: Box<dyn std::error::Error + Send + Sync> = "boom".into();
        assert_eq!(agent_exit_of(plain.as_ref()), None);
    }
}
