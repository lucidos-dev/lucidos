#![allow(unused_imports)]

mod common;

pub use lucidos_core::{engine, ports};

pub mod test_support {
    pub use crate::common::*;
}

#[path = "."]
pub mod core {
    pub use lucidos_core::core::*;

    #[path = "."]
    mod changes_projection_tests {
        use lucidos_core::core::changes_projection::*;
        use sqlx::PgPool;
        use uuid::Uuid;

        #[path = "changes_projection_tests/helpers.rs"]
        mod cp_helpers;

        #[path = "changes_projection_tests/projection.rs"]
        mod projection_tests;

        #[path = "changes_projection_tests/rebuild.rs"]
        mod rebuild_tests;

        #[path = "changes_projection_tests/set_aside.rs"]
        mod set_aside_tests;

        #[path = "changes_projection_tests/summary.rs"]
        mod summary_tests;

        #[path = "changes_projection_tests/withdrawn.rs"]
        mod withdrawn_tests;
    }
}
