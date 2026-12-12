#![allow(unused_imports, dead_code)]

mod common;

pub use lucidos_engine::{
    api_shared, app_reach_policy, build_identity, core, llm, mcp, memory, net_config, paths,
    runtime, scheduler, triggers, LucidosEngine,
};

pub mod engine {
    pub use crate::common::provider_test_support;
    pub use lucidos_engine::engine::*;
}

pub mod test_support {
    pub use crate::common::*;
}

#[path = "."]
mod suite_tests {
    #[path = "."]
    mod engine {
        pub use crate::engine::*;

        #[path = "event_bus_engine_tests/mod.rs"]
        mod event_bus_engine_tests;
    }
}
