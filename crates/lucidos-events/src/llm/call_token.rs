/// Sealed token proving a billable LLM call entered through the metered path.
#[derive(Clone, Copy, Debug)]
pub struct CallToken {
    _sealed: (),
}

impl CallToken {
    /// INVARIANT: Reserved for `lucidos_llm::llm::metered`. No other engine
    /// production source may call this (`no_engine_source_mints_the_eval_token`).
    #[doc(hidden)]
    pub fn mint_internal() -> Self {
        Self { _sealed: () }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test() -> Self {
        Self::mint_internal()
    }

    /// INVARIANT: A token for `lucidos-eval`, which scores models outside any workspace
    /// and has no event bus to record on. No engine source may call this:
    /// `no_engine_source_mints_the_eval_token` holds that.
    #[doc(hidden)]
    pub fn for_eval_harness() -> Self {
        Self::mint_internal()
    }
}
