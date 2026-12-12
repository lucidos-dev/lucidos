#![allow(unused_imports, dead_code)]

mod common;

pub use crate::common::engine_test_support;
pub use lucidos_engine::{
    api_shared, app_reach_policy, build_identity, core, gateway_users, llm, mcp, memory,
    net_config, paths, runtime, scheduler, triggers, LucidosEngine,
};

pub mod engine {
    pub use crate::common::provider_test_support;
    pub use lucidos_engine::engine::context::format_history_steps;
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

        #[path = "kernel_engine/announced_surfaces_tests.rs"]
        mod announced_surfaces_tests;

        #[path = "kernel_engine/changes_reader_tests.rs"]
        mod changes_reader_tests;

        #[path = "kernel_engine/plugin_release_tests.rs"]
        mod plugin_release_tests;

        #[path = "kernel_engine/resume_history_tests.rs"]
        mod resume_history_tests;

        #[path = "kernel_engine/retired_question_tests.rs"]
        mod retired_question_tests;

        #[path = "kernel_engine/session_scope_integration_tests.rs"]
        mod session_scope_integration_tests;

        #[path = "kernel_engine/taken_back_message_tests.rs"]
        mod taken_back_message_tests;

        #[path = "."]
        mod archive_family_rules {
            pub use crate::engine::archive_family_rules::*;

            #[path = "kernel_engine/family_tests.rs"]
            mod family_tests;
        }

        #[path = "."]
        mod agent_drafts {
            pub use crate::core::draft_submission::{SavedDraftRow, SavedDraftSnapshot};
            pub use crate::core::preference_catalog as prefs;
            pub use crate::core::store::{EventStore, MAX_COMPOSE_IMAGES, MAX_COMPOSE_TEXT_BYTES};
            pub use crate::core::ModelDefaults;
            pub use crate::engine::agent_drafts::*;
            pub use crate::engine::event_bus::{BusEvent, EventBus};
            pub use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
            pub use crate::llm::model_registry::ProviderKind;
            pub use crate::runtime::CodingAgent;
            pub use uuid::Uuid;

            #[path = "kernel_engine/agent_drafts_tests.rs"]
            mod agent_drafts_tests;
        }

        #[path = "."]
        mod agent_pause {
            pub use crate::engine::agent_pause::*;
            pub use crate::engine::event_bus::EventBus;
            pub use crate::engine::thread_events::{AgentPauseCause, MessageOrigin};
            pub use sqlx::PgPool;
            pub use uuid::Uuid;

            #[path = "kernel_engine/agent_pause_tests.rs"]
            mod agent_pause_tests;
        }

        #[path = "."]
        mod card_hold {
            pub use crate::engine::card_hold::*;
            pub use crate::engine::thread_events::ThreadEvent;
            pub use crate::LucidosEngine;
            pub use std::sync::Arc;
            pub use uuid::Uuid;

            #[path = "kernel_engine/card_hold_tests.rs"]
            mod card_hold_tests;
        }

        #[path = "."]
        mod change_summary_consumer {
            pub use crate::engine::change_summary_consumer::*;
            pub use crate::engine::event_bus::{BusEvent, EventBus};
            pub use crate::engine::thread_events::{EventMeta, ThreadEvent};
            pub use std::sync::Arc;
            pub use std::time::Duration;
            pub use uuid::Uuid;

            #[path = "kernel_engine/change_summary_consumer_tests.rs"]
            mod change_summary_consumer_tests;
        }

        #[path = "."]
        mod handoff_estimate {
            pub use crate::engine::handoff_estimate::*;
            pub use crate::llm::intelligence_rungs::IntelligenceRung;
            pub use crate::llm::model_prices::{price_of, ModelPrice};
            pub use sqlx::PgPool;
            pub use uuid::Uuid;

            #[path = "kernel_engine/handoff_estimate_tests.rs"]
            mod handoff_estimate_tests;
        }

        #[path = "."]
        mod handoff_history {
            pub use crate::engine::__handoff_history_test_exports::*;
            pub use sqlx::PgPool;
            pub use uuid::Uuid;

            #[path = "kernel_engine/handoff_history_tests.rs"]
            mod handoff_history_tests;
        }

        #[path = "."]
        mod read_request {
            pub use crate::engine::event_bus::{BusEvent, EventBus};
            pub use crate::engine::read_request::*;
            pub use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
            pub use crate::gateway_users::Reader;
            pub use sqlx::PgPool;
            pub use uuid::Uuid;

            #[path = "kernel_engine/read_request_tests.rs"]
            mod read_request_tests;
        }

        #[path = "."]
        mod session_seed {
            pub use crate::engine::session_seed::*;

            #[path = "kernel_engine/session_seed_tests.rs"]
            mod session_seed_tests;
        }

        #[path = "."]
        mod switch_estimate {
            pub use crate::engine::cache_ttl::CacheTtl;
            pub use crate::engine::switch_estimate::*;
            pub use crate::llm::model_prices::{price_of, ModelPrice};
            pub use crate::runtime::CodingAgent;
            pub use uuid::Uuid;

            #[path = "kernel_engine/switch_estimate_tests.rs"]
            mod switch_estimate_tests;
        }

        #[path = "."]
        mod thread_hold {
            pub use crate::engine::event_bus::EventBus;
            pub use crate::engine::thread_events::{MessageOrigin, ThreadEvent};
            pub use crate::engine::thread_hold::*;
            pub use sqlx::PgPool;
            pub use std::sync::Arc;
            pub use uuid::Uuid;

            #[path = "kernel_engine/thread_hold_tests.rs"]
            mod thread_hold_tests;
        }

        #[path = "."]
        mod thread_search {
            pub use crate::engine::thread_search::*;

            #[path = "kernel_engine/thread_search_tests.rs"]
            mod thread_search_tests;
        }

        #[path = "."]
        mod thread_users {
            pub use crate::core::store::thread_audience::{audience, fold, RoleEvent};
            pub use crate::engine::event_bus::{BusEvent, EventBus};
            pub use crate::engine::thread_events::EventMeta;
            pub use crate::engine::thread_users::*;
            pub use crate::gateway_users::{UserRef, UserSnapshot};
            pub use sqlx::PgPool;
            pub use std::collections::BTreeSet;
            pub use uuid::Uuid;

            #[path = "kernel_engine/thread_users_tests.rs"]
            mod thread_users_tests;
        }
    }
}
