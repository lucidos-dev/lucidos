//! Waiting cards that a standing grant on another card covers (decision 17 of
//! `docs/plans/2026-12-18-command-judge-failures-never-break-work.md`).
//!
//! Each card runs its own grant check again, so a grant only resolves the
//! cards whose own policy it satisfies. Allow once and Deny resolve no other
//! card.

use serde_json::Value;
use uuid::Uuid;

use crate::core::grants::GrantFile;
use crate::engine::agent_permission::allow_covered_agent_card;
use crate::engine::command_permission::allow_covered_command_card;
use crate::engine::command_recheck::{resume_parked_run, run_thread_of};
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::tool_grants;
use crate::engine::thread_events::permission::batch::BatchItem;
use crate::engine::thread_events::{
    AnswerKind, CoveringGrant, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::ports::guard::GuardHost;
use crate::triggers::config::TriggerProgramGrant;

/// INVARIANT: Resolve every waiting card, in any thread, that its own grant
/// check now allows. `by` is the card whose standing grant was just recorded.
pub async fn resolve_covered_gates(
    host: &dyn GuardHost,
    by: CoveringGrant,
    actor: Option<MessageOrigin>,
) {
    let registry = host.tool_registry();
    let chat = host.pending_command_permission().lock().unwrap().rechecks();
    for (request_id, thread_id, recheck) in chat {
        let granted =
            tool_grants::granted_lines(host.event_bus(), GrantFile::AgentCommands, Some(thread_id))
                .await;
        if recheck(&granted, registry).await {
            allow_covered_command_card(host, &request_id, &by, actor.clone()).await;
        }
    }
    let agent = host.pending_agent_permission().lock().unwrap().rechecks();
    for (request_id, thread_id, recheck) in agent {
        let granted = tool_grants::granted_lines(
            host.event_bus(),
            GrantFile::CodingAgentTools,
            Some(thread_id),
        )
        .await;
        if recheck(&granted, registry).await {
            allow_covered_agent_card(host, &request_id, &by, actor.clone()).await;
        }
    }
    resolve_covered_trigger_cards(host, &by, actor).await;
}

async fn resolve_covered_trigger_cards(
    host: &dyn GuardHost,
    by: &CoveringGrant,
    actor: Option<MessageOrigin>,
) {
    let cards = match waiting_trigger_cards(host.pool()).await {
        Ok(cards) => cards,
        Err(error) => {
            crate::log_legacy!("[CommandGuard] The waiting trigger cards are unreadable: {error}");
            return;
        }
    };
    for (thread_id, tool_use_id, item) in cards {
        if !trigger_card_covered_now(host, &item) {
            continue;
        }
        let answered = host
            .event_bus()
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id,
                    answer: AnswerKind::GrantCovered { by: by.clone() },
                    quiet: false,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Trigger),
                    actor: actor.clone(),
                    ..EventMeta::NONE
                },
            })
            .await;
        match answered {
            Ok(_) => resume_parked_run(host, &item, thread_id).await,
            Err(error) => crate::log_legacy!(
                "[CommandGuard] The covered card on thread {thread_id} was not resolved: {error}"
            ),
        }
    }
}

fn trigger_card_covered_now(host: &dyn GuardHost, item: &BatchItem) -> bool {
    let trigger_id = match item {
        BatchItem::TriggerProgramGrant { trigger_id, .. }
        | BatchItem::TriggerCommandGrant { trigger_id, .. } => trigger_id,
        _ => return false,
    };
    let configs = host.trigger_configs().read().unwrap();
    configs.get(trigger_id).is_some_and(|config| {
        trigger_card_covered(
            item,
            &config.definition_digest(),
            &config.program_grants,
            &config.program_denies,
        )
    })
}

/// INVARIANT: A trigger card is covered only while the trigger is unchanged.
/// Its grants must cover every program the card needs, and no deny may name one.
fn trigger_card_covered(
    item: &BatchItem,
    digest: &str,
    grants: &[TriggerProgramGrant],
    denies: &[String],
) -> bool {
    let granted = |pattern: &String| {
        grants
            .iter()
            .any(|grant| grant.legacy.is_none() && &grant.pattern == pattern)
    };
    let denied = |pattern: &String| denies.contains(pattern);
    match item {
        BatchItem::TriggerProgramGrant {
            definition_digest,
            pattern,
            queue_entry_id: None,
            ..
        } => definition_digest == digest && granted(pattern) && !denied(pattern),
        BatchItem::TriggerCommandGrant {
            definition_digest,
            covering,
            ..
        } => {
            definition_digest == digest
                && !covering.is_empty()
                && covering.iter().all(granted)
                && !covering.iter().any(denied)
        }
        _ => false,
    }
}

/// Open cards of parked trigger intent runs that ask for a program grant.
async fn waiting_trigger_cards(
    pool: &sqlx::PgPool,
) -> Result<Vec<(Uuid, String, BatchItem)>, sqlx::Error> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT q.thread_id, q.payload->>'tool_use_id', \
                    q.payload->'permission_request'->'batch'->'items'->0 \
               FROM events q \
              WHERE q.event_type = 'UserQuestionAsked' \
                AND COALESCE((q.payload->'permission_request'->>'holds_a_turn')::boolean, false) \
                AND q.payload->'permission_request'->'batch'->'items'->0->>'kind' \
                    IN ('trigger_program_grant', 'trigger_command_grant') \
                AND {open} \
                AND NOT EXISTS (SELECT 1 FROM events t WHERE t.thread_id = q.thread_id \
                                  AND t.sequence > q.sequence \
                                  AND t.event_type IN ('ResponseGenerated', 'ResponseCanceled', \
                                                       'ResponseAborted', 'ResponseFailed')) \
              ORDER BY q.sequence",
            open = crate::engine::question_park_sql::open_posted_card_sql("q", "q.thread_id"),
        )
    });
    let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(&SQL).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(thread_id, tool_use_id, item)| {
            let item: BatchItem = serde_json::from_value(item).ok()?;
            run_thread_of(&item).filter(|run| *run == thread_id)?;
            Some((thread_id, tool_use_id, item))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(pattern: &str) -> TriggerProgramGrant {
        TriggerProgramGrant {
            pattern: pattern.into(),
            legacy: None,
        }
    }

    fn program_card(pattern: &str) -> BatchItem {
        BatchItem::TriggerProgramGrant {
            trigger_id: "t".into(),
            definition_digest: "d".into(),
            pattern: pattern.into(),
            queue_entry_id: None,
            run_thread_id: Uuid::nil(),
        }
    }

    fn command_card(covering: &[&str]) -> BatchItem {
        BatchItem::TriggerCommandGrant {
            trigger_id: "t".into(),
            definition_digest: "d".into(),
            command: "git status && jq . x".into(),
            covering: covering.iter().map(|p| p.to_string()).collect(),
            run_thread_id: Uuid::nil(),
        }
    }

    #[test]
    fn a_program_card_is_covered_only_by_its_own_grant_on_an_unchanged_trigger() {
        let card = program_card("Bash(git:*)");
        assert!(trigger_card_covered(
            &card,
            "d",
            &[grant("Bash(git:*)")],
            &[]
        ));
        assert!(!trigger_card_covered(
            &card,
            "d",
            &[grant("Bash(jq:*)")],
            &[]
        ));
        assert!(
            !trigger_card_covered(&card, "changed", &[grant("Bash(git:*)")], &[]),
            "a trigger edited since the card keeps the card with the owner"
        );
        assert!(!trigger_card_covered(
            &card,
            "d",
            &[grant("Bash(git:*)")],
            &["Bash(git:*)".into()]
        ));
    }

    #[test]
    fn a_command_card_needs_every_covering_grant_and_no_denied_segment() {
        let card = command_card(&["Bash(git:*)", "Bash(jq:*)"]);
        let both = [grant("Bash(git:*)"), grant("Bash(jq:*)")];
        assert!(trigger_card_covered(&card, "d", &both, &[]));
        assert!(
            !trigger_card_covered(&card, "d", &both[..1], &[]),
            "a partly covered card stays open"
        );
        assert!(!trigger_card_covered(
            &card,
            "d",
            &both,
            &["Bash(jq:*)".into()]
        ));
    }

    #[test]
    fn a_command_no_program_grant_covers_is_never_covered() {
        let card = command_card(&[]);
        assert!(!trigger_card_covered(
            &card,
            "d",
            &[grant("Bash(curl:*)")],
            &[]
        ));
    }
}
