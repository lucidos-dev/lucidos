pub use lucidos_gateway_constants::WORKSPACE_ORIGIN_ENV;

pub fn is_machine_made(origin: Option<&str>) -> bool {
    origin.is_some_and(lucidos_gateway_constants::is_machine_made_workspace_origin)
}

/// The origin the gateway stamped on this engine's workspace. A source run or a
/// script-run e2e engine has none.
pub fn of_this_engine() -> Option<String> {
    std::env::var(WORKSPACE_ORIGIN_ENV).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agent_demo_eval_and_e2e_origins_are_machine_made() {
        for origin in ["agent", "demo", "eval", "e2e"] {
            assert!(is_machine_made(Some(origin)), "{origin}");
        }
        for origin in [
            None,
            Some("user"),
            Some("unknown"),
            Some("future"),
            Some("AGENT"),
            Some(""),
        ] {
            assert!(!is_machine_made(origin), "{origin:?}");
        }
    }
}
