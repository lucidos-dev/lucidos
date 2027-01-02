#![allow(unused_imports)]

mod common;

pub use lucidos_core::{core, ports};

pub mod test_support {
    pub use crate::common::*;
}

#[path = "."]
pub mod engine {
    pub use lucidos_core::engine::*;

    use chrono::Utc;
    use lucidos_core::engine::event_bus::{append_horizon, parent_callback, *};
    use lucidos_core::engine::thread_events::CancelCause;
    use lucidos_core::engine::thread_lifecycle::ChangeStateKind;
    use sqlx::PgPool;
    use tokio::sync::{broadcast, mpsc};
    use uuid::Uuid;

    #[path = "event_bus_tests/mod.rs"]
    mod event_bus_tests;

    #[path = "engine_tests/apply_claim.rs"]
    mod apply_claim_tests;

    #[path = "engine_tests/thread_family.rs"]
    mod thread_family_tests;
}
