use crate::engine::thread_events::{CodingAgentExit, CodingAgentExitStage};

#[derive(Debug)]
pub struct AgentStartFailure {
    pub message: String,
    pub exit: CodingAgentExit,
}

impl AgentStartFailure {
    pub fn startup(error: impl std::fmt::Display) -> Box<dyn std::error::Error + Send + Sync> {
        Box::new(Self {
            message: error.to_string(),
            exit: CodingAgentExit {
                stage: CodingAgentExitStage::Startup,
                code: None,
            },
        })
    }
}

impl std::fmt::Display for AgentStartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AgentStartFailure {}

/// The agent started, tried to resume its session, and could not.
#[derive(Debug)]
pub struct ResumeFailed(pub String);

impl std::fmt::Display for ResumeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ResumeFailed {}

pub fn agent_exit_of(
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<CodingAgentExit> {
    error.downcast_ref::<AgentStartFailure>().map(|f| f.exit)
}

#[derive(Debug)]
pub struct StartAwaitsOwner;

impl std::fmt::Display for StartAwaitsOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "This run is waiting for the owner's answer on its permission card."
        )
    }
}

impl std::error::Error for StartAwaitsOwner {}

pub fn awaits_owner(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    error.is::<StartAwaitsOwner>()
}
