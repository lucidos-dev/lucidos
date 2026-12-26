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
        use std::collections::HashMap;
        use std::sync::Arc;

        #[path = "mod_tests/common.rs"]
        mod common;

        #[path = "mod_tests/migration.rs"]
        mod migration_tests;

        #[path = "mod_tests/provider_config_trigger.rs"]
        mod provider_config_trigger_tests;

        #[path = "mod_tests/config_mirrors_after_lag.rs"]
        mod config_mirrors_after_lag_tests;

        #[path = "mod_tests/lifecycle.rs"]
        mod lifecycle_tests;

        #[path = "mod_tests/injection.rs"]
        mod injection_tests;

        #[path = "mod_tests/restart_anchor.rs"]
        mod restart_anchor_tests;

        #[path = "mod_tests/rest_of_sentence.rs"]
        mod rest_of_sentence_tests;
    }
}
