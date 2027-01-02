pub mod agent_backend;
pub use lucidos_agent_runtime::runtime::agent_commands;
pub mod agent_driver;
pub use lucidos_agent_runtime::runtime::agent_notes;
pub mod agent_registry;
pub use lucidos_agent_runtime::runtime::agent_run_marker;
pub use lucidos_agent_runtime::runtime::agent_runtime;
pub use lucidos_agent_runtime::runtime::agent_sign_in;
pub mod binary_probe;
pub use crate::core::agent_sandbox;
pub use crate::engine::thread_events::billing_provider;
pub use lucidos_agent_runtime::runtime::browser_state;
pub use lucidos_agent_runtime::runtime::compile_server;
pub use lucidos_agent_runtime::runtime::docker_relay;
pub use lucidos_llm::runtime::chat_ladder;
pub use lucidos_llm::runtime::intelligence_ladder;
pub mod lucidos_cli;
pub use lucidos_agent_runtime::runtime::pty;
pub use lucidos_agent_runtime::runtime::spawn_env;
#[cfg(any(test, feature = "test-support"))]
pub use lucidos_core::runtime::stub_executable;
pub use lucidos_llm::runtime::review_roster;

#[doc(hidden)]
pub use agent_backend::StubAgentBackend;
pub use agent_backend::{AgentBackend, BrowserBackend, CodingAgentContext, PythonBackend};
pub use agent_driver::CodingAgentDriver;
#[doc(hidden)]
pub use agent_driver::StubAgentDriver;
pub use agent_registry::AgentRegistry;
pub use agent_runtime::{
    AccountPin, AgentBinaryStatus, AgentEvent, AgentExitFacts, AgentInput, AgentPermissionRequest,
    AgentQuestionOption, AgentQuestionReply, AgentQuestionRequest, AgentRuntime, CodingAgent,
    ControlRequest, InputWithdrawal, RunningAgent, SessionContextBlock, SessionCopyAsk,
    SessionCopyReply, SpawnArgs, WithdrawRequest, CC_MCP_ASK_USER_QUESTION_TOOL,
    CC_NATIVE_ASK_USER_QUESTION_TOOL, CC_PERMISSION_PROMPT_TOOL, MCP_ASK_USER_QUESTION_TOOL,
    UNREQUESTED_INTERRUPT_ERROR, USER_ANSWER_WAIT_SECS,
};
pub use binary_probe::{detect_cli_binary, probe_agent_version_command, probe_agent_version_in};
pub use browser_state::{BrowserLogins, HeadlessBlocklist};
pub use lucidos_core::runtime::GROUP_TEARDOWN_GRACE;
pub use lucidos_core::runtime::{
    AgentCapabilities, AgentId, McpSignInTrigger, NotesVisibility, PermissionModel, SignInKind,
};

/// INVARIANT: True for every wire tool name that raises a Lucidos QuestionCard.
///
/// ONE list, because two separate gates key on it and a name missing from
/// either produces a different broken flow:
///
/// - `api::internal::permission_prompt` auto-allows these, so the user is not
///   asked to approve the question before being shown it.
/// - `agent_session::run_session` suppresses their `CodingAgentToolCalled`, so
///   the `UserQuestionAsked` card is the only thing on the timeline instead of
///   a tool-call step stacked above it.
///
/// SUPPRESSION IS THE EMIT ONLY. The `ToolUse` still increments
/// `tools_in_flight` at the run-loop call site, BEFORE this branch, because the
/// user may take ten minutes to answer and the watchdog must stay disarmed for
/// all of it. Folding that increment into the else arm on the reading that a
/// question tool_use is a no-op would euthanize the session mid-question.
pub fn is_user_question_tool(name: &str) -> bool {
    USER_QUESTION_TOOLS.contains(&name)
}

pub const AGENT_ASK_USER_QUESTION_TOOL: &str = "ask_user_question";
pub const COPILOT_ASK_USER_TOOL: &str = "ask_user";
/// Sentinel answer returned to coding agents when the user dismisses a question card.
pub const USER_QUESTION_CANCELED_ANSWER: &str = "(canceled)";

pub const USER_QUESTION_TOOLS: [&str; 5] = [
    CC_NATIVE_ASK_USER_QUESTION_TOOL,
    CC_MCP_ASK_USER_QUESTION_TOOL,
    MCP_ASK_USER_QUESTION_TOOL,
    AGENT_ASK_USER_QUESTION_TOOL,
    COPILOT_ASK_USER_TOOL,
];

/// INVARIANT: Whether the engine is running inside a packaged build (the macOS `.app` /
/// headless tarball / `install.sh` service all set `LUCIDOS_PACKAGED=1` — see
/// `desktop.rs::spawn_gateway` and `service.sh::service_runtime_env_pairs`).
/// Dev / e2e leave it unset. Used to fail fast on a missing bundled runtime
/// dependency in packaged while keeping dev's tolerant degrade-with-log path.
pub fn is_packaged() -> bool {
    std::env::var_os("LUCIDOS_PACKAGED").is_some_and(|v| v == "1")
}
