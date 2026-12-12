#![allow(unused_imports, dead_code)]

mod common;

pub use crate::common::engine_test_support;
pub use lucidos_engine::{
    api_shared, app_reach_policy, build_identity, core, gateway_users, llm, mcp, memory,
    net_config, paths, runtime, scheduler, triggers, LucidosEngine,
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
        #[path = "."]
        mod context_ceiling {
            pub use crate::engine::context_ceiling::*;
            pub use crate::engine::handoff_estimate::HANDOFF_FLOOR_TOKENS;
            pub use sqlx::PgPool;
            pub use uuid::Uuid;

            #[path = "kernel_inline/context_ceiling_tests.rs"]
            mod context_ceiling_tests;
        }

        #[path = "."]
        mod plan_lifecycle {
            pub use crate::engine::event_bus::{BusEvent, EventBus};
            pub use crate::engine::plan_lifecycle::*;
            pub use crate::engine::thread_events::{EventMeta, PlanKind, ThreadEvent};
            pub use crate::engine::{git_ops, thread_events};
            pub use uuid::Uuid;

            #[path = "kernel_inline/plan_lifecycle_tests.rs"]
            mod plan_lifecycle_tests;
        }

        #[path = "."]
        mod agent_context {
            pub use crate::core::devices::SeenDevice;
            pub use crate::core::preference_catalog as prefs;
            pub use crate::core::preferences::PreferenceStore;
            pub use crate::core::EventRow;
            pub use crate::engine::agent_context::*;
            pub use std::collections::HashMap;
            pub use uuid::Uuid;

            #[path = "kernel_inline/agent_context_tests.rs"]
            mod agent_context_tests;
        }

        #[path = "."]
        mod engine_impl {
            #[path = "."]
            mod accessors {
                pub use crate::engine::engine_impl::*;
                pub use crate::engine::*;

                #[path = "kernel_inline/accessors_tests.rs"]
                mod accessors_tests;
            }

            #[path = "."]
            mod trigger_runs {
                pub use crate::engine::engine_impl::*;
                pub use crate::engine::*;
                pub use crate::triggers::TriggerConfig;

                #[path = "kernel_inline/trigger_runs_tests.rs"]
                mod trigger_runs_tests;
            }

            #[path = "."]
            mod scripts {
                pub use crate::core::subprocess_origin::subprocess_origin_env_vars;
                pub use crate::engine::engine_impl::*;
                pub use crate::engine::*;
                pub use uuid::Uuid;

                #[path = "kernel_inline/scripts_tests.rs"]
                mod scripts_tests;
            }

            #[path = "."]
            mod construction {
                pub use crate::engine::engine_impl::*;
                pub use crate::engine::*;

                #[path = "kernel_inline/construction_tests.rs"]
                mod construction_tests;
            }
        }

        #[path = "."]
        mod presence_tracker {
            pub use crate::engine::presence_tracker::*;
            pub use crate::scheduler::PresenceOutcome;
            pub use std::time::Instant;
            pub use uuid::Uuid;

            #[path = "kernel_inline/presence_tracker_tests.rs"]
            mod presence_tracker_tests;
        }

        #[path = "."]
        mod user_only_message_delivery {
            pub use crate::engine::thread_users::UserOnlyMessageNotice;
            pub use crate::engine::user_only_message_delivery::*;
            pub use uuid::Uuid;

            #[path = "kernel_inline/user_only_message_delivery_tests.rs"]
            mod user_only_message_delivery_tests;
        }

        #[path = "."]
        mod archive_family {
            pub use crate::engine::archive_family::*;
            pub use crate::engine::archive_family_rules::{
                classify_family, FamilyDecision, FamilyRow, FamilyVerb,
            };
            pub use crate::engine::thread_lifecycle::ThreadStatus;
            pub use axum::http::StatusCode;
            pub use uuid::Uuid;

            #[path = "kernel_inline/archive_family_tests.rs"]
            mod archive_family_tests;
        }

        #[path = "."]
        mod image_size_hint {
            pub use crate::engine::image_size_hint::*;

            #[path = "kernel_inline/image_size_hint_tests.rs"]
            mod image_size_hint_tests;
        }

        #[path = "."]
        mod session_entry_guard {
            pub use crate::engine::__session_entry_guard_test_exports::*;
            pub use crate::engine::event_bus::EventBus;
            pub use crate::engine::thread_events::EventMeta;
            pub use crate::engine::types::AgentSession;
            pub use std::collections::HashMap;
            pub use std::sync::atomic::AtomicBool;
            pub use std::sync::Arc;
            pub use tokio::sync::Mutex;
            pub use uuid::Uuid;

            #[path = "kernel_inline/session_entry_guard_tests.rs"]
            mod session_entry_guard_tests;
        }

        #[path = "."]
        mod undelivered_input {
            pub use crate::engine::undelivered_input::*;
            pub use uuid::Uuid;

            #[path = "kernel_inline/undelivered_input_tests.rs"]
            mod undelivered_input_tests;
        }

        #[path = "."]
        mod user_profile {
            pub use crate::engine::user_profile::*;

            #[path = "kernel_inline/user_profile_tests.rs"]
            mod user_profile_tests;
        }

        #[path = "."]
        mod preferences {
            pub use crate::core::preference_catalog as prefs;
            pub use crate::core::preference_catalog::PrefSideEffect;
            pub use crate::engine::__preferences_test_exports::*;
            pub use crate::engine::event_bus::{BusEvent, SystemEvent};

            #[path = "kernel_inline/preferences_tests.rs"]
            mod preferences_tests;
        }

        #[path = "."]
        mod pending_change_watch {
            pub use crate::engine::pending_change_watch::*;
            pub use crate::engine::thread_events::ThreadEvent;
            pub use crate::engine::thread_lifecycle::ThreadStatus;
            pub use uuid::Uuid;

            #[path = "kernel_inline/pending_change_watch_tests.rs"]
            mod pending_change_watch_tests;
        }

        #[path = "."]
        mod accepted_messages {
            pub use crate::engine::__accepted_messages_test_exports::*;
            pub use std::time::{Duration, Instant};
            pub use uuid::Uuid;

            #[path = "kernel_inline/accepted_messages_tests.rs"]
            mod accepted_messages_tests;
        }

        #[path = "."]
        mod notification_plain_text {
            pub use crate::engine::notification_plain_text::*;

            #[path = "kernel_inline/notification_plain_text_tests.rs"]
            mod notification_plain_text_tests;
        }

        #[path = "."]
        mod build_deferral {
            pub use crate::core::preference_catalog as prefs;
            pub use crate::engine::build_deferral::*;

            #[path = "kernel_inline/build_deferral_tests.rs"]
            mod build_deferral_tests;
        }

        #[path = "."]
        mod ports {
            #[path = "."]
            mod voice {
                pub use crate::engine::ports::voice::*;
                pub use uuid::Uuid;

                #[path = "kernel_inline/ports_voice_tests.rs"]
                mod ports_voice_tests;
            }
        }

        #[path = "."]
        mod workspace_directory {
            pub use crate::engine::workspace_directory::*;
            pub use axum::http::StatusCode;

            #[path = "kernel_inline/workspace_directory_tests.rs"]
            mod workspace_directory_tests;
        }

        #[path = "."]
        mod types {
            pub use crate::engine::types::*;

            #[path = "kernel_inline/types_tests.rs"]
            mod types_tests;
        }

        #[path = "."]
        mod supervisor_respawn_sidecar {
            pub use crate::engine::supervisor_respawn_sidecar::*;

            #[path = "kernel_inline/supervisor_respawn_sidecar_tests.rs"]
            mod supervisor_respawn_sidecar_tests;
        }

        #[path = "."]
        mod model_swap {
            pub use crate::engine::model_swap::*;
            pub use crate::llm::intelligence_rungs::IntelligenceRung;

            #[path = "kernel_inline/model_swap_tests.rs"]
            mod model_swap_tests;
        }

        #[path = "."]
        mod session_claim {
            pub use crate::engine::session_claim::*;
            pub use crate::runtime::CodingAgent;
            pub use uuid::Uuid;

            #[path = "kernel_inline/session_claim_tests.rs"]
            mod session_claim_tests;
        }

        #[path = "."]
        mod worktree_cleanup {
            pub use crate::engine::worktree_cleanup::*;
            pub use std::sync::Arc;
            pub use uuid::Uuid;

            #[path = "kernel_inline/worktree_cleanup_tests.rs"]
            mod worktree_cleanup_tests;
        }

        #[path = "."]
        mod thread_agent {
            pub use crate::engine::thread_agent::*;
            pub use uuid::Uuid;

            #[path = "kernel_inline/thread_agent_tests.rs"]
            mod thread_agent_tests;
        }

        #[path = "."]
        mod engine_mod_suite {
            pub use crate::engine::*;

            #[path = "kernel_inline/engine_mod_tests.rs"]
            mod engine_mod_tests;
        }

        #[path = "."]
        mod sse_connections {
            pub use crate::engine::sse_connections::*;

            #[path = "kernel_inline/sse_connections_tests.rs"]
            mod sse_connections_tests;
        }

        #[path = "."]
        mod session_capture_sql {
            pub use crate::engine::session_capture_sql::*;

            #[path = "kernel_inline/session_capture_sql_tests.rs"]
            mod session_capture_sql_tests;
        }
    }
}
