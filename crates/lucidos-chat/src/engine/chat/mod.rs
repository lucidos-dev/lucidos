pub(crate) mod agent_archive;
pub(crate) mod child_detach;
pub(crate) mod child_follow_up;
mod events;
#[cfg(test)]
mod held_deliveries;
pub(crate) mod held_messages;
mod images;
pub mod process;
mod process_cc;
pub(crate) mod process_helpers;
pub(crate) mod queued_recovery;
pub mod recovery;
pub(crate) mod rerun;
pub mod rung;
pub(crate) mod spawn;
pub(crate) mod title;

pub(crate) use crate::engine::message_events::make_message_received;
use crate::engine::PreEmittedOrigin;

#[cfg(feature = "test-support")]
pub async fn spawn_child_chat_turn_for_test(
    engine: &crate::engine::LucidosEngine,
    child: uuid::Uuid,
    parent: uuid::Uuid,
    text: &str,
) {
    use crate::engine::chat::process::ChatProcessExt;
    let _ = engine
        .process_message_with_steps(
            text,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
            None,
            Some(child),
            None,
            None,
            None,
            Some(parent),
            None,
            None,
            crate::engine::thread_events::ActorMode::Agent,
            None,
            None,
            None,
            None,
            None,
            None,
            crate::engine::FollowUpUrgency::Normal,
            None,
            None,
        )
        .await;
}
pub(crate) use title::{generate_thread_title, spawn_naming, title_call};
