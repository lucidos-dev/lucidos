#![allow(unused_imports, dead_code)]

mod common;

pub use crate::common::engine_test_support;
pub use lucidos_engine::{
    api_shared, app_reach_policy, build_identity, core, gateway_users, llm, mcp, memory,
    net_config, paths, scheduler, triggers, LucidosEngine,
};

pub mod engine {
    pub use crate::common::provider_test_support;
    pub use lucidos_engine::engine::*;
}

pub mod test_support {
    pub use crate::common::*;
}

#[path = "kernel_api_runtime/rung_vocabulary_tests.rs"]
mod rung_vocabulary_tests;

#[path = "kernel_api_runtime/lib_test_util_tests.rs"]
mod lib_test_util_tests;

#[path = "."]
pub mod runtime {
    pub use lucidos_engine::runtime::*;

    #[path = "kernel_api_runtime/agent_sandbox_boundary_tests.rs"]
    mod agent_sandbox_boundary_tests;
    #[cfg(unix)]
    #[path = "kernel_api_runtime/repository_writers_tests.rs"]
    mod repository_writers_tests;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[path = "kernel_api_runtime/agent_sandbox_startup_tests.rs"]
    mod agent_sandbox_startup_tests;

    #[path = "kernel_api_runtime/runtime_mod_tests.rs"]
    mod runtime_mod_tests;

    #[path = "."]
    pub mod agent_registry {
        pub use crate::core::preference_catalog::PrefSpec;
        pub use lucidos_engine::runtime::agent_registry::*;
        pub use lucidos_engine::runtime::{
            AgentCapabilities, AgentId, CodingAgent, CodingAgentDriver,
        };
        pub use std::sync::Arc;

        #[path = "kernel_api_runtime/agent_registry_tests.rs"]
        mod agent_registry_tests;
    }
}

#[path = "."]
mod suite_tests {
    #[path = "."]
    mod api_shared {
        #[path = "."]
        mod local_auth {
            pub use crate::engine::thread_events::{ActorMode, MessageOrigin};
            pub use axum::http::HeaderMap;
            pub use lucidos_engine::api_shared::local_auth::*;
            pub use lucidos_local_token as local_token;

            #[path = "kernel_api_runtime/local_auth_tests.rs"]
            mod local_auth_tests;
        }

        #[path = "."]
        mod error {
            pub use axum::http::StatusCode;
            pub use axum::response::IntoResponse;
            pub use lucidos_engine::api_shared::error::*;

            #[path = "kernel_api_runtime/error_tests.rs"]
            mod error_tests;
        }

        #[path = "."]
        mod batch_query {
            pub use axum::http::StatusCode;
            pub use lucidos_engine::api_shared::batch_query::*;
            pub use uuid::Uuid;

            #[path = "kernel_api_runtime/batch_query_tests.rs"]
            mod batch_query_tests;
        }

        #[path = "."]
        mod socket_ticket {
            pub use lucidos_engine::api_shared::socket_ticket::*;
            pub use std::time::{Duration, Instant};
            pub use uuid::Uuid;

            #[path = "kernel_api_runtime/socket_ticket_tests.rs"]
            mod socket_ticket_tests;
        }
    }
}
