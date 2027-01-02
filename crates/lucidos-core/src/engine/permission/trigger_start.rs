use std::collections::HashMap;
use std::sync::RwLock;

use uuid::Uuid;

use super::menu::{ALLOW_FOR_THIS_THREAD_LABEL, DONT_ALLOW_LABEL};
use super::{
    one_line, Action, Holder, Lifetime, PermissionCardText, PermissionChoice, RequestCard,
    RequestOption,
};
use crate::ports::scheduler::triggers::TriggerConfig;

pub const ALWAYS_ALLOW_TRIGGER_START_LABEL: &str = "Always allow for this trigger";

pub fn trigger_start_card(
    trigger_configs: &RwLock<HashMap<String, TriggerConfig>>,
    thread_id: Uuid,
    trigger_id: &str,
    existing_agent: bool,
) -> Option<RequestCard> {
    let configs = trigger_configs.read().unwrap();
    let config = configs.get(trigger_id)?;
    let name = one_line(&config.name);
    let request = if existing_agent {
        "run this coding agent"
    } else {
        "start a coding agent from this thread"
    };
    let refusal = if existing_agent {
        "End this turn without running the coding agent."
    } else {
        "Refuse this coding agent. No new thread is created."
    };
    Some(RequestCard {
        question: PermissionCardText::new(&format!("Let trigger \"{name}\" {request}?"))
            .paragraph("The trigger does not have the \"Allow coding agents\" grant.")
            .finish(None),
        header: "Coding agent permission",
        action: Action::StartTriggerCodingAgent,
        breadth: Some(trigger_id.to_owned()),
        options: vec![
            RequestOption {
                label: ALLOW_FOR_THIS_THREAD_LABEL.into(),
                description: format!(
                    "Allow coding-agent starts from this thread, including later runs of \"{name}\" \
                     that continue it. A new thread will still ask."
                ),
                choice: PermissionChoice::grant(Lifetime::ThisThread, Holder::Thread { thread_id }),
            },
            RequestOption {
                label: ALWAYS_ALLOW_TRIGGER_START_LABEL.into(),
                description: format!(
                    "Start this coding agent and turn on \"Allow coding agents\" on \"{name}\" \
                     for future runs. You can turn it off in Triggers."
                ),
                choice: PermissionChoice::GrantTriggerCodingAgent {
                    definition_digest: config.definition_digest(),
                },
            },
            RequestOption {
                label: DONT_ALLOW_LABEL.into(),
                description: refusal.into(),
                choice: PermissionChoice::Refuse,
            },
        ],
        batch: None,
    })
}
