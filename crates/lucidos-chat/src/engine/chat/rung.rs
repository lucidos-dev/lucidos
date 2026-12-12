use uuid::Uuid;

use crate::core::ResolvedModelSelection;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{EventChannel, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::thread_lifecycle::ThreadStatus;
use crate::engine::turn_start_gate::TurnStartGate;

pub use crate::engine::ports::chat::ChatSettingsOutcome;

pub fn turn_open(status: ThreadStatus) -> bool {
    matches!(
        status,
        ThreadStatus::Running | ThreadStatus::WaitingForUserAnswer | ThreadStatus::Paused
    )
}

async fn thread_status(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<ThreadStatus, sqlx::Error> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await?;
    Ok(ThreadStatus::parse(status.as_deref().unwrap_or_default()))
}

async fn record_pick(
    bus: &EventBus,
    gate: &TurnStartGate,
    thread_id: Uuid,
    pair: impl std::future::Future<Output = Result<ResolvedModelSelection, String>>,
    picked_model: String,
    actor: Option<MessageOrigin>,
) -> Result<ChatSettingsOutcome, Box<dyn std::error::Error + Send + Sync>> {
    let _pick = gate.picks.lock().await;
    let _hold = gate.hold(thread_id).await;
    let resolved = match pair.await {
        Ok(resolved) => resolved,
        Err(reason) => return Ok(ChatSettingsOutcome::OffLadder(reason)),
    };
    let ResolvedModelSelection {
        model,
        reasoning_effort,
        provider,
    } = resolved;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChatSettingsChanged {
            model: model.unwrap_or(picked_model),
            reasoning_effort,
            provider,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::with_actor(actor)
        },
    })
    .await?;
    Ok(ChatSettingsOutcome::Recorded)
}

fn check_resolved_provider(
    offer: &crate::runtime::intelligence_ladder::ChatOffer,
    model: &str,
    effort: &str,
    provider: Option<&str>,
) -> Result<(), String> {
    use crate::llm::model_registry::{self, ProviderKind, Unconfigured};
    let chosen = provider
        .map(|provider| {
            ProviderKind::from_name(provider)
                .ok_or_else(|| model_registry::unknown_provider_message(provider))
        })
        .transpose()?;
    let route = model_registry::resolve_route(&offer.routes.registry, model, chosen, |kind| {
        offer.routes.configured.contains(&kind)
    })
    .map_err(|error| match error {
        Unconfigured::Provider(provider) => format!(
            "Provider '{}' is not configured for '{model}'.",
            provider.as_str()
        ),
        Unconfigured::NoSupportedRoute => format!("No configured route serves '{model}'."),
    })?;
    if offer
        .unavailable_routes
        .contains(&(route.provider, model.to_string()))
    {
        return Err(format!(
            "Provider '{}' does not serve '{model}' on this account.",
            route.provider.as_str()
        ));
    }
    if !crate::llm::reasoning::supported_efforts(route.provider, &route.wire_id).contains(&effort) {
        return Err(format!(
            "Provider '{}' does not take {effort} for '{model}'.",
            route.provider.as_str()
        ));
    }
    Ok(())
}

async fn live_pair(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<ResolvedModelSelection, sqlx::Error> {
    let row = sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
        "SELECT payload->>'model', payload->>'reasoning_effort', payload->>'provider' FROM events
         WHERE thread_id = $1 AND (
           (event_type = 'ChatTurnSettingsResolved' AND payload->>'request_event_id' IS NOT NULL)
           OR (event_type IN ('MessageReceived', 'TriggerStarted') AND payload->>'request_event_id' IS NULL)
         ) ORDER BY (event_type = 'ChatTurnSettingsResolved') DESC, sequence DESC LIMIT 1"
    ).bind(thread_id).fetch_optional(pool).await?;
    Ok(row
        .map(
            |(model, reasoning_effort, provider)| ResolvedModelSelection {
                model,
                reasoning_effort,
                provider,
            },
        )
        .unwrap_or_default())
}

async fn turn_runs(
    pool: &sqlx::PgPool,
    gate: &TurnStartGate,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let _pick = gate.picks.lock().await;
    let Some(_hold) = gate.try_hold(thread_id) else {
        return Ok(true);
    };
    Ok(turn_open(thread_status(pool, thread_id).await?))
}

async fn running_turn_overrides(
    pool: &sqlx::PgPool,
    gate: &TurnStartGate,
    thread_id: Uuid,
) -> Result<ResolvedModelSelection, sqlx::Error> {
    if turn_runs(pool, gate, thread_id).await? {
        live_pair(pool, thread_id).await
    } else {
        Ok(ResolvedModelSelection::default())
    }
}

#[easy_ext::ext(RungExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn chat_turn_runs(&self, thread_id: Uuid) -> Result<bool, sqlx::Error> {
        turn_runs(self.pool(), &self.turn_start_gate, thread_id).await
    }

    async fn running_turn_overrides(
        &self,
        thread_id: Uuid,
    ) -> Result<ResolvedModelSelection, sqlx::Error> {
        running_turn_overrides(self.pool(), &self.turn_start_gate, thread_id).await
    }

    async fn record_chat_settings(
        &self,
        thread_id: Uuid,
        pick: ResolvedModelSelection,
        actor: Option<MessageOrigin>,
        require_ladder_pick: bool,
    ) -> Result<ChatSettingsOutcome, Box<dyn std::error::Error + Send + Sync>> {
        use crate::runtime::intelligence_ladder::{self, ChatOffer, IntelligenceRung};
        let picked_model = pick.model.clone().unwrap_or_default();
        let requested_effort = pick.reasoning_effort.clone();
        let requested_provider = pick.provider.clone();
        let resolve = async {
            let resolved = self.resolve_chat_pair(thread_id, pick).await;
            if require_ladder_pick {
                let (Some(model), Some(effort)) = (
                    resolved.model.as_deref(),
                    resolved.reasoning_effort.as_deref(),
                ) else {
                    return Err("The resolved pick needs both a model and an effort on the Lucidos Agent's ladder.".to_string());
                };
                if let Some(requested) = requested_effort
                    .as_deref()
                    .filter(|requested| *requested != effort)
                {
                    return Err(format!(
                        "The thread's route for '{model}' does not take {requested}."
                    ));
                }
                if let Some(requested) = requested_provider
                    .as_deref()
                    .filter(|requested| resolved.provider.as_deref() != Some(requested))
                {
                    return Err(format!("'{model}' has no route on '{requested}'."));
                }
                let offer = ChatOffer::load(self.pool(), self.model_routes()).await;
                check_resolved_provider(&offer, model, effort, resolved.provider.as_deref())?;
                intelligence_ladder::load_chat_with_offer(self.pool(), &offer, None)
                    .await
                    .check_pick(&IntelligenceRung::new(model, effort))?;
            }
            Ok(resolved)
        };
        record_pick(
            &self.event_bus,
            &self.turn_start_gate,
            thread_id,
            resolve,
            picked_model,
            actor,
        )
        .await
    }

    async fn resolve_chat_pair(
        &self,
        thread_id: Uuid,
        overrides: ResolvedModelSelection,
    ) -> ResolvedModelSelection {
        crate::engine::chat::process::resolve_available_route_overrides(
            self.pool(),
            &self.model_routes(),
            None,
            Some(thread_id),
            None,
            overrides,
        )
        .await
    }

    async fn live_chat_pair(&self, thread_id: Uuid) -> Result<ResolvedModelSelection, sqlx::Error> {
        live_pair(self.pool(), thread_id).await
    }

    /// INVARIANT: Whether a message for a running turn names a pair other than the one
    /// that turn answers with. The caller refuses such a message before it
    /// records anything, so its override is never dropped silently.
    async fn mid_turn_override_differs(
        &self,
        thread_id: Uuid,
        overrides: ResolvedModelSelection,
    ) -> Result<bool, sqlx::Error> {
        if overrides == ResolvedModelSelection::default() || !self.chat_turn_runs(thread_id).await?
        {
            return Ok(false);
        }
        let live = self.live_chat_pair(thread_id).await?;
        Ok(self.resolve_chat_pair(thread_id, overrides).await != live)
    }
}

#[cfg(test)]
#[path = "rung_tests.rs"]
mod tests;

#[cfg(feature = "test-support")]
pub async fn queued_turns_read_pending_picks_and_keep_explicit_overrides_case(
    engine: std::sync::Arc<crate::engine::LucidosEngine>,
) {
    use crate::engine::chat::process::ChatProcessExt;
    use crate::engine::{thread_events::ActorMode, FollowUpUrgency};
    use lucidos_engine::test_support::seed_chat_thread;
    use std::time::Duration;

    let pair = |model: &str, effort: &str| ResolvedModelSelection {
        model: Some(model.to_string()),
        reasoning_effort: Some(effort.to_string()),
        provider: None,
    };

    for explicit in [false, true] {
        let thread = seed_chat_thread(&engine.event_bus, "hello").await;
        let (_, _rx, guard) = engine.try_register_thread(thread).unwrap();
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::ChatTurnSettingsResolved {
                    model: "mock".into(),
                    reasoning_effort: Some("low".into()),
                    provider: None,
                },
                meta: EventMeta {
                    request_event_id: Some(Uuid::new_v4()),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
        let engine_task = engine.clone();
        let queued = tokio::spawn(async move {
            engine_task
                .process_message_with_steps(
                    "queued regression",
                    explicit.then_some("mock"),
                    None,
                    None,
                    explicit.then_some("high"),
                    None,
                    None,
                    None,
                    Some(false),
                    None,
                    Some(thread),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    ActorMode::Human,
                    None,
                    None,
                    None,
                    Some("Rung regression"),
                    None,
                    None,
                    if explicit {
                        FollowUpUrgency::Normal
                    } else {
                        FollowUpUrgency::Urgent
                    },
                    None,
                    None,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!queued.is_finished());
        for effort in ["high", "medium"] {
            tokio::time::timeout(
                Duration::from_secs(2),
                engine.record_chat_settings(thread, pair("mock", effort), None, false),
            )
            .await
            .expect("a queued turn must release the start gate")
            .unwrap();
        }
        assert_eq!(
            engine
                .live_chat_pair(thread)
                .await
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("low")
        );
        drop(guard);
        tokio::time::timeout(Duration::from_secs(20), queued)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let applied = engine.live_chat_pair(thread).await.unwrap();
        let picks: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM events \
             WHERE thread_id = $1 AND event_type = 'ChatSettingsChanged' ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(engine.pool())
        .await
        .unwrap();
        assert_eq!(
            picks.len(),
            2,
            "applied settings must not masquerade as user picks"
        );
        assert_eq!(
            applied.reasoning_effort.as_deref(),
            Some(if explicit { "high" } else { "medium" })
        );
    }
}
