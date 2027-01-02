use super::*;

fn five_minute_rates(model: &str) -> SessionRates {
    let price = price_of(model).expect("priced");
    SessionRates::new(&price, price.cache.write_5m)
}

fn opus() -> SessionRates {
    five_minute_rates("claude-opus-5-5")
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
        None,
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
            CacheWarmth::Warm,
            None
        )
        .pays
    );
}

#[test]
fn calls_left_are_units_times_calls_per_unit() {
    let reading = estimate(200_000, &opus(), 3, 30.0, 60_000.0, CacheWarmth::Warm, None);
    assert_eq!(reading.calls_left, 90.0);
    assert_eq!(reading.units_left, 3);
    assert_eq!(reading.calls_per_unit, 30.0);
    assert!(
        !estimate(400_000, &opus(), 0, 30.0, 60_000.0, CacheWarmth::Warm, None).pays,
        "no units left"
    );
}

#[test]
fn the_saving_weighs_the_gap_to_a_fresh_context() {
    assert!(
        !estimate(
            272_000,
            &opus(),
            1,
            21.0,
            220_000.0,
            CacheWarmth::Warm,
            None
        )
        .pays
    );
    assert!(
        estimate(
            272_000,
            &opus(),
            1,
            38.0,
            116_000.0,
            CacheWarmth::Warm,
            None
        )
        .pays
    );
    let smaller_than_fresh = estimate(
        110_000,
        &opus(),
        1,
        21.0,
        116_000.0,
        CacheWarmth::Warm,
        None,
    );
    assert_eq!(smaller_than_fresh.saving_usd, 0.0);
    assert!(!smaller_than_fresh.pays);
}

#[test]
fn a_cheaper_read_share_needs_more_calls() {
    let fable = five_minute_rates("claude-fable-5-1");
    assert!(estimate(150_000, &opus(), 1, 40.0, 60_000.0, CacheWarmth::Warm, None).pays);
    assert!(!estimate(150_000, &fable, 1, 40.0, 60_000.0, CacheWarmth::Warm, None).pays);
}

const CEILING: u64 = 300_000;

fn forecast(growth_per_call: f64) -> Option<CeilingReading> {
    Some(CeilingReading {
        ceiling: CeilingInForce::Tokens(CEILING),
        growth_per_call: Some(growth_per_call),
    })
}

/// Whether an estimate is `near_ceiling`, and whether it `reaches_ceiling`.
const STAY: (bool, bool) = (false, false);
const FRESH_CROSSES_TOO: (bool, bool) = (true, false);
const FRESH_FINISHES: (bool, bool) = (true, true);

#[test]
fn the_ceiling_ahead_pays_when_a_fresh_session_has_twice_the_room() {
    let floor = HANDOFF_FLOOR_TOKENS;
    let cases = [
        (
            "the build crosses once",
            260_000,
            60_000.0,
            6_000.0,
            FRESH_FINISHES,
        ),
        (
            "a small context, long work",
            110_000,
            100_000.0,
            19_000.0,
            STAY,
        ),
        (
            "an exact fit never crosses",
            260_000,
            60_000.0,
            1_000.0,
            STAY,
        ),
        (
            "one token over crosses",
            260_001,
            60_000.0,
            1_000.0,
            FRESH_FINISHES,
        ),
        (
            "a fresh session crosses by one token",
            260_000,
            60_001.0,
            6_000.0,
            FRESH_CROSSES_TOO,
        ),
        (
            "staying crosses once more",
            260_000,
            60_000.0,
            12_000.0,
            FRESH_CROSSES_TOO,
        ),
        (
            "a fresh session at the ceiling",
            310_000,
            300_000.0,
            6_000.0,
            STAY,
        ),
        (
            "a fresh session one token below",
            310_000,
            299_999.0,
            6_000.0,
            FRESH_CROSSES_TOO,
        ),
        ("at the floor", floor, 60_000.0, 6_000.0, STAY),
        (
            "one token more than half the room",
            199_999,
            100_000.0,
            10_000.0,
            STAY,
        ),
        (
            "half the room",
            200_000,
            100_000.0,
            10_000.0,
            FRESH_CROSSES_TOO,
        ),
        (
            "one token less than half the room",
            200_001,
            100_000.0,
            10_000.0,
            FRESH_CROSSES_TOO,
        ),
    ];
    for (case, context, fresh, growth, expected) in cases {
        let at = |ceiling| estimate(context, &opus(), 1, 40.0, fresh, CacheWarmth::Warm, ceiling);
        let flags = |e: HandoffEstimate| (e.near_ceiling, e.reaches_ceiling);
        let forecasted = at(forecast(growth));
        let by_cost = at(None);
        assert_eq!(flags(forecasted), expected, "{case}");
        assert_eq!(forecasted.pays, expected.0 || by_cost.pays, "{case}");
        for ceiling in [CeilingInForce::Off, CeilingInForce::Unknown] {
            let unbounded = at(Some(CeilingReading {
                ceiling,
                growth_per_call: Some(growth),
            }));
            assert_eq!(flags(unbounded), STAY, "{case}: {ceiling:?}");
            assert_eq!(unbounded.pays, by_cost.pays, "{case}: {ceiling:?}");
        }
    }
}

#[test]
fn more_calls_left_turn_the_ceiling_on_once() {
    let near: Vec<bool> = (0..200)
        .map(|calls| {
            estimate(
                215_000,
                &opus(),
                1,
                f64::from(calls),
                123_567.0,
                CacheWarmth::Warm,
                forecast(10_700.0),
            )
            .near_ceiling
        })
        .collect();
    let first = near.iter().position(|n| *n).expect("it turns on");
    assert!(first > 0, "no work left is no reason");
    assert!(near[first..].iter().all(|n| *n), "and stays on");
}

#[test]
fn the_ceiling_goes_on_the_wire_in_three_forms() {
    let wire = |ceiling: CeilingInForce| serde_json::to_value(ceiling).unwrap();
    assert_eq!(
        wire(CeilingInForce::Tokens(CEILING)),
        serde_json::json!({"tokens": 300_000})
    );
    assert_eq!(wire(CeilingInForce::Off), "off");
    assert_eq!(wire(CeilingInForce::Unknown), "unknown");
}

#[test]
fn two_readings_a_few_calls_apart_forecast_the_same() {
    let reaches = |context: u64, growth_per_call| {
        estimate(
            context,
            &opus(),
            4,
            CALLS_PER_UNIT_FALLBACK,
            132_497.5,
            CacheWarmth::Warm,
            forecast(growth_per_call),
        )
        .near_ceiling
    };
    let first = reaches(159_960, (159_960.0 - 44_855.0) / 16.0);
    let second = reaches(165_742, (165_742.0 - 44_855.0) / 17.0);
    assert_eq!(first, second);
    assert!(!first, "a fresh session gains too little room");
}

#[test]
fn a_plan_card_near_the_ceiling_recommends_a_fresh_session() {
    let price = price_of("claude-opus-5-6").expect("priced");
    let reading = estimate(
        215_000,
        &SessionRates::new(&price, price.cache.write_1h),
        2,
        30.07,
        123_567.0,
        CacheWarmth::Warm,
        forecast(10_700.0),
    );
    assert!(
        reading.saving_usd < reading.cost_usd,
        "the cost alone says stay"
    );
    assert!(reading.pays && reading.near_ceiling);
    assert!(
        !reading.reaches_ceiling,
        "a fresh session would cross the ceiling too"
    );
}

#[test]
fn a_fractional_growth_rate_still_fits_exactly() {
    let forecast = CeilingForecast {
        ceiling: CEILING as f64,
        growth_per_call: 73_750.0 / 9.0,
    };
    assert!(!forecast.crosses(226_250.0, 9.0), "an exact fit");
    assert!(forecast.crosses(226_251.0, 9.0), "one token over");
}

#[test]
fn a_forecast_with_no_saving_never_pays() {
    let none_left = estimate(
        310_000,
        &opus(),
        0,
        40.0,
        60_000.0,
        CacheWarmth::Warm,
        forecast(6_000.0),
    );
    assert_eq!(none_left.saving_usd, 0.0);
    assert!(!none_left.pays);
}

fn round_rates() -> SessionRates {
    SessionRates {
        write: 1.0,
        read: 0.1,
        output: 1.0,
    }
}

#[test]
fn a_warm_handoff_prices_the_narrative_turn() {
    let warm = estimate(
        200_000,
        &round_rates(),
        1,
        10.0,
        50_000.0,
        CacheWarmth::Warm,
        None,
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
        &round_rates(),
        1,
        10.0,
        50_000.0,
        CacheWarmth::Cold,
        None,
    );
    assert_eq!(cold.saving_usd, 10.0 * 150_000.0 * 0.1 + 200_000.0);
    assert_eq!(cold.cost_usd, 50_000.0);
    assert!(cold.pays);
}

#[test]
fn the_same_context_pays_cold_and_not_warm() {
    let few = |warmth| estimate(200_000, &round_rates(), 1, 4.0, 50_000.0, warmth, None);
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
        crate::test_support::test_coding_agent_registry(),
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
    use crate::engine::context_ceiling::ContextCeiling;
    use crate::engine::event_bus::EventBus;
    use crate::engine::handoff_state::session_growth;
    use crate::test_support::context_ceiling_fixture::{insert, set};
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

    async fn capture(pool: &PgPool, thread: Uuid, tokens: u64, cache: serde_json::Value) {
        let mut usage = serde_json::json!({ "input_tokens": tokens });
        usage
            .as_object_mut()
            .unwrap()
            .extend(cache.as_object().unwrap().clone());
        let payload = serde_json::json!({ "model": "claude-fable-5-1", "usage": usage });
        insert(pool, thread, "ContextCaptured", payload).await;
    }

    #[tokio::test]
    async fn a_write_is_priced_at_what_this_session_shows() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let price = price_of("claude-fable-5-1").unwrap();
        let context = 400_000;
        for (case, cache, share, warmth) in [
            (
                "reports one hour",
                serde_json::json!({"cache_creation_tokens": 1000, "cache_creation_1h_tokens": 1000}),
                price.cache.write_1h,
                CacheWarmth::Warm,
            ),
            (
                "reports five minutes",
                serde_json::json!({"cache_creation_tokens": 1000, "cache_creation_1h_tokens": 0}),
                price.cache.write_5m,
                CacheWarmth::Warm,
            ),
            (
                "asked for one hour",
                serde_json::json!({"cache_creation_tokens": 1000, "cache_creation_requested_ttl": "1h"}),
                price.cache.write_1h,
                CacheWarmth::Warm,
            ),
            (
                "a write with no lifetime",
                serde_json::json!({"cache_creation_tokens": 1000}),
                price.cache.write_5m,
                CacheWarmth::Unknown,
            ),
            (
                "reads and no write",
                serde_json::json!({"cache_creation_tokens": 0, "cache_read_tokens": 900}),
                1.0,
                CacheWarmth::Unknown,
            ),
            (
                "no cache at all",
                serde_json::json!({}),
                1.0,
                CacheWarmth::Cold,
            ),
        ] {
            let thread = seed_coding_thread(&bus, None).await;
            capture(&pool, thread, context, cache).await;
            let got = handoff_verdict(&pool, thread, &pre_harden())
                .await
                .unwrap()
                .estimate
                .unwrap();
            assert_eq!(got.warmth, warmth, "{case}");
            let write = |tokens: f64| tokens * price.input * share / 1e6;
            let narrative = context as f64 * price.input * price.cache.read / 1e6
                + NARRATIVE_OUTPUT_TOKENS * price.output / 1e6;
            let per_call = (context as f64 - got.fresh_tokens) * price.input * price.cache.read;
            let mut cost = write(got.fresh_tokens);
            let mut saving = got.calls_left * per_call / 1e6;
            match warmth {
                CacheWarmth::Warm => cost += narrative,
                CacheWarmth::Cold => saving += write(context as f64),
                CacheWarmth::Unknown => {}
            }
            assert!((got.cost_usd - cost).abs() < 1e-9, "{case}: {got:?}");
            assert!((got.saving_usd - saving).abs() < 1e-9, "{case}: {got:?}");
        }
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_card_prices_a_write_at_its_real_lifetime() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        for (written_1h, shows) in [(0, true), (1000, false)] {
            let thread = seed_coding_thread(&bus, None).await;
            let cache = serde_json::json!({
                "cache_creation_tokens": 1000,
                "cache_creation_1h_tokens": written_1h,
            });
            capture(&pool, thread, 180_000, cache).await;
            let context = crate::engine::handoff_state::thread_context(&pool, thread)
                .await
                .unwrap();
            let card = card_verdict(&pool, thread, &context, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(card.warm, shows, "{written_1h} of 1000 at the 1-hour rate");
        }
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_verdict_that_does_not_pay_names_its_reason() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let verdict = |thread| {
            let pool = pool.clone();
            async move {
                let verdict = handoff_verdict(&pool, thread, &pre_harden()).await.unwrap();
                serde_json::to_value(verdict).unwrap()
            }
        };
        let unread = verdict(seed_coding_thread(&bus, None).await).await;
        assert!(unread["pays"].is_null() && unread.get("stay_reason").is_none());

        for (model, tokens, reason) in [
            (
                "claude-opus-5-5",
                HANDOFF_FLOOR_TOKENS,
                Some("small-context"),
            ),
            ("claude-fable-5-1", 150_000, Some("costs-more")),
            ("claude-opus-5-5", 400_000, None),
        ] {
            let thread = seed_coding_thread(&bus, None).await;
            calls(&pool, thread, model, tokens).await;
            let got = verdict(thread).await;
            assert_eq!(got["pays"], reason.is_none(), "{got}");
            assert_eq!(
                got.get("stay_reason").and_then(|r| r.as_str()),
                reason,
                "{got}"
            );
            assert_eq!(got["estimate"]["floor_tokens"], HANDOFF_FLOOR_TOKENS);
        }

        let thread = seed_coding_thread(&bus, None).await;
        calls(&pool, thread, "claude-opus-5-5", 400_000).await;
        sqlx::query("UPDATE thread_summaries SET apply_in_flight = true WHERE thread_id = $1")
            .bind(thread)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(verdict(thread).await["stay_reason"], "open-change");
        let successor = seed_coding_thread(&bus, None).await;
        sqlx::query("UPDATE thread_summaries SET successor_thread_id = $2 WHERE thread_id = $1")
            .bind(thread)
            .bind(successor)
            .execute(&pool)
            .await
            .unwrap();
        let handed_off = verdict(thread).await;
        assert_eq!(handed_off["pays"], false);
        assert_eq!(handed_off["stay_reason"], "already-handed-off");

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

    async fn grow(
        pool: &PgPool,
        thread: Uuid,
        sizes: impl Iterator<Item = u64>,
        window: impl Into<Option<u64>>,
    ) {
        let window = window.into();
        for tokens in sizes {
            let capture = serde_json::json!({
                "model": "claude-fable-5-1",
                "context_window": window,
                "usage": {"input_tokens": tokens, "cache_creation_tokens": 1000,
                          "cache_creation_1h_tokens": 0},
            });
            insert(pool, thread, "ContextCaptured", capture).await;
        }
    }

    #[tokio::test]
    async fn the_forecast_reads_the_ceiling_in_force() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let run = pre_harden();
        let read = |thread| {
            let (pool, run) = (pool.clone(), run.clone());
            async move {
                let verdict = handoff_verdict(&pool, thread, &run).await.unwrap();
                let estimate = verdict.estimate.unwrap();
                assert_eq!(estimate.near_ceiling, estimate.reaches_ceiling);
                (estimate.near_ceiling, estimate.ceiling.unwrap())
            }
        };
        let tokens = CeilingInForce::Tokens;
        let thread = seed_coding_thread(&bus, None).await;
        grow(
            &pool,
            thread,
            (0..10).map(|n| 206_000 + n * 6_000),
            1_000_000,
        )
        .await;
        assert_eq!(read(thread).await, (true, tokens(300_000)), "the default");
        for (ceiling, expected) in [
            (ContextCeiling::Tokens(600_000), (false, tokens(600_000))),
            (ContextCeiling::WindowShare(40), (true, tokens(400_000))),
            (ContextCeiling::WindowShare(60), (false, tokens(600_000))),
            (ContextCeiling::Off, (false, CeilingInForce::Off)),
        ] {
            set(&bus, thread, ceiling).await;
            assert_eq!(read(thread).await, expected, "{ceiling:?}");
        }

        for (window, expected) in [
            (200_000, (true, tokens(150_000))),
            (1_000_000, (false, tokens(300_000))),
        ] {
            let thread = seed_coding_thread(&bus, None).await;
            grow(&pool, thread, (0..10).map(|n| 131_000 + n * 1_000), window).await;
            assert_eq!(read(thread).await, expected, "a {window} token window");
        }

        let thread = seed_coding_thread(&bus, None).await;
        grow(&pool, thread, (0..10).map(|n| 206_000 + n * 6_000), None).await;
        set(&bus, thread, ContextCeiling::WindowShare(40)).await;
        assert_eq!(
            read(thread).await,
            (false, CeilingInForce::Unknown),
            "a share of an unreported window"
        );

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_short_session_names_its_ceiling_and_reads_the_cost_alone() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        grow(
            &pool,
            thread,
            (0..9).map(|n| 212_000 + n * 6_000),
            1_000_000,
        )
        .await;
        let estimate = handoff_verdict(&pool, thread, &pre_harden())
            .await
            .unwrap()
            .estimate
            .unwrap();
        assert_eq!(estimate.ceiling, Some(CeilingInForce::Tokens(300_000)));
        assert!(!estimate.near_ceiling && !estimate.reaches_ceiling);
        assert_eq!(estimate.pays, estimate.saving_usd > estimate.cost_usd);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_card_never_reads_the_forecast() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        grow(&pool, thread, (0..10).map(|n| 141_000 + n * 1_000), 200_000).await;
        let estimate = handoff_verdict(&pool, thread, &pre_harden())
            .await
            .unwrap()
            .estimate
            .unwrap();
        assert!(estimate.pays && estimate.near_ceiling && estimate.reaches_ceiling);
        assert!(
            estimate.saving_usd < estimate.cost_usd,
            "only the ceiling pays"
        );
        let context = crate::engine::handoff_state::thread_context(&pool, thread)
            .await
            .unwrap();
        let card = card_verdict(&pool, thread, &context, None)
            .await
            .unwrap()
            .unwrap();
        assert!(!card.warm, "the card reads the cost alone");

        sqlx::query("UPDATE thread_summaries SET apply_in_flight = true WHERE thread_id = $1")
            .bind(thread)
            .execute(&pool)
            .await
            .unwrap();
        let applying = handoff_verdict(&pool, thread, &pre_harden())
            .await
            .unwrap()
            .estimate
            .unwrap();
        assert!(!applying.pays && !applying.near_ceiling && !applying.reaches_ceiling);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn growth_reads_this_session_since_its_last_compaction() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let growth = || async { session_growth(&pool, thread, FRESH_CALL).await.unwrap() };
        let window = 1_000_000;
        assert_eq!(growth().await, None, "no captures");
        grow(&pool, thread, (0..9).map(|n| 50_000 + n * 6_000), window).await;
        assert_eq!(growth().await, None, "too few captures");
        let sub_agent = serde_json::json!({
            "model": "claude-fable-5-1", "parent_tool_use_id": "toolu_a",
            "usage": {"input_tokens": 900_000},
        });
        insert(&pool, thread, "ContextCaptured", sub_agent).await;
        assert_eq!(growth().await, None, "a sub-agent's capture is not one");
        grow(&pool, thread, [104_000].into_iter(), window).await;
        assert_eq!(growth().await, Some(6_000.0));

        let compacted = serde_json::json!({"post_tokens": 40_000});
        insert(&pool, thread, "CodingAgentCompacted", compacted).await;
        grow(&pool, thread, (0..9).map(|n| 40_000 + n * 2_000), window).await;
        assert_eq!(growth().await, None, "too few since the compaction");
        grow(&pool, thread, [58_000].into_iter(), window).await;
        assert_eq!(growth().await, Some(2_000.0));

        let handoff = serde_json::json!({"continuity": {"kind": "handoff", "opening": "brief"}});
        insert(&pool, thread, "SessionStarted", handoff).await;
        assert_eq!(growth().await, None, "a new session starts over");
        grow(&pool, thread, (0..10).map(|n| 30_000 + n * 3_000), window).await;
        assert_eq!(growth().await, Some(3_000.0));
        grow(&pool, thread, [30_000].into_iter(), window).await;
        assert_eq!(growth().await, None, "a session that is not growing");

        teardown_test_db(&db).await;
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
    let at = |warmth| estimate(200_000, &opus(), 3, 30.0, 60_000.0, warmth, None);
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
