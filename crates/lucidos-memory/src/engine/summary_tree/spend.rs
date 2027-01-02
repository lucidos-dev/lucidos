//! INVARIANT: What a Tree backfill has spent, against the cap it pauses at.
//!
//! **A backfill episode** runs from `TreeBackfillStarted` to
//! `TreeBackfillEnded` or `TreeBackfillReset`. Its spend is every compactor
//! call recorded since it started, at the prices Lucidos ships. A model
//! the compactor catalog has since dropped still counts. Its cap is the one the
//! newest `TreeBackfillStarted` or `TreeBackfillCapRaised` names.
//!
//! **The workspace's price file never counts.** An agent can write it, so a
//! price there moves neither the spend nor the cap (ADR 0987).
//!
//! **Events are the authority.** The compactor keeps a running total between
//! seeds, and each seed reads the episode again from the events. So a restart
//! holds a backfill that had reached its cap, even when a recount puts the
//! spend below it. Only a raise ends that pause.
//!
//! **A model with no shipped price cannot count toward the cap.** So a capped episode
//! runs one only after the user allowed it, which covers that model alone.

use std::collections::BTreeSet;

use sqlx::PgPool;

use super::compactor_models::{call_usd, Tokens};
use super::estimate::compaction_captures_where;
use crate::llm::model_prices::shipped_price_of;
use crate::llm::ServiceTier;

const CAP_MULTIPLE: f64 = 1.5;

pub(crate) fn cap_for(central: f64) -> f64 {
    central * CAP_MULTIPLE
}

pub use crate::engine::thread_events::tree_backfill::StartEstimate;
pub use lucidos_core::ports::memory::BackfillSpend as Episode;
#[cfg(test)]
use lucidos_core::ports::memory::BACKFILL_CAP_RAISE_SHARE as RAISE_SHARE;

pub(crate) fn record_spend(
    episode: &mut Episode,
    model: &str,
    tier: Option<ServiceTier>,
    tokens: Tokens,
) -> bool {
    let Some(price) = shipped_price_of(model) else {
        return false;
    };
    episode.spent_usd += call_usd(price, tokens, tier);
    let reached = episode.held() && !episode.cap_announced;
    episode.cap_announced |= reached;
    reached
}

pub(crate) fn pauses(episode: &Episode) -> bool {
    episode.held() || episode.unpriced_model.is_some()
}

pub(crate) fn may_run(episode: &Episode, model: &str) -> bool {
    episode.cap_usd.is_none()
        || shipped_price_of(model).is_some()
        || episode.allowed_models.contains(model)
}

const NEWEST_START_SQL: &str = "SELECT s.sequence, s.payload->'data', EXISTS ( \
       SELECT 1 FROM events e \
       WHERE e.event_type IN ('TreeBackfillEnded', 'TreeBackfillReset') \
         AND e.sequence > s.sequence) \
     FROM events s WHERE s.event_type = 'TreeBackfillStarted' \
     ORDER BY s.sequence DESC LIMIT 1";

const NEWEST_RAISE_SQL: &str = "SELECT sequence, (payload->'data'->>'cap_usd')::float8 \
     FROM events WHERE event_type = 'TreeBackfillCapRaised' AND sequence > $1 \
     ORDER BY sequence DESC LIMIT 1";

const THIS_CAP_REACHED_SQL: &str = "SELECT EXISTS (SELECT 1 FROM events \
     WHERE event_type = 'TreeBackfillCapReached' AND sequence > $1 \
       AND (payload->'data'->>'cap_usd')::float8 = $2)";

const MODELS_NAMED_SINCE_SQL: &str = "SELECT DISTINCT payload->'data'->>'model' FROM events \
     WHERE event_type = $1 AND sequence > $2 AND payload->'data'->>'model' IS NOT NULL";

const SPENT_SQL: &str = concat!(
    "SELECT payload->>'model', payload->'usage'->>'service_tier', \
       sum((payload->'usage'->>'input_tokens')::bigint)::float8, \
       sum(COALESCE((payload->'usage'->>'cache_read_tokens')::bigint, 0))::float8, \
       sum(COALESCE((payload->'usage'->>'cache_creation_tokens')::bigint, 0))::float8, \
       sum((payload->'usage'->>'output_tokens')::bigint)::float8 \
     FROM events WHERE ",
    compaction_captures_where!(),
    " AND payload ? 'usage' AND sequence > $1 GROUP BY 1, 2"
);

pub async fn load(pool: &PgPool) -> Result<Option<Episode>, sqlx::Error> {
    let start: Option<(i64, serde_json::Value, bool)> = sqlx::query_as(NEWEST_START_SQL)
        .fetch_optional(pool)
        .await?;
    let Some((started_seq, data, false)) = start else {
        return Ok(None);
    };
    let raise: Option<(i64, Option<f64>)> = sqlx::query_as(NEWEST_RAISE_SQL)
        .bind(started_seq)
        .fetch_optional(pool)
        .await?;
    let (cap_seq, cap_usd) = match raise {
        Some((seq, cap)) => (seq, cap),
        None => (started_seq, data["cap_usd"].as_f64()),
    };
    let cap_announced: bool = sqlx::query_scalar(THIS_CAP_REACHED_SQL)
        .bind(cap_seq)
        .bind(cap_usd)
        .fetch_one(pool)
        .await?;
    Ok(Some(Episode {
        central_usd: data["estimate"]["cost"]["backfill_usd_central"].as_f64(),
        cap_usd,
        spent_usd: spent_since(pool, started_seq).await?,
        cap_announced,
        allowed_models: models_named_since(pool, "TreeBackfillUnpricedModelAllowed", started_seq)
            .await?,
        announced_models: models_named_since(pool, "TreeBackfillModelUnpriced", started_seq)
            .await?,
        unpriced_model: None,
    }))
}

async fn models_named_since(
    pool: &PgPool,
    event_type: &str,
    seq: i64,
) -> Result<BTreeSet<String>, sqlx::Error> {
    let models: Vec<String> = sqlx::query_scalar(MODELS_NAMED_SINCE_SQL)
        .bind(event_type)
        .bind(seq)
        .fetch_all(pool)
        .await?;
    Ok(models.into_iter().collect())
}

pub(crate) async fn spent_since(pool: &PgPool, seq: i64) -> Result<f64, sqlx::Error> {
    type Row = (
        Option<String>,
        Option<String>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
    );
    let rows: Vec<Row> = sqlx::query_as(SPENT_SQL).bind(seq).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(model, tier, input, cache_read, cache_write, output)| {
            let tokens = Tokens {
                input: input.unwrap_or_default(),
                cache_read: cache_read.unwrap_or_default(),
                cache_write: cache_write.unwrap_or_default(),
                output: output.unwrap_or_default(),
            };
            let tier = tier.as_deref().and_then(ServiceTier::from_wire);
            Some(call_usd(shipped_price_of(&model?)?, tokens, tier))
        })
        .sum())
}

#[cfg(test)]
mod tests {
    use super::super::compactor_models::priced;
    use super::*;

    fn episode(cap: Option<f64>, spent: f64) -> Episode {
        Episode {
            central_usd: Some(10.0),
            cap_usd: cap,
            spent_usd: spent,
            cap_announced: false,
            allowed_models: BTreeSet::new(),
            announced_models: BTreeSet::new(),
            unpriced_model: None,
        }
    }

    #[test]
    fn an_episode_holds_once_it_has_spent_its_cap() {
        assert!(!episode(Some(15.0), 14.99).held());
        assert!(episode(Some(15.0), 15.0).held());
        assert!(!episode(None, 1e9).held(), "no cap never holds");
    }

    #[test]
    fn a_reached_cap_holds_below_it_and_a_raise_still_clears_it() {
        let mut reached = episode(Some(15.0), 3.0);
        reached.cap_announced = true;
        assert!(reached.held(), "a lower recount never ends the pause");
        assert_eq!(reached.next_cap(), Some(15.0 + 10.0 * RAISE_SHARE));
        reached.cap_usd = None;
        assert!(!reached.held(), "no cap never holds");
    }

    #[test]
    fn only_a_capped_episode_asks_before_a_model_without_a_price() {
        let mut capped = episode(Some(15.0), 0.0);
        assert!(may_run(&capped, "gpt-6.2-sol"));
        assert!(!may_run(&capped, "an-unpriced-model"));
        assert!(may_run(&episode(None, 0.0), "an-unpriced-model"));
        capped.allowed_models.insert("an-unpriced-model".into());
        assert!(may_run(&capped, "an-unpriced-model"));
        assert!(!may_run(&capped, "another-unpriced-model"));
    }

    #[test]
    fn a_raise_adds_a_share_of_the_estimate_past_the_cap_or_the_spend() {
        let step = 10.0 * RAISE_SHARE;
        assert_eq!(episode(Some(15.0), 15.2).next_cap(), Some(15.2 + step));
        assert_eq!(episode(Some(15.0), 3.0).next_cap(), Some(15.0 + step));
        assert_eq!(episode(None, 3.0).next_cap(), None);
    }

    #[test]
    fn the_crossing_call_reports_the_cap_once() {
        let call = Tokens {
            input: 100.0,
            output: 10.0,
            ..Tokens::default()
        };
        let one = priced("gpt-6.2-sol").expect("priced").usd(call, None);
        let mut e = episode(Some(one * 1.5), 0.0);
        assert!(
            !record_spend(&mut e, "gpt-6.2-sol", None, call),
            "one call is under the cap"
        );
        assert!(
            record_spend(&mut e, "gpt-6.2-sol", None, call),
            "two cross it"
        );
        assert!(
            !record_spend(&mut e, "gpt-6.2-sol", None, call),
            "already announced"
        );
        assert!(!record_spend(&mut e, "an-unpriced-model", None, call));
        assert!((e.spent_usd - 3.0 * one).abs() < 1e-12);
    }

    #[test]
    fn a_model_the_catalog_dropped_still_counts_toward_the_cap() {
        let call = Tokens {
            input: 100.0,
            output: 10.0,
            ..Tokens::default()
        };
        assert!(
            priced("gpt-6.1-sol").is_none(),
            "pick a retired compactor model"
        );
        let mut e = episode(Some(1e9), 0.0);
        record_spend(&mut e, "gpt-6.1-sol", None, call);
        assert!(e.spent_usd > 0.0, "a backfill begun on it keeps its spend");
    }

    #[test]
    fn a_flex_call_is_priced_at_the_flex_rate() {
        let call = Tokens {
            input: 1_000.0,
            cache_read: 500.0,
            cache_write: 300.0,
            output: 100.0,
        };
        let sol = shipped_price_of("gpt-6.1-sol").expect("Sol 6.1 is priced");
        let share = sol.flex.expect("Sol 6.1 has a Flex rate");
        let standard = call_usd(sol, call, None);
        assert!((call_usd(sol, call, Some(ServiceTier::Flex)) - standard * share).abs() < 1e-12);
        let hydrogen = priced("gemini-4-hydrogen").expect("Hydrogen is priced");
        assert_eq!(
            hydrogen.usd(call, Some(ServiceTier::Flex)),
            hydrogen.usd(call, None),
            "no Flex rate prices at the standard rate"
        );
    }

    #[tokio::test]
    async fn an_answer_older_than_the_newest_start_covers_nothing() {
        use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let start = || SystemEvent::TreeBackfillStarted {
            estimate: StartEstimate {
                model: "m".into(),
                effort: None,
                calls: Default::default(),
                cost: None,
            },
            cap_usd: Some(5.0),
            actor: None,
        };
        let allowed = || SystemEvent::TreeBackfillUnpricedModelAllowed {
            model: "m".into(),
            actor: None,
        };
        for event in [start(), allowed()] {
            bus.emit(BusEvent::System(event)).await.unwrap();
        }
        let first = load(&pool).await.unwrap().expect("an open episode");
        assert!(may_run(&first, "m"));
        bus.emit(BusEvent::System(start())).await.unwrap();
        let second = load(&pool).await.unwrap().expect("an open episode");
        assert!(!may_run(&second, "m"));
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_cap_pause_holds_only_the_cap_it_names() {
        use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let reached = |cap_usd: f64| SystemEvent::TreeBackfillCapReached {
            spent_usd: cap_usd,
            cap_usd,
        };
        let (old_cap, new_cap) = (5.1, 7.3);
        for (event, held) in [
            (
                SystemEvent::TreeBackfillStarted {
                    estimate: StartEstimate {
                        model: "m".into(),
                        effort: None,
                        calls: Default::default(),
                        cost: None,
                    },
                    cap_usd: Some(old_cap),
                    actor: None,
                },
                false,
            ),
            (reached(old_cap), true),
            (
                SystemEvent::TreeBackfillCapRaised {
                    cap_usd: new_cap,
                    actor: None,
                },
                false,
            ),
            (reached(old_cap), false),
            (reached(new_cap), true),
        ] {
            let name = format!("{event:?}");
            bus.emit(BusEvent::System(event)).await.unwrap();
            let episode = load(&pool).await.unwrap().expect("an open episode");
            assert_eq!(episode.held(), held, "after {name}");
        }
        crate::test_support::teardown_test_db(&db_name).await;
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn every_prose_copy_states_the_cap_and_the_raise() {
            let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let doc = |path: &str| crate::core::knowhow::doc_family_text(&repo, path);
            let cap = format!("{CAP_MULTIPLE} times");
            let raise = match RAISE_SHARE {
                0.5 => "half the estimate",
                other => panic!("say how far a raise moves the cap ({other}), then pin it here"),
            };
            for path in ["system-knowhow/preferences.md", "docs/glossary.md"] {
                assert!(doc(path).contains(&cap), "{path} omits {cap}");
            }
            for path in ["system-knowhow/thread-events.md", "docs/glossary.md"] {
                assert!(doc(path).contains(raise), "{path} omits {raise}");
            }
        }
    }
}
