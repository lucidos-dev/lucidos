use super::*;
use crate::llm::model_prices::CacheShares;

fn opus() -> ModelPrice {
    price_of("claude-opus-5-5").expect("priced")
}

#[test]
fn any_well_formed_name_is_a_checkpoint() {
    for name in ["pre-harden", "root-cause", "x", "phase-2", "9lives"] {
        assert_eq!(CheckpointName::parse(name).unwrap().as_str(), name);
    }
    let long = "a".repeat(65);
    for name in [
        "",
        "-lead",
        "Upper",
        "with space",
        "under_score",
        "dot.ted",
        &long,
    ] {
        assert!(CheckpointName::parse(name).is_err(), "{name:?}");
    }
}

#[test]
fn the_progress_parses_and_counts_the_units_left() {
    let run = |progress| CheckpointRun::parse("phase-commit", progress);
    assert_eq!(run(Some("2/5")).unwrap().units_left(), 3);
    assert_eq!(run(Some("0/4")).unwrap().units_left(), 4);
    assert_eq!(run(Some("3/3")).unwrap().units_left(), 0);
    assert_eq!(
        run(None).unwrap().units_left(),
        1,
        "no progress is one unit"
    );
    for progress in ["4/3", "0/0", "two of three", "3", "-1/3"] {
        assert!(run(Some(progress)).is_err(), "{progress}");
    }
}

#[test]
fn a_checkpoint_progress_writes_back_the_form_it_parsed() {
    let progress = CheckpointRun::parse("phase-commit", Some("2/5"))
        .unwrap()
        .progress
        .unwrap();
    assert_eq!(progress.to_string(), "2/5");
}

#[test]
fn the_floor_holds_at_any_call_count() {
    let at_floor = estimate(
        HANDOFF_FLOOR_TOKENS,
        &opus(),
        1,
        10_000.0,
        10_000.0,
        CacheWarmth::Warm,
    );
    assert!(!at_floor.pays);
    assert!(
        at_floor.saving_usd > at_floor.cost_usd,
        "only the floor refuses"
    );
    assert!(
        estimate(
            HANDOFF_FLOOR_TOKENS + 1,
            &opus(),
            1,
            10_000.0,
            10_000.0,
            CacheWarmth::Warm
        )
        .pays
    );
}

#[test]
fn calls_left_are_units_times_calls_per_unit() {
    let reading = estimate(200_000, &opus(), 3, 30.0, 60_000.0, CacheWarmth::Warm);
    assert_eq!(reading.calls_left, 90.0);
    assert_eq!(reading.units_left, 3);
    assert_eq!(reading.calls_per_unit, 30.0);
    assert!(
        !estimate(400_000, &opus(), 0, 30.0, 60_000.0, CacheWarmth::Warm).pays,
        "no units left"
    );
}

#[test]
fn the_saving_weighs_the_gap_to_a_fresh_context() {
    assert!(!estimate(272_000, &opus(), 1, 21.0, 220_000.0, CacheWarmth::Warm).pays);
    assert!(estimate(272_000, &opus(), 1, 38.0, 116_000.0, CacheWarmth::Warm).pays);
    let smaller_than_fresh = estimate(110_000, &opus(), 1, 21.0, 116_000.0, CacheWarmth::Warm);
    assert_eq!(smaller_than_fresh.saving_usd, 0.0);
    assert!(!smaller_than_fresh.pays);
}

#[test]
fn a_cheaper_read_share_needs_more_calls() {
    let fable = price_of("claude-fable-5-1").expect("priced");
    assert!(estimate(150_000, &opus(), 1, 40.0, 60_000.0, CacheWarmth::Warm).pays);
    assert!(!estimate(150_000, &fable, 1, 40.0, 60_000.0, CacheWarmth::Warm).pays);
}

fn round_price() -> ModelPrice {
    let mut price = opus();
    price.input = 1e6;
    price.output = 1e6;
    price.cache = CacheShares {
        read: 0.1,
        write_5m: 1.0,
        write_1h: 1.0,
        write_12h: 1.0,
    };
    price.flex = None;
    price.long = None;
    price
}

#[test]
fn a_warm_handoff_prices_the_narrative_turn() {
    let warm = estimate(
        200_000,
        &round_price(),
        1,
        10.0,
        50_000.0,
        CacheWarmth::Warm,
    );
    assert_eq!(warm.saving_usd, 10.0 * 150_000.0 * 0.1);
    assert_eq!(
        warm.cost_usd,
        50_000.0 + 200_000.0 * 0.1 + NARRATIVE_OUTPUT_TOKENS
    );
    assert!(warm.pays);
    assert_eq!(warm.warmth, CacheWarmth::Warm);
}

#[test]
fn a_cold_handoff_saves_the_rewrite_of_staying() {
    let cold = estimate(
        200_000,
        &round_price(),
        1,
        10.0,
        50_000.0,
        CacheWarmth::Cold,
    );
    assert_eq!(cold.saving_usd, 10.0 * 150_000.0 * 0.1 + 200_000.0);
    assert_eq!(cold.cost_usd, 50_000.0);
    assert!(cold.pays);
}

#[test]
fn the_same_context_pays_cold_and_not_warm() {
    let few = |warmth| estimate(200_000, &round_price(), 1, 4.0, 50_000.0, warmth);
    assert!(!few(CacheWarmth::Warm).pays, "60k saved against 74k spent");
    assert!(few(CacheWarmth::Cold).pays, "260k saved against 50k spent");
}

#[test]
fn a_decline_holds_the_card_for_a_hundred_thousand_tokens() {
    assert!(!offer_held_back(None, 500_000));
    let held = |current| offer_held_back(Some(300_000), current);
    assert!(held(300_000));
    assert!(held(300_000 + OFFER_DECLINE_HOLD_TOKENS));
    assert!(!held(300_000 + OFFER_DECLINE_HOLD_TOKENS + 1));
    assert!(!held(80_000), "a compaction lifts the hold");
}

fn five_rungs() -> Vec<IntelligenceRung> {
    ["low", "medium", "high", "xhigh", "max"]
        .map(|effort| IntelligenceRung::new("m", effort))
        .to_vec()
}

const CLAUDE_RUNGS: &str =
    "claude-sonnet-5-5=high,claude-opus-5-5=medium,claude-opus-5-5=high,claude-opus-5-5=max";

fn none_refused(_: &crate::runtime::AgentId, _: &str) -> bool {
    false
}

fn rung(effort: &str) -> Option<IntelligenceRung> {
    Some(IntelligenceRung::new("m", effort))
}

#[test]
fn a_thread_below_the_default_is_offered_the_floor_and_the_risk_rung() {
    let on = five_rungs();
    let offered = |thread_at| FloorRungs::offered(&on, Some(1), thread_at);
    assert_eq!(
        offered(Some(0)),
        FloorRungs {
            other_backends: Vec::new(),
            floor_rung: rung("medium"),
            risk_rung: rung("high"),
        }
    );
    assert_eq!(
        offered(Some(1)),
        FloorRungs {
            other_backends: Vec::new(),
            floor_rung: None,
            risk_rung: rung("high"),
        },
        "at the default, never lowered or raised to it"
    );
    for above in [2, 3, 4] {
        assert_eq!(offered(Some(above)), FloorRungs::default(), "{above}");
    }
}

#[test]
fn off_the_ladder_or_without_a_default_nothing_is_offered() {
    let on = five_rungs();
    assert_eq!(
        FloorRungs::offered(&on, Some(1), None),
        FloorRungs::default()
    );
    assert_eq!(
        FloorRungs::offered(&on, None, Some(0)),
        FloorRungs::default()
    );
}

#[test]
fn the_risk_rung_is_never_the_top() {
    let on = five_rungs();
    assert_eq!(
        FloorRungs::offered(&on, Some(3), Some(0)),
        FloorRungs {
            other_backends: Vec::new(),
            floor_rung: rung("xhigh"),
            risk_rung: None,
        }
    );
    assert_eq!(
        FloorRungs::offered(&on, Some(4), Some(0)),
        FloorRungs {
            other_backends: Vec::new(),
            floor_rung: rung("max"),
            risk_rung: None,
        }
    );
}

fn served(
    surface: crate::runtime::intelligence_ladder::LadderSurface,
    override_value: Option<&str>,
    reference: &str,
    share: f64,
) -> crate::runtime::intelligence_ladder::IntelligenceLadder {
    use crate::runtime::intelligence_ladder::{
        assemble, LadderSurface, LongPromptShare, SurfaceOffer,
    };
    struct OfferAll(crate::runtime::AgentRegistry, LadderSurface);
    impl SurfaceOffer for OfferAll {
        fn offers(&self, _: &str, _: &str) -> bool {
            true
        }
        fn label(&self, model: &str) -> String {
            model.to_string()
        }
        fn is_free(&self, _: &str) -> bool {
            false
        }
        fn effort_vocabulary(&self) -> &'static [&'static str] {
            match &self.1 {
                LadderSurface::Chat => crate::llm::intelligence_rungs::CHAT_EFFORTS,
                LadderSurface::CodingAgent(id) => self.0.effort_vocabulary(id),
            }
        }
        fn model_options(&self) -> std::sync::Arc<[crate::llm::coding_agent_models::CcMenuOption]> {
            match &self.1 {
                LadderSurface::Chat => std::sync::Arc::from([]),
                LadderSurface::CodingAgent(id) => self.0.model_options(id),
            }
        }
    }
    let default = match &surface {
        LadderSurface::CodingAgent(id) if id.as_str() == "codex" => {
            IntelligenceRung::new("gpt-6.1-sol", reference)
        }
        _ => IntelligenceRung::new("claude-opus-5-5", reference),
    };
    let offer = OfferAll(
        crate::engine_test_support::test_coding_agent_registry(),
        surface.clone(),
    );
    assemble(
        surface,
        &offer,
        override_value,
        Some(default.clone().into()),
        Some(default),
        Some(LongPromptShare {
            effective: share,
            set: None,
            measured: Some(share),
            line_tokens: 100_000,
        }),
    )
}

#[test]
fn a_claude_code_ladder_offers_the_default_and_the_rung_above_it() {
    use crate::runtime::intelligence_ladder::LadderSurface;
    let cc = LadderSurface::CodingAgent(crate::runtime::AgentId::new("claude-code").unwrap());
    let ladder = served(cc, Some(CLAUDE_RUNGS), "medium", 0.0);
    let sonnet = IntelligenceRung::new("claude-sonnet-5-5", "high");
    assert_eq!(
        FloorRungs::on_ladder(&ladder, Some(&sonnet), none_refused),
        FloorRungs {
            other_backends: Vec::new(),
            floor_rung: Some(IntelligenceRung::new("claude-opus-5-5", "medium")),
            risk_rung: Some(IntelligenceRung::new("claude-opus-5-5", "high")),
        }
    );
    assert_eq!(
        FloorRungs::on_ladder(&ladder, None, none_refused),
        FloorRungs::default(),
        "a thread with no rung is off the ladder"
    );
    let mut unclimbing = ladder.clone();
    unclimbing.climbs = false;
    assert_eq!(
        FloorRungs::on_ladder(&unclimbing, Some(&sonnet), none_refused),
        FloorRungs::default(),
        "floor I2: a ladder that does not climb raises nobody"
    );
}

#[test]
fn a_refused_model_is_never_a_floor_or_risk_rung() {
    use crate::runtime::intelligence_ladder::LadderSurface;
    use crate::runtime::AgentId;
    let cc_id = AgentId::new("claude-code").unwrap();
    let codex_id = AgentId::new("codex").unwrap();
    let ladder = served(
        LadderSurface::CodingAgent(cc_id.clone()),
        Some(CLAUDE_RUNGS),
        "medium",
        0.0,
    );
    let sonnet = IntelligenceRung::new("claude-sonnet-5-5", "high");
    let opus_refused = |agent: &AgentId, model: &str| agent == &cc_id && model == "claude-opus-5-5";
    let rungs = FloorRungs::on_ladder(&ladder, Some(&sonnet), opus_refused);
    assert_eq!(rungs.floor_rung, None);
    assert_eq!(rungs.risk_rung, None);
    assert!(super::OtherBackendRungs::on_ladder(&ladder, opus_refused).is_none());
    let codex = served(
        LadderSurface::CodingAgent(codex_id),
        Some("gpt-6.1-sol=medium,gpt-6.1-sol=high,gpt-6.1-sol=max"),
        "medium",
        0.0,
    );
    let every_model_refused_on_claude = |agent: &AgentId, _: &str| agent == &cc_id;
    assert!(super::OtherBackendRungs::on_ladder(&codex, every_model_refused_on_claude).is_some());
}

mod db {
    use super::super::*;
    use crate::engine::event_bus::EventBus;
    use crate::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};

    include!("handoff_estimate_capture_test.rs");

    fn pre_harden() -> CheckpointRun {
        CheckpointRun::parse("pre-harden", None).unwrap()
    }

    #[tokio::test]
    async fn an_unpriced_model_gives_no_verdict() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let run = pre_harden();
        let verdict = || handoff_verdict(&pool, thread, &run);
        assert_eq!(verdict().await.unwrap().pays, None, "no reading yet");
        calls(&pool, thread, "my-local-model", 400_000).await;
        assert_eq!(verdict().await.unwrap().pays, None);
        calls(&pool, thread, "claude-opus-5-5", 400_000).await;
        let paying = verdict().await.unwrap();
        assert_eq!(paying.pays, Some(true));
        assert_eq!(
            paying.estimate.unwrap().calls_per_unit,
            CALLS_PER_UNIT_FALLBACK,
            "no history reads the default"
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_pending_change_never_pays() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        calls(&pool, thread, "claude-opus-5-5", 400_000).await;
        sqlx::query(
            "INSERT INTO changes (request_id, thread_id, branch_name, repo_root, status) \
             VALUES (gen_random_uuid(), $1, 'claude-code/x', '/repo', 'pending')",
        )
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
        let verdict = handoff_verdict(&pool, thread, &pre_harden()).await.unwrap();
        assert_eq!(verdict.pays, Some(false));
        let floored = record_checkpoint(
            &bus,
            &pool,
            thread,
            &pre_harden(),
            false,
            Some(offer()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            floored.rungs,
            FloorRungs::default(),
            "floor I3: an open change is never raised"
        );

        teardown_test_db(&db).await;
    }

    fn offer() -> FloorRungs {
        FloorRungs {
            other_backends: vec![super::OtherBackendRungs {
                coding_agent: crate::runtime::AgentId::new("codex").unwrap(),
                floor_rung: IntelligenceRung::new("gpt-6.1-sol", "medium"),
                risk_rung: Some(IntelligenceRung::new("gpt-6.1-sol", "high")),
            }],
            floor_rung: Some(IntelligenceRung::new("claude-opus-5-5", "medium")),
            risk_rung: Some(IntelligenceRung::new("claude-opus-5-5", "high")),
        }
    }

    async fn latest_payload(pool: &PgPool, thread_id: Uuid) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT payload FROM events \
              WHERE thread_id = $1 AND event_type = 'HandoffCheckpointReached' \
              ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_floor_run_records_its_rungs_and_a_plain_run_none() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;

        let plain = record_checkpoint(&bus, &pool, thread, &pre_harden(), false, None, None)
            .await
            .unwrap();
        assert_eq!(plain.rungs, FloorRungs::default());
        let payload = latest_payload(&pool, thread).await;
        assert!(payload.get("default_floor").is_none(), "{payload}");
        assert!(payload.get("floor_rung").is_none(), "{payload}");

        let floored = record_checkpoint(
            &bus,
            &pool,
            thread,
            &pre_harden(),
            false,
            Some(offer()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(floored.pays, None, "no reading yet");
        assert_eq!(floored.rungs, offer(), "a raise needs no reading");
        let payload = latest_payload(&pool, thread).await;
        assert_eq!(payload["default_floor"], true);
        assert_eq!(
            payload["floor_rung"],
            serde_json::json!({"model": "claude-opus-5-5", "effort": "medium"})
        );
        assert_eq!(
            payload["risk_rung"],
            serde_json::json!({"model": "claude-opus-5-5", "effort": "high"})
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_checkpoint_run_records_what_it_read() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        calls(&pool, thread, "claude-opus-5-5[1m]", 400_000).await;
        let run = CheckpointRun::parse("plan-approval", Some("0/4")).unwrap();
        let verdict = record_checkpoint(&bus, &pool, thread, &run, true, None, None)
            .await
            .unwrap();
        assert_eq!(verdict.pays, Some(true));
        let payload: serde_json::Value = sqlx::query_scalar(
            "SELECT payload FROM events \
              WHERE thread_id = $1 AND event_type = 'HandoffCheckpointReached'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(payload["name"], "plan-approval");
        assert_eq!(
            payload["progress"],
            serde_json::json!({"done": 0, "total": 4})
        );
        assert_eq!(payload["context_tokens"], 400_000);
        assert_eq!(payload["model"], "claude-opus-5-5[1m]");
        assert_eq!(payload["offered"], true);
        assert_eq!(payload["pays"], true);

        teardown_test_db(&db).await;
    }
}

#[test]
fn a_cache_with_time_left_is_warm_and_an_unknown_one_is_unknown() {
    use crate::engine::switch_estimate::CacheRemaining;
    assert_eq!(
        CacheWarmth::of_remaining(CacheRemaining::Warm(1)),
        CacheWarmth::Warm
    );
    assert_eq!(
        CacheWarmth::of_remaining(CacheRemaining::Cold),
        CacheWarmth::Cold
    );
    assert_eq!(
        CacheWarmth::of_remaining(CacheRemaining::Unknown),
        CacheWarmth::Unknown
    );
}

#[test]
fn an_unknown_warmth_claims_neither_warm_nor_cold_costs() {
    let at = |warmth| estimate(200_000, &opus(), 3, 30.0, 60_000.0, warmth);
    let (warm, cold, unknown) = (
        at(CacheWarmth::Warm),
        at(CacheWarmth::Cold),
        at(CacheWarmth::Unknown),
    );
    assert!(unknown.cost_usd < warm.cost_usd);
    assert!(unknown.saving_usd < cold.saving_usd);
    assert_eq!(unknown.cost_usd, cold.cost_usd);
    assert_eq!(unknown.saving_usd, warm.saving_usd);
}

#[test]
fn other_backend_offers_default_and_next_rung_without_a_thread_position() {
    use crate::runtime::intelligence_ladder::LadderSurface;
    use crate::runtime::AgentId;
    let codex_id = AgentId::new("codex").unwrap();
    let cc_id = AgentId::new("claude-code").unwrap();
    let mut ladder = served(
        LadderSurface::CodingAgent(codex_id.clone()),
        Some("gpt-6.1-sol=medium,gpt-6.1-sol=high,gpt-6.1-sol=max"),
        "medium",
        0.0,
    );
    let offer = super::OtherBackendRungs::on_ladder(&ladder, none_refused).unwrap();
    assert_eq!(offer.coding_agent, codex_id);
    assert_eq!(Some(offer.floor_rung), ladder.default_intelligence_rung);
    assert_eq!(
        offer.risk_rung,
        Some(IntelligenceRung::new("gpt-6.1-sol", "high"))
    );
    let top_next = served(
        LadderSurface::CodingAgent(codex_id),
        Some("gpt-6.1-sol=medium,gpt-6.1-sol=max"),
        "medium",
        0.0,
    );
    assert!(super::OtherBackendRungs::on_ladder(&top_next, none_refused)
        .unwrap()
        .risk_rung
        .is_none());
    let claude = served(
        LadderSurface::CodingAgent(cc_id),
        Some(CLAUDE_RUNGS),
        "medium",
        0.0,
    );
    let risk = super::OtherBackendRungs::on_ladder(&claude, none_refused)
        .unwrap()
        .risk_rung;
    assert_eq!(risk, Some(IntelligenceRung::new("claude-opus-5-5", "high")));
    ladder.climbs = false;
    assert!(super::OtherBackendRungs::on_ladder(&ladder, none_refused).is_none());
}
