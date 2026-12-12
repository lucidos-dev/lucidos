pub use lucidos_api::test_support::{lucidos_gateway_stamp, lucidos_local_token};
pub use lucidos_engine::{core, engine, llm, net_config, runtime, test_support};

pub mod api {
    pub use lucidos_api::api::*;
    pub use lucidos_engine::api_shared::local_auth;

    pub mod settings {
        pub use lucidos_api::test_support::{
            lowers_send_confirmation, preference_write_actor,
            require_owner_for_human_only_preference,
        };
    }

    pub mod permission_requests {
        pub use lucidos_api::test_support::{prepare, thread_ask};

        pub mod tests {
            pub use lucidos_api::test_support::{ask_prepared, grant};
        }
    }
}

mod actor {
    use crate::core::subprocess_origin::{
        subprocess_origin, SubprocessOrigin, HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
    };
    use crate::engine::thread_events::{ActorMode, MessageOrigin, ThreadDirection};
    use crate::{lucidos_gateway_stamp, lucidos_local_token};
    pub use lucidos_engine::api_shared::actor::*;
    use uuid::Uuid;

    mod tests {
        include!("api_actor_and_reach_tests/actor_tests.rs");
    }
}

mod thread_reach {
    use crate::core::subprocess_origin::SubprocessOrigin;
    use crate::engine::permission::Action;
    use crate::lucidos_local_token;
    use axum::http::{HeaderMap, StatusCode};
    pub use lucidos_engine::api_shared::thread_reach::*;
    use uuid::Uuid;

    mod tests {
        include!("api_actor_and_reach_tests/thread_reach_tests.rs");
    }
}

mod owner_door {
    use crate::api::actor::NOT_ATTESTED_AS_OWNER;
    use crate::lucidos_local_token;
    use axum::http::StatusCode;

    mod tests {
        include!("api_actor_and_reach_tests/owner_door_tests.rs");
    }
}
