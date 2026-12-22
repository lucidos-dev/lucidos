use super::*;
use std::collections::HashSet;

use crate::llm::model_registry::{self, ProviderKind};
use crate::test_support::{setup_test_db, teardown_test_db};

struct EveryPair(Vec<IntelligenceRung>);

impl SurfaceOffer for EveryPair {
    fn offers(&self, _: &str, _: &str) -> bool {
        true
    }
    fn label(&self, model: &str) -> String {
        model.to_string()
    }
    fn is_free(&self, _: &str) -> bool {
        false
    }
    fn joining_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        self.0.clone()
    }
}

fn shipped_on_models() -> Vec<String> {
    let mut models: Vec<String> = LadderSurface::Chat
        .shipped_pairs()
        .iter()
        .filter(|p| p.on)
        .map(|p| p.model.clone())
        .collect();
    models.dedup();
    models
}

fn pair(model: &str, effort: &str) -> IntelligenceRung {
    IntelligenceRung::new(model, effort)
}

#[test]
fn the_shipped_models_on_keep_the_shipped_ladder() {
    let enabled = shipped_on_models();
    let joining = enabled.iter().map(|m| pair(m, "medium")).collect();
    assert_eq!(upgraded_chat_ladder(&EveryPair(joining), &enabled), None);
}

#[test]
fn an_upgrade_where_no_enabled_model_joins_keeps_the_shipped_ladder() {
    let enabled = vec!["retired-model".to_string()];
    let joining = vec![pair("claude-haiku-5-5", "low")];
    assert_eq!(upgraded_chat_ladder(&EveryPair(joining), &enabled), None);
}

#[test]
fn an_upgrade_lists_every_enabled_model_in_shipped_order() {
    let enabled: Vec<String> = [
        "claude-haiku-5-5",
        "claude-sonnet-5-5[1m]",
        "gpt-6-luna",
        "my-model",
    ]
    .map(str::to_string)
    .to_vec();
    let joining = vec![
        pair("claude-haiku-5-5", "low"),
        pair("claude-opus-5-5", "medium"),
        pair("claude-sonnet-5-5", "medium"),
        pair("gpt-6-luna", "max"),
        pair("my-model", "high"),
    ];
    let pairs = upgraded_chat_ladder(&EveryPair(joining), &enabled).expect("an override");
    let shipped: Vec<IntelligenceRung> = LadderSurface::Chat
        .shipped_pairs()
        .iter()
        .filter(|p| {
            (p.model == "claude-haiku-5-5" && (p.on || p.effort == "low"))
                || (p.model == "claude-sonnet-5-5" && p.effort == "medium")
                || (p.model == "gpt-6-luna" && p.on)
        })
        .map(|p| pair(&p.model, &p.effort))
        .collect();
    let mut expected = shipped;
    expected.push(pair("gpt-6-luna", "max"));
    assert_eq!(pairs, expected);
    assert!(pairs.iter().all(|p| p.model != "claude-opus-5-5"));
}

#[test]
fn an_upgrade_leaves_a_model_without_an_estimate_off() {
    let enabled: Vec<String> = ["claude-haiku-5-5", "my-model"]
        .map(str::to_string)
        .to_vec();
    let joining = vec![pair("claude-haiku-5-5", "low"), pair("my-model", "high")];
    let pairs = upgraded_chat_ladder(&EveryPair(joining), &enabled).expect("an override");
    assert!(pairs.contains(&pair("claude-haiku-5-5", "low")));
    assert!(pairs.iter().all(|p| p.model != "my-model"));
}

#[test]
fn an_upgrade_keeps_the_shipped_rungs_of_a_model_whose_joining_rung_is_unestimated() {
    let enabled: Vec<String> = ["claude-haiku-5-5", "gpt-6-luna"]
        .map(str::to_string)
        .to_vec();
    let joining = vec![
        pair("claude-haiku-5-5", "low"),
        pair("gpt-6-luna", "no-such-effort"),
    ];
    let pairs = upgraded_chat_ladder(&EveryPair(joining), &enabled).expect("an override");
    assert!(pairs.iter().any(|p| p.model == "gpt-6-luna"));
    assert!(!pairs.contains(&pair("gpt-6-luna", "no-such-effort")));
}

#[test]
fn an_upgrade_of_only_unestimated_models_keeps_the_shipped_ladder() {
    let enabled = vec!["my-model".to_string()];
    let joining = vec![pair("my-model", "high")];
    assert_eq!(upgraded_chat_ladder(&EveryPair(joining), &enabled), None);
}

async fn routes_of(pool: &PgPool) -> ModelRoutes {
    let registry = model_registry::empty();
    model_registry::reload(&registry, pool).await;
    ModelRoutes {
        registry,
        configured: ProviderKind::ALL.to_vec(),
        provider: None,
    }
}

async fn snapshot(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT model_id FROM chat_ladder_upgrade_models ORDER BY model_id")
        .fetch_all(pool)
        .await
        .unwrap()
}

const MIGRATION: &str = include_str!(
    "../../../lucidos-store/migrations/20261019131405_chat_ladder_replaces_enabled.sql"
);

#[tokio::test]
async fn upgrading_a_custom_enabled_set_hides_nothing_and_runs_once() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    assert_eq!(
        snapshot(&pool).await,
        Vec::<String>::new(),
        "a new database"
    );

    let on = [
        "claude-haiku-5-5",
        "gemini-4-carbon",
        "grok-4.6",
        "my-model",
    ];
    for statement in [
        "INSERT INTO models (id, label, routes, sort_order, source) VALUES \
         ('my-model', 'My Model', '[{\"provider\": \"local\"}]', 1000, 'user')"
            .to_string(),
        "UPDATE models SET enabled = FALSE".to_string(),
        format!(
            "UPDATE models SET enabled = TRUE WHERE id IN ({})",
            on.map(|id| format!("'{id}'")).join(", ")
        ),
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload) VALUES \
         (gen_random_uuid(), 'ops', 'global', 'Seeded', '{}')"
            .to_string(),
    ] {
        sqlx::query(&statement)
            .execute(&pool)
            .await
            .expect(&statement);
    }
    sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();
    assert_eq!(snapshot(&pool).await, on.map(str::to_string).to_vec());

    let routes = routes_of(&pool).await;
    upgrade_from_enabled(&pool, &bus, &routes).await;
    let ladder = ladder::load(&pool, &routes, LadderSurface::Chat).await;
    assert!(ladder.customised);
    for id in ["claude-haiku-5-5", "gemini-4-carbon"] {
        assert!(ladder.lists_model(id), "{id} was enabled and must list");
    }
    for id in ["grok-4.6", "my-model"] {
        assert!(
            !ladder.lists_model(id),
            "{id} has no estimate and stays off"
        );
    }
    assert!(
        ladder.lists_model("claude-opus-5-6"),
        "the default stays on"
    );
    assert!(
        !ladder.lists_model("gpt-6.2-sol"),
        "the non-default model stays off"
    );
    assert_eq!(snapshot(&pool).await, Vec::<String>::new());

    PreferenceStore::delete(&pool, &bus, prefs::INTELLIGENCE_LADDER_CHAT.key(), None)
        .await
        .unwrap();
    upgrade_from_enabled(&pool, &bus, &routes).await;
    assert_eq!(
        prefs::INTELLIGENCE_LADDER_CHAT.read(&pool).await,
        None,
        "a reset to the shipped ladder sticks"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_upgrade_never_overwrites_an_override() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let owned = "claude-haiku-5-5=low";
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        owned,
        None,
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO chat_ladder_upgrade_models (model_id) VALUES ('grok-4.6')")
        .execute(&pool)
        .await
        .unwrap();
    upgrade_from_enabled(&pool, &bus, &routes_of(&pool).await).await;
    assert_eq!(
        prefs::INTELLIGENCE_LADDER_CHAT.read(&pool).await.as_deref(),
        Some(owned)
    );
    assert_eq!(snapshot(&pool).await, Vec::<String>::new());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_model_turns_on_and_off_the_chat_ladder() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let routes = routes_of(&pool).await;
    let set = |model: &'static str, on: bool| {
        let (pool, bus, routes) = (pool.clone(), bus.clone(), routes.clone());
        async move { set_model_on_chat_ladder(&pool, &bus, &routes, model, on, None).await }
    };

    let joining =
        ladder::chat_joining_intelligence_rung(&routes.registry, "grok-4.6").expect("a row");
    assert_eq!(
        set("grok-4.6", true).await,
        Ok(ChatLadderChange::TurnedOn(joining.clone()))
    );
    assert_eq!(set("grok-4.6", true).await, Ok(ChatLadderChange::Unchanged));
    let ladder = ladder::load(&pool, &routes, LadderSurface::Chat).await;
    assert!(ladder.lists_model("grok-4.6"));
    assert!(
        ladder.lists_model("gpt-6-luna"),
        "the shipped rungs stay on"
    );

    PreferenceStore::set(&pool, &bus, prefs::CHAT_MODEL.key(), "grok-4.6", None)
        .await
        .unwrap();

    match set("gpt-6-luna", false).await {
        Ok(ChatLadderChange::TurnedOff(off)) => {
            assert!(off.len() > 1 && off.iter().all(|p| p.model == "gpt-6-luna"));
        }
        other => panic!("{other:?}"),
    }
    let ladder = ladder::load(&pool, &routes, LadderSurface::Chat).await;
    assert!(!ladder.lists_model("gpt-6-luna"));
    assert!(ladder.lists_model("grok-4.6"));

    assert!(set("no-such-model", true).await.is_err());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_last_model_cannot_leave_the_chat_ladder() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        "claude-haiku-5-5=low, claude-haiku-5-5=high",
        None,
    )
    .await
    .unwrap();
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_MODEL.key(),
        "claude-haiku-5-5",
        None,
    )
    .await
    .unwrap();
    let routes = routes_of(&pool).await;
    let err = set_model_on_chat_ladder(&pool, &bus, &routes, "claude-haiku-5-5", false, None)
        .await
        .unwrap_err();
    assert!(err.contains("Pick another default"), "{err}");
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_MODEL.key(),
        "claude-opus-5-5",
        None,
    )
    .await
    .unwrap();
    let mut unconfigured = routes;
    unconfigured.configured.clear();
    let err = set_model_on_chat_ladder(&pool, &bus, &unconfigured, "claude-haiku-5-5", false, None)
        .await
        .unwrap_err();
    assert!(err.contains("only model"), "{err}");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn deleting_a_user_model_takes_it_off_the_chat_ladder() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    sqlx::query(
        "INSERT INTO models (id, label, routes, sort_order, source) VALUES \
         ('local/my-model', 'My Model', '[{\"provider\": \"local\"}]', 1000, 'user')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let routes = routes_of(&pool).await;
    let mine =
        ladder::chat_joining_intelligence_rung(&routes.registry, "local/my-model").expect("a row");
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        &override_value(&[mine]),
        None,
    )
    .await
    .unwrap();

    PreferenceStore::set(&pool, &bus, prefs::CHAT_MODEL.key(), "local/my-model", None)
        .await
        .unwrap();
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_REASONING_EFFORTS.key(),
        &override_value(&[ladder::chat_joining_intelligence_rung(
            &routes.registry,
            "local/my-model",
        )
        .unwrap()]),
        None,
    )
    .await
    .unwrap();
    let err = delete_user_model(&pool, &bus, &routes, "local/my-model", None)
        .await
        .unwrap_err();
    assert!(err.contains("Pick another default"), "{err}");
    let kept = crate::core::ModelStore::get(&pool, "local/my-model").await;
    assert!(kept.unwrap().is_some(), "a refusal deletes nothing");

    set_model_on_chat_ladder(&pool, &bus, &routes, "claude-haiku-5-5", true, None)
        .await
        .unwrap();
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_MODEL.key(),
        "claude-haiku-5-5",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        delete_user_model(&pool, &bus, &routes, "local/my-model", None).await,
        Ok(true)
    );
    let stored = prefs::INTELLIGENCE_LADDER_CHAT.read(&pool).await.unwrap();
    assert!(!stored.contains("my-model"), "{stored}");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_default_model_off_the_ladder_cannot_be_deleted() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    sqlx::query(
        "INSERT INTO models (id, label, routes, sort_order, source) VALUES \
         ('local/my-model', 'My Model', '[{\"provider\": \"local\"}]', 1000, 'user')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let routes = routes_of(&pool).await;
    let mine =
        ladder::chat_joining_intelligence_rung(&routes.registry, "local/my-model").expect("a row");
    let haiku = ladder::chat_joining_intelligence_rung(&routes.registry, "claude-haiku-5-5")
        .expect("a row");
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        &override_value(&[haiku]),
        None,
    )
    .await
    .unwrap();
    PreferenceStore::set(&pool, &bus, prefs::CHAT_MODEL.key(), "local/my-model", None)
        .await
        .unwrap();
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_REASONING_EFFORTS.key(),
        &override_value(&[mine]),
        None,
    )
    .await
    .unwrap();
    let mut unconfigured = routes;
    unconfigured
        .configured
        .retain(|provider| *provider != ProviderKind::Local);
    assert!(
        !ladder::load(&pool, &unconfigured, LadderSurface::Chat)
            .await
            .lists_model("local/my-model"),
        "an unavailable provider takes the model off the ladder"
    );

    let err = delete_user_model(&pool, &bus, &unconfigured, "local/my-model", None)
        .await
        .unwrap_err();
    assert!(err.contains("Pick another default"), "{err}");
    let kept = crate::core::ModelStore::get(&pool, "local/my-model").await;
    assert!(kept.unwrap().is_some(), "a refusal deletes nothing");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_user_model_joins_the_chat_ladder_off_and_unbanded() {
    let (pool, db_name) = setup_test_db().await;
    sqlx::query(
        "INSERT INTO models (id, label, routes, sort_order, source) VALUES \
         ('local/my-model', 'My Model', '[{\"provider\": \"local\"}]', 1000, 'user')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let routes = routes_of(&pool).await;
    let ladder = ladder::load(&pool, &routes, LadderSurface::Chat).await;
    let mine: Vec<_> = ladder
        .intelligence_rungs
        .iter()
        .filter(|r| r.model == "local/my-model")
        .collect();
    assert_eq!(
        mine.iter()
            .map(|row| row.effort.as_str())
            .collect::<Vec<_>>(),
        crate::llm::reasoning::supported_efforts(ProviderKind::Local, "local/my-model"),
    );
    assert!(mine
        .iter()
        .all(|row| !row.on && row.intelligence.is_none() && row.label == "My Model"));
    let luna: HashSet<_> = ladder
        .intelligence_rungs
        .iter()
        .filter(|row| row.model == "gpt-6-luna")
        .map(|row| row.effort.as_str())
        .collect();
    for shipped in LadderSurface::Chat
        .shipped_pairs()
        .iter()
        .filter(|p| p.model == "gpt-6-luna")
    {
        assert!(luna.contains(shipped.effort.as_str()));
    }
    assert!(
        ladder
            .intelligence_rungs
            .iter()
            .all(|r| !r.model.ends_with("[1m]")),
        "a [1m] twin is its bare model's rung"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn copy_from_chat_writes_the_coding_override_and_leaves_chat_alone() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let chat_value = "claude-haiku-5-5=high, gemini-4-hydrogen=high, claude-opus-5-5=max";
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        chat_value,
        None,
    )
    .await
    .unwrap();
    let routes = routes_of(&pool).await;
    let registry = crate::runtime::intelligence_ladder::tests::test_coding_agent_registry();
    let copy = |target| {
        let (pool, bus, registry, routes) =
            (pool.clone(), bus.clone(), registry.clone(), routes.clone());
        async move { copy_chat_ladder_to(&pool, &bus, &registry, &routes, target, None).await }
    };

    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_REASONING_EFFORTS.key(),
        "claude-opus-5-5=max",
        None,
    )
    .await
    .unwrap();

    let cc_surface =
        LadderSurface::CodingAgent(crate::runtime::AgentId::new("claude-code").unwrap());
    let codex_surface = LadderSurface::CodingAgent(crate::runtime::AgentId::new("codex").unwrap());
    let cc_key = ladder_pref_key(&registry, &cc_surface).unwrap();
    let codex_key = ladder_pref_key(&registry, &codex_surface).unwrap();
    let copied = copy(cc_surface.clone()).await.expect("a copy");
    let expected = vec![
        pair("claude-haiku-5-5", "high"),
        pair("claude-opus-5-6", "medium"),
        pair("claude-opus-5-5", "max"),
    ];
    assert_eq!(copied, expected);
    assert_eq!(
        crate::core::preferences::read_pref_optional(&pool, cc_key)
            .await
            .as_deref(),
        Some("claude-haiku-5-5=high, claude-opus-5-6=medium, claude-opus-5-5=max")
    );
    assert_eq!(
        prefs::INTELLIGENCE_LADDER_CHAT.read(&pool).await.as_deref(),
        Some(chat_value),
        "the chat override is only read"
    );

    let err = copy(codex_surface.clone()).await.unwrap_err();
    assert!(err.contains("Codex runs none"), "{err}");
    assert!(
        crate::core::preferences::read_pref_optional(&pool, codex_key)
            .await
            .is_none()
    );
    assert!(copy(LadderSurface::Chat).await.is_err());

    PreferenceStore::delete(&pool, &bus, prefs::CHAT_REASONING_EFFORTS.key(), None)
        .await
        .unwrap();
    let cc_agent = crate::runtime::AgentId::new("claude-code").unwrap();
    let shipped_cc = ladder::shipped_on(&cc_surface, |m, e| {
        ladder::is_offered(&registry, &cc_agent, m, e)
    });
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        &override_value(&shipped_cc),
        None,
    )
    .await
    .unwrap();
    assert_eq!(copy(cc_surface.clone()).await, Ok(shipped_cc));
    assert!(
        crate::core::preferences::read_pref_optional(&pool, cc_key)
            .await
            .is_none(),
        "a copy equal to the shipped ladder clears the override"
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn sort_ladder_writes_the_sorted_override_and_clears_one_equal_to_shipped() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let routes = routes_of(&pool).await;
    let registry = crate::runtime::intelligence_ladder::tests::test_coding_agent_registry();
    let target = LadderSurface::CodingAgent(crate::runtime::AgentId::new("claude-code").unwrap());
    let target_key = ladder_pref_key(&registry, &target).unwrap();
    let set = |value: String| {
        let (pool, bus) = (pool.clone(), bus.clone());
        async move {
            PreferenceStore::set(&pool, &bus, target_key, &value, None)
                .await
                .unwrap();
        }
    };

    set("claude-sonnet-5-5=high, claude-haiku-5-5=low".into()).await;
    assert!(
        !ladder::load_with_registry(&pool, &registry, &routes, target.clone())
            .await
            .climbs
    );
    let sorted = sort_ladder(&pool, &bus, &registry, &routes, target.clone(), None)
        .await
        .expect("a sort");
    assert_eq!(
        sorted,
        vec![
            pair("claude-haiku-5-5", "low"),
            pair("claude-sonnet-5-5", "high"),
            pair("claude-opus-5-6", "medium")
        ]
    );
    assert_eq!(
        crate::core::preferences::read_pref_optional(&pool, target_key)
            .await
            .as_deref(),
        Some("claude-haiku-5-5=low, claude-sonnet-5-5=high, claude-opus-5-6=medium")
    );
    let served = ladder::load_with_registry(&pool, &registry, &routes, target.clone()).await;
    assert!(served.climbs && served.customised);

    let mut swapped = served.shipped_intelligence_rungs.clone();
    swapped.swap(0, 1);
    set(override_value(&swapped)).await;
    assert!(
        !ladder::load_with_registry(&pool, &registry, &routes, target.clone())
            .await
            .climbs
    );
    let sorted = sort_ladder(&pool, &bus, &registry, &routes, target.clone(), None)
        .await
        .expect("a sort");
    assert_eq!(sorted, served.shipped_intelligence_rungs);
    assert!(
        crate::core::preferences::read_pref_optional(&pool, target_key)
            .await
            .is_none()
    );
    assert!(
        !ladder::load_with_registry(&pool, &registry, &routes, target)
            .await
            .customised
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn starring_an_unestimated_intelligence_rung_turns_on_only_that_effort() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let routes = routes_of(&pool).await;
    let registry = crate::runtime::intelligence_ladder::tests::test_coding_agent_registry();
    let surface = LadderSurface::CodingAgent(crate::runtime::AgentId::new("pi").unwrap());
    let pick = pair("gpt-6.2-astra", "high");
    let load = || ladder::load_with_registry(&pool, &registry, &routes, surface.clone());
    let expected = load()
        .await
        .on_with(&pick)
        .expect("an offered catalogue pair");
    set_default_intelligence_rung(
        &pool,
        &bus,
        &registry,
        &routes,
        surface.clone(),
        &pick,
        MessageOrigin::Device {
            device_id: "test-device".into(),
        },
    )
    .await
    .unwrap();
    let current = load().await;
    assert_eq!(current.default_intelligence_rung.as_ref(), Some(&pick));
    assert_eq!(current.pairs(), expected);

    let key = ladder_pref_key(&registry, &surface).unwrap();
    PreferenceStore::delete(&pool, &bus, key, None)
        .await
        .unwrap();
    assert!(
        load()
            .await
            .pairs()
            .iter()
            .filter(|row| row.model == pick.model)
            .count()
            > 1
    );
    let next = pair("grok-4.6", "medium");
    set_default_intelligence_rung(
        &pool,
        &bus,
        &registry,
        &routes,
        surface.clone(),
        &next,
        MessageOrigin::Device {
            device_id: "test-device".into(),
        },
    )
    .await
    .unwrap();
    let current = load().await;
    assert_eq!(current.default_intelligence_rung, Some(next.clone()));
    let kept: Vec<_> = expected
        .into_iter()
        .filter(|row| row != &pick)
        .chain([next])
        .collect();
    assert_eq!(current.pairs(), kept);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn clearing_continuation_does_not_revalidate_an_untouched_pick() {
    use serde_json::json;
    assert!(!ladder::trigger_update_needs_ladder_check(
        &json!({"continue_key": null}),
        false
    ));
    assert!(!ladder::trigger_update_needs_ladder_check(
        &json!({"continue_key": []}),
        false
    ));
    assert!(ladder::trigger_update_needs_ladder_check(
        &json!({"continue_key": ["item"]}),
        true
    ));
    assert!(ladder::trigger_update_needs_ladder_check(
        &json!({"continue_key": null, "provider": null}),
        false
    ));
    assert!(!ladder::trigger_update_needs_ladder_check(
        &json!({"name": "New name"}),
        true
    ));
}

#[tokio::test]
async fn model_enable_and_implicit_picks_share_the_route_effort() {
    struct RefusedRoute;

    #[async_trait::async_trait]
    impl crate::llm::LlmProvider for RefusedRoute {
        async fn chat(
            &self,
            _: Vec<crate::llm::Message>,
            _: Vec<crate::llm::provider::ToolDefinition>,
            _: crate::llm::ModelSelection<'_>,
            _: Option<&str>,
            _: Option<crate::llm::TokenCallback>,
            _: crate::llm::metered::CallToken,
        ) -> Result<crate::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
        {
            unreachable!("checking a route never calls the model")
        }

        async fn route_available(
            &self,
            _: ProviderKind,
            model: &str,
            _: &str,
        ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
            Ok(model != "multi-route")
        }
    }

    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    sqlx::query(r#"INSERT INTO models (id, label, routes, preferred_provider, sort_order, source) VALUES
      ('multi-route', 'Multi-route', '[{"provider":"local"},{"provider":"opencode-free","id":"x-preview-f-free"}]', 'opencode-free', 1000, 'user')"#)
        .execute(&pool).await.unwrap();
    let mut routes = routes_of(&pool).await;
    routes.configured = vec![ProviderKind::Local, ProviderKind::OpenCodeFree];
    let before = ladder::load(&pool, &routes, LadderSurface::Chat).await;
    assert!(before.position_of(&pair("multi-route", "medium")).is_none());
    let change = set_model_on_chat_ladder(&pool, &bus, &routes, "multi-route", true, None)
        .await
        .unwrap();
    assert_eq!(
        change,
        ChatLadderChange::TurnedOn(pair("multi-route", "high"))
    );
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::CHAT_REASONING_EFFORTS.key(),
        "multi-route=medium",
        None,
    )
    .await
    .unwrap();
    let registry = crate::runtime::intelligence_ladder::tests::test_coding_agent_registry();
    let model = Some("multi-route");
    assert!(ladder::check_agent_pick_with_registry(
        &pool,
        &routes,
        &registry,
        LadderSurface::Chat,
        model,
        None,
        None,
    )
    .await
    .is_ok());
    assert!(
        ladder::check_agent_pick_with_registry(
            &pool,
            &routes,
            &registry,
            LadderSurface::Chat,
            model,
            None,
            Some("local"),
        )
        .await
        .is_err(),
        "the alternate route runs the off-ladder Medium effort"
    );
    PreferenceStore::set(&pool, &bus, prefs::CHAT_MODEL.key(), "multi-route", None)
        .await
        .unwrap();
    for (provider, accepted) in [("opencode-free", true), ("local", false)] {
        let result = ladder::check_agent_pick_with_registry(
            &pool,
            &routes,
            &registry,
            LadderSurface::Chat,
            None,
            None,
            Some(provider),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "default choice on {provider}: {result:?}"
        );
    }
    PreferenceStore::set(&pool, &bus, prefs::CHAT_MODEL.key(), "gpt-6.2-sol", None)
        .await
        .unwrap();
    PreferenceStore::set(&pool, &bus, prefs::TRIGGER_MODEL.key(), "multi-route", None)
        .await
        .unwrap();
    assert!(
        ladder::check_trigger_agent_pick(&pool, &routes, None, Some("high"), None, true)
            .await
            .is_ok()
    );
    assert!(ladder::check_trigger_agent_pick(
        &pool,
        &routes,
        model,
        Some("high"),
        Some("openai"),
        true
    )
    .await
    .is_ok());
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        "multi-route=max",
        None,
    )
    .await
    .unwrap();
    for (provider, continuing, accepted) in [
        (None, false, true),
        (None, true, false),
        (Some("opencode-free"), true, true),
    ] {
        let result = ladder::check_trigger_agent_pick(
            &pool,
            &routes,
            model,
            Some("max"),
            provider,
            continuing,
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "continue={continuing} provider={provider:?}: {result:?}"
        );
    }
    let missing_effort =
        ladder::check_trigger_agent_pick(&pool, &routes, model, None, Some("opencode-free"), true)
            .await
            .unwrap_err();
    assert!(missing_effort.contains("pin a reasoning effort"));
    PreferenceStore::delete(&pool, &bus, prefs::CHAT_MODEL.key(), None)
        .await
        .unwrap();
    PreferenceStore::set(
        &pool,
        &bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        "multi-route=medium",
        None,
    )
    .await
    .unwrap();
    for (provider, accepted) in [("opencode-free", false), ("local", true)] {
        let result = ladder::check_agent_pick_with_registry(
            &pool,
            &routes,
            &registry,
            LadderSurface::Chat,
            model,
            Some("medium"),
            Some(provider),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "explicit effort on {provider}: {result:?}"
        );
    }

    PreferenceStore::delete(&pool, &bus, prefs::INTELLIGENCE_LADDER_CHAT.key(), None)
        .await
        .unwrap();
    routes.provider = Some(std::sync::Arc::new(RefusedRoute));
    let change = set_model_on_chat_ladder(&pool, &bus, &routes, "multi-route", true, None)
        .await
        .unwrap();
    assert_eq!(
        change,
        ChatLadderChange::TurnedOn(pair("multi-route", "medium"))
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn setting_the_default_persists_the_pair_on_each_surface() {
    let (pool, db_name) = setup_test_db().await;
    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    let routes = routes_of(&pool).await;
    let registry = crate::runtime::intelligence_ladder::tests::test_coding_agent_registry();
    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    let effort_key = prefs::CHAT_REASONING_EFFORTS.key();
    PreferenceStore::set(&pool, &bus, effort_key, "claude-opus-5-5=high", None)
        .await
        .unwrap();

    for (surface, pick) in [
        (LadderSurface::Chat, pair("claude-sonnet-5-5", "low")),
        (
            LadderSurface::CodingAgent(crate::runtime::AgentId::new("claude-code").unwrap()),
            pair("claude-sonnet-5-5", "low"),
        ),
        (
            LadderSurface::CodingAgent(crate::runtime::AgentId::new("codex").unwrap()),
            pair("gpt-6.2-sol", "high"),
        ),
    ] {
        let key = ladder_pref_key(&registry, &surface).unwrap();
        let original_default =
            ladder::load_with_registry(&pool, &registry, &routes, surface.clone())
                .await
                .default_intelligence_rung
                .unwrap();
        assert!(crate::core::preferences::read_pref_optional(&pool, key)
            .await
            .is_none());
        set_default_intelligence_rung(
            &pool,
            &bus,
            &registry,
            &routes,
            surface.clone(),
            &pick,
            actor.clone(),
        )
        .await
        .unwrap();
        assert!(
            crate::core::preferences::read_pref_optional(&pool, key)
                .await
                .is_none(),
            "an unset override stays unset"
        );
        let current = ladder::load_with_registry(&pool, &registry, &routes, surface.clone()).await;
        assert_eq!(current.default_intelligence_rung.as_ref(), Some(&pick));
        assert_eq!(current.check_pick(&pick), Ok(()));

        let original = format!("{original_default}, unavailable-model=low");
        PreferenceStore::set(&pool, &bus, key, &original, None)
            .await
            .unwrap();
        set_default_intelligence_rung(
            &pool,
            &bus,
            &registry,
            &routes,
            surface.clone(),
            &original_default,
            actor.clone(),
        )
        .await
        .unwrap();
        let customised =
            ladder::load_with_registry(&pool, &registry, &routes, surface.clone()).await;
        assert!(customised.check_pick(&pick).is_err());
        let expected = customised.on_with(&pick).unwrap();
        set_default_intelligence_rung(
            &pool,
            &bus,
            &registry,
            &routes,
            surface.clone(),
            &pick,
            actor.clone(),
        )
        .await
        .unwrap();
        set_default_intelligence_rung(
            &pool,
            &bus,
            &registry,
            &routes,
            surface.clone(),
            &original_default,
            actor.clone(),
        )
        .await
        .unwrap();

        let current = ladder::load_with_registry(&pool, &registry, &routes, surface).await;
        assert_eq!(current.pairs(), expected);
        let stored = crate::core::preferences::read_pref_optional(&pool, key)
            .await
            .unwrap();
        assert!(stored.contains("unavailable-model=low"), "{stored}");
        assert!(stored.contains(&pick.to_string()), "{stored}");
    }
    assert_eq!(
        PreferenceStore::user_chat_effort(&pool, "claude-opus-5-5")
            .await
            .as_deref(),
        Some("high"),
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}
