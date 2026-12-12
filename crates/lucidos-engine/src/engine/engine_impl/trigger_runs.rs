//! Off-schedule trigger runs: firing an existing trigger once, right now.
//!
//! Part of the `LucidosEngine` inherent impl, split from engine_impl.rs.
//!
//! An **off-schedule run** is deliberately *indistinguishable* downstream from
//! a scheduled fire. It submits the same [`ThreadQueueRequest::Cron`] the
//! scheduler submits, so it inherits `ACTIVE_TRIGGER_ID`, `ACTIVE_TASK_COUNT`,
//! the trigger event channel, `go_to_review`, the side-effect grant, the
//! per-trigger concurrency cap, and `record_trigger_executed` without adding a
//! `TriggerInvocation` variant, an event type, or an actor stamp. Nothing
//! downstream has to learn a third case: in particular `catch_up_decision`
//! reads `last_run` as "did this work happen", not "did the schedule fire", so
//! an off-schedule run correctly suppresses a redundant restart-time catch-up.
//!
//! What is *not* indistinguishable is the answer given to the caller. Four
//! situations would otherwise report a run that never happened, and each is
//! refused or reported instead.

use super::super::*;
use crate::triggers::TriggerConfig;

/// Why an off-schedule run request cannot proceed. Each variant is a case where
/// submitting anyway would report a run that does not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunRefusal {
    /// No trigger with this id is registered.
    NotFound { trigger_id: String },
    /// The caller is itself a trigger fire. Refused even when the target is the
    /// firing trigger's own id: self-pause and self-delete terminate, self-run
    /// recurses, and the per-trigger concurrency cap of 1 turns that into a
    /// queue that grows by one entry per fire rather than stopping it.
    InsideTriggerFire {
        active_id: String,
        active_name: String,
    },
    /// The trigger is paused. Submitting would be dropped by the queue executor
    /// with only a log line, which is a quieter version of the bug this whole
    /// operation exists to fix.
    Paused { name: String },
    /// The trigger has no cron schedule, so a payload-less fire is a shape it
    /// has never had: an intent run would find no `## Triggering Event` block
    /// and a script run would get none of the `TRIGGER_EVENT_*` env vars.
    /// Emitting the subscribed event reproduces a real fire faithfully.
    EventOnly {
        name: String,
        event_types: Vec<String>,
    },
}

impl RunRefusal {
    /// User- and agent-facing explanation. Names the trigger and, where there
    /// is one, the action that does work instead.
    pub fn message(&self) -> String {
        match self {
            Self::NotFound { trigger_id } => {
                format!("No trigger found with ID {}", trigger_id)
            }
            Self::InsideTriggerFire {
                active_id,
                active_name,
            } => format!(
                "Off-schedule runs are disabled during trigger fires. You are currently \
                 executing trigger '{}' (id: {}). Execute the trigger's steps directly \
                 instead; running a trigger from inside a fire recurses.",
                active_name, active_id
            ),
            Self::Paused { name } => format!(
                "Trigger '{}' is paused, so it fires nothing. Resume it first if it should \
                 run now (resuming restores the schedule; it does not itself run anything).",
                name
            ),
            Self::EventOnly { name, event_types } => {
                let subscriptions = if event_types.is_empty() {
                    "no event subscriptions".to_string()
                } else {
                    event_types.join(", ")
                };
                format!(
                    "Trigger '{}' has no cron schedule, so there is no scheduled fire to \
                     reproduce. It runs on events ({}). Emit one of those events instead, \
                     with a payload that passes any per-entry condition.",
                    name, subscriptions
                )
            }
        }
    }
}

/// What an accepted off-schedule run did. `AlreadyRunning` is a real outcome,
/// not an error: cron admission coalesces a redundant fire, and reporting it as
/// started would be a lie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// Admitted and running now.
    Started { name: String },
    /// Over capacity; runs when capacity frees. `position` is the 1-based queue
    /// slot when the queue reported one, and `None` when it did not: the
    /// `Overflow` arm of `submit` enqueues the entry but returns `position: 0`,
    /// and 0 is not a slot. Unreachable for a cron entry today (overflow needs
    /// 25 already queued, and the second one would have coalesced), but the
    /// outcome must not invent a slot number if that ever changes.
    Queued {
        name: String,
        position: Option<usize>,
    },
    /// A fire of this trigger was already active or queued, so this request was
    /// coalesced away and nothing new started.
    AlreadyRunning { name: String },
}

impl RunOutcome {
    /// Machine-readable discriminator for API consumers, kebab-case per the
    /// public-API convention. The frontend picks its toast style from this;
    /// `already-running` must never be styled as a successful start.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Queued { .. } => "queued",
            Self::AlreadyRunning { .. } => "already-running",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Started { name } => {
                format!("Started an off-schedule run of trigger '{}'.", name)
            }
            Self::Queued { name, position } => {
                let slot = match position {
                    Some(p) => format!(" at position {}", p),
                    None => String::new(),
                };
                format!(
                    "Queued an off-schedule run of trigger '{}'{} (system at capacity); \
                     it runs when capacity frees.",
                    name, slot
                )
            }
            Self::AlreadyRunning { name } => format!(
                "Trigger '{}' is already running (or queued), so nothing new was started. \
                 Scheduled fires coalesce to at most one pending run per trigger.",
                name
            ),
        }
    }
}

/// Pure precondition check for an off-schedule run, ordered so the most
/// specific refusal wins. `config` is `None` when no trigger has the id;
/// `active_trigger_id` / `active_trigger_name` come from `ACTIVE_TRIGGER_ID` at
/// the call site and are `None` outside a trigger fire.
///
/// Kept pure and separate from the submit so every refusal is unit-testable
/// without an engine, a queue, or a database.
#[doc(hidden)]
pub fn check_off_schedule_run(
    trigger_id: &str,
    config: Option<&TriggerConfig>,
    active_trigger_id: Option<&str>,
    active_trigger_name: Option<&str>,
) -> Option<RunRefusal> {
    // The recursion guard comes first: it does not depend on the target
    // existing, and "you cannot do this here" is the more useful answer than
    // "that id is unknown" when a trigger's intent asks to run something.
    if let Some(active_id) = active_trigger_id {
        return Some(RunRefusal::InsideTriggerFire {
            active_id: active_id.to_string(),
            active_name: active_trigger_name.unwrap_or("(unknown)").to_string(),
        });
    }
    let Some(config) = config else {
        return Some(RunRefusal::NotFound {
            trigger_id: trigger_id.to_string(),
        });
    };
    if config.paused {
        return Some(RunRefusal::Paused {
            name: config.name.clone(),
        });
    }
    if config.schedule.is_empty() {
        return Some(RunRefusal::EventOnly {
            name: config.name.clone(),
            event_types: config.on.iter().map(|s| s.event_type.clone()).collect(),
        });
    }
    None
}

impl LucidosEngine {
    /// Fire an existing trigger once, right now, outside its schedule.
    ///
    /// Submits the same [`ThreadQueueRequest::Cron`] the scheduler submits, with
    /// no actor and no cancel token, so the resulting run is indistinguishable
    /// from a scheduled one in every event, projection, and API response.
    ///
    /// Returns as soon as admission is decided; it never awaits
    /// `SubmitOutcome::completion`, because a trigger run is unbounded in
    /// duration and the callers are a chat turn, a CLI invocation, and an HTTP
    /// request.
    pub async fn run_trigger_off_schedule(
        &self,
        trigger_id: &str,
    ) -> Result<RunOutcome, RunRefusal> {
        let active_id = crate::scheduler::user_tasks::current_trigger_id();
        let (config, active_name) = {
            let configs = self.trigger_configs.read().unwrap();
            (
                configs.get(trigger_id).cloned(),
                active_id
                    .as_deref()
                    .and_then(|id| configs.get(id).map(|c| c.name.clone())),
            )
        };

        if let Some(refusal) = check_off_schedule_run(
            trigger_id,
            config.as_ref(),
            active_id.as_deref(),
            active_name.as_deref(),
        ) {
            return Err(refusal);
        }
        let name = config
            .expect("check_off_schedule_run rejects a missing config")
            .name;

        log_legacy!(
            "[Triggers] Off-schedule run requested for '{}' ({})",
            name,
            trigger_id
        );
        let outcome = self
            .thread_queue
            .submit(
                crate::engine::thread_queue::ThreadQueueRequest::Cron {
                    retry_of: None,
                    trigger_id: trigger_id.to_string(),
                },
                None,
            )
            .await;

        Ok(if outcome.coalesced {
            RunOutcome::AlreadyRunning { name }
        } else if outcome.admitted {
            RunOutcome::Started { name }
        } else {
            RunOutcome::Queued {
                name,
                // 0 is `submit`'s "no slot reported" (the Overflow arm), not a
                // queue position; Queue reports 1-based.
                position: (outcome.position > 0).then_some(outcome.position),
            }
        })
    }
}
