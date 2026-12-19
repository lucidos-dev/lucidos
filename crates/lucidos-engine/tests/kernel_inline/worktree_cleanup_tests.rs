pub use super::*;

mod tests {
    use super::*;

    fn idle_engine_probe() -> (
        EngineActiveThreads,
        Arc<tokio::sync::Mutex<std::collections::HashMap<Uuid, crate::engine::AgentSession>>>,
    ) {
        let sessions = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        let registry =
            crate::engine::bash_background::BackgroundBashRegistry::new(Default::default());
        let probe = EngineActiveThreads::new(
            sessions.clone(),
            registry,
            crate::engine::terminal::TerminalRegistry::new(),
        );
        (probe, sessions)
    }

    #[tokio::test]
    async fn a_claimed_run_makes_its_thread_active_until_it_lets_go() {
        let (probe, sessions) = idle_engine_probe();
        let thread_id = Uuid::new_v4();
        assert!(!probe.is_active(thread_id).await, "nothing running yet");
        let claim = crate::test_support::claim_thread_for(
            &mut *sessions.lock().await,
            thread_id,
            crate::runtime::CodingAgent::ClaudeCode,
            crate::engine::session_claim::ClaimFor::Run,
        )
        .unwrap();
        assert!(probe.is_active(thread_id).await, "the run is starting");
        assert!(
            !probe.is_active(Uuid::new_v4()).await,
            "another thread's run does not count"
        );
        drop(claim);
        assert!(
            !probe.is_active(thread_id).await,
            "a run that let go does not count"
        );
    }
}
