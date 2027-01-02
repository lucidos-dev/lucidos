//! The startup steps for the variables in Settings → System → Environment
//! Variables. Where each one loads is `core::environment_variables::Reach`.

mod env_file_import;
mod env_file_notices;
mod notices;
#[cfg(test)]
mod store_tests;

pub use env_file_import::migrate_env_file_to_db;
pub use notices::announce_unloaded_variables;
