use crate::engine::start_failure::AgentStartFailure;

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
        Err(other) => format!("{PREFIX}: {other}").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::start_failure::agent_exit_of;
    use crate::engine::thread_events::{CodingAgentExit, CodingAgentExitStage};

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
    fn a_failed_spawn_without_an_exit_stays_plain() {
        let failure = spawn_failed("No such file or directory".into());
        assert_eq!(
            failure.to_string(),
            "Failed to start the coding agent: No such file or directory"
        );
        assert_eq!(agent_exit_of(failure.as_ref()), None);
    }

    #[test]
    fn a_plain_error_carries_no_exit() {
        let plain: Box<dyn std::error::Error + Send + Sync> = "boom".into();
        assert_eq!(agent_exit_of(plain.as_ref()), None);
    }
}
