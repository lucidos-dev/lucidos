//! Root registration wiring for `lucidos-agent-session` (Wave D).

use lucidos_engine::LucidosEngine;

pub fn register(engine: &LucidosEngine) {
    lucidos_agent_session::service::AgentSessionServiceImpl::register(engine);
}
