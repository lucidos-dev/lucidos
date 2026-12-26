//! Root registration wiring for `lucidos-agent-loop` (Wave D).

use lucidos_engine::LucidosEngine;

pub fn register(engine: &LucidosEngine) {
    lucidos_agent_loop::service::AgentLoopServiceImpl::register(engine);
}
