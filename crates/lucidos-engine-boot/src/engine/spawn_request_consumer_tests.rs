#[test]
fn the_continue_consumer_claims_before_it_emits_or_runs() {
    const SRC: &str = include_str!("spawn_request_consumer.rs");
    let consumer = &SRC[SRC
        .find("SpawnRequest::Continue {")
        .expect("the consumer must still match SpawnRequest::Continue")..];
    let claim = consumer
        .find(".claim_thread_for_spawn(thread_id, None)")
        .expect("the consumer must claim the thread");
    let emit = consumer
        .find("ThreadEvent::ContinuationStarted")
        .expect("the consumer must still open the resume exchange");
    let run = consumer
        .find(".run_direct_agent(")
        .expect("the consumer must still run the agent");
    assert!(claim < emit && claim < run);
}
