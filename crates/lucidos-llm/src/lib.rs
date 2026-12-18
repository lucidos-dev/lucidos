#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_store;

pub use lucidos_events::providers_settings;
pub use lucidos_store::{log, log_legacy, log_line, log_stamp, module_label, typed_log_line};

pub mod engine;
pub mod llm;
pub mod runtime;

#[cfg(test)]
pub(crate) use lucidos_events::capability_manifest;
#[cfg(test)]
pub(crate) use lucidos_store::paths;
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use lucidos_store::test_support::*;

    pub(crate) async fn setup_test_db() -> (sqlx::PgPool, String) {
        lucidos_store::core::secret_store::key_store::install_test_key_store();
        lucidos_store::test_support::setup_test_db().await
    }
}

pub(crate) mod core {
    pub(crate) use lucidos_events::core::{codegen, event_subscription, hex};
    #[cfg(test)]
    pub(crate) use lucidos_events::core::{coding_agent, tool_describe::tool_label};
    pub(crate) use lucidos_store::core::{
        credentials::{credential_scope_covers, AuthType, Credential, CredentialStore},
        models::ModelStore,
        pref_domain, preference_catalog, preference_catalog as prefs, preferences,
        preferences::PreferenceStore,
        store, sweep_schedule, EventRow,
    };
    pub(crate) mod knowhow {
        pub(crate) use lucidos_store::core::pref_domain::is_knowhow_not_found_body as is_not_found_body;
        #[cfg(test)]
        pub(crate) use lucidos_store::core::pref_domain::knowhow_not_found_body;
    }
    #[cfg(test)]
    pub(crate) use lucidos_store::core::models::{self, validate_routes, ModelFields, Route};
}
