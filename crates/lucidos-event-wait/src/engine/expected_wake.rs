pub use crate::engine::ports::event_wait::{
    describe_span, record_agent_expected_wake, record_expected_wake, ExpectedWake,
    EXPECT_WAKE_MINUTES_ARG, EXPECT_WAKE_REASON_ARG,
};

#[cfg(test)]
#[path = "expected_wake_tests.rs"]
mod tests;
