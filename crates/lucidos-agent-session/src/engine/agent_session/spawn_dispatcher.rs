pub use crate::engine::event_bus::SpawnRequest;
pub use crate::engine::ports::agent_session::SpawnDispatcher;

#[cfg(test)]
#[path = "spawn_dispatcher_tests.rs"]
mod tests;
