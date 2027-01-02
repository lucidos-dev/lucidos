#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub(crate) mod core {
    pub use lucidos_content::core::*;
    #[cfg(test)]
    pub use lucidos_content::core::{credentials, secret_store};
    pub use lucidos_core::core::*;
}
pub(crate) mod engine {
    pub use lucidos_core::engine::{event_bus, thread_events};
    pub mod context {
        pub use lucidos_llm::llm::context_tokens::*;
    }
}
pub(crate) use lucidos_core::{log_legacy, ports};
pub(crate) use lucidos_llm::llm;

pub(crate) mod runtime {
    pub use lucidos_core::core::agent_sandbox;
    pub use lucidos_core::runtime::process_group as spawn_env;
    pub use lucidos_core::runtime::*;
}

#[cfg(test)]
pub(crate) mod test_support {
    pub use lucidos_core::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_core::test_support::setup_test_db().await
    }
}

pub mod mcp;
