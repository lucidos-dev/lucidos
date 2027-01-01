pub use lucidos_engine::api_shared as api;
pub use lucidos_engine::core;
pub use lucidos_engine::runtime;
pub use lucidos_engine::test_support;

pub mod engine {
    pub use lucidos_engine::engine::*;
    pub mod agent_session {
        pub use lucidos_engine::engine::ports::agent_session::CC_TURN_CLOSER_EVENTS;
    }
}

pub use lucidos_engine::engine::event_bus::*;
use sqlx::PgPool;
use uuid::Uuid;

mod tests {
    use super::*;
    use crate::engine::event_bus_test_support::*;
    use crate::engine::thread_events::{
        ActorMode, AnswerKind, EventChannel, EventMeta, MessageOrigin, SessionEndReason,
        ThreadEvent,
    };
    use crate::test_support::{setup_test_db, teardown_test_db};

    include!("event_bus_tests/fixtures.rs");

    mod origin_and_resume {
        include!("event_bus_tests/origin_and_resume.rs");
    }
    mod recovery_and_pipeline {
        include!("event_bus_tests/recovery_and_pipeline.rs");
    }
    mod thread_state_and_eviction {
        include!("event_bus_tests/thread_state_and_eviction.rs");
    }
}
