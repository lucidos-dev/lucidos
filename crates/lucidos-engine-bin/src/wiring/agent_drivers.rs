use std::sync::Arc;

use lucidos_engine::llm::ModelRegistry;
use lucidos_engine::runtime::CodingAgentDriver;

pub fn builtin_drivers(registry: &ModelRegistry) -> Vec<Arc<dyn CodingAgentDriver>> {
    vec![
        Arc::new(
            lucidos_agent_claude_code::ClaudeCodeDriver::new()
                .with_model_registry(registry.clone()),
        ),
        Arc::new(lucidos_agent_codex::CodexDriver::new().with_model_registry(registry.clone())),
        Arc::new(lucidos_agent_pi::PiDriver::new().with_model_registry(registry.clone())),
        Arc::new(lucidos_agent_copilot::CopilotDriver::new().with_model_registry(registry.clone())),
    ]
}
